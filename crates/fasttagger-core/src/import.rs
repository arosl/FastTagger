//! The import of FastPhotoTagger settings (SPEC.md §3.10).
//!
//! FPT exports its settings as a Java properties file in XML. FPT does not document its keys;
//! the ones below were seen in exports that FPT 4.3 wrote (`VERIFIED_FPT`, SPEC.md §3.1):
//!
//! - `<order>.Metadata.<label>` = `<tags>|<size>|<DB flag>` is a **field**;
//! - `hierkey.<hierarchical tag>` = `<flat tag>` is a **pair** of keyword fields;
//! - `<n>.Keypath` = `<path>` is a **keyword list file**, and `<n>.KeypathN` says whether it is
//!   active;
//! - `Abbreviation.<abbreviation>` = `<expansion>` is an **abbreviation**;
//! - `Slideshow.<name>` is a setting of the **slideshow** (FPT's "Program Settings / Slideshow"):
//!   the caption's tags (`metadata`, `metaother`), its size, place and letters, whether it is over
//!   the photo, the seconds of a slide, whether it plays from the start and whether its buttons are
//!   there.
//!
//! Every other setting, and one of these that is not in its form, is kept as inactive import
//! data in the import report. A field whose tags FastTagger cannot write stays read-only, and
//! FPT's own data files next to the export are noted and not used, except the keywords that FPT
//! suggests (`autokeywords.txt`): those can be added to the ones that FastTagger suggests, which
//! are in a file of their own ([`crate::suggest`]). Nothing is activated before
//! the user has seen the preview and what it will change; applying is one database transaction;
//! the export is only ever read.

use crate::engine::{
    CAPTION_FONT, CAPTION_SHARE, CaptionPlace, Engine, KeywordFileSetting, SLIDE_SECONDS, Settings, SlideshowSettings,
    check_configuration,
};
use crate::model::{Error, ErrorKind, Result, hex, new_id, now_ms};
use crate::plan::{self, FieldDefinition, TagKind, Target};
use crate::suggest::Suggestions;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The largest export that is read, the most settings it may hold, and the deepest nesting.
const LARGEST: u64 = 16 * 1024 * 1024;
const MOST_ENTRIES: usize = 100_000;
const DEEPEST: usize = 64;

/// The keywords that FPT suggests, one per line.
const FPT_SUGGESTIONS: &str = "autokeywords.txt";

/// FPT's own data files (SPEC.md §1.6). They are noted when they are found next to the
/// export or in FPT's folder, and never used; but for the keywords in [`FPT_SUGGESTIONS`], which
/// are used when the user chooses so.
const FPT_FILES: [&str; 5] = [
    "exiftool.txt",
    FPT_SUGGESTIONS,
    "multikeywords.txt",
    "search.txt",
    "fastphototagger_ps.txt",
];

/// One setting of the export: where it is in the file, and its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub value: String,
}

fn malformed(text: &str, at: usize, what: &str) -> Error {
    let line = text.get(..at).map_or(1, |before| before.matches('\n').count() + 1);
    Error::invalid(format!(
        "the settings file is not well-formed XML at line {line}: {what}"
    ))
}

/// Replaces the five predefined entities and character references. An entity that a document
/// type declares is never expanded: it stays as it is written, and that is noted.
fn decode_entities(text: &str, notes: &mut Vec<String>) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let name = after.find(';').filter(|end| *end <= 10).map(|end| &after[..end]);
        let character = match name {
            Some("lt") => Some('<'),
            Some("gt") => Some('>'),
            Some("amp") => Some('&'),
            Some("quot") => Some('"'),
            Some("apos") => Some('\''),
            Some(reference) => reference
                .strip_prefix("#x")
                .map(|digits| u32::from_str_radix(digits, 16))
                .or_else(|| reference.strip_prefix('#').map(str::parse))
                .and_then(|code| code.ok())
                .and_then(char::from_u32),
            None => None,
        };
        match (character, name) {
            (Some(character), Some(name)) => {
                decoded.push(character);
                rest = &after[name.len() + 1..];
            }
            _ => {
                let note = "an entity that this reader does not expand was left as it is written";
                if !notes.iter().any(|known| known == note) {
                    notes.push(note.to_string());
                }
                decoded.push('&');
                rest = after;
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

/// The name and the attributes of a start tag, without its angle brackets.
fn parse_tag(text: &str, at: usize, inner: &str, notes: &mut Vec<String>) -> Result<(String, Vec<(String, String)>)> {
    let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
    let name = &inner[..name_end];
    if name.is_empty() {
        return Err(malformed(text, at, "a tag has no name"));
    }
    let mut attributes = Vec::new();
    let mut rest = inner[name_end..].trim_start();
    while !rest.is_empty() {
        let equals = rest
            .find('=')
            .ok_or_else(|| malformed(text, at, "an attribute has no value"))?;
        let attribute = rest[..equals].trim();
        let value = rest[equals + 1..].trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
        let Some(quote) = quote else {
            return Err(malformed(text, at, "an attribute value is not quoted"));
        };
        let end = value[1..]
            .find(quote)
            .ok_or_else(|| malformed(text, at, "an attribute value is not closed"))?;
        attributes.push((attribute.to_string(), decode_entities(&value[1..=end], notes)));
        rest = value[end + 2..].trim_start();
    }
    Ok((name.to_string(), attributes))
}

struct Open {
    name: String,
    /// What the element is called in a key: its `name` or `key` attribute, or its tag name.
    label: String,
    /// It has a `key` attribute, so its text is a value that is kept as it is.
    keyed: bool,
    has_children: bool,
    text: String,
}

/// Reads an XML document into settings. It understands elements, attributes, text, comments,
/// CDATA sections and processing instructions. A document type declaration is skipped as a
/// whole; nothing it declares is used.
///
/// - `<entry key="k">v</entry>` (the shape of Java property files, and of FPT's exports) is the
///   setting `k`. Its value is kept to the last space, and may be empty.
/// - `<entry key="k" value="v"/>` (the shape of Java preference files) is the setting `k` too.
/// - An element that holds only text is a setting named by the element.
/// - Any other attribute is a setting named `element@attribute`.
///
/// A key is the path of the elements above, each by its `name` or `key` attribute or, without
/// one, by its tag name.
fn parse_xml(text: &str) -> Result<(Vec<Entry>, Vec<String>)> {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut at = 0;
    let path = |open: &[Open], last: &str| {
        let mut parts: Vec<&str> = open.iter().map(|element| element.label.as_str()).collect();
        parts.push(last);
        parts.join("/")
    };
    while let Some(rest) = text.get(at..).filter(|rest| !rest.is_empty()) {
        if entries.len() > MOST_ENTRIES {
            return Err(Error::invalid(
                "the settings file holds more settings than FastTagger reads",
            ));
        }
        if let Some(after) = rest.strip_prefix("<!--") {
            let end = after
                .find("-->")
                .ok_or_else(|| malformed(text, at, "a comment is not closed"))?;
            at += 4 + end + 3;
        } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let end = after
                .find("]]>")
                .ok_or_else(|| malformed(text, at, "a CDATA section is not closed"))?;
            if let Some(element) = open.last_mut() {
                element.text.push_str(&after[..end]);
            }
            at += 9 + end + 3;
        } else if rest.starts_with("<?") {
            let end = rest
                .find("?>")
                .ok_or_else(|| malformed(text, at, "a processing instruction is not closed"))?;
            at += end + 2;
        } else if rest.starts_with("<!") {
            // A document type declaration, with or without an internal subset. Every properties
            // file of Java names its document type; only a file that declares something itself
            // is worth a note.
            let close = rest.find('>').unwrap_or(rest.len());
            let end = match rest.find('[').filter(|bracket| *bracket < close) {
                Some(bracket) => {
                    notes.push("the file declares a document type of its own; nothing it declares is used".to_string());
                    rest[bracket..]
                        .match_indices(']')
                        .find(|(index, _)| rest[bracket + index + 1..].trim_start().starts_with('>'))
                        .and_then(|(index, _)| rest[bracket + index..].find('>').map(|more| bracket + index + more))
                }
                None => rest.find('>'),
            };
            let end = end.ok_or_else(|| malformed(text, at, "a declaration is not closed"))?;
            at += end + 1;
        } else if let Some(after) = rest.strip_prefix("</") {
            let end = after
                .find('>')
                .ok_or_else(|| malformed(text, at, "a closing tag is not closed"))?;
            let closed = open
                .pop()
                .ok_or_else(|| malformed(text, at, "a closing tag has no opening tag"))?;
            if closed.name != after[..end].trim() {
                return Err(malformed(text, at, "a closing tag does not match its opening tag"));
            }
            let written = if closed.keyed {
                closed.text.as_str()
            } else {
                closed.text.trim()
            };
            let value = decode_entities(written, &mut notes);
            if !closed.has_children && (closed.keyed || !value.is_empty()) {
                entries.push(Entry {
                    key: path(&open, &closed.label),
                    value,
                });
            }
            at += 2 + end + 1;
        } else if rest.starts_with('<') {
            // The end of the tag is the first '>' that is not inside a quoted value.
            let mut quote = None;
            let end = rest.char_indices().find_map(|(index, c)| match (quote, c) {
                (None, '>') => Some(index),
                (None, '"' | '\'') => {
                    quote = Some(c);
                    None
                }
                (Some(open), c) if open == c => {
                    quote = None;
                    None
                }
                _ => None,
            });
            let end = end.ok_or_else(|| malformed(text, at, "a tag is not closed"))?;
            let inner = &rest[1..end];
            let (inner, self_closing) = match inner.strip_suffix('/') {
                Some(inner) => (inner, true),
                None => (inner, false),
            };
            let (name, attributes) = parse_tag(text, at, inner, &mut notes)?;
            if open.len() >= DEEPEST {
                return Err(malformed(text, at, "the elements are nested too deeply"));
            }
            if let Some(parent) = open.last_mut() {
                parent.has_children = true;
            }
            let attribute = |wanted: &str| {
                attributes
                    .iter()
                    .find(|(name, _)| name == wanted)
                    .map(|(_, value)| value.clone())
            };
            let naming = ["name", "key"]
                .into_iter()
                .find(|naming| attributes.iter().any(|(name, _)| name == naming));
            let label = naming.and_then(attribute).unwrap_or_else(|| name.clone());
            let mut keyed = naming == Some("key");
            match (attribute("key"), attribute("value")) {
                (Some(key), Some(value)) => {
                    entries.push(Entry {
                        key: path(&open, &key),
                        value,
                    });
                    keyed = false;
                }
                _ => {
                    for (attribute, value) in &attributes {
                        if Some(attribute.as_str()) != naming {
                            entries.push(Entry {
                                key: format!("{}@{attribute}", path(&open, &label)),
                                value: value.clone(),
                            });
                        }
                    }
                }
            }
            if !self_closing {
                open.push(Open {
                    name,
                    label,
                    keyed,
                    has_children: false,
                    text: String::new(),
                });
            } else if keyed {
                entries.push(Entry {
                    key: path(&open, &label),
                    value: String::new(),
                });
            }
            at += end + 1;
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            match open.last_mut() {
                Some(element) => element.text.push_str(&rest[..end]),
                None if rest[..end].trim().is_empty() => {}
                None => return Err(malformed(text, at, "there is text outside of every element")),
            }
            at += end;
        }
    }
    if !open.is_empty() {
        return Err(malformed(text, text.len(), "an element is not closed"));
    }
    notes.dedup();
    Ok((entries, notes))
}

/// Reads the settings of an export. The second part of the result is what the reader noted
/// about the file.
pub fn read_entries(bytes: &[u8]) -> Result<(Vec<Entry>, Vec<String>)> {
    let (text, encoding_note) = crate::keywords::decode(bytes);
    let (entries, mut notes) = parse_xml(&text)?;
    notes.extend(encoding_note.map(str::to_string));
    Ok((entries, notes))
}

/// What a setting of FPT's is, by its key.
enum Meaning<'a> {
    Field { order: u64, label: &'a str },
    Pair { hierarchical: &'a str },
    List(u64),
    ListState(u64),
    Abbreviation(&'a str),
    Slideshow(&'a str),
}

/// The names of FPT's slideshow settings (`Slideshow.<name>`) that FastTagger knows, in the order
/// of FPT's panel. The two of the caption are one setting here.
const SLIDESHOW_NAMES: [&str; 9] = [
    "metadata",
    "metaother",
    "size",
    "location",
    "overlaid",
    "fontsize",
    "time",
    "auto",
    "controls",
];

/// What the key of an entry says it is. `None` for a setting that FastTagger does not use.
fn meaning(key: &str) -> Option<Meaning<'_>> {
    let key = key.strip_prefix("properties/")?;
    if let Some(short) = key.strip_prefix("Abbreviation.") {
        return Some(Meaning::Abbreviation(short));
    }
    if let Some(name) = key.strip_prefix("Slideshow.") {
        return SLIDESHOW_NAMES.contains(&name).then_some(Meaning::Slideshow(name));
    }
    if let Some(hierarchical) = key.strip_prefix("hierkey.") {
        return Some(Meaning::Pair { hierarchical });
    }
    let (number, rest) = key.split_once('.')?;
    if !number.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let number = number.parse().ok()?;
    match rest {
        "Keypath" => Some(Meaning::List(number)),
        "KeypathN" => Some(Meaning::ListState(number)),
        _ => rest
            .strip_prefix("Metadata.")
            .map(|label| Meaning::Field { order: number, label }),
    }
}

/// A keyword list file that the export names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordFileCandidate {
    /// The file, as a full path where it could be found.
    pub path: String,
    /// The setting that names it, and how it names it.
    pub key: String,
    pub written: String,
    /// The file is there and can be read. Only such a file can be activated.
    pub found: bool,
    /// The setting that says whether FPT used the list, and what it says.
    pub state_key: Option<String>,
    pub active: Option<bool>,
}

/// A field of FPT's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldCandidate {
    pub key: String,
    /// FPT's label. The user may correct it.
    pub label: String,
    /// FPT's tags, in its order.
    pub tags: Vec<String>,
    /// FPT's size word (`large`, `small`, `none`, or empty where none was set), as it is written.
    pub size: String,
    /// FPT's database flag, where the export says it in the form that is known.
    pub in_db: Option<bool>,
    /// Why a field with these tags would be read-only, or empty.
    pub read_only: String,
}

impl FieldCandidate {
    /// FPT shows the field on its screen (`DOCUMENTED_FPT`: a field of the size `none` is in
    /// its database only).
    pub fn on_screen(&self) -> bool {
        !self.size.trim().eq_ignore_ascii_case("none")
    }

    fn definition(&self, id: String, label: String, provenance: &str) -> FieldDefinition {
        FieldDefinition {
            id,
            label,
            tags: self.tags.clone(),
            multiline: self.size.trim().eq_ignore_ascii_case("large"),
            legacy_size: Some(self.size.clone()),
            legacy_db: self.in_db,
            flat_field: None,
            provenance: provenance.to_string(),
        }
    }

    /// FPT's definition in words.
    pub fn legacy(&self) -> String {
        format!(
            "{}; size {}; {}",
            self.tags.join(", "),
            match self.size.trim() {
                "" => "not set",
                size => size,
            },
            match self.in_db {
                Some(true) => "in FPT's database",
                Some(false) => "not in FPT's database",
                None => "database flag not known",
            }
        )
    }
}

/// A hierarchical keyword tag and the flat tag that FPT fills along with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairCandidate {
    pub key: String,
    pub hierarchical: String,
    pub flat: String,
}

/// An abbreviation of FPT's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbbreviationCandidate {
    pub key: String,
    pub short: String,
    pub long: String,
    /// Why FastTagger cannot use it, or empty.
    pub problem: String,
}

/// What a setting of FPT's slideshow is in FastTagger's [`SlideshowSettings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlideshowValue {
    /// The tags of the caption, in FPT's order; none where FPT showed no caption.
    Caption(Vec<String>),
    Share(u8),
    /// `None` is FPT's place "none": no caption.
    Place(Option<CaptionPlace>),
    Overlay(bool),
    FontSize(u8),
    Seconds(u16),
    AutoStart(bool),
    Controls(bool),
}

/// A setting of FPT's slideshow (its "Program Settings / Slideshow").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlideshowCandidate {
    /// The settings of the export that hold it: two for the caption (`Slideshow.metadata` and
    /// `Slideshow.metaother`), one for the others.
    pub keys: Vec<String>,
    /// What it is, in FPT's words.
    pub what: String,
    /// What the export says, as it is written.
    pub legacy: String,
    /// What FastTagger can take from it; `None` where nothing.
    pub value: Option<SlideshowValue>,
    /// Why FastTagger cannot use it, or empty.
    pub problem: String,
}

/// Java's reading of a yes or no (`Boolean.parseBoolean`), which FPT 4.3 shows: `true` in any case
/// is yes, and everything else no (FPT 4.3's import read `yes` as no).
fn java_bool(value: &str) -> bool {
    value.eq_ignore_ascii_case("true")
}

/// The slideshow settings of the export (`entries` by name, the last of each), in the order of
/// FPT's panel.
fn slideshow_of(entries: &HashMap<&str, &Entry>) -> Vec<SlideshowCandidate> {
    let mut found = Vec::new();
    let (metadata, other) = (entries.get("metadata").copied(), entries.get("metaother").copied());
    if metadata.is_some() || other.is_some() {
        // FPT writes the first ticked tag into `metadata` and the others into `metaother`.
        let tags: Vec<String> = metadata
            .into_iter()
            .chain(other)
            .flat_map(|entry| entry.value.split(','))
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect();
        found.push(SlideshowCandidate {
            keys: metadata
                .into_iter()
                .chain(other)
                .map(|entry| entry.key.clone())
                .collect(),
            what: "Metadata Tag for caption".to_string(),
            legacy: if tags.is_empty() {
                "no tag".to_string()
            } else {
                tags.join(", ")
            },
            value: Some(SlideshowValue::Caption(tags)),
            problem: String::new(),
        });
    }
    let number = |value: &str, (least, most): (u16, u16)| {
        value
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|n| (least..=most).contains(n))
            .ok_or(format!("FastTagger takes {least} to {most}"))
    };
    let wide = |(least, most): (u8, u8)| (u16::from(least), u16::from(most));
    let small = |n: u16| u8::try_from(n).map_err(|_| "it is too large".to_string());
    for name in &SLIDESHOW_NAMES[2..] {
        let Some(entry) = entries.get(name) else { continue };
        let value = entry.value.trim();
        let (what, parsed): (&str, std::result::Result<SlideshowValue, String>) = match *name {
            "size" => (
                "Caption size as % of window",
                number(value, wide(CAPTION_SHARE))
                    .and_then(small)
                    .map(SlideshowValue::Share),
            ),
            "location" => (
                "Caption location",
                match value {
                    "above" => Ok(SlideshowValue::Place(Some(CaptionPlace::Above))),
                    "below" => Ok(SlideshowValue::Place(Some(CaptionPlace::Below))),
                    "left" => Ok(SlideshowValue::Place(Some(CaptionPlace::Left))),
                    "right" => Ok(SlideshowValue::Place(Some(CaptionPlace::Right))),
                    "none" => Ok(SlideshowValue::Place(None)),
                    _ => Err("FPT's places are above, below, left, right and none".to_string()),
                },
            ),
            "overlaid" => ("Overlay caption", Ok(SlideshowValue::Overlay(java_bool(value)))),
            "fontsize" => (
                "Caption font size",
                number(value, wide(CAPTION_FONT))
                    .and_then(small)
                    .map(SlideshowValue::FontSize),
            ),
            "time" => (
                "Slide view time (seconds)",
                number(value, SLIDE_SECONDS).map(SlideshowValue::Seconds),
            ),
            "auto" => ("Auto start slideshow", Ok(SlideshowValue::AutoStart(java_bool(value)))),
            _ => (
                "Show slideshow controls",
                Ok(SlideshowValue::Controls(java_bool(value))),
            ),
        };
        let (value, problem) = match parsed {
            Ok(value) => (Some(value), String::new()),
            Err(why) => (None, why),
        };
        found.push(SlideshowCandidate {
            keys: vec![entry.key.clone()],
            what: what.to_string(),
            legacy: entry.value.clone(),
            value,
            problem,
        });
    }
    found
}

/// What an export holds, before anything is used (SPEC.md §3.10: "The wizard previews everything
/// and lists problems before it enables writes").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportPreview {
    pub source: String,
    pub sha256: String,
    /// Every setting of the export.
    pub entries: Vec<Entry>,
    pub keyword_files: Vec<KeywordFileCandidate>,
    /// FPT's fields, in FPT's order.
    pub fields: Vec<FieldCandidate>,
    pub pairs: Vec<PairCandidate>,
    pub abbreviations: Vec<AbbreviationCandidate>,
    /// FPT's slideshow settings, in the order of its panel.
    #[serde(default)]
    pub slideshow: Vec<SlideshowCandidate>,
    /// FPT's own data files that were found. They are not used.
    pub fpt_files: Vec<String>,
    /// The keywords that FPT suggested, and the file that holds them; empty where there is none.
    pub suggestions: Vec<String>,
    pub suggestions_file: String,
    pub problems: Vec<String>,
}

impl ImportPreview {
    /// What is proposed before the user chooses: what FPT used, where it can be used here. That is
    /// the active lists that are there, the fields that FPT showed (one that FastTagger cannot write
    /// is read-only), and the abbreviations. The fields replace the ones that are set (SPEC.md §3.10).
    /// Nothing is in use before [`apply`].
    pub fn suggested(&self) -> ImportChoice {
        ImportChoice {
            keyword_files: self
                .keyword_files
                .iter()
                .filter(|file| file.found && file.active == Some(true))
                .map(|file| file.path.clone())
                .collect(),
            fields: self
                .fields
                .iter()
                .filter(|field| field.on_screen())
                .map(|field| (field.key.clone(), field.label.clone()))
                .collect(),
            replace_fields: true,
            abbreviations: self
                .abbreviations
                .iter()
                .filter(|abbreviation| abbreviation.problem.is_empty())
                .map(|abbreviation| abbreviation.key.clone())
                .collect(),
            suggestions: !self.suggestions.is_empty(),
            slideshow: self.slideshow_usable(),
            ..ImportChoice::default()
        }
    }

    /// The export has a setting of the slideshow that FastTagger can use.
    pub fn slideshow_usable(&self) -> bool {
        self.slideshow.iter().any(|setting| setting.value.is_some())
    }

    /// The settings of the export that are none of the above: they are only kept.
    pub fn other_entries(&self) -> Vec<&Entry> {
        let known: HashSet<&str> = self
            .keyword_files
            .iter()
            .flat_map(|file| std::iter::once(&file.key).chain(&file.state_key))
            .chain(self.fields.iter().map(|field| &field.key))
            .chain(self.pairs.iter().map(|pair| &pair.key))
            .chain(self.abbreviations.iter().map(|abbreviation| &abbreviation.key))
            .chain(self.slideshow.iter().flat_map(|setting| &setting.keys))
            .map(String::as_str)
            .collect();
        self.entries
            .iter()
            .filter(|entry| !known.contains(entry.key.as_str()))
            .collect()
    }
}

/// The field that the value of a field's setting describes: `<tags>|<size>|<DB flag>`. FPT
/// stores the tags separated by spaces, also where they were typed with commas.
fn field_of(key: &str, label: &str, value: &str) -> Option<FieldCandidate> {
    let parts: Vec<&str> = value.split('|').collect();
    let &[tags, size, db] = parts.as_slice() else {
        return None;
    };
    let tags: Vec<String> = tags
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect();
    if tags.is_empty() || label.trim().is_empty() {
        return None;
    }
    let mut field = FieldCandidate {
        key: key.to_string(),
        label: label.trim().to_string(),
        tags,
        size: size.to_string(),
        in_db: match db.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        },
        read_only: String::new(),
    };
    let refusal = field
        .definition(String::new(), field.label.clone(), "")
        .writable()
        .err();
    field.read_only = refusal.map_or(String::new(), |refusal| refusal.message);
    Some(field)
}

/// Whether a path starts at the top of a file system of Unix or of Windows, whichever system
/// this is: it is never looked for below another folder.
pub(crate) fn is_rooted(path: &str) -> bool {
    let drive = path.as_bytes();
    path.starts_with(['/', '\\']) || (drive.len() > 1 && drive[0].is_ascii_alphabetic() && drive[1] == b':')
}

/// Why an abbreviation of the export cannot be used, or empty. FPT's rule is that an
/// abbreviation stands between white space (`VERIFIED_FPT`), so one that holds white space
/// is never recognised.
fn abbreviation_problem(short: &str, long: &str) -> String {
    if short.is_empty() || short.chars().any(char::is_whitespace) {
        "it is not one word".to_string()
    } else if long.is_empty() {
        "it expands to nothing".to_string()
    } else {
        String::new()
    }
}

/// Where FastPhotoTagger keeps its settings and its lists unless it was told otherwise
/// (as FPT's documentation says). An import looks there for the files that an export names without
/// a folder.
pub fn fpt_folder() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".fastphototagger"))
}

/// Reads an export and says what it holds. `fpt_folder` is FPT's own settings folder (by
/// default [`fpt_folder`]); file names in the export are also looked for there. Nothing is changed
/// anywhere.
pub fn preview(export: &Path, fpt_folder: Option<&Path>) -> Result<ImportPreview> {
    let size = std::fs::metadata(export)
        .map_err(|e| Error::io("reading the settings file", export, &e))?
        .len();
    if size > LARGEST {
        return Err(Error::invalid("the settings file is larger than FastTagger reads").at(export));
    }
    let bytes = std::fs::read(export).map_err(|e| Error::io("reading the settings file", export, &e))?;
    let (entries, mut problems) = read_entries(&bytes).map_err(|e| e.at(export))?;
    let folders: Vec<&Path> = export.parent().into_iter().chain(fpt_folder).collect();
    // Java keeps the last of several values of one key.
    let last: HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.key.as_str(), index))
        .collect();

    let mut lists: Vec<(u64, KeywordFileCandidate)> = Vec::new();
    let mut fields: Vec<(u64, FieldCandidate)> = Vec::new();
    let mut states: HashMap<u64, &Entry> = HashMap::new();
    let mut pairs = Vec::new();
    let mut abbreviations = Vec::new();
    let mut slideshow: HashMap<&str, &Entry> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let Some(meaning) = meaning(&entry.key) else { continue };
        if last.get(entry.key.as_str()) != Some(&index) {
            problems.push(format!(
                "the setting {} is there twice; its last value counts",
                entry.key
            ));
            continue;
        }
        let key = entry.key.clone();
        let value = entry.value.trim();
        match meaning {
            Meaning::Field { order, label } => match field_of(&entry.key, label, value) {
                Some(field) => {
                    if field.in_db.is_none() {
                        problems.push(format!("the database flag of the setting {key} is not known"));
                    }
                    fields.push((order, field));
                }
                None => problems.push(format!(
                    "the setting {key} does not have the form of a field; it is kept and not used"
                )),
            },
            Meaning::Pair { hierarchical } => pairs.push(PairCandidate {
                key,
                hierarchical: hierarchical.trim().to_string(),
                flat: value.to_string(),
            }),
            Meaning::ListState(number) => {
                states.insert(number, entry);
            }
            Meaning::Slideshow(name) => {
                slideshow.insert(name, entry);
            }
            Meaning::Abbreviation(short) => {
                let problem = abbreviation_problem(short, &entry.value);
                if !problem.is_empty() {
                    problems.push(format!("the abbreviation {short:?} cannot be used: {problem}"));
                }
                abbreviations.push(AbbreviationCandidate {
                    key,
                    short: short.to_string(),
                    long: entry.value.clone(),
                    problem,
                });
            }
            Meaning::List(number) if value.is_empty() || value.contains(['\r', '\n', '\0']) => {
                problems.push(format!("the setting {number}.Keypath names no file"));
            }
            Meaning::List(number) => {
                // A relative name is looked for next to the export and in FPT's folder.
                let places: Vec<PathBuf> = if is_rooted(value) {
                    vec![PathBuf::from(value)]
                } else {
                    folders.iter().map(|folder| folder.join(value)).collect()
                };
                let found = places.iter().find(|place| place.is_file());
                let path = found
                    .or(places.first())
                    .map_or_else(|| value.to_string(), |place| place.to_string_lossy().into_owned());
                if found.is_none() {
                    problems.push(format!("the setting {key} names the file {value}, which is not there"));
                }
                lists.push((
                    number,
                    KeywordFileCandidate {
                        path,
                        key,
                        written: entry.value.clone(),
                        found: found.is_some(),
                        state_key: None,
                        active: None,
                    },
                ));
            }
        }
    }
    fields.sort_by_key(|(order, _)| *order);
    lists.sort_by_key(|(number, _)| *number);
    let mut keyword_files: Vec<KeywordFileCandidate> = Vec::new();
    for (number, mut list) in lists {
        if let Some(state) = states.get(&number) {
            list.state_key = Some(state.key.clone());
            // The first character is the flag, the rest the name of the file.
            list.active = match state.value.chars().next() {
                Some('1') => Some(true),
                Some('0') => Some(false),
                _ => None,
            };
        }
        if list.active.is_none() {
            problems.push(format!(
                "the export does not say in a known form whether the list of {} is active",
                list.key
            ));
        }
        if !keyword_files.iter().any(|known| known.path == list.path) {
            keyword_files.push(list);
        }
    }
    let mut fpt_files = Vec::new();
    let (mut suggestions, mut suggestions_file) = (Vec::new(), String::new());
    for folder in &folders {
        for name in FPT_FILES {
            let file = folder.join(name);
            let shown = file.to_string_lossy().into_owned();
            if !file.is_file() || file == export || fpt_files.contains(&shown) || shown == suggestions_file {
                continue;
            }
            if name == FPT_SUGGESTIONS && suggestions_file.is_empty() {
                match Suggestions::read(&file) {
                    Ok(found) => {
                        suggestions = found.keywords().map(str::to_string).collect();
                        suggestions_file = shown;
                        continue;
                    }
                    Err(e) => problems.push(format!("the keywords that FPT suggested: {}", e.message)),
                }
            }
            fpt_files.push(shown);
        }
    }
    let slideshow = slideshow_of(&slideshow);
    for setting in slideshow.iter().filter(|setting| setting.value.is_none()) {
        problems.push(format!(
            "the slideshow setting {} is {:?}, and {}; it is not used",
            setting.what, setting.legacy, setting.problem
        ));
    }
    if entries.is_empty() {
        problems.push("the file holds no setting that FastTagger can read".to_string());
    } else if keyword_files.is_empty()
        && fields.is_empty()
        && pairs.is_empty()
        && abbreviations.is_empty()
        && slideshow.is_empty()
    {
        problems.push("the file holds no setting that FastTagger knows from FPT's exports".to_string());
    }
    Ok(ImportPreview {
        source: export.to_string_lossy().into_owned(),
        sha256: hex(&Sha256::digest(&bytes)),
        entries,
        keyword_files,
        fields: fields.into_iter().map(|(_, field)| field).collect(),
        pairs,
        abbreviations,
        slideshow,
        fpt_files,
        suggestions,
        suggestions_file,
        problems,
    })
}

/// What the user chose in the preview. "Use only these" with nothing chosen replaces nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImportChoice {
    /// The keyword list files to use (paths of candidates that were found).
    pub keyword_files: Vec<String>,
    /// Use only these lists, instead of adding them to the ones that are set already.
    pub replace: bool,
    /// The fields to use: the setting that holds the field, and the label the user gave it.
    pub fields: Vec<(String, String)>,
    /// Use only these fields, instead of adding them to the ones that are set already.
    pub replace_fields: bool,
    /// The abbreviations to use, by their settings.
    pub abbreviations: Vec<String>,
    /// Use only these abbreviations, instead of adding them to the ones that are set already.
    pub replace_abbreviations: bool,
    /// Add the keywords that FPT suggested to the ones that are suggested here.
    #[serde(default)]
    pub suggestions: bool,
    /// Use the settings of FPT's slideshow that FastTagger can use, in place of its own.
    #[serde(default)]
    pub slideshow: bool,
}

/// A field that an import put in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedField {
    /// The setting of the export that holds the field.
    pub key: String,
    /// The ID of the field in FastTagger.
    pub id: String,
    pub label: String,
    pub tags: Vec<String>,
    /// Why the field is read-only, or empty.
    pub read_only: String,
}

/// One line of the comparison of FPT's settings with FastTagger's (SPEC.md §3.10: "A read-only
/// comparison shows the legacy settings beside the imported ones").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compared {
    /// What is compared, for example the field and its label.
    pub what: String,
    /// What FPT's export says.
    pub legacy: String,
    /// What FastTagger has after the import.
    pub now: String,
    /// What is different, or kept without being used; empty when there is nothing to say.
    pub note: String,
}

/// What an import did, kept with the settings and exportable as text (SPEC.md §3.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub id: String,
    pub source: String,
    pub sha256: String,
    pub at_ms: i64,
    /// The keyword list files that are in use because of this import, each with the setting
    /// that names it and how that setting writes it.
    pub activated: Vec<KeywordFileCandidate>,
    pub replaced: bool,
    /// The fields that are in use because of this import.
    pub fields: Vec<ImportedField>,
    pub replaced_fields: bool,
    /// The abbreviations that are in use because of this import.
    pub abbreviations: Vec<AbbreviationCandidate>,
    pub replaced_abbreviations: bool,
    /// How many of the keywords that FPT suggested are suggested here too, and where they were.
    #[serde(default)]
    pub suggestions: usize,
    #[serde(default)]
    pub suggestions_file: String,
    /// How many of FPT's slideshow settings are in use because of this import.
    #[serde(default)]
    pub slideshow: usize,
    /// FPT's fields, pairs, lists, abbreviations and slideshow settings, each next to FastTagger's.
    pub compared: Vec<Compared>,
    /// Every setting of the export that is not in use: kept, not used.
    pub inactive: Vec<Entry>,
    pub fpt_files: Vec<String>,
    pub problems: Vec<String>,
}

impl ImportReport {
    /// The report as text, for the window and for a file.
    pub fn text(&self) -> String {
        let how = |count: usize, replaced: bool, what: &str| {
            format!(
                "  {what}: {count}{}",
                match (count, replaced) {
                    (0, _) => "",
                    (_, true) => ", in place of the ones that were set",
                    (_, false) => ", added to the ones that were set",
                }
            )
        };
        let mut lines = vec![
            format!("FastTagger import report {}", self.id),
            format!("Source: {} (SHA-256 {})", self.source, self.sha256),
            String::new(),
            "In use because of this import:".to_string(),
            how(self.fields.len(), self.replaced_fields, "Fields"),
            how(self.activated.len(), self.replaced, "Keyword list files"),
            how(self.abbreviations.len(), self.replaced_abbreviations, "Abbreviations"),
            match self.suggestions {
                0 => "  Suggested keywords: 0".to_string(),
                n => format!("  Suggested keywords: {n}, of {}", self.suggestions_file),
            },
            format!("  Slideshow settings: {}", self.slideshow),
            String::new(),
            "FastPhotoTagger's settings, and FastTagger's after this import:".to_string(),
        ];
        let listed = |lines: &mut Vec<String>, items: Vec<String>| {
            if items.is_empty() {
                lines.push("  (none)".to_string());
            }
            lines.extend(items.into_iter().map(|item| format!("  {item}")));
            lines.push(String::new());
        };
        let setting = |entry: &Entry| format!("{} = {}", entry.key, entry.value);
        listed(
            &mut lines,
            self.compared
                .iter()
                .flat_map(|row| {
                    let note = (!row.note.is_empty()).then(|| format!("  Note: {}", row.note));
                    [
                        row.what.clone(),
                        format!("  FastPhotoTagger: {}", row.legacy),
                        format!("  FastTagger: {}", row.now),
                    ]
                    .into_iter()
                    .chain(note)
                })
                .collect(),
        );
        lines.push("FPT's own files that were found. They are not used.".to_string());
        listed(&mut lines, self.fpt_files.clone());
        lines.push("Problems:".to_string());
        listed(&mut lines, self.problems.clone());
        lines.push(format!(
            "Settings kept as inactive import data ({}):",
            self.inactive.len()
        ));
        listed(&mut lines, self.inactive.iter().map(setting).collect());
        lines.join("\n")
    }
}

/// What an import would put in use, worked out from the settings that are in use now. Nothing
/// is saved: [`changes`] shows it, and [`apply`] saves it.
struct Planned {
    fields: Vec<FieldDefinition>,
    settings: Settings,
    lists: Vec<KeywordFileCandidate>,
    imported: Vec<ImportedField>,
    abbreviations: Vec<AbbreviationCandidate>,
    /// FPT's slideshow settings that are in use, each with what it is in FPT's words.
    slideshow: Vec<(String, SlideshowValue)>,
    compared: Vec<Compared>,
    /// The settings of the export that are in use, by key.
    used: HashSet<String>,
    replace_lists: bool,
    replace_fields: bool,
    replace_abbreviations: bool,
}

/// Whether two tags, as FPT's settings write them, are one tag.
fn same_tag(a: &str, b: &str) -> bool {
    match (plan::resolve(a), plan::resolve(b)) {
        (Target::Unverified(_), Target::Unverified(_)) => a.trim().eq_ignore_ascii_case(b.trim()),
        (Target::Physical(a) | Target::Family0(a), Target::Physical(b) | Target::Family0(b)) => a == b,
        (a, b) => a == b,
    }
}

fn has_tag(field: &FieldDefinition, tag: &str) -> bool {
    field.tags.iter().any(|own| same_tag(own, tag))
}

/// Whether a field may be one half of a pair ([`check_configuration`] refuses a field that is
/// known to hold a text).
fn may_hold_list(field: &FieldDefinition) -> bool {
    field.writable().is_err() || field.kind() == TagKind::List
}

/// The label of the field with this ID.
fn label_of<'a>(fields: &'a [FieldDefinition], id: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|field| field.id == id)
        .map(|field| field.label.as_str())
}

/// Puts one pair of the export into use: the imported field that has the hierarchical tag fills
/// the field that has the flat tag. `Err` says why not.
fn plan_pair(
    pair: &PairCandidate,
    fields: &mut [FieldDefinition],
    imported: &[ImportedField],
    provenance: &str,
) -> std::result::Result<String, String> {
    let is_imported = |field: &FieldDefinition| imported.iter().any(|one| one.id == field.id);
    let at = fields
        .iter()
        .position(|field| is_imported(field) && has_tag(field, &pair.hierarchical))
        .ok_or_else(|| format!("no imported field has the tag {}", pair.hierarchical))?;
    let candidates = |wanted: bool| {
        fields.iter().enumerate().find(move |(other, field)| {
            *other != at && is_imported(field) == wanted && has_tag(field, &pair.flat) && may_hold_list(field)
        })
    };
    let flat = candidates(true)
        .or_else(|| candidates(false))
        .map(|(_, field)| (field.id.clone(), field.label.clone()))
        .ok_or_else(|| format!("no field for a list has the tag {}", pair.flat))?;
    let field = &mut fields[at];
    if !may_hold_list(field) {
        return Err(format!("the field {} does not hold a list", field.label));
    }
    match &field.flat_field {
        Some(own) if *own != flat.0 => Err(format!("the field {} already fills another field", field.label)),
        // A field that was there before the import stays as the user has it.
        None if field.provenance != provenance => Err(format!(
            "the field {} was there already, and fills no field",
            field.label
        )),
        _ => {
            field.flat_field = Some(flat.0);
            Ok(format!("the keywords of {} also go to {}", field.label, flat.1))
        }
    }
}

/// What FastTagger's slideshow does in the respect of `value` (the setting of FPT's that it came
/// from), in words.
fn slideshow_words(value: &SlideshowValue, show: &SlideshowSettings, fields: &[FieldDefinition]) -> String {
    let either = |on: bool, yes: &str, no: &str| if on { yes } else { no }.to_string();
    match value {
        SlideshowValue::Caption(_) => {
            let labels: Vec<&str> = show
                .caption_fields
                .iter()
                .filter_map(|id| label_of(fields, id))
                .collect();
            if labels.is_empty() {
                "no caption".to_string()
            } else {
                labels.join(", ")
            }
        }
        SlideshowValue::Share(_) => format!("{} %", show.caption_share),
        SlideshowValue::Place(_) if show.caption_fields.is_empty() => "no caption".to_string(),
        SlideshowValue::Place(_) => match show.caption_place {
            CaptionPlace::Above => "above",
            CaptionPlace::Below => "below",
            CaptionPlace::Left => "left",
            CaptionPlace::Right => "right",
        }
        .to_string(),
        SlideshowValue::Overlay(_) => either(show.overlay, "over the photo", "beside the photo"),
        SlideshowValue::FontSize(_) => format!("{} points", show.font_size),
        SlideshowValue::Seconds(_) => format!("{} seconds", show.seconds),
        SlideshowValue::AutoStart(_) => either(show.auto_start, "plays from the start", "waits on the first photo"),
        SlideshowValue::Controls(_) => either(show.controls, "buttons at the bottom", "no buttons"),
    }
}

/// Puts FPT's slideshow settings into `settings` where the choice says so:
/// the caption's tags become the fields of `fields` that have them, FPT's place "none" a caption
/// without fields, and the rest the same values. Gives the settings that were used, and FPT's
/// settings next to FastTagger's.
fn plan_slideshow(
    preview: &ImportPreview,
    choice: &ImportChoice,
    fields: &[FieldDefinition],
    settings: &mut Settings,
    used: &mut HashSet<String>,
) -> (Vec<(String, SlideshowValue)>, Vec<Compared>) {
    let mut notes = vec![String::new(); preview.slideshow.len()];
    let mut applied = vec![false; preview.slideshow.len()];
    let mut values = Vec::new();
    if choice.slideshow {
        let show = &mut settings.slideshow;
        let mut no_caption = false;
        for (at, setting) in preview.slideshow.iter().enumerate() {
            let Some(value) = &setting.value else { continue };
            match value {
                SlideshowValue::Caption(tags) => {
                    let missing: Vec<&str> = tags
                        .iter()
                        .filter(|tag| !fields.iter().any(|field| has_tag(field, tag)))
                        .map(String::as_str)
                        .collect();
                    // In the order of the fields, as the settings page keeps them.
                    let ids: Vec<String> = fields
                        .iter()
                        .filter(|field| tags.iter().any(|tag| has_tag(field, tag)))
                        .map(|field| field.id.clone())
                        .collect();
                    if ids.is_empty() && !tags.is_empty() {
                        notes[at] = format!(
                            "No field has the tag {}, so FPT shows nothing for it; the caption stays as it is.",
                            missing.join(", ")
                        );
                        continue;
                    }
                    if !missing.is_empty() {
                        notes[at] = format!(
                            "No field has the tag {}: FPT shows an empty line for it, and FastTagger does not show it.",
                            missing.join(", ")
                        );
                    }
                    show.caption_fields = ids;
                }
                SlideshowValue::Share(share) => show.caption_share = *share,
                SlideshowValue::Place(Some(place)) => show.caption_place = *place,
                SlideshowValue::Place(None) => {
                    no_caption = true;
                    notes[at] =
                        "FPT shows no caption there; FastTagger shows none when no field is ticked for it.".to_string();
                }
                SlideshowValue::Overlay(on) => show.overlay = *on,
                SlideshowValue::FontSize(size) => show.font_size = *size,
                SlideshowValue::Seconds(seconds) => show.seconds = *seconds,
                SlideshowValue::AutoStart(on) => show.auto_start = *on,
                SlideshowValue::Controls(on) => show.controls = *on,
            }
            applied[at] = true;
            used.extend(setting.keys.iter().cloned());
            values.push((setting.what.clone(), value.clone()));
        }
        if no_caption {
            show.caption_fields.clear();
        }
    }
    let rows = preview
        .slideshow
        .iter()
        .zip(applied.into_iter().zip(notes))
        .map(|(setting, (applied, note))| Compared {
            what: format!("Slideshow: {}", setting.what),
            legacy: setting.legacy.clone(),
            now: match &setting.value {
                Some(value) if applied => slideshow_words(value, &settings.slideshow, fields),
                _ => "not used".to_string(),
            },
            note: if setting.value.is_none() {
                format!("FastTagger cannot use it: {}.", setting.problem)
            } else {
                note
            },
        })
        .collect();
    (values, rows)
}

/// The fields and settings that applying the choice would put in use, as [`apply`] plans them; nothing
/// is saved, and no report is made.
pub(crate) fn planned_configuration(
    engine: &Engine,
    preview: &ImportPreview,
    choice: &ImportChoice,
    provenance: &str,
) -> Result<(Vec<FieldDefinition>, Settings)> {
    let planned = plan_import(engine, preview, choice, provenance)?;
    Ok((planned.fields, planned.settings))
}

fn plan_import(engine: &Engine, preview: &ImportPreview, choice: &ImportChoice, provenance: &str) -> Result<Planned> {
    let mut used: HashSet<String> = HashSet::new();
    let mut compared = Vec::new();
    let mut settings: Settings = engine.settings().clone();
    let (replace_lists, replace_fields, replace_abbreviations) = (
        choice.replace && !choice.keyword_files.is_empty(),
        choice.replace_fields && !choice.fields.is_empty(),
        choice.replace_abbreviations && !choice.abbreviations.is_empty(),
    );

    // The fields.
    let mut fields: Vec<FieldDefinition> = if replace_fields {
        Vec::new()
    } else {
        engine.fields().to_vec()
    };
    let mut imported: Vec<ImportedField> = Vec::new();
    for (key, label) in &choice.fields {
        let candidate = preview
            .fields
            .iter()
            .find(|candidate| candidate.key == *key)
            .ok_or_else(|| Error::invalid(format!("the export holds no field in the setting {key}")))?;
        let label = label.trim().to_string();
        let same = |field: &FieldDefinition| {
            field.label.trim().to_lowercase() == label.to_lowercase() && field.tags == candidate.tags
        };
        // Importing the same field again adds nothing twice.
        let id = match fields.iter_mut().find(|field| same(field)) {
            Some(known) => {
                // FPT's size word and flag are data that is kept, not a change of the field.
                known.legacy_size = Some(candidate.size.clone());
                known.legacy_db = candidate.in_db;
                known.id.clone()
            }
            None => {
                let taken: Vec<&str> = fields.iter().map(|field| field.id.as_str()).collect();
                let id = plan::new_field_id(&label, &taken);
                fields.push(candidate.definition(id.clone(), label.clone(), provenance));
                id
            }
        };
        used.insert(key.clone());
        imported.push(ImportedField {
            key: key.clone(),
            id,
            label,
            tags: candidate.tags.clone(),
            read_only: candidate.read_only.clone(),
        });
    }
    let mut pairs = Vec::new();
    for pair in &preview.pairs {
        let outcome = plan_pair(pair, &mut fields, &imported, provenance);
        if outcome.is_ok() {
            used.insert(pair.key.clone());
        }
        pairs.push((pair, outcome));
    }
    for candidate in &preview.fields {
        let row = imported.iter().find(|one| one.key == candidate.key);
        let field = row.and_then(|row| fields.iter().find(|field| field.id == row.id));
        compared.push(Compared {
            what: format!("Field {}", candidate.label),
            legacy: candidate.legacy(),
            now: field.map_or_else(
                || "not used".to_string(),
                |field| {
                    format!(
                        "{}: {}; {}",
                        field.label,
                        field.tags.join(", "),
                        match (field.writable().is_ok(), field.multiline) {
                            (false, _) => "read-only",
                            (true, true) => "a large entry box",
                            (true, false) => "a one-line entry box",
                        }
                    )
                },
            ),
            note: match field {
                None if !candidate.on_screen() => "FPT does not show this field either".to_string(),
                None => String::new(),
                Some(_) => [
                    candidate.read_only.as_str(),
                    "FPT's size and database flag are kept with the field.",
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            },
        });
    }
    compared.extend(pairs.into_iter().map(|(pair, outcome)| {
        let (now, note) = match outcome {
            Ok(now) => (now, String::new()),
            Err(why) => ("not used".to_string(), why),
        };
        Compared {
            what: "Hierarchical keywords and their flat keywords".to_string(),
            legacy: format!("{} also fills {}", pair.hierarchical, pair.flat),
            now,
            note,
        }
    }));

    // The keyword list files.
    if replace_lists {
        settings.keyword_files.clear();
    }
    let mut lists = Vec::new();
    for path in &choice.keyword_files {
        let candidate = preview
            .keyword_files
            .iter()
            .find(|candidate| candidate.path == *path)
            .ok_or_else(|| Error::invalid(format!("the export does not name the keyword list file {path}")))?;
        if !candidate.found {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("the keyword list file {path} is not there"),
            ));
        }
        match settings.keyword_files.iter_mut().find(|file| file.path == *path) {
            // Importing the same export again adds nothing twice.
            Some(known) => known.active = true,
            None => settings.keyword_files.push(KeywordFileSetting {
                path: path.clone(),
                active: true,
            }),
        }
        used.insert(candidate.key.clone());
        used.extend(candidate.state_key.clone());
        lists.push(candidate.clone());
    }
    compared.extend(preview.keyword_files.iter().map(|candidate| {
        let state = settings
            .keyword_files
            .iter()
            .find(|file| file.path == candidate.path)
            .map(|file| file.active);
        Compared {
            what: "Keyword list file".to_string(),
            legacy: format!(
                "{} ({})",
                candidate.written,
                match candidate.active {
                    Some(true) => "active",
                    Some(false) => "not active",
                    None => "not known whether active",
                }
            ),
            now: match state {
                Some(true) => format!("{} (active)", candidate.path),
                Some(false) => format!("{} (not active)", candidate.path),
                None => "not used".to_string(),
            },
            note: if candidate.found {
                String::new()
            } else {
                "The file is not there.".to_string()
            },
        }
    }));

    // The abbreviations.
    if replace_abbreviations {
        settings.abbreviations.clear();
    }
    let mut abbreviations = Vec::new();
    for key in &choice.abbreviations {
        let candidate = preview
            .abbreviations
            .iter()
            .find(|candidate| candidate.key == *key)
            .ok_or_else(|| Error::invalid(format!("the export holds no abbreviation in the setting {key}")))?;
        if !candidate.problem.is_empty() {
            return Err(Error::invalid(format!(
                "the abbreviation {:?} cannot be used: {}",
                candidate.short, candidate.problem
            )));
        }
        let expansion = (candidate.short.clone(), candidate.long.clone());
        match settings
            .abbreviations
            .iter_mut()
            .find(|(short, _)| *short == candidate.short)
        {
            Some(known) => *known = expansion,
            None => settings.abbreviations.push(expansion),
        }
        // An imported abbreviation that is not expanded would be no abbreviation. The export
        // does not hold FPT's "Use Abbreviations".
        settings.use_abbreviations = true;
        used.insert(key.clone());
        abbreviations.push(candidate.clone());
    }
    compared.extend(preview.abbreviations.iter().map(|candidate| {
        Compared {
            what: format!("Abbreviation {}", candidate.short),
            legacy: candidate.long.clone(),
            now: settings
                .abbreviations
                .iter()
                .find(|(short, _)| *short == candidate.short)
                .map_or_else(|| "not used".to_string(), |(_, long)| long.clone()),
            note: candidate.problem.clone(),
        }
    }));

    // The slideshow, whose caption is made of the fields that the import has.
    let (slideshow, rows) = plan_slideshow(preview, choice, &fields, &mut settings, &mut used);
    compared.extend(rows);

    check_configuration(&fields, &settings)?;
    Ok(Planned {
        fields,
        settings,
        lists,
        imported,
        abbreviations,
        slideshow,
        compared,
        used,
        replace_lists,
        replace_fields,
        replace_abbreviations,
    })
}

/// What applying a choice would change, for the user to read before confirming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub lines: Vec<String>,
    /// FPT's settings next to what FastTagger would have.
    pub compared: Vec<Compared>,
}

/// What applying the choice would change (SPEC.md §3.10: the import replaces the default fields
/// "after the wizard has shown what will change"). Nothing is changed or saved. The
/// choice is checked exactly as [`apply`] checks it, so a choice that would be refused is
/// refused here.
pub fn changes(engine: &Engine, preview: &ImportPreview, choice: &ImportChoice) -> Result<Changes> {
    let planned = plan_import(engine, preview, choice, "import:preview")?;
    let mut lines = Vec::new();
    let before = engine.fields();
    let same = |a: &FieldDefinition, b: &FieldDefinition| a.label == b.label && a.tags == b.tags;
    // What the user sees of a field besides its label and tags.
    let shown = |field: &FieldDefinition, all: &[FieldDefinition]| {
        let flat = field.flat_field.as_deref().and_then(|id| label_of(all, id));
        format!(
            "{}: {}{}{}",
            field.label,
            field.tags.join(", "),
            flat.map_or(String::new(), |flat| format!("; its keywords also go to {flat}")),
            if field.multiline { "; a large entry box" } else { "" }
        )
    };
    let find = |fields: &'_ [FieldDefinition], wanted: &FieldDefinition| {
        fields.iter().find(|field| same(field, wanted)).cloned()
    };
    let removed: Vec<String> = before
        .iter()
        .filter(|old| find(&planned.fields, old).is_none())
        .map(|old| format!("  goes: {}", shown(old, before)))
        .collect();
    let added: Vec<String> = planned
        .fields
        .iter()
        .filter(|new| find(before, new).is_none())
        .map(|new| {
            let note = planned
                .imported
                .iter()
                .find(|imported| imported.id == new.id)
                .filter(|imported| !imported.read_only.is_empty())
                .map_or(String::new(), |imported| {
                    format!("   (read-only: {})", imported.read_only)
                });
            format!("  new: {}{note}", shown(new, &planned.fields))
        })
        .collect();
    let changed: Vec<String> = planned
        .fields
        .iter()
        .filter_map(|new| {
            let old = shown(&find(before, new)?, before);
            let new = shown(new, &planned.fields);
            (old != new).then(|| format!("  changes: {old} → {new}"))
        })
        .collect();
    if !removed.is_empty() || !added.is_empty() || !changed.is_empty() {
        lines.push(if planned.replace_fields {
            format!(
                "The fields that are set ({}) are replaced by the fields of the export ({}).",
                before.len(),
                planned.fields.len()
            )
        } else {
            format!(
                "Fields from the export ({}) are added to the fields that are set ({}).",
                added.len(),
                before.len()
            )
        });
        lines.extend(removed);
        lines.extend(added);
        lines.extend(changed);
        // A staged edit is written only for the definition that it was staged for.
        let keeps = |old: &FieldDefinition| {
            let mut new = planned.fields.iter().filter(|new| new.id == old.id);
            new.any(|new| new.fingerprint() == old.fingerprint())
        };
        if !before.iter().all(keeps) {
            lines.push(
                "Edits that are staged for a field that goes, or that writes to other places than before, stay staged. They are not written; they wait for your review."
                    .to_string(),
            );
        }
    }
    let listed = |files: &[KeywordFileSetting]| -> Vec<String> {
        files
            .iter()
            .filter(|file| file.active)
            .map(|file| file.path.clone())
            .collect()
    };
    let abbreviations = |settings: &Settings| -> Vec<String> {
        settings
            .abbreviations
            .iter()
            .map(|(short, long)| format!("{short} → {long}"))
            .collect()
    };
    let old = engine.settings();
    for (title, old, new) in [
        (
            "Keyword list files:",
            listed(&old.keyword_files),
            listed(&planned.settings.keyword_files),
        ),
        ("Abbreviations:", abbreviations(old), abbreviations(&planned.settings)),
    ] {
        let gone: Vec<&String> = old.iter().filter(|item| !new.contains(item)).collect();
        let added: Vec<&String> = new.iter().filter(|item| !old.contains(item)).collect();
        if !gone.is_empty() || !added.is_empty() {
            lines.push(title.to_string());
            lines.extend(gone.iter().map(|item| format!("  goes: {item}")));
            lines.extend(added.iter().map(|item| format!("  new: {item}")));
        }
    }
    let shows: Vec<String> = planned
        .slideshow
        .iter()
        .filter_map(|(what, value)| {
            let was = slideshow_words(value, &old.slideshow, before);
            let will = slideshow_words(value, &planned.settings.slideshow, &planned.fields);
            (was != will).then(|| format!("  {what}: {was} → {will}"))
        })
        .collect();
    if !shows.is_empty() {
        lines.push("Slideshow:".to_string());
        lines.extend(shows);
    }
    if planned.settings.use_abbreviations && !old.use_abbreviations {
        lines.push("\"Use Abbreviations\" is on.".to_string());
    }
    if choice.suggestions {
        let known = engine.suggestions()?;
        let new = Suggestions::new(preview.suggestions.iter().map(String::as_str).chain(known.keywords()));
        let added = new.len() - known.len();
        if added > 0 {
            lines.push(format!(
                "Keywords that are suggested while you type: {added} of FastPhotoTagger's are added."
            ));
        }
    }
    if lines.is_empty() {
        lines.push("Nothing would change: what you chose is in use already.".to_string());
    }
    lines.push("The export is only read, and what is staged is not touched.".to_string());
    Ok(Changes {
        lines,
        compared: planned.compared,
    })
}

/// Applies an import: the chosen fields, keyword list files and abbreviations are used from now
/// on, and the report with every setting of the export is saved with them, all in one database
/// transaction. Staged edits and the export itself are not touched. What the fields and
/// settings must fulfil is checked first ([`check_configuration`]); if it is not fulfilled,
/// nothing is applied.
pub fn apply(engine: &mut Engine, preview: &ImportPreview, choice: &ImportChoice) -> Result<ImportReport> {
    let id = new_id()?;
    let provenance = format!("import:{id}");
    let planned = plan_import(engine, preview, choice, &provenance)?;
    // They are in a file of their own. When they cannot be added, nothing else is applied either.
    let suggestions: &[String] = if choice.suggestions { &preview.suggestions } else { &[] };
    engine.add_suggestions(suggestions)?;
    let mut fpt_files = preview.fpt_files.clone();
    if suggestions.is_empty() && !preview.suggestions_file.is_empty() {
        fpt_files.push(preview.suggestions_file.clone());
    }
    let report = ImportReport {
        id,
        source: preview.source.clone(),
        sha256: preview.sha256.clone(),
        at_ms: now_ms(),
        activated: planned.lists,
        replaced: planned.replace_lists,
        fields: planned.imported,
        replaced_fields: planned.replace_fields,
        abbreviations: planned.abbreviations,
        replaced_abbreviations: planned.replace_abbreviations,
        compared: planned.compared,
        inactive: preview
            .entries
            .iter()
            .filter(|entry| !planned.used.contains(&entry.key))
            .cloned()
            .collect(),
        suggestions: suggestions.len(),
        suggestions_file: preview.suggestions_file.clone(),
        slideshow: planned.slideshow.len(),
        fpt_files,
        problems: preview.problems.clone(),
    };
    let saved =
        serde_json::to_value(&report).map_err(|e| Error::internal(format!("the report cannot be saved: {e}")))?;
    engine.save_import(planned.fields, planned.settings, saved, &provenance)?;
    Ok(report)
}

/// The first number of the keys of FPT's fields and of its keyword list files, as FPT 4.3 numbers
/// them in its exports.
const FIRST_FIELD: u64 = 3_000_000;
const FIRST_LIST: u64 = 2_000_000;

/// Text for an XML file: the five special characters, and the white space that an XML reader
/// would change in an attribute (a line break becomes a space there) or in text (CR LF becomes LF),
/// as character references. Another control character cannot be in an XML 1.0 file at all.
fn xml_escaped(text: &str, what: &str) -> Result<String> {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\t' => escaped.push_str("&#9;"),
            '\n' => escaped.push_str("&#10;"),
            '\r' => escaped.push_str("&#13;"),
            c if c < ' ' || matches!(c, '\u{FFFE}' | '\u{FFFF}') => {
                return Err(Error::invalid(format!(
                    "{what} holds a control character, which a settings file cannot hold"
                )));
            }
            c => escaped.push(c),
        }
    }
    Ok(escaped)
}

/// The size word of FPT's for a field: `large` for a large entry box. Otherwise the word that an
/// import brought along is kept, but not `none`, which hides the field in FPT
/// (`DOCUMENTED_FPT`): FastTagger shows every field it has.
fn size_word(field: &FieldDefinition) -> &str {
    match field.legacy_size.as_deref().map(str::trim) {
        _ if field.multiline => "large",
        Some(word) if !word.eq_ignore_ascii_case("large") && !word.eq_ignore_ascii_case("none") => word,
        _ => "",
    }
}

/// The slideshow's settings as FPT 4.3 writes its group `Slideshow.` (`VERIFIED_FPT`): the
/// first tag of the first caption field in `metadata`, the first tag of each other caption field
/// in `metaother` (in the order of the fields, joined by commas without spaces), the place `none`
/// when the caption has no field, and the numbers and `true` or `false` of its lists. A caption
/// field that is not there any more is left out, as the slideshow leaves it out.
fn slideshow_entries(fields: &[FieldDefinition], show: &SlideshowSettings) -> Result<Vec<(String, String)>> {
    let mut tags: Vec<&str> = Vec::new();
    for field in fields.iter().filter(|field| show.caption_fields.contains(&field.id)) {
        let Some(tag) = field.tags.first() else { continue };
        if tag.contains(',') {
            return Err(Error::invalid(format!(
                "the field {} is in the slideshow's caption with the tag {tag:?}, which FPT's settings file cannot hold",
                field.label
            )));
        }
        tags.push(tag);
    }
    let place = if tags.is_empty() {
        "none"
    } else {
        match show.caption_place {
            CaptionPlace::Above => "above",
            CaptionPlace::Below => "below",
            CaptionPlace::Left => "left",
            CaptionPlace::Right => "right",
        }
    };
    let word = |on: bool| if on { "true" } else { "false" }.to_string();
    Ok(vec![
        (
            "Slideshow.metadata".to_string(),
            tags.first().copied().unwrap_or("").to_string(),
        ),
        (
            "Slideshow.metaother".to_string(),
            tags.iter().skip(1).copied().collect::<Vec<_>>().join(","),
        ),
        ("Slideshow.size".to_string(), show.caption_share.to_string()),
        ("Slideshow.location".to_string(), place.to_string()),
        ("Slideshow.overlaid".to_string(), word(show.overlay)),
        ("Slideshow.fontsize".to_string(), show.font_size.to_string()),
        ("Slideshow.time".to_string(), show.seconds.to_string()),
        ("Slideshow.auto".to_string(), word(show.auto_start)),
        ("Slideshow.controls".to_string(), word(show.controls)),
    ])
}

/// FastTagger's fields and settings as FastPhotoTagger's "Export Settings" writes them
/// (`VERIFIED_FPT`; FPT's settings export, SPEC.md §3.2): a Java properties file in XML, which
/// [`preview`] reads again and FPT imports. It holds the fields with their sizes, the pairs of
/// hierarchical and flat keyword fields, the keyword list files with whether they are active, the
/// abbreviations and the slideshow group. FPT's format has no key for "Use Abbreviations", "Use
/// Suggestions", the boxes of the keyword chooser or the search folders, so they are not in it.
pub fn export_text(fields: &[FieldDefinition], settings: &Settings) -> Result<String> {
    properties_text("FastTagger Settings", &export_entries(fields, settings)?)
}

/// The settings of [`export_text`], as keys and values, in their order.
pub(crate) fn export_entries(fields: &[FieldDefinition], settings: &Settings) -> Result<Vec<(String, String)>> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for (number, file) in (FIRST_LIST..).zip(&settings.keyword_files) {
        let name = Path::new(&file.path)
            .file_name()
            .map_or_else(|| file.path.clone(), |name| name.to_string_lossy().into_owned());
        entries.push((format!("{number}.Keypath"), file.path.clone()));
        entries.push((
            format!("{number}.KeypathN"),
            format!("{}{name}", if file.active { '1' } else { '0' }),
        ));
    }
    for (number, field) in (FIRST_FIELD..).zip(fields) {
        // FPT parts the tags by white space and the three parts by `|`.
        if let Some(tag) = field
            .tags
            .iter()
            .find(|tag| tag.is_empty() || tag.contains('|') || tag.contains(char::is_whitespace))
        {
            return Err(Error::invalid(format!(
                "the field {} has the tag {tag:?}, which FPT's settings file cannot hold",
                field.label
            )));
        }
        let flag = if field.legacy_db == Some(false) { '0' } else { '1' };
        entries.push((
            format!("{number}.Metadata.{}", field.label.trim()),
            format!("{}|{}|{flag}", field.tags.join(" "), size_word(field)),
        ));
    }
    // FPT pairs a hierarchical tag with a flat one; the import gives each to the field that has it.
    let mut paired: HashSet<String> = HashSet::new();
    for field in fields {
        let flat = field
            .flat_field
            .as_deref()
            .and_then(|id| fields.iter().find(|other| other.id == id));
        if let (Some(hierarchical), Some(flat)) = (field.tags.first(), flat.and_then(|flat| flat.tags.first()))
            && paired.insert(hierarchical.to_lowercase())
        {
            entries.push((format!("hierkey.{hierarchical}"), flat.clone()));
        }
    }
    for (short, long) in &settings.abbreviations {
        entries.push((format!("Abbreviation.{short}"), long.clone()));
    }
    entries.extend(slideshow_entries(fields, &settings.slideshow)?);
    Ok(entries)
}

/// A Java properties file in XML, as FPT writes its export, with this comment and these settings.
pub(crate) fn properties_text(comment: &str, entries: &[(String, String)]) -> Result<String> {
    let mut text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n\
         <!DOCTYPE properties SYSTEM \"http://java.sun.com/dtd/properties.dtd\">\n\
         <properties>\n\
         <comment>{}</comment>\n",
        xml_escaped(comment, "the comment")?
    );
    for (key, value) in entries {
        let what = format!("the setting {key}");
        text.push_str(&format!(
            "<entry key=\"{}\">{}</entry>\n",
            xml_escaped(key, &what)?,
            xml_escaped(value, &what)?
        ));
    }
    text.push_str("</properties>\n");
    Ok(text)
}

/// Writes [`export_text`] of the fields and settings in use to `file`, which the user chose. A file
/// that is there is replaced only by a complete one: the text goes into a new file next to it first,
/// which then takes its place. No photo is touched.
pub fn export(engine: &Engine, file: &Path) -> Result<()> {
    write_whole(file, &export_text(engine.fields(), engine.settings())?)
}

/// Writes `text` to `file` so that a file that is there is replaced only by a complete one.
pub(crate) fn write_whole(file: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let name = file
        .file_name()
        .ok_or_else(|| Error::invalid("the settings file has no name").at(file))?;
    let mut part_name = std::ffi::OsString::from(".");
    part_name.push(name);
    part_name.push(format!(".{}.part", new_id()?));
    let part = file.with_file_name(part_name);
    let written = (|| {
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&part, file)
    })();
    written.map_err(|e| {
        // The part is this function's own, and is never the user's file.
        let _ = std::fs::remove_file(&part);
        Error::io("saving the settings", file, &e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings export in the structure of FPT 4.3's (`VERIFIED_FPT`), with invented
    /// labels and values.
    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE properties SYSTEM "http://java.sun.com/dtd/properties.dtd">
<properties>
<comment>an export</comment>
<entry key="3000010.Metadata.Subjects">IPTC:Keywords XMP-dc:Subject|large|1</entry>
<entry key="Show.colour">blue</entry>
<entry key="Show.empty"></entry>
<entry key="3000002.Metadata.Name &amp; more">XMP:XMP-dc:Title||0</entry>
<entry key="3000003.Metadata.Tree">XMP:XMP-LR:HierarchicalSubject|small|1</entry>
<entry key="3000004.Metadata.Hidden">Custom:Thing|none|1</entry>
<entry key="3000005.Metadata.Odd">XMP-dc:Title|1</entry>
<entry key="3000006.Metadata.Unsure">XMP-dc:Rights||yes</entry>
<entry key="hierkey.XMP:XMP-LR:HierarchicalSubject">IPTC:Keywords</entry>
<entry key="2000001.Keypath">missing list.csv</entry>
<entry key="2000001.KeypathN">0missing list.csv</entry>
<entry key="2000000.Keypath">nature</entry>
<entry key="2000000.KeypathN">1nature</entry>
<entry key="Abbreviation.gy">Geyser field; </entry>
<entry key="Abbreviation.two words">x</entry>
<entry key="Abbreviation.none"/>
</properties>
"#;

    fn entry(key: &str, value: &str) -> Entry {
        Entry {
            key: key.to_string(),
            value: value.to_string(),
        }
    }

    #[test]
    fn xml_is_read_into_settings_with_their_place() {
        let (entries, notes) = read_entries(SAMPLE.as_bytes()).unwrap();
        assert_eq!(entries.len(), 17);
        assert_eq!(entries[0], entry("properties/comment", "an export"));
        assert_eq!(entries[3], entry("properties/Show.empty", ""));
        assert_eq!(entries[4].key, "properties/3000002.Metadata.Name & more");
        assert_eq!(
            entries[14],
            entry("properties/Abbreviation.gy", "Geyser field; "),
            "a value is kept to the last space"
        );
        assert_eq!(entries[16], entry("properties/Abbreviation.none", ""));
        assert!(notes.is_empty(), "{notes:?}");
        // The other shapes of XML are read too, so that nothing of a file is lost.
        let (entries, _) = read_entries(
            b"<preferences V=\"1\"><node name=\"n\"><map><entry key=\"k\" value=\" v\"/></map><colour> blue </colour></node></preferences>",
        )
        .unwrap();
        assert_eq!(
            entries,
            [
                entry("preferences@V", "1"),
                entry("preferences/n/map/k", " v"),
                entry("preferences/n/colour", "blue")
            ]
        );
    }

    #[test]
    fn hostile_and_broken_xml_is_refused_or_read_without_expanding_anything() {
        // Entities that the document declares are never expanded, however they are nested.
        let bomb = r#"<?xml version="1.0"?>
<!DOCTYPE lolz [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
  <!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">
  <!ENTITY file SYSTEM "file:///etc/passwd">
]>
<settings><a>&lol3;</a><b v="&file;"/><c>&#65;&#x42;&amp;</c></settings>"#;
        let (entries, notes) = read_entries(bomb.as_bytes()).unwrap();
        assert_eq!(
            entries,
            [
                entry("settings/a", "&lol3;"),
                entry("settings/b@v", "&file;"),
                entry("settings/c", "AB&")
            ]
        );
        assert!(notes.iter().any(|note| note.contains("nothing it declares is used")));
        assert!(notes.iter().any(|note| note.contains("does not expand")));
        // What is not well-formed is an error with its line.
        for (broken, what) in [
            ("<a><b></a>", "does not match"),
            ("<a>", "not closed"),
            ("<a x=1/>", "not quoted"),
            ("<a x=\"1/>", "not closed"),
            ("</a>", "no opening tag"),
            ("<a/>text", "outside"),
            ("key=value", "outside"),
            ("<!-- never closed", "comment"),
        ] {
            let error = read_entries(broken.as_bytes()).unwrap_err();
            assert!(error.message.contains(what), "{broken}: {}", error.message);
            assert!(error.message.contains("line 1"));
        }
        // Nesting has a limit; so the reader's own memory does.
        let deep = format!("{}{}", "<a>".repeat(100), "</a>".repeat(100));
        assert!(
            read_entries(deep.as_bytes())
                .unwrap_err()
                .message
                .contains("too deeply")
        );
        // A '>' inside a quoted value does not end the tag, and CDATA is text.
        let (entries, _) = read_entries(b"<s><e key='k' value='a > b'/><t><![CDATA[<raw> & text]]></t></s>").unwrap();
        assert_eq!(entries, [entry("s/k", "a > b"), entry("s/t", "<raw> & text")]);
    }

    #[test]
    fn a_preview_recognises_fpts_settings_by_their_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (exports, fpt) = (dir.path().join("exports"), dir.path().join("fpt"));
        std::fs::create_dir_all(&exports).unwrap();
        std::fs::create_dir_all(&fpt).unwrap();
        let export = exports.join("settings.xml");
        std::fs::write(&export, SAMPLE).unwrap();
        // The list is in FPT's folder; FPT's own command file is next to the export.
        std::fs::write(fpt.join("nature"), "nature\n geyser\n").unwrap();
        std::fs::write(exports.join("exiftool.txt"), "-ver\n").unwrap();

        let preview = preview(&export, Some(&fpt)).unwrap();
        assert_eq!(
            std::fs::read(&export).unwrap(),
            SAMPLE.as_bytes(),
            "the export is only read"
        );
        // The lists, in FPT's order.
        let files: Vec<(String, bool, Option<bool>)> = preview
            .keyword_files
            .iter()
            .map(|candidate| (candidate.path.clone(), candidate.found, candidate.active))
            .collect();
        assert_eq!(
            files,
            [
                (fpt.join("nature").to_string_lossy().into_owned(), true, Some(true)),
                (
                    exports.join("missing list.csv").to_string_lossy().into_owned(),
                    false,
                    Some(false)
                ),
            ]
        );
        // The fields, by their number, with FPT's label, tags, size and database flag.
        let fields: Vec<String> = preview
            .fields
            .iter()
            .map(|field| {
                let writable = if field.read_only.is_empty() {
                    "writable"
                } else {
                    "read-only"
                };
                let screen = if field.on_screen() { "shown" } else { "hidden" };
                format!("{}: {}; {writable}; {screen}", field.label, field.legacy())
            })
            .collect();
        assert_eq!(
            fields,
            [
                "Name & more: XMP:XMP-dc:Title; size not set; not in FPT's database; writable; shown",
                "Tree: XMP:XMP-LR:HierarchicalSubject; size small; in FPT's database; writable; shown",
                "Hidden: Custom:Thing; size none; in FPT's database; read-only; hidden",
                "Unsure: XMP-dc:Rights; size not set; database flag not known; writable; shown",
                "Subjects: IPTC:Keywords, XMP-dc:Subject; size large; in FPT's database; writable; shown",
            ]
        );
        assert_eq!(preview.pairs[0].hierarchical, "XMP:XMP-LR:HierarchicalSubject");
        assert_eq!(preview.pairs[0].flat, "IPTC:Keywords");
        // An abbreviation that cannot be one is shown with the reason; it is not dropped.
        let abbreviations: Vec<(&str, &str, bool)> = preview
            .abbreviations
            .iter()
            .map(|one| (one.short.as_str(), one.long.as_str(), one.problem.is_empty()))
            .collect();
        assert_eq!(
            abbreviations,
            [
                ("gy", "Geyser field; ", true),
                ("two words", "x", false),
                ("none", "", false)
            ]
        );
        let others: Vec<&str> = preview.other_entries().iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(
            others,
            [
                "properties/comment",
                "properties/Show.colour",
                "properties/Show.empty",
                "properties/3000005.Metadata.Odd"
            ]
        );
        assert_eq!(
            preview.fpt_files,
            [exports.join("exiftool.txt").to_string_lossy().into_owned()]
        );
        for problem in [
            "Metadata.Odd does not have the form of a field",
            "database flag of the setting properties/3000006",
            "missing list.csv, which is not there",
            "\"two words\" cannot be used: it is not one word",
            "\"none\" cannot be used: it expands to nothing",
        ] {
            assert!(
                preview.problems.iter().any(|found| found.contains(problem)),
                "{problem}: {:?}",
                preview.problems
            );
        }
        assert_eq!(preview.problems.len(), 5, "{:?}", preview.problems);
    }

    #[test]
    fn a_repeated_setting_a_foreign_path_and_another_file_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        let export = dir.path().join("settings.xml");
        let read = |xml: &str| {
            std::fs::write(&export, xml).unwrap();
            preview(&export, None).unwrap()
        };
        let twice = read(
            "<properties><entry key='Abbreviation.a'>one</entry><entry key='Abbreviation.a'>two</entry></properties>",
        );
        assert_eq!(twice.abbreviations.len(), 1);
        assert_eq!(twice.abbreviations[0].long, "two");
        assert!(twice.problems[0].contains("there twice"));
        assert_eq!(twice.entries.len(), 2, "every setting is kept");
        // A full path of another system is never looked for next to the export.
        for path in [r"C:\lists\a.txt", "/lists/a.txt", r"\\server\lists\a.txt"] {
            let list = read(&format!(
                "<properties><entry key='1.Keypath'>{path}</entry><entry key='1.KeypathN'>xa.txt</entry></properties>"
            ))
            .keyword_files
            .remove(0);
            assert_eq!((list.path.as_str(), list.found, list.active), (path, false, None));
        }
        // Keys that only look like FPT's, and files that are no export of FPT's.
        for xml in [
            "<properties><entry key='x1.Metadata.A'>XMP-dc:Title||1</entry></properties>",
            "<properties><entry key='.Keypath'>a.txt</entry></properties>",
            "<properties><entry key='99999999999999999999.Keypath'>a.txt</entry></properties>",
            "<other><entry key='1.Metadata.A'>XMP-dc:Title||1</entry></other>",
        ] {
            let preview = read(xml);
            assert!(preview.fields.is_empty() && preview.keyword_files.is_empty(), "{xml}");
            assert!(preview.problems[0].contains("knows from FPT's exports"), "{xml}");
        }
        assert!(preview(&dir.path().join("none.xml"), None).is_err());
        let empty = read("");
        assert!(empty.entries.is_empty() && empty.problems[0].contains("no setting"));
    }
}
