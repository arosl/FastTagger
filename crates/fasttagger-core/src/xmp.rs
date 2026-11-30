//! XMP packets (SPEC.md §10.6): the reader and the editor of the native backend
//! ([`crate::native`]).
//!
//! [`edit`] changes the text of a packet where the edited properties stand, and nowhere else: it
//! makes a list of places with their new text ([`Splice`]) and never writes a packet from what was
//! read. [`Packet::parse`] takes the content of an XMP segment (header, `xpacket` wrapper and padding
//! included) and gives its properties, each with its value, its qualifiers and its place in the
//! packet, and the [`Piece`]s that the whole packet consists of. `roxmltree` decides whether the
//! XML is well-formed, and gives its tree and its namespaces. The places and the texts are read
//! here: `roxmltree` gives the place of the first part only of a text with a CDATA section, and
//! it keeps a line end's carriage return in front of a reference, and at the end behind one.
//!
//! Every byte of the packet is in exactly one piece. What the reader does not know is a piece of
//! its own kind, [`PieceKind::Unknown`], and a property of a form that it does not know has the
//! value [`Value::Unsupported`]: nothing is dropped. A packet with an unknown piece is not
//! editable.
//!
//! [`Packet::occurrences`] names the properties as the documented ExifTool groups and tags. The
//! tables of names at the end of this module come from ExifTool's own list of its tags
//! (`-listx`) and from observing the pinned program, never from its source.

use crate::jpeg::Container;
use crate::model::{MetadataValue, NoteOf, Refusal, RefusalCode, Snapshot, TagId, TagOccurrence};
use crate::native::Edited;
use crate::plan::{Effect, Footprint, PhysicalTag, TagKind, physical};
use roxmltree::{Document, Node, NodeType, ParsingOptions};
use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

/// The name space of RDF.
pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const ENVELOPE: &str = "adobe:ns:meta/";
const NOTE: &str = "http://ns.adobe.com/xmp/note/";
const REGIONS: &str = "http://www.metadataworkinggroup.com/schemas/regions/";
const XML: &str = roxmltree::NS_XML_URI;

// The bounds of SPEC.md §10.2. A standard packet has at most 65,502 bytes; the size leaves room
// for the parts of an extended packet that were put together.
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Elements inside elements. Each level of a list of structures takes two or three.
const MAX_NESTING: usize = 100;
/// Attributes and namespace declarations of one element.
const MAX_ATTRIBUTES: usize = 500;
/// Elements, attributes, namespace declarations, comments, instructions and CDATA sections
/// together. What is between two of them is at most one part more.
const MAX_PARTS: usize = 100_000;
const MAX_NAMESPACES: usize = 500;
/// The bytes of a name with its prefix, and of the URI of a namespace.
const MAX_NAME: usize = 500;

/// Why a packet cannot be read. It is never read as an empty one (SPEC.md §10.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unreadable {
    /// Not UTF-8, or it says that it is something else.
    Encoding,
    NotWellFormed,
    /// A document type, with or without entity declarations.
    DocumentType,
    /// Well-formed XML without an `rdf:RDF` element where a packet has it.
    NotXmp,
    TooLarge,
    NestedTooDeep,
    /// Too many elements, attributes, namespaces, comments or instructions, or a name that is too
    /// long.
    TooManyParts,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unreadable::Encoding => "its XMP is not UTF-8",
            Unreadable::NotWellFormed => "its XMP is not well-formed XML",
            Unreadable::DocumentType => "its XMP declares a document type or entities",
            Unreadable::NotXmp => "its XMP segment holds no XMP packet",
            Unreadable::TooLarge => "its XMP is too large",
            Unreadable::NestedTooDeep => "its XMP is nested too deeply",
            Unreadable::TooManyParts => "its XMP has too many or too long elements, attributes or namespaces",
        })
    }
}

impl From<Unreadable> for Refusal {
    fn from(reason: Unreadable) -> Refusal {
        Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only: {reason}."),
        )
    }
}

/// A name in its namespace. The namespace is empty for a name that is in none.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name {
    pub namespace: String,
    pub local: String,
}

impl Name {
    fn is(&self, namespace: &str, local: &str) -> bool {
        self.namespace == namespace && self.local == local
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Attribute,
    Element,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Bag,
    Seq,
    Alt,
}

/// A property, a field of a structure, an item of a list or a qualifier: they all have the same
/// forms. All places are in bytes of the packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub name: Name,
    /// The prefix that it is written with.
    pub prefix: String,
    pub form: Form,
    /// The whole attribute, or the element from its `<` to its last `>`.
    pub range: Range<usize>,
    /// Where the value stands: the text between the quotes or the tags, the items between the
    /// tags of a list, the fields between the tags of a structure. `None` where there is no
    /// such place: an empty-element tag, the fields that are attributes of one, or a form that
    /// the reader does not know.
    pub inside: Option<Range<usize>>,
    pub value: Value,
    /// In their order, `xml:lang` and `rdf:datatype` among them.
    pub qualifiers: Vec<Property>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// The text as XML defines it, not trimmed.
    Text(String),
    /// The target of an `rdf:resource`.
    Uri(String),
    List(ListKind, Vec<Property>),
    Structure(Vec<Property>),
    /// A form that the reader does not know. It is kept as it is and never edited.
    Unsupported(&'static str),
}

impl Property {
    /// The language as it is written (`xml:lang`).
    pub fn language(&self) -> Option<&str> {
        self.qualifiers.iter().find_map(|q| match &q.value {
            Value::Text(language) if q.name.is(XML, "lang") => Some(language.as_str()),
            _ => None,
        })
    }

    /// Whether it is, as a qualifier, the language or the type of a value, which say something of
    /// that value only. Any other qualifier is data.
    fn is_note(&self) -> bool {
        self.name.is(XML, "lang") || self.name.is(RDF, "datatype")
    }

    /// A list of alternatives that all have a language.
    fn has_languages(&self) -> bool {
        match &self.value {
            Value::List(ListKind::Alt, items) => {
                !items.is_empty() && items.iter().all(|item| item.language().is_some())
            }
            _ => false,
        }
    }
}

/// What a part of the packet is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceKind {
    /// The property with this index in [`Packet::properties`].
    Property(usize),
    /// The tags of the envelope, of RDF and of descriptions, with their namespace declarations.
    Scaffolding,
    WhiteSpace,
    Comment,
    /// The `xpacket` instructions, the XML declaration, a byte order mark, and the NUL bytes that
    /// some programs put behind the packet.
    Wrapper,
    /// Something the reader does not know. It is also listed as an unsupported property with this
    /// index.
    Unknown(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub range: Range<usize>,
    pub kind: PieceKind,
}

/// A packet that was read completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// In the order of the packet, every occurrence.
    pub properties: Vec<Property>,
    /// The whole packet, without a gap, in its order.
    pub pieces: Vec<Piece>,
    /// The group of each namespace that the packet declares.
    groups: BTreeMap<String, String>,
}

impl Packet {
    pub fn parse(packet: &[u8]) -> Result<Packet, Unreadable> {
        if packet.len() > MAX_BYTES {
            return Err(Unreadable::TooLarge);
        }
        let nuls = packet.iter().rev().take_while(|byte| **byte == 0).count();
        let content = packet.get(..packet.len() - nuls).unwrap_or(&[]);
        let is_wide = content.starts_with(&[0xfe, 0xff]) || content.starts_with(&[0xff, 0xfe]);
        if is_wide || content.iter().take(4).any(|byte| *byte == 0) {
            return Err(Unreadable::Encoding);
        }
        let text = std::str::from_utf8(content).map_err(|_| Unreadable::Encoding)?;
        check_bounds(text)?;
        let options = ParsingOptions {
            allow_dtd: false,
            ..ParsingOptions::default()
        };
        let document = Document::parse_with_options(text, options).map_err(|e| match e {
            roxmltree::Error::DtdDetected => Unreadable::DocumentType,
            _ => Unreadable::NotWellFormed,
        })?;
        let mut reader = Reader {
            text,
            properties: Vec::new(),
            pieces: Vec::new(),
        };
        reader.document(&document)?;
        reader.piece(content.len()..packet.len(), PieceKind::Wrapper);
        Ok(Packet {
            properties: reader.properties,
            pieces: reader.pieces,
            groups: groups(text, &document)?,
        })
    }

    /// Whether the reader knows every byte of the packet. Without that, nothing may be edited.
    pub fn is_editable(&self) -> bool {
        !self.pieces.iter().any(|p| matches!(p.kind, PieceKind::Unknown(_)))
    }

    /// Whether the descriptions name more than one resource. XMP has one for each packet
    /// (ISO 16684-1 §7.4), so it is not clear which of them a new property would be about. An
    /// empty or missing `rdf:about` names none: it is the one that the others name.
    fn names_several_resources(&self) -> bool {
        // Only a description has the attribute: what it says elsewhere is not a property of the packet.
        let mut named = self.properties.iter().filter_map(|p| match &p.value {
            Value::Text(resource) if p.form == Form::Attribute && p.name.is(RDF, "about") && !resource.is_empty() => {
                Some(resource)
            }
            _ => None,
        });
        let first = named.next();
        named.any(|resource| Some(resource) != first)
    }

    /// The names of the extended parts that the packet says it continues in (one, or none), each
    /// `None` where it is not a plain text.
    pub fn extended_parts(&self) -> Vec<Option<&str>> {
        let names = self.properties.iter().filter(|p| p.name.is(NOTE, "HasExtendedXMP"));
        names
            .map(|p| match &p.value {
                Value::Text(name) if p.qualifiers.is_empty() => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Whether this packet, the extended part of another one, lets that one be edited: the part is
    /// known to its last byte, and it holds no property of the edit. The part itself is never
    /// edited (SPEC.md §10.6).
    pub fn allows_beside_it(&self, footprint: &Footprint) -> Result<(), Refusal> {
        if !self.is_editable() {
            return Err(read_only(
                "its extended XMP holds something that FastTagger does not know",
            ));
        }
        for effect in footprint.effects.iter().filter(|e| e.container == Container::Xmp) {
            let (tag, name) = address(effect)?;
            let is_it =
                |p: &Property| p.name.namespace == name.namespace && p.name.local.eq_ignore_ascii_case(&name.local);
            if self.properties.iter().any(is_it) {
                return Err(not_for_this_edit(&format!(
                    "the tag {} is in the extended part of its XMP, which FastTagger does not change",
                    tag.id()
                )));
            }
        }
        Ok(())
    }

    /// The properties as tags. `place` is where the packet is in the file, in ExifTool's words.
    pub fn snapshot(&self, place: &str) -> Snapshot {
        let mut tags = Tags {
            packet: self,
            place,
            occurrences: Vec::new(),
            copies: BTreeMap::new(),
        };
        for property in &self.properties {
            tags.add(property);
        }
        Snapshot {
            occurrences: tags.occurrences,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The text of the packet

fn is_space(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
}

/// An attribute or a namespace declaration as it is written.
struct Written {
    range: Range<usize>,
    name: Range<usize>,
    /// Between the quotes.
    value: Range<usize>,
}

/// A start tag or an empty-element tag as it is written.
struct Tag {
    range: Range<usize>,
    name: Range<usize>,
    attributes: Vec<Written>,
    /// An empty-element tag.
    is_empty: bool,
}

impl Tag {
    /// Reads the tag whose `<` is at `start`.
    fn read(text: &str, start: usize) -> Option<Tag> {
        let bytes = text.as_bytes();
        let until = |from: usize, stop: &dyn Fn(u8) -> bool| -> Option<usize> {
            bytes.get(from..)?.iter().position(|b| stop(*b)).map(|n| from + n)
        };
        let space = |byte: u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
        let mut at = until(start + 1, &|b| space(b) || b == b'/' || b == b'>')?;
        let name = start + 1..at;
        let mut attributes = Vec::new();
        loop {
            at = until(at, &|b| !space(b))?;
            match bytes.get(at)? {
                b'>' => {
                    return Some(Tag {
                        range: start..at + 1,
                        name,
                        attributes,
                        is_empty: false,
                    });
                }
                b'/' => {
                    return (bytes.get(at + 1) == Some(&b'>')).then_some(Tag {
                        range: start..at + 2,
                        name,
                        attributes,
                        is_empty: true,
                    });
                }
                _ => {}
            }
            let name_end = until(at, &|b| space(b) || matches!(b, b'=' | b'>' | b'/'))?;
            let equals = until(name_end, &|b| !space(b)).filter(|n| bytes.get(*n) == Some(&b'='))?;
            let open = until(equals + 1, &|b| !space(b))?;
            let quote = *bytes.get(open).filter(|b| matches!(b, b'"' | b'\''))?;
            let close = until(open + 1, &|b| b == quote)?;
            attributes.push(Written {
                range: at..close + 1,
                name: at..name_end,
                value: open + 1..close,
            });
            at = close + 1;
        }
    }
}

impl Written {
    /// The prefix that it declares (empty for the default namespace), if it is a declaration.
    fn declares<'t>(&self, text: &'t str) -> Option<&'t str> {
        let name = text.get(self.name.clone())?;
        match name.strip_prefix("xmlns") {
            Some("") => Some(""),
            Some(rest) => rest.strip_prefix(':'),
            None => None,
        }
    }

    fn prefix<'t>(&self, text: &'t str) -> &'t str {
        prefix_of(text.get(self.name.clone()).unwrap_or(""))
    }
}

fn prefix_of(qualified: &str) -> &str {
    qualified.split_once(':').map_or("", |(prefix, _)| prefix)
}

/// Checks the bounds before the text is given to `roxmltree`, whose work grows faster than the
/// text does for some of them. Where the text is not well-formed, the two may see different
/// tags, but only behind the place at which `roxmltree` refuses it. The namespace rules that
/// `roxmltree` does not check are checked here too.
fn check_bounds(text: &str) -> Result<(), Unreadable> {
    let end_of = |from: usize, mark: &str| -> Result<usize, Unreadable> {
        let found = text.get(from..).and_then(|rest| rest.find(mark));
        found.map(|n| from + n + mark.len()).ok_or(Unreadable::NotWellFormed)
    };
    let (mut depth, mut parts, mut namespaces) = (0usize, 0usize, 0usize);
    let mut at = 0;
    while let Some(found) = text.get(at..).and_then(|rest| rest.find('<')) {
        at += found;
        let rest = text.get(at..).unwrap_or("");
        let between = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")];
        if let Some((open, close)) = between.iter().find(|(open, _)| rest.starts_with(open)) {
            at = end_of(at + open.len(), close)?;
            parts += 1;
            if parts > MAX_PARTS {
                return Err(Unreadable::TooManyParts);
            }
        } else if rest.starts_with("<!DOCTYPE") {
            return Err(Unreadable::DocumentType);
        } else if rest.starts_with("</") {
            depth = depth.checked_sub(1).ok_or(Unreadable::NotWellFormed)?;
            at = end_of(at + 2, ">")?;
        } else {
            let tag = Tag::read(text, at).ok_or(Unreadable::NotWellFormed)?;
            let mut defaults = 0;
            let mut too_long = tag.name.len() > MAX_NAME;
            let names = tag.attributes.iter().map(|written| &written.name);
            // At most one prefix, and nothing empty on either side of its colon (the same).
            let is_qualified = |name: &str| name.split(':').count() <= 2 && !name.split(':').any(str::is_empty);
            if !names
                .chain([&tag.name])
                .all(|name| is_qualified(text.get(name.clone()).unwrap_or("")))
            {
                return Err(Unreadable::NotWellFormed);
            }
            for written in &tag.attributes {
                if let Some(prefix) = written.declares(text) {
                    namespaces += 1;
                    defaults += usize::from(prefix.is_empty());
                    // A prefix cannot be taken back (Namespaces in XML 1.0).
                    if !prefix.is_empty() && written.value.is_empty() {
                        return Err(Unreadable::NotWellFormed);
                    }
                    too_long |= written.value.len() > MAX_NAME;
                }
                too_long |= written.name.len() > MAX_NAME;
            }
            if defaults > 1 {
                return Err(Unreadable::NotWellFormed);
            }
            parts += 1 + tag.attributes.len();
            depth += usize::from(!tag.is_empty);
            if depth > MAX_NESTING {
                return Err(Unreadable::NestedTooDeep);
            }
            let most = tag.attributes.len() > MAX_ATTRIBUTES;
            if too_long || most || parts > MAX_PARTS || namespaces > MAX_NAMESPACES {
                return Err(Unreadable::TooManyParts);
            }
            at = tag.range.end;
        }
    }
    Ok(())
}

/// The character or the characters that a reference stands for. `rest` starts with its `&`.
fn reference(rest: &str) -> Option<(char, usize)> {
    let end = rest.find(';')?;
    let name = rest.get(1..end)?;
    let character = match name {
        "lt" => '<',
        "gt" => '>',
        "amp" => '&',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((character, end + 1))
}

/// The text between two tags: references replaced, CDATA as it is, comments and instructions
/// left out, every line end a line feed (XML 1.0 §2.11).
fn text_of(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find(['&', '<', '\r']) {
        out.push_str(rest.get(..at)?);
        rest = rest.get(at..)?;
        let after = |mark: &str| rest.find(mark).map(|n| (n, n + mark.len()));
        rest = if rest.starts_with('\r') {
            out.push('\n');
            rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\r'))?
        } else if rest.starts_with('&') {
            let (character, length) = reference(rest)?;
            out.push(character);
            rest.get(length..)?
        } else if rest.starts_with("<![CDATA[") {
            let (end, next) = after("]]>")?;
            out.push_str(&rest.get(9..end)?.replace("\r\n", "\n").replace('\r', "\n"));
            rest.get(next..)?
        } else if rest.starts_with("<!--") {
            rest.get(after("-->")?.1..)?
        } else if rest.starts_with("<?") {
            rest.get(after("?>")?.1..)?
        } else {
            return None;
        };
    }
    out.push_str(rest);
    Some(out)
}

/// The value of an attribute: references replaced, every other white space character and every
/// line end a space (XML 1.0 §3.3.3).
fn attribute_of(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find(['&', '\t', '\r', '\n']) {
        out.push_str(rest.get(..at)?);
        rest = rest.get(at..)?;
        rest = if rest.starts_with('&') {
            let (character, length) = reference(rest)?;
            out.push(character);
            rest.get(length..)?
        } else {
            out.push(' ');
            rest.strip_prefix("\r\n").or_else(|| rest.get(1..))?
        };
    }
    out.push_str(rest);
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// The reader

struct Reader<'t> {
    text: &'t str,
    properties: Vec<Property>,
    pieces: Vec<Piece>,
}

fn name_of(node: &Node<'_, '_>) -> Name {
    let name = node.tag_name();
    Name {
        namespace: name.namespace().unwrap_or("").to_string(),
        local: name.name().to_string(),
    }
}

/// The attributes of a property element, by what they mean.
#[derive(Default)]
struct Meaning {
    resource: Option<Property>,
    parse_type: Option<String>,
    value: Option<Property>,
    qualifiers: Vec<Property>,
    fields: Vec<Property>,
    /// An attribute that the reader does not know here.
    unknown: bool,
}

const UNKNOWN_ATTRIBUTE: &str = "an attribute that FastTagger does not know";
const UNKNOWN_FORM: &str = "a form that FastTagger does not know";

impl<'t> Reader<'t> {
    fn slice(&self, range: Range<usize>) -> &'t str {
        self.text.get(range).unwrap_or("")
    }

    fn piece(&mut self, range: Range<usize>, kind: PieceKind) {
        if !range.is_empty() {
            self.pieces.push(Piece { range, kind });
        }
    }

    fn unknown(&mut self, name: Name, prefix: &str, range: Range<usize>, what: &'static str) {
        self.properties.push(Property {
            name,
            prefix: prefix.to_string(),
            form: Form::Element,
            range: range.clone(),
            inside: None,
            value: Value::Unsupported(what),
            qualifiers: Vec::new(),
        });
        self.piece(range, PieceKind::Unknown(self.properties.len() - 1));
    }

    fn known(&mut self, property: Property) {
        let range = property.range.clone();
        self.properties.push(property);
        self.piece(range, PieceKind::Property(self.properties.len() - 1));
    }

    /// What is between two children of an element that has no text of its own.
    fn gap(&mut self, range: Range<usize>) {
        if is_space(self.slice(range.clone())) {
            self.piece(range, PieceKind::WhiteSpace);
        } else {
            let name = Name {
                namespace: String::new(),
                local: "text".to_string(),
            };
            self.unknown(name, "", range, "text outside of every property");
        }
    }

    fn instruction(&mut self, node: &Node<'_, '_>) {
        let name = Name {
            namespace: String::new(),
            local: node.pi().map_or("", |pi| pi.target).to_string(),
        };
        self.unknown(name, "", node.range(), "an instruction that FastTagger does not know");
    }

    /// The tag of an element that `roxmltree` read, with its attributes: the two agree on them.
    fn tag(&self, node: &Node<'_, '_>) -> Result<Tag, Unreadable> {
        Tag::read(self.text, node.range().start).ok_or(Unreadable::NotWellFormed)
    }

    /// The attributes of an element as properties, in their order, without the namespace
    /// declarations.
    fn attributes(&self, node: &Node<'_, '_>, tag: &Tag) -> Result<Vec<Property>, Unreadable> {
        let written = tag.attributes.iter().filter(|w| w.declares(self.text).is_none());
        let mut attributes = Vec::with_capacity(node.attributes().len());
        let mut parsed = node.attributes();
        for written in written {
            let attribute = parsed.next().ok_or(Unreadable::NotWellFormed)?;
            let text = attribute_of(self.slice(written.value.clone())).ok_or(Unreadable::NotWellFormed)?;
            attributes.push(Property {
                name: Name {
                    namespace: attribute.namespace().unwrap_or("").to_string(),
                    local: attribute.name().to_string(),
                },
                prefix: written.prefix(self.text).to_string(),
                form: Form::Attribute,
                range: written.range.clone(),
                inside: Some(written.value.clone()),
                value: Value::Text(text),
                qualifiers: Vec::new(),
            });
        }
        match parsed.next() {
            None => Ok(attributes),
            Some(_) => Err(Unreadable::NotWellFormed),
        }
    }

    /// Where the content of an element is: `None` for an empty-element tag.
    fn inside(&self, node: &Node<'_, '_>, tag: &Tag) -> Result<Option<Range<usize>>, Unreadable> {
        if tag.is_empty {
            return Ok(None);
        }
        // The end tag holds no other `</`, so the last one of the element is its own.
        let whole = node.range();
        let end = self.slice(whole.clone()).rfind("</").map(|n| whole.start + n);
        end.map(|end| Some(tag.range.end..end)).ok_or(Unreadable::NotWellFormed)
    }

    fn document(&mut self, document: &Document<'_>) -> Result<(), Unreadable> {
        let mut at = 0;
        if self.text.starts_with('\u{feff}') {
            at = '\u{feff}'.len_utf8();
            self.piece(0..at, PieceKind::Wrapper);
        }
        if self.slice(at..self.text.len()).starts_with("<?xml ") {
            let length = self.slice(at..self.text.len()).find("?>").map(|n| n + 2);
            let end = at + length.ok_or(Unreadable::NotWellFormed)?;
            check_encoding(self.slice(at..end))?;
            self.piece(at..end, PieceKind::Wrapper);
            at = end;
        }
        for child in document.root().children() {
            let range = child.range();
            self.gap(at..range.start);
            at = range.end;
            match child.node_type() {
                NodeType::Element => self.root(&child)?,
                NodeType::Comment => self.piece(range, PieceKind::Comment),
                NodeType::PI => match child.pi().map_or("", |pi| pi.target) {
                    // `roxmltree` ends a target also where no space follows it, as in `<?xpacket<a>?>`:
                    // what is in such an instruction is nothing that is known.
                    "xpacket" if self.slice(range.clone()).starts_with("<?xpacket ") => {
                        check_encoding(self.slice(range.clone()))?;
                        self.piece(range, PieceKind::Wrapper);
                    }
                    target if target.eq_ignore_ascii_case("xml") => return Err(Unreadable::NotWellFormed),
                    _ => self.instruction(&child),
                },
                _ => return Err(Unreadable::NotWellFormed),
            }
        }
        self.gap(at..self.text.len());
        Ok(())
    }

    fn root(&mut self, node: &Node<'_, '_>) -> Result<(), Unreadable> {
        let name = name_of(node);
        if name.is(RDF, "RDF") {
            return self.rdf(node);
        }
        if !name.is(ENVELOPE, "xmpmeta") && !name.is(ENVELOPE, "xapmeta") {
            return Err(Unreadable::NotXmp);
        }
        let mut found = false;
        let is_note = |p: &Property| p.name.is(ENVELOPE, "xmptk") || p.name.is(ENVELOPE, "xaptk");
        self.scaffold(
            node,
            |p| if is_note(p) { Use::Property } else { Use::Unknown },
            |reader, child| {
                if !found && name_of(child).is(RDF, "RDF") {
                    found = true;
                    return reader.rdf(child);
                }
                reader.unknown_element(child)
            },
        )?;
        if found { Ok(()) } else { Err(Unreadable::NotXmp) }
    }

    fn rdf(&mut self, node: &Node<'_, '_>) -> Result<(), Unreadable> {
        self.scaffold(
            node,
            |_| Use::Unknown,
            |reader, child| {
                if name_of(child).is(RDF, "Description") {
                    return reader.description(child);
                }
                reader.unknown_element(child)
            },
        )
    }

    fn description(&mut self, node: &Node<'_, '_>) -> Result<(), Unreadable> {
        self.scaffold(
            node,
            |p| {
                let is_about = p.name.is(RDF, "about") || p.name.is("", "about");
                if is_about && p.value == Value::Text(String::new()) {
                    Use::Scaffolding
                } else if is_about || ![RDF, XML, ""].contains(&p.name.namespace.as_str()) {
                    Use::Property
                } else {
                    Use::Unknown
                }
            },
            |reader, child| {
                let name = name_of(child);
                if name.namespace.is_empty() {
                    return reader.unknown_element(child);
                }
                let mut property = reader.property(child)?;
                if name.namespace == RDF {
                    property.value = Value::Unsupported("a property of RDF itself");
                    property.inside = None;
                }
                reader.known(property);
                Ok(())
            },
        )
    }

    fn unknown_element(&mut self, node: &Node<'_, '_>) -> Result<(), Unreadable> {
        let tag = self.tag(node)?;
        let prefix = prefix_of(self.slice(tag.name.clone()));
        self.unknown(name_of(node), prefix, node.range(), UNKNOWN_FORM);
        Ok(())
    }

    /// An element that is no property: its tags, its attributes by their use, and its children.
    fn scaffold(
        &mut self,
        node: &Node<'_, '_>,
        use_of: impl Fn(&Property) -> Use,
        mut element: impl FnMut(&mut Self, &Node<'_, '_>) -> Result<(), Unreadable>,
    ) -> Result<(), Unreadable> {
        let tag = self.tag(node)?;
        let mut at = tag.range.start;
        for mut attribute in self.attributes(node, &tag)? {
            let meant = use_of(&attribute);
            if meant == Use::Scaffolding {
                continue;
            }
            self.piece(at..attribute.range.start, PieceKind::Scaffolding);
            at = attribute.range.end;
            if meant == Use::Property {
                // The old form without a prefix means the same.
                if attribute.name.is("", "about") {
                    attribute.name.namespace = RDF.to_string();
                }
                self.known(attribute);
            } else {
                let Property {
                    name, prefix, range, ..
                } = attribute;
                self.unknown(name, &prefix, range, UNKNOWN_ATTRIBUTE);
            }
        }
        self.piece(at..tag.range.end, PieceKind::Scaffolding);
        let Some(inside) = self.inside(node, &tag)? else {
            return Ok(());
        };
        let mut at = inside.start;
        for child in node.children().filter(|child| !child.is_text()) {
            let range = child.range();
            self.gap(at..range.start);
            at = range.end;
            match child.node_type() {
                NodeType::Element => element(self, &child)?,
                NodeType::Comment => self.piece(range, PieceKind::Comment),
                _ => self.instruction(&child),
            }
        }
        self.gap(at..inside.end);
        self.piece(inside.end..node.range().end, PieceKind::Scaffolding);
        Ok(())
    }

    /// A property element in any of its forms (ISO 16684-1 §7). The nesting is bounded.
    fn property(&self, node: &Node<'_, '_>) -> Result<Property, Unreadable> {
        let tag = self.tag(node)?;
        let inside = self.inside(node, &tag)?;
        let mut meaning = Meaning::default();
        for attribute in self.attributes(node, &tag)? {
            let name = &attribute.name;
            let text = match &attribute.value {
                Value::Text(text) => text.clone(),
                _ => String::new(),
            };
            match (name.namespace.as_str(), name.local.as_str()) {
                (XML, "lang") | (RDF, "datatype") => meaning.qualifiers.push(attribute),
                (RDF, "resource") => {
                    meaning.resource = Some(Property {
                        value: Value::Uri(text),
                        ..attribute
                    });
                }
                (RDF, "parseType") => meaning.parse_type = Some(text),
                (RDF, "value") => meaning.value = Some(attribute),
                (RDF | XML | "", _) => meaning.unknown = true,
                _ => meaning.fields.push(attribute),
            }
        }
        let mut property = Property {
            name: name_of(node),
            prefix: prefix_of(self.slice(tag.name.clone())).to_string(),
            form: Form::Element,
            range: node.range(),
            inside: None,
            value: Value::Unsupported(UNKNOWN_FORM),
            qualifiers: std::mem::take(&mut meaning.qualifiers),
        };
        if meaning.unknown {
            property.value = Value::Unsupported(UNKNOWN_ATTRIBUTE);
        } else if let Some((value, at, qualifiers)) = self.value(node, inside, meaning)? {
            property.value = value;
            property.inside = at;
            property.qualifiers.extend(qualifiers);
        }
        Ok(property)
    }

    /// The value of a property element, its place and its qualifiers; `None` for a form that the
    /// reader does not know.
    #[allow(clippy::type_complexity)]
    fn value(
        &self,
        node: &Node<'_, '_>,
        inside: Option<Range<usize>>,
        meaning: Meaning,
    ) -> Result<Option<(Value, Option<Range<usize>>, Vec<Property>)>, Unreadable> {
        let Meaning {
            resource,
            parse_type,
            value,
            fields,
            ..
        } = meaning;
        let plain = resource.is_none() && value.is_none() && fields.is_empty();
        let content = self.slice(inside.clone().unwrap_or(0..0));
        let mut elements = node.children().filter(Node::is_element);
        let (first, second) = (elements.next(), elements.next());

        if let Some(parse_type) = parse_type {
            if parse_type != "Resource" || !plain || !self.has_only_elements(node, inside.clone()) {
                return Ok(None);
            }
            let fields = self.fields(node)?;
            return Ok(structure(fields, inside));
        }
        let Some(child) = first else {
            if plain {
                let text = text_of(content).ok_or(Unreadable::NotWellFormed)?;
                return Ok(Some((Value::Text(text), inside, Vec::new())));
            }
            // With these attributes, an element is empty.
            if !content.is_empty() {
                return Ok(None);
            }
            return Ok(match (resource, value) {
                (None, None) => Some((Value::Structure(fields), None, Vec::new())),
                (Some(target), None) | (None, Some(target)) => Some((target.value, target.inside, fields)),
                (Some(_), Some(_)) => None,
            });
        };
        if second.is_some() || !plain || !self.has_only_elements(node, inside) {
            return Ok(None);
        }
        let tag = self.tag(&child)?;
        let within = self.inside(&child, &tag)?;
        let mut attributes = self.attributes(&child, &tag)?;
        let name = name_of(&child);
        let kind = match name.local.as_str() {
            _ if name.namespace != RDF => return Ok(None),
            "Bag" => ListKind::Bag,
            "Seq" => ListKind::Seq,
            "Alt" => ListKind::Alt,
            "Description" => {
                let is_name = |p: &Property| p.name.is("", "about") || p.name.is(RDF, "about");
                attributes.retain(|p| !(is_name(p) && p.value == Value::Text(String::new())));
                let is_known =
                    |p: &Property| p.name.is(RDF, "value") || ![RDF, XML, ""].contains(&p.name.namespace.as_str());
                if !attributes.iter().all(is_known) || !self.has_only_elements(&child, within.clone()) {
                    return Ok(None);
                }
                attributes.extend(self.fields(&child)?);
                return Ok(structure(attributes, within));
            }
            _ => return Ok(None),
        };
        let items = child.children().filter(Node::is_element);
        let are_items = items.clone().all(|item| name_of(&item).is(RDF, "li"));
        if !attributes.is_empty() || !are_items || !self.has_only_elements(&child, within.clone()) {
            return Ok(None);
        }
        let items: Result<Vec<Property>, Unreadable> = items.map(|item| self.property(&item)).collect();
        Ok(Some((Value::List(kind, items?), within, Vec::new())))
    }

    fn fields(&self, node: &Node<'_, '_>) -> Result<Vec<Property>, Unreadable> {
        let elements = node.children().filter(Node::is_element);
        elements.map(|field| self.property(&field)).collect()
    }

    /// Whether there is nothing but elements, comments and white space in an element.
    fn has_only_elements(&self, node: &Node<'_, '_>, inside: Option<Range<usize>>) -> bool {
        let Some(inside) = inside else {
            return true;
        };
        let mut at = inside.start;
        for child in node.children().filter(|child| !child.is_text()) {
            let range = child.range();
            if child.is_pi() || !is_space(self.slice(at..range.start)) {
                return false;
            }
            at = range.end;
        }
        is_space(self.slice(at..inside.end))
    }
}

/// What an attribute of an element that is no property is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    Property,
    Scaffolding,
    Unknown,
}

/// The fields of a structure, or a value with qualifiers if one of them is `rdf:value`.
#[allow(clippy::type_complexity)]
fn structure(
    mut fields: Vec<Property>,
    inside: Option<Range<usize>>,
) -> Option<(Value, Option<Range<usize>>, Vec<Property>)> {
    let is_value = |p: &Property| p.name.is(RDF, "value");
    let is_own = |p: &Property| p.name.namespace.is_empty() || (p.name.namespace == RDF && !is_value(p));
    let values = fields.iter().filter(|p| is_value(p)).count();
    if values > 1 || fields.iter().any(is_own) {
        return None;
    }
    let Some(position) = fields.iter().position(is_value) else {
        return Some((Value::Structure(fields), inside, Vec::new()));
    };
    let value = fields.remove(position);
    let mut qualifiers = value.qualifiers;
    qualifiers.extend(fields);
    Some((value.value, value.inside, qualifiers))
}

/// Refuses an XML declaration or an `xpacket` instruction that names another encoding.
fn check_encoding(instruction: &str) -> Result<(), Unreadable> {
    let Some((_, rest)) = instruction.split_once("encoding") else {
        return Ok(());
    };
    let named = rest.trim_start().strip_prefix('=').map(str::trim_start);
    let quoted = named.and_then(|named| {
        let quote = named.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        named.get(1..)?.split_once(quote).map(|(encoding, _)| encoding)
    });
    match quoted {
        Some(encoding) if encoding.eq_ignore_ascii_case("utf-8") => Ok(()),
        _ => Err(Unreadable::Encoding),
    }
}

// ---------------------------------------------------------------------------------------------
// The names of the tags

/// The group of each namespace that the packet declares. A namespace that is not in the table is
/// shown by its prefix. Where that would be the group of another namespace, it is shown by its
/// URI: an unknown name is never taken for a known one.
fn groups(text: &str, document: &Document<'_>) -> Result<BTreeMap<String, String>, Unreadable> {
    let mut groups = BTreeMap::new();
    let mut taken: BTreeSet<String> = NAMESPACES.iter().map(|(_, group)| group.to_ascii_lowercase()).collect();
    for node in document.descendants().filter(Node::is_element) {
        let tag = Tag::read(text, node.range().start).ok_or(Unreadable::NotWellFormed)?;
        for written in &tag.attributes {
            let Some(prefix) = written.declares(text) else {
                continue;
            };
            let value = text.get(written.value.clone()).and_then(attribute_of);
            let uri = value.ok_or(Unreadable::NotWellFormed)?;
            if groups.contains_key(&uri) {
                continue;
            }
            let known = NAMESPACES.iter().find(|(known, _)| *known == uri);
            let by_prefix = format!("XMP-{prefix}");
            let group = match known {
                Some((_, group)) => group.to_string(),
                None if prefix.is_empty() || !taken.insert(by_prefix.to_ascii_lowercase()) => format!("XMP-{uri}"),
                None => by_prefix,
            };
            groups.insert(uri, group);
        }
    }
    Ok(groups)
}

fn capitalised(name: &str) -> String {
    let mut characters = name.chars();
    match characters.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + characters.as_str(),
        None => String::new(),
    }
}

/// The name of a tag that is not in the table, as the oracle shows it.
fn shown(local: &str) -> String {
    let name = capitalised(local);
    if name.len() < 2 || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return format!("Tag{name}");
    }
    name
}

fn is_language_text(group: &str, local: &str) -> bool {
    LANGUAGE_TEXTS
        .iter()
        .any(|(g, names)| *g == group && names.contains(&local))
}

/// Whether a name is that of a property of the tables. Tag names have no capitals of their own
/// ([`TagId::same_as`]).
fn is_in_table(group: &str, name: &str) -> bool {
    let of_group = |g: &&str| *g == group;
    let named = NAMES
        .iter()
        .any(|(g, _, n)| of_group(g) && n.eq_ignore_ascii_case(name));
    let mut texts = LANGUAGE_TEXTS.iter().filter(|(g, _)| of_group(g));
    named || texts.any(|(_, locals)| locals.iter().any(|l| l.eq_ignore_ascii_case(name)))
}

/// The language of an alternative as the oracle puts it behind the name: nothing for the default
/// language and for an alternative without one.
fn language_suffix(language: Option<&str>) -> String {
    let Some(language) = language else {
        return String::new();
    };
    let plain: String = language
        .chars()
        .map(|c| if c == '_' { '-' } else { c.to_ascii_lowercase() })
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if plain == "x-default" {
        return String::new();
    }
    // The country of `en-us`, and of `de-de-1996`, in capitals.
    match plain.split('-').collect::<Vec<&str>>().as_slice() {
        [language, country, rest @ ..] if language.len() == 2 && country.len() == 2 => {
            let mut parts = vec![language.to_string(), country.to_ascii_uppercase()];
            parts.extend(rest.iter().map(|part| part.to_string()));
            format!("-{}", parts.join("-"))
        }
        _ => format!("-{plain}"),
    }
}

fn not_decoded(property: &Property, what: &str) -> String {
    format!("{what}, {} bytes", property.range.len())
}

/// Puts a part into a structure. A name that is taken gets a number: no name of XML holds a space,
/// and the number grows with each part.
fn put(object: &mut Map<String, Json>, key: &str, value: Json) {
    let key = match object.contains_key(key) {
        true => format!("{key} ({})", object.len() + 1),
        false => key.to_string(),
    };
    object.insert(key, value);
}

/// The values as the oracle's structures show them: each text as it is, and the parts by their
/// own names. What would not fit that (two parts with one name, a qualifier, a form that is not
/// known) gets a name that says so.
impl Packet {
    fn group(&self, namespace: &str) -> &str {
        self.groups.get(namespace).map_or("XMP", String::as_str)
    }

    fn json(&self, property: &Property) -> Json {
        match &property.value {
            Value::Text(text) | Value::Uri(text) => Json::String(text.clone()),
            Value::List(_, items) => Json::Array(items.iter().map(|item| self.json_item(item)).collect()),
            Value::Structure(fields) => {
                // The parts of this one are whole properties of any namespace.
                let with_group = property.name.is(REGIONS, "Extensions");
                let mut object = Map::new();
                for field in fields {
                    let mut key = capitalised(&field.name.local);
                    if with_group {
                        key = format!("{}:{key}", self.group(&field.name.namespace));
                    }
                    self.put_field(&mut object, &key, field);
                }
                Json::Object(object)
            }
            Value::Unsupported(what) => {
                let mut object = Map::new();
                let text = Json::String(not_decoded(property, what));
                object.insert("(not decoded)".to_string(), text);
                Json::Object(object)
            }
        }
    }

    fn json_item(&self, item: &Property) -> Json {
        if item.qualifiers.is_empty() {
            return self.json(item);
        }
        let mut object = Map::new();
        object.insert("(value)".to_string(), self.json(item));
        self.put_qualifiers(&mut object, "", item.qualifiers.iter());
        Json::Object(object)
    }

    fn put_field(&self, object: &mut Map<String, Json>, key: &str, field: &Property) {
        match &field.value {
            Value::List(_, items) if field.has_languages() => {
                for item in items {
                    let suffix = language_suffix(item.language());
                    put(object, &format!("{key}{suffix}"), self.json(item));
                    let others = item.qualifiers.iter().filter(|q| !q.name.is(XML, "lang"));
                    self.put_qualifiers(object, key, others);
                }
            }
            _ => put(object, key, self.json(field)),
        }
        self.put_qualifiers(object, key, field.qualifiers.iter());
    }

    fn put_qualifiers<'a>(
        &self,
        object: &mut Map<String, Json>,
        base: &str,
        qualifiers: impl Iterator<Item = &'a Property>,
    ) {
        for qualifier in qualifiers {
            let key = format!("{base}{}", capitalised(&qualifier.name.local));
            put(object, &key, self.json(qualifier));
            self.put_qualifiers(object, base, qualifier.qualifiers.iter());
        }
    }

    fn value_of(&self, property: &Property) -> MetadataValue {
        match &property.value {
            Value::Text(text) | Value::Uri(text) => MetadataValue::Scalar(text.clone()),
            Value::List(_, items) => match texts(items) {
                Some(texts) => MetadataValue::OrderedList(texts),
                None => MetadataValue::Structured(self.json(property).to_string()),
            },
            Value::Structure(_) => MetadataValue::Structured(self.json(property).to_string()),
            Value::Unsupported(what) => MetadataValue::Unsupported(not_decoded(property, what)),
        }
    }
}

struct Tags<'p> {
    packet: &'p Packet,
    place: &'p str,
    occurrences: Vec<TagOccurrence>,
    copies: BTreeMap<(String, String), u32>,
}

impl Tags<'_> {
    fn push(&mut self, group: &str, name: &str, value: MetadataValue, note_of: Option<NoteOf>) {
        let copies = self.copies.entry((group.to_string(), name.to_string()));
        let copy = copies.and_modify(|n| *n += 1).or_insert(0);
        self.occurrences.push(TagOccurrence {
            family0: "XMP".to_string(),
            tag: TagId::new(group, name),
            copy: *copy,
            path: self.place.to_string(),
            value,
            note_of,
        });
    }

    /// The name of a property: that of the table, or its local name. A name that differs from
    /// one of the table only in its capitals is another property, and is shown as it is written.
    fn name(&self, group: &str, property: &Property) -> String {
        let local = property.name.local.as_str();
        if let Some((_, _, name)) = NAMES.iter().find(|(g, l, _)| *g == group && *l == local) {
            return name.to_string();
        }
        let name = shown(local);
        if !is_language_text(group, local) && is_in_table(group, &name) {
            return format!("{}:{local}", property.prefix);
        }
        name
    }

    fn add(&mut self, property: &Property) {
        let group = self.packet.group(&property.name.namespace).to_string();
        let name = self.name(&group, property);
        let base = capitalised(&property.name.local);
        let is_text = is_language_text(&group, &property.name.local);
        // Whether a list holds languages is decided by the property where the table has it, and
        // otherwise by what is there: alternatives that all have a language.
        let in_table = NAMESPACES.iter().any(|(_, g)| *g == group);
        let languages = match &property.value {
            Value::List(_, items) if is_text || (!in_table && property.has_languages()) => Some(items),
            _ => None,
        };
        let of = |name: &str, item: Option<usize>| NoteOf {
            tag: TagId::new(&group, name),
            item,
        };
        match (languages, &property.value) {
            (Some(items), _) if !items.is_empty() => {
                // What is said of all alternatives: of one that no edit takes out, if there is any.
                let mut suffixes = items.iter().map(|item| language_suffix(item.language()));
                let kept = suffixes.find(|suffix| !suffix.is_empty()).unwrap_or_default();
                let of_all = format!("{name}{kept}");
                for item in items {
                    let name = format!("{name}{}", language_suffix(item.language()));
                    self.push(&group, &name, self.packet.value_of(item), None);
                    let others = item.qualifiers.iter().filter(|q| !q.name.is(XML, "lang"));
                    self.qualifiers(&group, &base, others, Some(&of(&name, None)));
                }
                self.qualifiers(&group, &base, property.qualifiers.iter(), Some(&of(&of_all, None)));
            }
            (_, Value::Text(text)) if is_text => {
                let name = format!("{name}{}", language_suffix(property.language()));
                self.push(&group, &name, MetadataValue::Scalar(text.clone()), None);
                let others = property.qualifiers.iter().filter(|q| !q.name.is(XML, "lang"));
                self.qualifiers(&group, &base, others, Some(&of(&name, None)));
            }
            (_, value) => {
                self.push(&group, &name, self.packet.value_of(property), None);
                if let Value::List(_, items) = value
                    && texts(items).is_some()
                {
                    for (n, item) in items.iter().enumerate() {
                        self.qualifiers(&group, &base, item.qualifiers.iter(), Some(&of(&name, Some(n))));
                    }
                }
                self.qualifiers(&group, &base, property.qualifiers.iter(), Some(&of(&name, None)));
            }
        }
    }

    /// Qualifiers are tags of their own, named after the property and themselves. The qualifiers of
    /// a qualifier too: no name grows with the nesting. `of` is the value that they qualify; only a
    /// note of it is marked so, because any other qualifier is data that no edit takes out.
    fn qualifiers<'a>(
        &mut self,
        group: &str,
        base: &str,
        qualifiers: impl Iterator<Item = &'a Property>,
        of: Option<&NoteOf>,
    ) {
        for qualifier in qualifiers {
            let mut name = format!("{base}{}", capitalised(&qualifier.name.local));
            if is_in_table(group, &name) {
                name = format!("{base}:{}", qualifier.name.local);
            }
            let note_of = of.filter(|_| qualifier.is_note()).cloned();
            self.push(group, &name, self.packet.value_of(qualifier), note_of);
            self.qualifiers(group, base, qualifier.qualifiers.iter(), None);
        }
    }
}

/// The items of a list of texts.
fn texts(items: &[Property]) -> Option<Vec<String>> {
    let text = |item: &Property| match &item.value {
        Value::Text(text) | Value::Uri(text) => Some(text.clone()),
        _ => None,
    };
    items.iter().map(text).collect()
}

// ---------------------------------------------------------------------------------------------
// The editor

/// The toolkit note of a packet that FastTagger creates. The note of any other packet stays.
pub const TOOLKIT: &str = concat!("FastTagger ", env!("CARGO_PKG_VERSION"));

/// Whether XML 1.0 can hold every character of a value (as itself or as a reference).
pub fn can_hold(value: &str) -> bool {
    value.chars().all(|c| {
        let is_control = c < ' ' && !matches!(c, '\t' | '\n' | '\r');
        !is_control && !matches!(c, '\u{fffe}' | '\u{ffff}')
    })
}

/// Applies the XMP effects of a footprint. `content` is the content of the XMP segment, or `None`
/// when the photo has none: it then gets a new, minimal packet. A packet in which an edit leaves
/// nothing but the toolkit note is removed.
pub fn edit(content: Option<&[u8]>, footprint: &Footprint) -> Result<Edited, Refusal> {
    Ok(match edited(content, footprint)? {
        (Edited::Content(_), true) if content.is_some() => Edited::Removed,
        (edited, _) => edited,
    })
}

/// The same for a container that stays also when nothing is left in it (a HEIC, SPEC.md §6.5).
pub(crate) fn edit_in_place(content: Option<&[u8]>, footprint: &Footprint) -> Result<Edited, Refusal> {
    edited(content, footprint).map(|(edited, _)| edited)
}

/// The packet with the effects of a footprint, and whether it holds nothing but the toolkit note.
fn edited(content: Option<&[u8]>, footprint: &Footprint) -> Result<(Edited, bool), Refusal> {
    let effects = || footprint.effects.iter().filter(|e| e.container == Container::Xmp);
    if effects().next().is_none() {
        return Ok((Edited::Unchanged, false));
    }
    let new = new_packet();
    let source = content.unwrap_or(new.as_bytes());
    let packet = Packet::parse(source)?;
    if !packet.is_editable() {
        return Err(read_only("its XMP holds something that FastTagger does not know"));
    }
    if packet.names_several_resources() {
        return Err(not_for_this_edit(
            "its XMP is about several resources (different rdf:about values)",
        ));
    }
    // What the reader took is UTF-8 and well-formed, up to the NUL bytes at its end.
    let text = std::str::from_utf8(source).map_err(|_| Unreadable::Encoding)?;
    let document = Document::parse(text.trim_end_matches('\0')).map_err(|_| Unreadable::NotWellFormed)?;
    let mut editor = Editor {
        text,
        packet: &packet,
        document: &document,
        splices: Vec::new(),
        filled: BTreeMap::new(),
        description: String::new(),
    };
    for effect in effects() {
        editor.apply(effect)?;
    }
    if editor.splices.is_empty() && editor.filled.is_empty() && editor.description.is_empty() {
        return Ok((Edited::Unchanged, false));
    }
    let edited = editor.finish()?;

    // Over a bound of the reader, or not what was planned: nobody is given such a packet.
    let after = Packet::parse(edited.as_bytes())?;
    for effect in effects() {
        let (tag, name) = address(effect)?;
        let planned = effect.value.as_deref().filter(|items| !items.is_empty());
        if after.held(tag, &after.all(&name)) != planned.map(<[String]>::to_vec) {
            return Err(not_for_this_edit(&format!(
                "the tag {} cannot be changed safely",
                tag.id()
            )));
        }
    }
    if !after.is_editable() {
        return Err(read_only("its XMP cannot be changed safely"));
    }
    Ok(match (after.holds_nothing(), content) {
        (true, None) => (Edited::Unchanged, true),
        (holds_nothing, _) => (Edited::Content(edited.into_bytes()), holds_nothing),
    })
}

fn read_only(reason: &str) -> Refusal {
    Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only: {reason}."),
    )
}

fn not_for_this_edit(reason: &str) -> Refusal {
    Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only for this edit: {reason}."),
    )
}

/// The packet of a photo that had none, before its first properties are added.
fn new_packet() -> String {
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"{ENVELOPE}\" x:xmptk=\"{TOOLKIT}\">\n\
         <rdf:RDF xmlns:rdf=\"{RDF}\">\n\
         <rdf:Description rdf:about=\"\"></rdf:Description>\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    )
}

/// The tag of an effect, and the property that it is.
fn address(effect: &Effect) -> Result<(&'static PhysicalTag, Name), Refusal> {
    let find = || {
        let tag = physical(&effect.tag).filter(|tag| tag.container == Container::Xmp)?;
        let (namespace, _) = NAMESPACES.iter().find(|(_, group)| *group == tag.group)?;
        let named = NAMES.iter().find(|(g, _, name)| *g == tag.group && *name == tag.name);
        let mut texts = LANGUAGE_TEXTS.iter().filter(|(group, _)| *group == tag.group);
        let local = match named {
            Some((_, local, _)) => local,
            None => texts.find_map(|(_, locals)| locals.iter().find(|local| capitalised(local) == tag.name))?,
        };
        let name = Name {
            namespace: namespace.to_string(),
            local: local.to_string(),
        };
        Some((tag, name))
    };
    find().ok_or_else(|| {
        Refusal::new(
            RefusalCode::UnverifiedMapping,
            format!("The tag {} has no verified write footprint.", effect.tag),
        )
    })
}

/// The container of a new list (SPEC.md §10.6).
fn container_of(tag: &PhysicalTag) -> &'static str {
    match tag.name {
        "Creator" => "Seq",
        _ => "Bag",
    }
}

impl Property {
    /// An alternative (or a text) of the default language: FastTagger edits no other.
    fn is_default_language(&self) -> bool {
        language_suffix(self.language()).is_empty()
    }

    /// It is shown as the default language, and what is written is something else: the name of a
    /// tag leaves out what no language has in it.
    fn only_looks_default(&self) -> bool {
        let written = self.language().map(|language| language.trim().replace('_', "-"));
        self.is_default_language() && written.is_some_and(|written| !written.eq_ignore_ascii_case("x-default"))
    }
}

impl Packet {
    fn all(&self, name: &Name) -> Vec<&Property> {
        self.properties.iter().filter(|p| p.name == *name).collect()
    }

    /// The value of a tag as a footprint says it: its items, of the default language where it has
    /// languages, or `None` where it is not there. An empty list is there.
    fn held(&self, tag: &PhysicalTag, properties: &[&Property]) -> Option<Vec<String>> {
        let mut held = None;
        for property in properties {
            let values = match &property.value {
                Value::List(_, items) if tag.lang_alt => {
                    let defaults: Vec<Property> = items.iter().filter(|i| i.is_default_language()).cloned().collect();
                    if defaults.is_empty() && !items.is_empty() {
                        continue;
                    }
                    texts(&defaults)
                }
                Value::List(_, items) => texts(items),
                _ if tag.lang_alt && !property.is_default_language() => continue,
                _ => texts(std::slice::from_ref(*property)),
            };
            held.get_or_insert_with(Vec::new).extend(values.unwrap_or_default());
        }
        held
    }

    /// Nothing but the tags around the properties, the toolkit note and white space.
    fn holds_nothing(&self) -> bool {
        let is_note = |p: &Property| p.name.namespace == ENVELOPE;
        let says_something = |p: &Piece| matches!(p.kind, PieceKind::Comment | PieceKind::Unknown(_));
        self.properties.iter().all(is_note) && !self.pieces.iter().any(says_something)
    }
}

/// A part of the packet and the text that takes its place. Nothing for an empty part: the text is
/// put in there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Splice {
    range: Range<usize>,
    text: String,
}

/// What comes into a list.
#[derive(Debug, Clone, Copy)]
enum New<'a> {
    /// A value, for an item of its own.
    Text(&'a str),
    /// An item of the same list that gets another place, as it is written.
    Moved(&'a str),
}

/// A value between two tags. A carriage return would be read as a line feed.
fn escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            // So that no value holds the end of a CDATA section, which a text must not.
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
    out
}

/// A value between these quotes. White space would be read as spaces.
fn escaped_in_quotes(value: &str, quote: char) -> String {
    let mut out = String::with_capacity(value.len());
    for c in escaped(value).chars() {
        match c {
            '"' if c == quote => out.push_str("&quot;"),
            '\'' if c == quote => out.push_str("&apos;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            c => out.push(c),
        }
    }
    out
}

/// The prefix of a tag's name with its colon, or nothing.
fn with_colon(qualified: &str) -> String {
    match prefix_of(qualified) {
        "" => String::new(),
        prefix => format!("{prefix}:"),
    }
}

/// A prefix that stands for the namespace inside of this element.
fn prefix_in_scope<'d>(node: &Node<'_, 'd>, namespace: &str) -> Option<&'d str> {
    let of_it = node.namespaces().filter(|ns| ns.uri() == namespace);
    let mut prefixes = of_it.filter_map(|ns| ns.name()).filter(|prefix| !prefix.is_empty());
    prefixes.find(|prefix| node.lookup_namespace_uri(Some(*prefix)) == Some(namespace))
}

struct Editor<'a> {
    text: &'a str,
    packet: &'a Packet,
    document: &'a Document<'a>,
    splices: Vec<Splice>,
    /// The properties that come into descriptions that are empty-element tags, by their places.
    filled: BTreeMap<usize, String>,
    /// The properties of a new description, for a packet in which there is none.
    description: String,
}

impl Editor<'_> {
    fn slice(&self, range: Range<usize>) -> &str {
        self.text.get(range).unwrap_or("")
    }

    fn put(&mut self, range: Range<usize>, text: impl Into<String>) {
        self.splices.push(Splice {
            range,
            text: text.into(),
        });
    }

    /// Makes an empty-element tag a start tag and an end tag, with this between them.
    fn fill(&mut self, start: &Tag, content: &str) {
        let name = self.slice(start.name.clone()).to_string();
        let end = start.range.end;
        self.put(end - 2..end, format!(">{content}</{name}>"));
    }

    fn apply(&mut self, effect: &Effect) -> Result<(), Refusal> {
        let (tag, name) = address(effect)?;
        let values: Vec<&str> = effect.value.iter().flatten().map(String::as_str).collect();
        let several = tag.kind == TagKind::Text && values.len() > 1;
        if several || values.iter().any(|v| v.is_empty() || !can_hold(v)) {
            return Err(Refusal::new(
                RefusalCode::InvalidValue,
                format!("The value for {} cannot be stored as it is.", tag.id()),
            ));
        }
        let found = self.packet.all(&name);
        let packet = self.packet;
        // Programs that do not tell the two apart (ExifTool is one) would read either of them.
        let is_like_it = |p: &Property| {
            p.name != name && p.name.namespace == name.namespace && p.name.local.eq_ignore_ascii_case(&name.local)
        };
        if packet.properties.iter().any(is_like_it) {
            return Err(not_for_this_edit(&format!(
                "its XMP holds a property whose name is that of {} in other capitals",
                tag.id()
            )));
        }
        let property = match found.as_slice() {
            [] if values.is_empty() => return Ok(()),
            [] => return self.add(tag, &name, &values),
            [property] => *property,
            _ => {
                return Err(not_for_this_edit(&format!(
                    "it holds the tag {} more than once",
                    tag.id()
                )));
            }
        };
        let is_known = match &property.value {
            Value::Text(_) | Value::Uri(_) => true,
            Value::List(_, items) if tag.lang_alt => items
                .iter()
                .filter(|item| item.is_default_language())
                .all(|item| matches!(item.value, Value::Text(_) | Value::Uri(_))),
            Value::List(_, items) => texts(items).is_some(),
            Value::Structure(_) | Value::Unsupported(_) => false,
        };
        let items = match &property.value {
            Value::List(_, items) => items.as_slice(),
            _ => &[],
        };
        let is_guess =
            tag.lang_alt && (property.only_looks_default() || items.iter().any(Property::only_looks_default));
        if !is_known || is_guess {
            return Err(self.form(tag));
        }
        let held = packet.held(tag, &found);
        if held.as_deref().unwrap_or(&[]) == values.as_slice() && held.is_some() != values.is_empty() {
            return Ok(());
        }
        match (&property.value, values.first()) {
            (Value::List(_, items), value) if tag.lang_alt => self.alternative(tag, property, items, value.copied()),
            (_, value) if tag.lang_alt => self.language_text(tag, property, value.copied()),
            (_, None) => self.remove(tag, property, property.range.clone()),
            (Value::List(_, items), Some(value)) => match items.as_slice() {
                // The one text of a tag that holds one, with its qualifiers.
                [item] if tag.kind == TagKind::Text => self.set_text(tag, item, value),
                items => self.set_items(tag, property, items, &values),
            },
            (_, Some(value)) if tag.kind == TagKind::Text => self.set_text(tag, property, value),
            _ if property.form == Form::Attribute => {
                self.put(property.range.clone(), "");
                self.add(tag, &name, &values)
            }
            // A text where a list belongs.
            _ => {
                if !property.qualifiers.is_empty() {
                    return Err(self.form(tag));
                }
                let rdf = self.rdf_prefix()?;
                self.set_content(tag, property, &list_markup(tag, &rdf, &values))
            }
        }
    }

    fn form(&self, tag: &PhysicalTag) -> Refusal {
        not_for_this_edit(&format!(
            "its XMP holds the tag {} in a form that FastTagger does not change",
            tag.id()
        ))
    }

    /// The prefix of RDF on the description that holds the properties, with its colon. (A property
    /// that uses the prefix for something else is found when the result is read.)
    fn rdf_prefix(&self) -> Result<String, Refusal> {
        let tag = Tag::read(self.text, self.rdf()?.range().start).ok_or(Unreadable::NotWellFormed)?;
        Ok(with_colon(self.slice(tag.name)))
    }

    fn rdf(&self) -> Result<Node<'_, '_>, Refusal> {
        let root = self.document.root_element();
        let is_rdf = |node: &Node<'_, '_>| name_of(node).is(RDF, "RDF");
        let rdf = std::iter::once(root).chain(root.children()).find(is_rdf);
        rdf.ok_or_else(|| Unreadable::NotXmp.into())
    }

    /// Takes a property or an item out. Its language and its type say something of its value only,
    /// and go with it; any other qualifier is data that the edit is not about.
    fn remove(&mut self, tag: &PhysicalTag, property: &Property, range: Range<usize>) -> Result<(), Refusal> {
        fn has_data(property: &Property) -> bool {
            let in_items = match &property.value {
                Value::List(_, items) => items.iter().any(has_data),
                _ => false,
            };
            in_items || property.qualifiers.iter().any(|q| !q.is_note())
        }
        if has_data(property) {
            return Err(not_for_this_edit(&format!(
                "the value of {} has qualifiers in its XMP, which would be lost with it",
                tag.id()
            )));
        }
        self.put(range, "");
        Ok(())
    }

    /// Gives a text, an item or a `rdf:value` another text where it stands.
    fn set_text(&mut self, tag: &PhysicalTag, property: &Property, value: &str) -> Result<(), Refusal> {
        match (&property.value, &property.inside) {
            (Value::Text(text), _) if text == value => Ok(()),
            (Value::Text(_), Some(inside)) => {
                let quote = self.slice(0..inside.start).chars().next_back();
                let text = match quote.filter(|c| matches!(c, '"' | '\'')) {
                    Some(quote) => escaped_in_quotes(value, quote),
                    None => escaped(value),
                };
                self.put(inside.clone(), text);
                Ok(())
            }
            _ => self.set_content(tag, property, &escaped(value)),
        }
    }

    /// Gives a property element that holds a text, a link or nothing another content. Its tags
    /// stay, but for the link and for what makes an empty-element tag one.
    fn set_content(&mut self, tag: &PhysicalTag, property: &Property, markup: &str) -> Result<(), Refusal> {
        let start = Tag::read(self.text, property.range.start).filter(|_| property.form == Form::Element);
        let Some(start) = start else {
            return Err(self.form(tag));
        };
        if let Value::Uri(_) = &property.value {
            let is_link = |w: &&Written| Some(&w.value) == property.inside.as_ref();
            let link = start.attributes.iter().find(is_link).map(|w| w.range.clone());
            match link {
                Some(link) if property.qualifiers.is_empty() => self.put(link, ""),
                _ => return Err(self.form(tag)),
            }
        } else if start.is_empty != property.inside.is_none() {
            return Err(self.form(tag));
        }
        if start.is_empty {
            self.fill(&start, markup);
            return Ok(());
        }
        let content = match (&property.value, &property.inside) {
            (Value::Text(_), Some(inside)) if inside.start == start.range.end => inside.clone(),
            (Value::Uri(_), _) => start.range.end..start.range.end,
            _ => return Err(self.form(tag)),
        };
        self.put(content, markup);
        Ok(())
    }

    /// The text of the default language among alternatives.
    fn alternative(
        &mut self,
        tag: &PhysicalTag,
        property: &Property,
        items: &[Property],
        value: Option<&str>,
    ) -> Result<(), Refusal> {
        let defaults: Vec<usize> = (0..items.len())
            .filter(|n| items.get(*n).is_some_and(Property::is_default_language))
            .collect();
        match (defaults.as_slice(), value) {
            ([only], Some(value)) => match items.get(*only) {
                Some(item) => self.set_text(tag, item, value),
                None => Ok(()),
            },
            ([only], None) if items.len() > 1 => match items.get(*only) {
                Some(item) => self.remove(tag, item, self.unit(property, items, *only)),
                None => Ok(()),
            },
            ([_] | [], None) => self.remove(tag, property, property.range.clone()),
            // The default language is the first alternative (ISO 16684-1).
            ([], Some(value)) => {
                let attributes = " xml:lang=\"x-default\"";
                self.insert_items(tag, property, items, None, &[New::Text(value)], attributes)
            }
            _ => Err(not_for_this_edit(&format!(
                "it holds the tag {} more than once",
                tag.id()
            ))),
        }
    }

    /// The text of the default language where the property is one text.
    fn language_text(&mut self, tag: &PhysicalTag, property: &Property, value: Option<&str>) -> Result<(), Refusal> {
        match (property.is_default_language(), value) {
            (true, Some(value)) => self.set_text(tag, property, value),
            (true, None) => self.remove(tag, property, property.range.clone()),
            (false, None) => Ok(()),
            // The text of another language becomes one of two alternatives, as it is written.
            (false, Some(value)) => {
                let ([language], Some(inside)) = (property.qualifiers.as_slice(), &property.inside) else {
                    return Err(self.form(tag));
                };
                let rdf = self.rdf_prefix()?;
                let item = |attributes: &str, text: &str| format!("<{rdf}li {attributes}>{text}</{rdf}li>");
                let markup = format!(
                    "<{rdf}Alt>{}{}</{rdf}Alt>",
                    item("xml:lang=\"x-default\"", &escaped(value)),
                    item(self.slice(language.range.clone()), self.slice(inside.clone()))
                );
                let language = language.range.clone();
                self.set_content(tag, property, &markup)?;
                self.put(language, "");
                Ok(())
            }
        }
    }

    /// The white space in front of an item, if there is nothing else.
    fn gap(&self, property: &Property, items: &[Property], index: usize) -> Range<usize> {
        let before = match index.checked_sub(1).and_then(|n| items.get(n)) {
            Some(item) => Some(item.range.end),
            None => property.inside.as_ref().map(|inside| inside.start),
        };
        let end = items.get(index).map_or(0, |item| item.range.start);
        let gap = before.unwrap_or(end)..end;
        if is_space(self.slice(gap.clone())) {
            gap
        } else {
            end..end
        }
    }

    /// An item with the white space in front of it: what goes with it, and what comes with a new
    /// one. So an item that is added and taken out again leaves the packet as it was.
    fn unit(&self, property: &Property, items: &[Property], index: usize) -> Range<usize> {
        let end = items.get(index).map_or(0, |item| item.range.end);
        self.gap(property, items, index).start..end
    }

    /// Puts new items behind the item with this index, or in front of all.
    fn insert_items(
        &mut self,
        tag: &PhysicalTag,
        property: &Property,
        items: &[Property],
        behind: Option<usize>,
        values: &[New<'_>],
        attributes: &str,
    ) -> Result<(), Refusal> {
        let markup = |rdf: &str, gap: &str| -> String {
            let item = |value: &New<'_>| match value {
                New::Text(value) => format!("{gap}<{rdf}li{attributes}>{}</{rdf}li>", escaped(value)),
                New::Moved(item) => format!("{gap}{item}"),
            };
            values.iter().map(item).collect()
        };
        let Some(inside) = &property.inside else {
            return self.fill_empty_list(tag, property, &markup);
        };
        // The end tag of the list is behind its items, and has the same prefix.
        let close = self.slice(inside.end..property.range.end).strip_prefix("</");
        let close = close.and_then(|close| close.split_once('>'));
        let rdf = with_colon(close.ok_or_else(|| self.form(tag))?.0);
        let place = match behind.and_then(|n| items.get(n)) {
            Some(item) => item.range.end,
            None => inside.start,
        };
        let gap = match items.is_empty() {
            true => String::new(),
            false => self.slice(self.gap(property, items, behind.unwrap_or(0))).to_string(),
        };
        self.put(place..place, markup(&rdf, &gap));
        Ok(())
    }

    /// Items for a list that is an empty-element tag.
    fn fill_empty_list(
        &mut self,
        tag: &PhysicalTag,
        property: &Property,
        markup: &dyn Fn(&str, &str) -> String,
    ) -> Result<(), Refusal> {
        let is_list = |n: &Node<'_, '_>| ["Bag", "Seq", "Alt"].iter().any(|kind| name_of(n).is(RDF, kind));
        let whole = &property.range;
        let mut inside = self.document.descendants().filter(|n| {
            let range = n.range();
            n.is_element() && whole.start < range.start && range.end < whole.end && is_list(n)
        });
        let (first, second) = (inside.next(), inside.next());
        let list = match (first, second) {
            (Some(list), None) => Tag::read(self.text, list.range().start).filter(|list| list.is_empty),
            _ => None,
        };
        let list = list.ok_or_else(|| self.form(tag))?;
        let items = markup(&with_colon(self.slice(list.name.clone())), "");
        self.fill(&list, &items);
        Ok(())
    }

    /// Makes the items of a list these values. An item whose value stays is not touched. One whose
    /// value gets another place moves there as it is written, with its language and its type. One
    /// whose value goes, and that has no qualifiers of its own, takes a new value where it stands.
    fn set_items(
        &mut self,
        tag: &PhysicalTag,
        property: &Property,
        items: &[Property],
        values: &[&str],
    ) -> Result<(), Refusal> {
        let is_text = |item: &Property, value: &str| match &item.value {
            Value::Text(text) | Value::Uri(text) => text == value,
            _ => false,
        };
        // Each run of items that go, with the values that come there.
        let mut runs: Vec<(Range<usize>, Vec<&str>)> = Vec::new();
        let mut old = 0;
        let mut new: Vec<&str> = Vec::new();
        for value in values {
            let rest = items.get(old..).unwrap_or(&[]);
            match rest.iter().position(|item| is_text(item, value)) {
                Some(skipped) => {
                    runs.push((old..old + skipped, std::mem::take(&mut new)));
                    old += skipped + 1;
                }
                None => new.push(value),
            }
        }
        runs.push((old..items.len(), new));
        let text = self.text;
        let runs_of_items = runs.iter().filter_map(|(run, _)| items.get(run.clone()));
        let mut gone: Vec<&Property> = runs_of_items.flatten().collect();
        // Of several items with a value, one that has more than the value comes back first.
        gone.sort_by_key(|item| item.qualifiers.is_empty());
        for (run, values) in runs {
            let new = |value| match gone.iter().position(|item| is_text(item, value)) {
                Some(n) => New::Moved(text.get(gone.remove(n).range.clone()).unwrap_or("")),
                None => New::Text(value),
            };
            let values: Vec<New<'_>> = values.into_iter().map(new).collect();
            self.replace_items(tag, property, items, run, &values)?;
        }
        Ok(())
    }

    /// Gives a run of items these values instead.
    fn replace_items(
        &mut self,
        tag: &PhysicalTag,
        property: &Property,
        items: &[Property],
        run: Range<usize>,
        values: &[New<'_>],
    ) -> Result<(), Refusal> {
        let last = run.end.checked_sub(1).filter(|last| run.contains(last));
        let mut values = values.iter();
        for index in run.clone() {
            let Some(item) = items.get(index) else { continue };
            match values.as_slice().first() {
                Some(New::Text(value)) if item.qualifiers.is_empty() => {
                    self.set_text(tag, item, value)?;
                    values.next();
                }
                _ => self.remove(tag, item, self.unit(property, items, index))?,
            }
        }
        let rest = values.as_slice();
        if rest.is_empty() {
            return Ok(());
        }
        let behind = last.or_else(|| run.start.checked_sub(1));
        self.insert_items(tag, property, items, behind, rest, "")
    }

    /// Adds a property that is not there: to a description in which its namespace has a prefix, or
    /// else to the first one. One that has an end tag goes before one that has none. Without a
    /// description the property gets a new one.
    fn add(&mut self, tag: &PhysicalTag, name: &Name, values: &[&str]) -> Result<(), Refusal> {
        let rdf = self.rdf()?;
        let mut descriptions: Vec<(Node<'_, '_>, Tag)> = Vec::new();
        for node in rdf.children().filter(|node| name_of(node).is(RDF, "Description")) {
            let start = Tag::read(self.text, node.range().start).ok_or(Unreadable::NotWellFormed)?;
            descriptions.push((node, start));
        }
        if descriptions.iter().any(|(_, start)| !start.is_empty) {
            descriptions.retain(|(_, start)| !start.is_empty);
        }
        let has_prefix = |(node, _): &&(Node<'_, '_>, Tag)| prefix_in_scope(node, &name.namespace).is_some();
        let home = descriptions.iter().find(has_prefix).or(descriptions.first());
        let (node, rdf_prefix) = match home {
            Some((node, start)) => (*node, with_colon(self.slice(start.name.clone()))),
            None => (rdf, self.rdf_prefix()?),
        };
        let (prefix, declaration) = match prefix_in_scope(&node, &name.namespace) {
            Some(prefix) => (prefix.to_string(), String::new()),
            None => {
                let prefix = self.free_prefix(tag, &name.namespace);
                let declaration = format!(" xmlns:{prefix}=\"{}\"", name.namespace);
                (prefix, declaration)
            }
        };
        let content = match (tag.lang_alt, tag.kind, values) {
            (true, _, [value, ..]) => format!(
                "<{rdf_prefix}Alt><{rdf_prefix}li xml:lang=\"x-default\">{}</{rdf_prefix}li></{rdf_prefix}Alt>",
                escaped(value)
            ),
            (false, TagKind::Text, [value, ..]) => escaped(value),
            _ => list_markup(tag, &rdf_prefix, values),
        };
        let qualified = format!("{prefix}:{}", name.local);
        let markup = format!("<{qualified}{declaration}>{content}</{qualified}>");
        match home {
            Some((_, start)) if start.is_empty => {
                let at = start.range.start;
                self.filled.entry(at).or_default().push_str(&markup);
            }
            Some((node, _)) => {
                let whole = node.range();
                let close = self.slice(whole.clone()).rfind("</");
                let place = whole.start + close.ok_or(Unreadable::NotWellFormed)?;
                self.put(place..place, markup);
            }
            None => self.description.push_str(&markup),
        }
        Ok(())
    }

    /// The usual prefix of a group, or one with a number where the packet uses that one for
    /// another namespace. No prefix is ever given a second meaning.
    fn free_prefix(&self, tag: &PhysicalTag, namespace: &str) -> String {
        let usual = tag.group.strip_prefix("XMP-").unwrap_or(tag.group);
        let mut taken: BTreeSet<&str> = BTreeSet::new();
        for node in self.document.descendants().filter(Node::is_element) {
            let Some(start) = Tag::read(self.text, node.range().start) else {
                continue;
            };
            for written in &start.attributes {
                let uri = attribute_of(self.slice(written.value.clone()));
                if uri.as_deref() != Some(namespace) {
                    taken.extend(written.declares(self.text));
                }
            }
        }
        let numbered = (1..=MAX_NAMESPACES).map(|n| format!("{usual}{n}"));
        let mut prefixes = std::iter::once(usual.to_string()).chain(numbered);
        let free = prefixes.find(|prefix| !taken.contains(prefix.as_str()));
        free.unwrap_or_else(|| usual.to_string())
    }

    /// The text of the packet with all changes.
    fn finish(mut self) -> Result<String, Refusal> {
        for (at, properties) in std::mem::take(&mut self.filled) {
            let start = Tag::read(self.text, at).ok_or(Unreadable::NotWellFormed)?;
            self.fill(&start, &properties);
        }
        if !self.description.is_empty() {
            self.add_description()?;
        }
        self.splices
            .sort_by_key(|splice| (splice.range.start, splice.range.end));
        let mut out = String::with_capacity(self.text.len());
        let mut at = 0;
        for splice in &self.splices {
            let kept = self.text.get(at..splice.range.start);
            let overlap = || Refusal::new(RefusalCode::IncompatibleEffects, "Two edits change the same XMP.");
            out.push_str(kept.ok_or_else(overlap)?);
            out.push_str(&splice.text);
            at = splice.range.end;
        }
        out.push_str(self.slice(at..self.text.len()));
        Ok(out)
    }

    /// A description, at the end of the packet's RDF, in which there is none.
    fn add_description(&mut self) -> Result<(), Refusal> {
        let rdf = self.rdf()?;
        let prefix = self.rdf_prefix()?;
        let new = format!(
            "<{prefix}Description {prefix}about=\"\">{}</{prefix}Description>",
            self.description
        );
        let whole = rdf.range();
        let start = Tag::read(self.text, whole.start).ok_or(Unreadable::NotWellFormed)?;
        if start.is_empty {
            self.fill(&start, &new);
            return Ok(());
        }
        let close = self.slice(whole.clone()).rfind("</");
        let place = whole.start + close.ok_or(Unreadable::NotWellFormed)?;
        self.put(place..place, new);
        Ok(())
    }
}

/// A new list. `rdf` is the prefix of RDF with its colon.
fn list_markup(tag: &PhysicalTag, rdf: &str, values: &[&str]) -> String {
    let item = |value: &&str| format!("<{rdf}li>{}</{rdf}li>", escaped(value));
    let items: String = values.iter().map(item).collect();
    let kind = container_of(tag);
    format!("<{rdf}{kind}>{items}</{rdf}{kind}>")
}

// ---------------------------------------------------------------------------------------------
// The tables. The groups and the names are ExifTool's documented ones (`-listx`); the namespaces
// are those that the pinned program writes for a tag of the group (observed).

/// Each namespace with its group. The namespaces of the parts of structures are not here: the
/// parts are named by themselves.
const NAMESPACES: &[(&str, &str)] = &[
    ("http://ns.apple.com/adjustment-settings/1.0/", "XMP-aas"),
    ("http://ns.acdsee.com/iptc/1.0/", "XMP-acdsee"),
    ("http://ns.acdsee.com/regions/", "XMP-acdsee-rs"),
    ("http://ns.adobe.com/album/1.0/", "XMP-album"),
    ("http://ns.apple.com/pixeldatainfo/1.0/", "XMP-apdi"),
    ("http://ns.apple.com/faceinfo/1.0/", "XMP-apple-fi"),
    ("http://ns.adobe.com/exif/1.0/aux/", "XMP-aux"),
    ("http://creativecommons.org/ns#", "XMP-cc"),
    ("http://developer.sonyericsson.com/cell/1.0/", "XMP-cell"),
    ("http://ns.adobe.com/camera-raw-defaults/1.0/", "XMP-crd"),
    ("http://ns.adobe.com/creatorAtom/1.0/", "XMP-creatorAtom"),
    ("http://ns.adobe.com/camera-raw-settings/1.0/", "XMP-crs"),
    ("http://purl.org/dc/elements/1.1/", "XMP-dc"),
    ("http://ns.google.com/photos/dd/1.0/device/", "XMP-Device"),
    ("http://ns.optimasc.com/dex/1.0/", "XMP-dex"),
    ("http://ns.adobe.com/DICOM/", "XMP-DICOM"),
    ("http://www.digikam.org/ns/1.0/", "XMP-digiKam"),
    ("http://www.dji.com/drone-dji/1.0/", "XMP-drone-dji"),
    ("http://rs.tdwg.org/dwc/index.htm", "XMP-dwc"),
    ("http://ns.exiftool.org/1.0/", "XMP-et"),
    ("http://ns.adobe.com/exif/1.0/", "XMP-exif"),
    ("http://cipa.jp/exif/1.0/", "XMP-exifEX"),
    ("http://ns.microsoft.com/expressionmedia/1.0/", "XMP-expressionmedia"),
    ("http://ns.extensis.com/extensis/1.0/", "XMP-extensis"),
    ("http://ns.fastpictureviewer.com/fpv/1.0/", "XMP-fpv"),
    ("http://ns.google.com/photos/1.0/audio/", "XMP-GAudio"),
    ("http://ns.google.com/photos/1.0/camera/", "XMP-GCamera"),
    ("http://ns.google.com/photos/1.0/container/", "XMP-GContainer"),
    ("http://ns.google.com/photos/1.0/creations/", "XMP-GCreations"),
    ("http://ns.google.com/photos/1.0/depthmap/", "XMP-GDepth"),
    ("http://xmp.gettyimages.com/gift/1.0/", "XMP-getty"),
    ("http://ns.google.com/photos/1.0/focus/", "XMP-GFocus"),
    ("http://ns.google.com/photos/1.0/image/", "XMP-GImage"),
    ("http://ns.google.com/photos/1.0/panorama/", "XMP-GPano"),
    ("http://ns.adobe.com/hdr-metadata/1.0/", "XMP-hdr"),
    ("http://ns.apple.com/HDRGainMap/1.0/", "XMP-HDRGainMap"),
    ("http://ns.adobe.com/hdr-gain-map/1.0/", "XMP-hdrgm"),
    ("http://ns.idimager.com/ics/1.0/", "XMP-ics"),
    ("http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/", "XMP-iptcCore"),
    ("http://iptc.org/std/Iptc4xmpExt/2008-02-29/", "XMP-iptcExt"),
    ("http://ns.leiainc.com/photos/1.0/image/", "XMP-LImage"),
    ("http://ns.adobe.com/lightroom/1.0/", "XMP-lr"),
    ("http://ns.iview-multimedia.com/mediapro/1.0/", "XMP-mediapro"),
    ("http://ns.microsoft.com/photo/1.0", "XMP-microsoft"),
    ("http://ns.microsoft.com/photo/1.2/", "XMP-MP"),
    ("http://ns.microsoft.com/photo/1.1", "XMP-MP1"),
    (
        "http://www.metadataworkinggroup.com/schemas/collections/",
        "XMP-mwg-coll",
    ),
    ("http://www.metadataworkinggroup.com/schemas/keywords/", "XMP-mwg-kw"),
    ("http://www.metadataworkinggroup.com/schemas/regions/", "XMP-mwg-rs"),
    ("http://ns.adobe.com/photoshop/1.0/panorama-profile", "XMP-panorama"),
    ("http://ns.adobe.com/pdf/1.3/", "XMP-pdf"),
    ("http://ns.adobe.com/pdfx/1.3/", "XMP-pdfx"),
    ("http://ns.camerabits.com/photomechanic/1.0/", "XMP-photomech"),
    ("http://ns.adobe.com/photoshop/1.0/", "XMP-photoshop"),
    ("http://ns.useplus.org/ldf/xmp/1.0/", "XMP-plus"),
    ("http://prismstandard.org/namespaces/pmi/2.2/", "XMP-pmi"),
    ("http://prismstandard.org/namespaces/basic/2.0/", "XMP-prism"),
    ("http://prismstandard.org/namespaces/prl/2.1/", "XMP-prl"),
    ("http://prismstandard.org/namespaces/prm/3.0/", "XMP-prm"),
    ("http://prismstandard.org/namespaces/prismusagerights/2.1/", "XMP-pur"),
    ("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "XMP-rdf"),
    ("http://ns.adobe.com/swf/1.0/", "XMP-swf"),
    ("http://ns.adobe.com/tiff/1.0/", "XMP-tiff"),
    ("adobe:ns:meta/", "XMP-x"),
    ("http://ns.adobe.com/xap/1.0/", "XMP-xmp"),
    ("http://ns.adobe.com/xap/1.0/bj/", "XMP-xmpBJ"),
    ("http://ns.adobe.com/xmp/1.0/DynamicMedia/", "XMP-xmpDM"),
    ("http://leica-camera.com/digital-shift-assistant/1.0/", "XMP-xmpDSA"),
    ("http://ns.adobe.com/xap/1.0/mm/", "XMP-xmpMM"),
    ("http://ns.adobe.com/xmp/note/", "XMP-xmpNote"),
    ("http://ns.adobe.com/xap/1.0/PLUS/", "XMP-xmpPLUS"),
    ("http://ns.adobe.com/xap/1.0/rights/", "XMP-xmpRights"),
    ("http://ns.adobe.com/xap/1.0/t/pg/", "XMP-xmpTPg"),
];

/// The tags whose name is not just the property's name with a capital, and those that FastTagger
/// writes: group, property, name.
const NAMES: &[(&str, &str, &str)] = &[
    ("XMP-acdsee", "datetime", "DateTime"),
    ("XMP-acdsee", "dpp", "DPP"),
    ("XMP-acdsee", "rpp", "RPP"),
    ("XMP-acdsee-rs", "Regions", "RegionInfoACDSee"),
    ("XMP-apple-fi", "Timestamp", "TimeStamp"),
    ("XMP-cc", "legalcode", "LegalCode"),
    ("XMP-cell", "cellid", "CellTowerID"),
    ("XMP-cell", "cgi", "CellGlobalID"),
    ("XMP-cell", "lac", "LocationAreaCode"),
    ("XMP-cell", "mcc", "MobileCountryCode"),
    ("XMP-cell", "mnc", "MobileNetworkCode"),
    ("XMP-cell", "r", "CellR"),
    ("XMP-crd", "RangeMaskMapInfo", "RangeMask"),
    ("XMP-crd", "Temperature", "ColorTemperature"),
    ("XMP-crs", "RangeMaskMapInfo", "RangeMask"),
    ("XMP-crs", "Temperature", "ColorTemperature"),
    ("XMP-dc", "creator", "Creator"),
    ("XMP-dc", "subject", "Subject"),
    ("XMP-dex", "crc32", "CRC32"),
    ("XMP-dex", "ffid", "FFID"),
    ("XMP-dex", "licensetype", "LicenseType"),
    ("XMP-dex", "os", "OS"),
    ("XMP-dex", "shortdescription", "ShortDescription"),
    ("XMP-DICOM", "PatientDOB", "PatientBirthDate"),
    ("XMP-drone-dji", "GpsLatitude", "GPSLatitude"),
    ("XMP-drone-dji", "GpsLongitude", "GPSLongitude"),
    ("XMP-drone-dji", "GpsLongtitude", "GPSLongtitude"),
    ("XMP-dwc", "Event", "DCEvent"),
    ("XMP-dwc", "dctermsLocation", "DCTermsLocation"),
    ("XMP-exif", "ExposureBiasValue", "ExposureCompensation"),
    ("XMP-exif", "FocalLengthIn35mmFilm", "FocalLengthIn35mmFormat"),
    ("XMP-exif", "GPSTimeStamp", "GPSDateTime"),
    ("XMP-exif", "ISOSpeedRatings", "ISO"),
    ("XMP-exif", "OECF", "Opto-ElectricConvFactor"),
    ("XMP-exif", "PixelXDimension", "ExifImageWidth"),
    ("XMP-exif", "PixelYDimension", "ExifImageHeight"),
    ("XMP-exifEX", "BodySerialNumber", "SerialNumber"),
    ("XMP-exifEX", "CameraOwnerName", "OwnerName"),
    ("XMP-exifEX", "InteroperabilityIndex", "InteropIndex"),
    ("XMP-exifEX", "LensSpecification", "LensInfo"),
    ("XMP-exifEX", "Temperature", "AmbientTemperature"),
    ("XMP-GAudio", "Data", "AudioData"),
    ("XMP-GAudio", "Mime", "AudioMimeType"),
    ("XMP-GCamera", "HdrPlusMakernote", "HDRPlusMakerNote"),
    ("XMP-GCamera", "hdrp_makernote", "HDRPMakerNote"),
    ("XMP-GCamera", "shot_log_data", "ShotLogData"),
    ("XMP-GContainer", "Directory", "ContainerDirectory"),
    ("XMP-GDepth", "Data", "DepthImage"),
    ("XMP-getty", "OriginalFilename", "OriginalFileName"),
    ("XMP-GImage", "Data", "ImageData"),
    ("XMP-GImage", "Mime", "ImageMimeType"),
    ("XMP-hdr", "ccv_avg_luminance_nits", "CCVAvgLuminanceNits"),
    ("XMP-hdr", "ccv_max_luminance_nits", "CCVMaxLuminanceNits"),
    ("XMP-hdr", "ccv_min_luminance_nits", "CCVMinLuminanceNits"),
    ("XMP-hdr", "ccv_primaries_xy", "CCVPrimariesXY"),
    ("XMP-hdr", "ccv_white_xy", "CCVWhiteXY"),
    ("XMP-hdr", "scene_referred", "SceneReferred"),
    ("XMP-iptcExt", "AddlModelInfo", "AdditionalModelInformation"),
    ("XMP-iptcExt", "CVterm", "ControlledVocabularyTerm"),
    ("XMP-iptcExt", "DigImageGUID", "DigitalImageGUID"),
    ("XMP-iptcExt", "DigitalSourcefileType", "DigitalSourceFileType"),
    ("XMP-iptcExt", "EventExt", "ShownEvent"),
    ("XMP-iptcExt", "EventId", "EventID"),
    ("XMP-iptcExt", "IptcLastEdited", "IPTCLastEdited"),
    ("XMP-iptcExt", "RegistryId", "RegistryID"),
    ("XMP-iptcExt", "SnapshotLink", "Snapshot"),
    ("XMP-iptcExt", "VisualColour", "VisualColor"),
    ("XMP-iptcExt", "audioBitRate", "AudioBitrate"),
    ("XMP-iptcExt", "audioBitRateMode", "AudioBitrateMode"),
    ("XMP-iptcExt", "parentId", "ParentID"),
    ("XMP-iptcExt", "videoBitRate", "VideoBitrate"),
    ("XMP-iptcExt", "videoBitRateMode", "VideoBitrateMode"),
    ("XMP-lr", "hierarchicalSubject", "HierarchicalSubject"),
    ("XMP-microsoft", "CreatorAppId", "CreatorAppID"),
    ("XMP-microsoft", "Rating", "RatingPercent"),
    ("XMP-MP", "RegionInfo", "RegionInfoMP"),
    ("XMP-mwg-kw", "Keywords", "KeywordInfo"),
    ("XMP-mwg-rs", "Regions", "RegionInfo"),
    ("XMP-photoshop", "City", "City"),
    ("XMP-photoshop", "Country", "Country"),
    ("XMP-photoshop", "Headline", "Headline"),
    ("XMP-photoshop", "ICCProfile", "ICCProfileName"),
    ("XMP-plus", "Version", "PLUSVersion"),
    ("XMP-prism", "doi", "DOI"),
    ("XMP-prism", "isbn", "ISBN"),
    ("XMP-prism", "issn", "ISSN"),
    ("XMP-prism", "url", "URL"),
    ("XMP-swf", "bgalpha", "BackgroundAlpha"),
    ("XMP-swf", "forwardlock", "ForwardLock"),
    ("XMP-swf", "maxstorage", "MaxStorage"),
    ("XMP-tiff", "ImageLength", "ImageHeight"),
    ("XMP-x", "xaptk", "XMPToolkit"),
    ("XMP-x", "xmptk", "XMPToolkit"),
    ("XMP-xmp", "Rating", "Rating"),
    ("XMP-xmpDM", "comment", "DMComment"),
];

/// The properties that are texts with language alternatives.
const LANGUAGE_TEXTS: &[(&str, &[&str])] = &[
    ("XMP-acdsee", &["dpp", "rpp"]),
    ("XMP-crd", &["Description", "Group", "Name", "ShortName", "SortName"]),
    ("XMP-crs", &["Description", "Group", "Name", "ShortName", "SortName"]),
    ("XMP-dc", &["description", "rights", "title"]),
    ("XMP-dex", &["shortdescription"]),
    ("XMP-digiKam", &["CaptionsAuthorNames", "CaptionsDateTimeStamps"]),
    ("XMP-exif", &["UserComment"]),
    ("XMP-iptcCore", &["AltTextAccessibility", "ExtDescrAccessibility"]),
    ("XMP-iptcExt", &["Dopesheet", "Event", "Headline", "Transcript"]),
    (
        "XMP-plus",
        &[
            "Custom1",
            "Custom10",
            "Custom2",
            "Custom3",
            "Custom4",
            "Custom5",
            "Custom6",
            "Custom7",
            "Custom8",
            "Custom9",
            "MediaConstraints",
            "OtherConditions",
            "OtherConstraints",
            "OtherImageInfo",
            "OtherLicenseInfo",
            "OtherLicenseRequirements",
            "ProductOrServiceConstraints",
            "RegionConstraints",
            "TermsAndConditionsText",
        ],
    ),
    ("XMP-pur", &["copyright"]),
    ("XMP-tiff", &["Copyright", "ImageDescription"]),
    ("XMP-xmp", &["Description", "Title"]),
    ("XMP-xmpRights", &["UsageTerms"]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::Moves;
    use crate::model::FieldValue;
    use crate::native::MetadataSegment;
    use crate::plan::{FieldDefinition, PHYSICAL_TAGS, apply, default_fields, parse_entry};
    use crate::synth;
    use std::time::{Duration, Instant};

    const NAMES_USED: &str = "xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:lr='http://ns.adobe.com/lightroom/1.0/' \
         xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' xmlns:own='http://example.com/own/'";

    fn rdf(descriptions: &str) -> String {
        format!(
            "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n<x:xmpmeta xmlns:x='adobe:ns:meta/'>\
             <rdf:RDF xmlns:rdf='{RDF}'>{descriptions}</rdf:RDF></x:xmpmeta>\n  \n<?xpacket end='w'?>"
        )
    }

    fn with(properties: &str) -> String {
        rdf(&format!(
            "<rdf:Description rdf:about='' {NAMES_USED}>{properties}</rdf:Description>"
        ))
    }

    fn parse(text: &str) -> Packet {
        let packet = Packet::parse(text.as_bytes()).unwrap();
        covers(&packet, text.len());
        packet
    }

    /// The one property of a packet that has one.
    fn only(properties: &str) -> Property {
        let mut packet = parse(&with(properties));
        assert_eq!(packet.properties.len(), 1, "{:?}", packet.properties);
        packet.properties.remove(0)
    }

    /// The tags, each as `group:name` with its value.
    fn tags(text: &str) -> Vec<(String, MetadataValue)> {
        let snapshot = parse(text).snapshot("here");
        snapshot
            .occurrences
            .iter()
            .map(|o| (o.tag.to_string(), o.value.clone()))
            .collect()
    }

    fn scalar(tag: &str, value: &str) -> (String, MetadataValue) {
        (tag.to_string(), MetadataValue::Scalar(value.to_string()))
    }

    fn list(tag: &str, items: &[&str]) -> (String, MetadataValue) {
        let items = items.iter().map(|item| item.to_string()).collect();
        (tag.to_string(), MetadataValue::OrderedList(items))
    }

    /// The notes of values: tag, value, and what it is a note of.
    fn notes(text: &str) -> Vec<(String, String, String, Option<usize>)> {
        let read = parse(text).snapshot("here");
        let note = |o: TagOccurrence| {
            let of = o.note_of?;
            let MetadataValue::Scalar(value) = o.value else {
                unreachable!("a note that is no text: {:?}", o.value)
            };
            Some((o.tag.to_string(), value, of.tag.to_string(), of.item))
        };
        read.occurrences.into_iter().filter_map(note).collect()
    }

    fn structured(tag: &str, json: &str) -> (String, MetadataValue) {
        let json: Json = serde_json::from_str(json).unwrap();
        (tag.to_string(), MetadataValue::Structured(json.to_string()))
    }

    /// The pieces are the whole packet, in its order, without a gap.
    fn covers(packet: &Packet, length: usize) {
        let mut at = 0;
        for piece in &packet.pieces {
            assert_eq!(piece.range.start, at, "{:?}", packet.pieces);
            assert!(piece.range.end > at);
            at = piece.range.end;
        }
        assert_eq!(at, length);
        for (index, property) in packet.properties.iter().enumerate() {
            let is_it = |p: &&Piece| matches!(p.kind, PieceKind::Property(n) | PieceKind::Unknown(n) if n == index);
            let pieces: Vec<&Piece> = packet.pieces.iter().filter(is_it).collect();
            assert_eq!(pieces.len(), 1);
            assert_eq!(pieces[0].range, property.range);
        }
    }

    // -----------------------------------------------------------------------------------------
    // The forms of a property, each with its place

    #[test]
    fn a_property_is_an_attribute_or_an_element_with_its_exact_place() {
        let text = rdf(&format!(
            "<rdf:Description rdf:about=\"\" {NAMES_USED} photoshop:City = \"Os&amp;lo\" own:x=''>\
             <photoshop:Country>Nor&#x67;e</photoshop:Country ><own:empty/><own:hollow></own:hollow></rdf:Description>"
        ));
        let packet = parse(&text);
        assert!(packet.is_editable());
        let found: Vec<(&str, Option<&str>, &Value, Form)> = packet
            .properties
            .iter()
            .map(|p| {
                (
                    &text[p.range.clone()],
                    p.inside.clone().map(|at| &text[at]),
                    &p.value,
                    p.form,
                )
            })
            .collect();
        let value = |text: &str| Value::Text(text.to_string());
        assert_eq!(
            found,
            [
                (
                    "photoshop:City = \"Os&amp;lo\"",
                    Some("Os&amp;lo"),
                    &value("Os&lo"),
                    Form::Attribute
                ),
                ("own:x=''", Some(""), &value(""), Form::Attribute),
                (
                    "<photoshop:Country>Nor&#x67;e</photoshop:Country >",
                    Some("Nor&#x67;e"),
                    &value("Norge"),
                    Form::Element
                ),
                ("<own:empty/>", None, &value(""), Form::Element),
                ("<own:hollow></own:hollow>", Some(""), &value(""), Form::Element),
            ]
        );
        let name = &packet.properties[0].name;
        assert_eq!(
            (name.namespace.as_str(), name.local.as_str()),
            ("http://ns.adobe.com/photoshop/1.0/", "City")
        );
    }

    #[test]
    fn every_container_keeps_its_kind_its_items_and_its_places() {
        for (tag, kind) in [("Bag", ListKind::Bag), ("Seq", ListKind::Seq), ("Alt", ListKind::Alt)] {
            let items = "<rdf:li>one</rdf:li> <!-- c --><rdf:li/>\n<rdf:li>one</rdf:li>";
            let text = with(&format!("<dc:subject> <rdf:{tag}>{items}</rdf:{tag}>\n</dc:subject>"));
            let packet = parse(&text);
            let property = &packet.properties[0];
            assert_eq!(&text[property.inside.clone().unwrap()], items);
            let Value::List(found, values) = &property.value else {
                unreachable!("{property:?}")
            };
            assert_eq!(*found, kind);
            let places: Vec<&str> = values.iter().map(|item| &text[item.range.clone()]).collect();
            assert_eq!(places, ["<rdf:li>one</rdf:li>", "<rdf:li/>", "<rdf:li>one</rdf:li>"]);
            assert_eq!(tags(&text), [list("XMP-dc:Subject", &["one", "", "one"])]);
        }
        // One item is a list, a text is none, and no item is neither of the two.
        assert_eq!(
            tags(&with("<dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>")),
            [list("XMP-dc:Subject", &["a"])]
        );
        assert_eq!(
            tags(&with("<dc:subject>a</dc:subject>")),
            [scalar("XMP-dc:Subject", "a")]
        );
        for empty in ["<rdf:Bag/>", "<rdf:Bag></rdf:Bag>", "<rdf:Bag> <!-- c -->\n</rdf:Bag>"] {
            let text = with(&format!("<dc:subject>{empty}</dc:subject><dc:title>{empty}</dc:title>"));
            assert_eq!(tags(&text), [list("XMP-dc:Subject", &[]), list("XMP-dc:Title", &[])]);
        }
        // A property that is named as a container is a property.
        assert_eq!(
            tags(&with(
                "<own:Alt>v</own:Alt><own:Bag><rdf:Bag><rdf:li>z</rdf:li></rdf:Bag></own:Bag>"
            )),
            [scalar("XMP-own:Alt", "v"), list("XMP-own:Bag", &["z"])]
        );
    }

    #[test]
    fn language_alternatives_keep_each_language() {
        let text = with(
            "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>T</rdf:li><rdf:li xml:lang='EN-us'>E</rdf:li>\
             <rdf:li xml:lang='en-us'>E2</rdf:li><rdf:li xml:lang='zh-Hans-CN'>Z</rdf:li></rdf:Alt></dc:title>",
        );
        assert_eq!(
            tags(&text),
            [
                scalar("XMP-dc:Title", "T"),
                scalar("XMP-dc:Title-en-US", "E"),
                scalar("XMP-dc:Title-en-US", "E2"),
                scalar("XMP-dc:Title-zh-hans-cn", "Z"),
            ]
        );
        let packet = parse(&text);
        assert_eq!(packet.snapshot("here").occurrences[2].copy, 1);
        let Value::List(ListKind::Alt, items) = &packet.properties[0].value else {
            unreachable!()
        };
        let languages: Vec<Option<&str>> = items.iter().map(Property::language).collect();
        assert_eq!(
            languages,
            [Some("x-default"), Some("EN-us"), Some("en-us"), Some("zh-Hans-CN")],
            "as they are written"
        );
        assert_eq!(&text[items[1].inside.clone().unwrap()], "E");
        // A text of a property that has languages, and languages of one that has none.
        assert_eq!(
            tags(&with("<dc:title xml:lang='fr'>X</dc:title>")),
            [scalar("XMP-dc:Title-fr", "X")]
        );
        assert_eq!(
            tags(&with(
                "<dc:subject><rdf:Bag><rdf:li xml:lang='de'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>"
            )),
            [list("XMP-dc:Subject", &["a", "b"]), scalar("XMP-dc:SubjectLang", "de")]
        );
        // A property that the table does not have: by what is there.
        assert_eq!(
            tags(&with(
                "<own:t><rdf:Alt><rdf:li xml:lang='x-default'>d</rdf:li><rdf:li xml:lang='de'>e</rdf:li></rdf:Alt></own:t>"
            )),
            [scalar("XMP-own:TagT", "d"), scalar("XMP-own:TagT-de", "e")]
        );
        assert_eq!(
            tags(&with(
                "<own:text><rdf:Alt><rdf:li xml:lang='x-default'>d</rdf:li><rdf:li>e</rdf:li></rdf:Alt></own:text>"
            )),
            [
                list("XMP-own:Text", &["d", "e"]),
                scalar("XMP-own:TextLang", "x-default")
            ]
        );
    }

    #[test]
    fn a_language_or_a_type_is_a_note_of_its_value_and_a_property_with_that_name_is_none() {
        let note = |tag: &str, value: &str, of: &str, item: Option<usize>| {
            (tag.to_string(), value.to_string(), of.to_string(), item)
        };
        let of_item = |tag: &str, value: &str, n: usize| note(tag, value, "XMP-dc:Subject", Some(n));
        let of_all = |tag: &str, value: &str| note(tag, value, "XMP-dc:Subject", None);
        let (lang, datatype) = ("XMP-dc:SubjectLang", "XMP-dc:SubjectDatatype");
        for (properties, expected) in [
            (
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li xml:lang='de' rdf:datatype='urn:t'>b</rdf:li></rdf:Bag></dc:subject>",
                vec![of_item(lang, "de", 1), of_item(datatype, "urn:t", 1)],
            ),
            // In each form of a value with qualifiers, at each of its elements.
            (
                "<dc:subject><rdf:Bag><rdf:li xml:lang='de' rdf:parseType='Resource'><rdf:value xml:lang='fr'>a</rdf:value></rdf:li>\
                 <rdf:li rdf:value='b' rdf:datatype='urn:t'/><rdf:li rdf:resource='urn:c' xml:lang='nb'/></rdf:Bag></dc:subject>",
                vec![
                    of_item(lang, "de", 0),
                    of_item(lang, "fr", 0),
                    of_item(lang, "nb", 2),
                    of_item(datatype, "urn:t", 1),
                ],
            ),
            // Of a list as a whole, and of a text where a list belongs.
            (
                "<dc:subject xml:lang='de'><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                vec![of_all(lang, "de")],
            ),
            (
                "<dc:subject rdf:datatype='urn:t'>a</dc:subject>",
                vec![of_all(datatype, "urn:t")],
            ),
            (
                "<photoshop:City xml:lang='nb'>Oslo</photoshop:City>",
                vec![note("XMP-photoshop:CityLang", "nb", "XMP-photoshop:City", None)],
            ),
            // Each alternative of a text is a tag, and its language is no other one.
            (
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default' rdf:datatype='urn:a'>A</rdf:li>\
                 <rdf:li xml:lang='de' rdf:datatype='urn:b'>B</rdf:li></rdf:Alt></dc:title>",
                vec![
                    note("XMP-dc:TitleDatatype", "urn:a", "XMP-dc:Title", None),
                    note("XMP-dc:TitleDatatype", "urn:b", "XMP-dc:Title-de", None),
                ],
            ),
            // What is said of all alternatives stays as long as one that no edit takes out.
            (
                "<dc:title rdf:datatype='urn:t'><rdf:Alt><rdf:li xml:lang='x-default'>A</rdf:li>\
                 <rdf:li xml:lang='de'>B</rdf:li><rdf:li xml:lang='fr'>C</rdf:li></rdf:Alt></dc:title>",
                vec![note("XMP-dc:TitleDatatype", "urn:t", "XMP-dc:Title-de", None)],
            ),
            (
                "<dc:title rdf:datatype='urn:t'><rdf:Alt><rdf:li xml:lang='x-default'>A</rdf:li></rdf:Alt></dc:title>",
                vec![note("XMP-dc:TitleDatatype", "urn:t", "XMP-dc:Title", None)],
            ),
            (
                "<dc:title rdf:datatype='urn:t'>A</dc:title>",
                vec![note("XMP-dc:TitleDatatype", "urn:t", "XMP-dc:Title", None)],
            ),
            (
                "<dc:title xml:lang='fr' rdf:datatype='urn:t'>A</dc:title>",
                vec![note("XMP-dc:TitleDatatype", "urn:t", "XMP-dc:Title-fr", None)],
            ),
            // A property with the name, a qualifier of another namespace with the name, and the
            // language of a qualifier: none of them is a note.
            ("<dc:subjectLang>de</dc:subjectLang>", vec![]),
            (
                "<dc:subject><rdf:Bag><rdf:li rdf:value='a' own:lang='de'/></rdf:Bag></dc:subject>",
                vec![],
            ),
            (
                "<dc:subject><rdf:Bag><rdf:li rdf:parseType='Resource'><rdf:value>a</rdf:value><own:q xml:lang='de'>1</own:q></rdf:li></rdf:Bag></dc:subject>",
                vec![],
            ),
        ] {
            let mut found = notes(&with(properties));
            let mut expected = expected;
            found.sort();
            expected.sort();
            assert_eq!(found, expected, "{properties}");
        }
        // The three that are called SubjectLang, one behind the other.
        let text = with(
            "<dc:subjectLang>own</dc:subjectLang><dc:subject><rdf:Bag><rdf:li xml:lang='de'>a</rdf:li></rdf:Bag></dc:subject>\
             <dc:SubjectLang>capital</dc:SubjectLang>",
        );
        let read = parse(&text).snapshot("here");
        let named = read.occurrences.iter().filter(|o| o.tag.name == "SubjectLang");
        let found: Vec<(&MetadataValue, bool, u32)> = named.map(|o| (&o.value, o.note_of.is_some(), o.copy)).collect();
        let scalar = |text: &str| MetadataValue::Scalar(text.to_string());
        assert_eq!(
            found,
            [
                (&scalar("own"), false, 0),
                (&scalar("de"), true, 1),
                (&scalar("capital"), false, 2)
            ]
        );
    }

    #[test]
    fn all_forms_of_a_structure_are_the_same_structure() {
        let forms = [
            "<own:s rdf:parseType='Resource'><own:a>1</own:a><own:b>2</own:b></own:s>",
            "<own:s><rdf:Description><own:a>1</own:a><own:b>2</own:b></rdf:Description></own:s>",
            "<own:s><rdf:Description own:a='1'><own:b>2</own:b></rdf:Description></own:s>",
            "<own:s> <rdf:Description rdf:about='' own:a='1' own:b='2'/> </own:s>",
            "<own:s own:a='1' own:b='2'/>",
            "<own:s own:a='1' own:b='2'></own:s>",
        ];
        for form in forms {
            assert_eq!(
                tags(&with(form)),
                [structured("XMP-own:TagS", r#"{"A":"1","B":"2"}"#)],
                "{form}"
            );
        }
        let Value::Structure(fields) = only(forms[2]).value else {
            unreachable!()
        };
        let shape: Vec<(&str, Form)> = fields.iter().map(|f| (f.name.local.as_str(), f.form)).collect();
        assert_eq!(shape, [("a", Form::Attribute), ("b", Form::Element)]);
        for empty in [
            "<own:s rdf:parseType='Resource'/>",
            "<own:s rdf:parseType='Resource'> </own:s>",
            "<own:s><rdf:Description/></own:s>",
        ] {
            assert_eq!(tags(&with(empty)), [structured("XMP-own:TagS", "{}")], "{empty}");
        }
        // Lists of structures, lists of lists, languages and two parts of one name.
        assert_eq!(
            tags(&with(
                "<own:list><rdf:Seq><rdf:li own:a='1'/><rdf:li rdf:parseType='Resource'><own:t><rdf:Alt>\
                 <rdf:li xml:lang='x-default'>d</rdf:li><rdf:li xml:lang='de'>e</rdf:li></rdf:Alt></own:t></rdf:li>\
                 <rdf:li><rdf:Bag><rdf:li>x</rdf:li></rdf:Bag></rdf:li></rdf:Seq></own:list>\
                 <own:twice own:a='1' dc:a='2' lr:a='3'/>"
            )),
            [
                structured("XMP-own:List", r#"[{"A":"1"},{"T":"d","T-de":"e"},["x"]]"#),
                structured("XMP-own:Twice", r#"{"A":"1","A (2)":"2","A (3)":"3"}"#),
            ]
        );
    }

    #[test]
    fn qualifiers_are_kept_with_their_value_in_every_form() {
        for form in [
            "<photoshop:City rdf:parseType='Resource'><rdf:value>Oslo</rdf:value><own:q>map</own:q></photoshop:City>",
            "<photoshop:City><rdf:Description><own:q>map</own:q><rdf:value>Oslo</rdf:value></rdf:Description></photoshop:City>",
            "<photoshop:City rdf:value='Oslo' own:q='map'/>",
        ] {
            let property = only(form);
            assert_eq!(property.value, Value::Text("Oslo".to_string()));
            let text = with(form);
            assert_eq!(
                &text[property.inside.clone().unwrap()],
                "Oslo",
                "the place of the value"
            );
            assert_eq!(property.qualifiers.len(), 1);
            assert_eq!(
                tags(&text),
                [
                    scalar("XMP-photoshop:City", "Oslo"),
                    scalar("XMP-photoshop:CityQ", "map")
                ]
            );
        }
        assert_eq!(
            tags(&with(
                "<dc:subject><rdf:Bag><rdf:li rdf:value='one' own:q='map'/><rdf:li>two</rdf:li></rdf:Bag></dc:subject>\
                 <own:n rdf:datatype='urn:int'>3</own:n><own:r rdf:resource='urn:a' own:q='b'/>"
            )),
            [
                list("XMP-dc:Subject", &["one", "two"]),
                scalar("XMP-dc:SubjectQ", "map"),
                scalar("XMP-own:TagN", "3"),
                scalar("XMP-own:NDatatype", "urn:int"),
                scalar("XMP-own:TagR", "urn:a"),
                scalar("XMP-own:RQ", "b"),
            ]
        );
        // Inside of structures they are parts of their own.
        assert_eq!(
            tags(&with(
                "<own:s rdf:parseType='Resource'><own:a rdf:value='1' own:q='2'/><own:l><rdf:Bag>\
                 <rdf:li rdf:value='3' own:q='4'/></rdf:Bag></own:l></own:s>"
            )),
            [structured(
                "XMP-own:TagS",
                r#"{"A":"1","AQ":"2","L":[{"(value)":"3","Q":"4"}]}"#
            )]
        );
        // Only a language and a type are notes of their value.
        assert_eq!(
            notes(&with(
                "<dc:subject><rdf:Bag><rdf:li rdf:value='one' own:q='map'/></rdf:Bag></dc:subject>"
            )),
            []
        );
        // A qualifier never takes the name of a tag that the table has.
        assert_eq!(
            tags(&with("<lr:hierarchical rdf:value='a' own:subject='b'/>")),
            [
                scalar("XMP-lr:Hierarchical", "a"),
                scalar("XMP-lr:Hierarchical:subject", "b")
            ]
        );
    }

    #[test]
    fn a_resource_is_a_value_with_its_place() {
        let property = only("<own:link rdf:resource='http://example.com/?a&amp;b'/>");
        assert_eq!(property.value, Value::Uri("http://example.com/?a&b".to_string()));
        let text = with("<own:link rdf:resource='http://example.com/?a&amp;b'/>");
        assert_eq!(&text[property.inside.unwrap()], "http://example.com/?a&amp;b");
        assert_eq!(
            tags(&with(
                "<dc:relation><rdf:Bag><rdf:li rdf:resource='urn:a'/></rdf:Bag></dc:relation>"
            )),
            [list("XMP-dc:Relation", &["urn:a"])]
        );
    }

    #[test]
    fn every_occurrence_of_a_property_is_kept_in_its_order() {
        let text = rdf(&format!(
            "<rdf:Description {NAMES_USED} photoshop:City='one'><photoshop:City>two</photoshop:City></rdf:Description>\
             <!-- c --><rdf:Description {NAMES_USED}><photoshop:City>three</photoshop:City>\
             <dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject></rdf:Description>\
             <rdf:Description {NAMES_USED}><dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject></rdf:Description>"
        ));
        assert_eq!(
            tags(&text),
            [
                scalar("XMP-photoshop:City", "one"),
                scalar("XMP-photoshop:City", "two"),
                scalar("XMP-photoshop:City", "three"),
                list("XMP-dc:Subject", &["a"]),
                list("XMP-dc:Subject", &["b", "c"]),
            ]
        );
        let copies: Vec<u32> = parse(&text)
            .snapshot("here")
            .occurrences
            .iter()
            .map(|o| o.copy)
            .collect();
        assert_eq!(copies, [0, 1, 2, 0, 1]);
    }

    #[test]
    fn values_are_exactly_what_xml_defines() {
        let cases = [
            (" \n Oslo\t ", " \n Oslo\t "),
            ("<![CDATA[<a> &amp; ]]>b&lt;<![CDATA[c\r\nd]]>", "<a> &amp; b<c\nd"),
            ("a<!-- no --> b", "a b"),
            ("&#9731;&#x2603;&quot;&apos;&gt;&amp;lt;", "☃☃\"'>&lt;"),
            ("one\r\ntwo\rthree\n\rfour", "one\ntwo\nthree\n\nfour"),
            // A carriage return that is written as a reference stays; one next to a reference is
            // a line end like any other.
            ("a&#13;\nb&#xD;&#xA;c&amp;\r\nd", "a\r\nb\r\nc&\nd"),
            ("\r&#10;b&amp;\r", "\n\nb&\n"),
            ("\u{a0}a\u{85}b\u{2028}", "\u{a0}a\u{85}b\u{2028}"),
            ("", ""),
        ];
        for (raw, value) in cases {
            let property = only(&format!("<photoshop:City>{raw}</photoshop:City>"));
            assert_eq!(property.value, Value::Text(value.to_string()), "{raw:?}");
            let text = with(&format!("<photoshop:City>{raw}</photoshop:City>"));
            assert_eq!(&text[property.inside.unwrap()], raw);
        }
        // Why the texts are read here: both carriage returns are line ends, and the parser keeps
        // them.
        for (raw, parsed, exact) in [("\r&#10;b", "\r\nb", "\n\nb"), ("&amp;\r", "&\r", "&\n")] {
            let xml = format!("<a>{raw}</a>");
            let document = Document::parse(&xml).unwrap();
            assert_eq!(document.root_element().text(), Some(parsed));
            assert_eq!(text_of(raw).as_deref(), Some(exact));
        }
        let cases = [
            (" a\tb\r\nc\rd\n ", " a b c d  "),
            ("&#9;&#xA;&#13;&lt;&quot;", "\t\n\r<\""),
            ("a > b", "a > b"),
        ];
        for (raw, value) in cases {
            let text = rdf(&format!("<rdf:Description {NAMES_USED} photoshop:City=\"{raw}\"/>"));
            assert_eq!(tags(&text), [scalar("XMP-photoshop:City", value)], "{raw:?}");
        }
    }

    // -----------------------------------------------------------------------------------------
    // Names and namespaces

    #[test]
    fn a_property_is_known_by_its_namespace_and_never_by_its_prefix() {
        let dc = "http://purl.org/dc/elements/1.1/";
        // Another prefix, a prefix for two namespaces, no prefix.
        let text = rdf(&format!(
            "<rdf:Description xmlns:a='{dc}'><a:title>T</a:title><a:City xmlns:a='http://ns.adobe.com/photoshop/1.0/'>C</a:City></rdf:Description>\
             <rdf:Description xmlns:a='http://ns.adobe.com/photoshop/1.0/'><a:Country>D</a:Country></rdf:Description>\
             <rdf:Description xmlns='{dc}'><format xmlns='{dc}'>F</format></rdf:Description>"
        ));
        assert_eq!(
            tags(&text),
            [
                scalar("XMP-dc:Title", "T"),
                scalar("XMP-photoshop:City", "C"),
                scalar("XMP-photoshop:Country", "D"),
                scalar("XMP-dc:Format", "F"),
            ]
        );
        // A known prefix for another namespace is not the known namespace, in any capitals.
        for prefix in ["dc", "DC"] {
            let text = rdf(&format!(
                "<rdf:Description xmlns:{prefix}='urn:other'><{prefix}:title>T</{prefix}:title></rdf:Description>"
            ));
            assert_eq!(tags(&text), [scalar("XMP-urn:other:Title", "T")]);
        }
        // An unknown prefix for two namespaces: the second one is named by its URI. Two prefixes
        // for one namespace are one group.
        let text = rdf(
            "<rdf:Description xmlns:a='urn:1' xmlns:b='urn:1'><b:thing>x</b:thing></rdf:Description>\
             <rdf:Description xmlns:a='urn:2'><a:thing>y</a:thing></rdf:Description>",
        );
        assert_eq!(
            tags(&text),
            [scalar("XMP-a:Thing", "x"), scalar("XMP-urn:2:Thing", "y")]
        );
    }

    #[test]
    fn rdf_may_have_another_prefix_and_the_packet_another_envelope() {
        let inner = |prefix: &str| {
            let p = prefix;
            format!(
                "<{p}:RDF xmlns:{p}='{RDF}'><{p}:Description {p}:about='' {NAMES_USED}>\
                 <dc:subject><{p}:Bag><{p}:li>a</{p}:li></{p}:Bag></dc:subject></{p}:Description></{p}:RDF>"
            )
        };
        let subject = list("XMP-dc:Subject", &["a"]);
        assert_eq!(tags(&inner("r")), std::slice::from_ref(&subject));
        let declared = format!(
            "\u{feff}<?xml version='1.0' encoding=\"utf-8\"?>\n{}\n\0\0",
            inner("rdf")
        );
        assert_eq!(tags(&declared), std::slice::from_ref(&subject));
        for (envelope, note) in [("xmpmeta", "xmptk"), ("xapmeta", "xaptk")] {
            let text = format!(
                "<y:{envelope} xmlns:y='adobe:ns:meta/' y:{note}='A toolkit'>{}</y:{envelope}>",
                inner("rdf")
            );
            assert_eq!(tags(&text), [scalar("XMP-x:XMPToolkit", "A toolkit"), subject.clone()]);
            assert!(parse(&text).is_editable());
        }
    }

    #[test]
    fn what_a_description_is_about_is_shown_where_it_says_something() {
        for about in ["rdf:about=''", "about=\"\"", ""] {
            let text = rdf(&format!("<rdf:Description {about} {NAMES_USED} dc:format='f'/>"));
            assert_eq!(tags(&text), [scalar("XMP-dc:Format", "f")]);
        }
        for about in ["rdf:about='urn:a'", "about='urn:a'"] {
            let text = rdf(&format!("<rdf:Description {about} {NAMES_USED} dc:format='f'/>"));
            assert_eq!(
                tags(&text),
                [scalar("XMP-rdf:About", "urn:a"), scalar("XMP-dc:Format", "f")]
            );
        }
    }

    #[test]
    fn the_tables_agree_with_what_fasttagger_writes_and_with_themselves() {
        for tag in PHYSICAL_TAGS.iter().filter(|tag| tag.family0 == "XMP") {
            assert!(NAMESPACES.iter().any(|(_, group)| *group == tag.group), "{}", tag.id());
            assert!(is_in_table(tag.group, tag.name), "{}", tag.id());
            let texts = LANGUAGE_TEXTS.iter().filter(|(group, _)| *group == tag.group);
            let mut names = texts.flat_map(|(_, locals)| locals.iter()).map(|l| capitalised(l));
            assert_eq!(names.any(|name| name == tag.name), tag.lang_alt, "{}", tag.id());
        }
        let groups: BTreeSet<&str> = NAMESPACES.iter().map(|(_, group)| *group).collect();
        let namespaces: BTreeSet<&str> = NAMESPACES.iter().map(|(uri, _)| *uri).collect();
        assert_eq!((groups.len(), namespaces.len()), (NAMESPACES.len(), NAMESPACES.len()));
        for (group, local, _) in NAMES {
            assert!(groups.contains(group), "{group}:{local}");
        }
        for (group, _) in LANGUAGE_TEXTS {
            assert!(groups.contains(group), "{group}");
        }
    }

    #[test]
    fn a_name_in_other_capitals_is_another_property() {
        assert_eq!(
            tags(&with(
                "<dc:Title>a</dc:Title><photoshop:city>b</photoshop:city><dc:SUBJECT>c</dc:SUBJECT>"
            )),
            [
                scalar("XMP-dc:dc:Title", "a"),
                scalar("XMP-photoshop:photoshop:city", "b"),
                scalar("XMP-dc:dc:SUBJECT", "c"),
            ]
        );
        assert_eq!(
            tags(&with(
                "<own:x>1</own:x><own:_x>2</own:_x><own:some-Name>3</own:some-Name>"
            )),
            [
                scalar("XMP-own:TagX", "1"),
                scalar("XMP-own:Tag_x", "2"),
                scalar("XMP-own:Some-Name", "3"),
            ]
        );
    }

    // -----------------------------------------------------------------------------------------
    // What the reader does not know, and what it refuses

    #[test]
    fn a_form_that_is_not_known_is_unsupported_and_never_dropped() {
        for form in [
            "<own:p own:q='a'>text</own:p>",
            "<own:p own:q='a'> </own:p>",
            "<own:p rdf:parseType='Literal'>a<b>c</b></own:p>",
            "<own:p rdf:parseType='Collection'><rdf:Description own:a='1'/></own:p>",
            "<own:p><own:Typed><own:a>1</own:a></own:Typed></own:p>",
            "<own:p>text<own:a>1</own:a></own:p>",
            "<own:p><own:a>1</own:a><own:b>2</own:b></own:p>",
            "<own:p><rdf:Bag><rdf:li>1</rdf:li></rdf:Bag><rdf:Bag/></own:p>",
            "<own:p><rdf:Bag><rdf:_1>1</rdf:_1></rdf:Bag></own:p>",
            "<own:p><rdf:Bag>text<rdf:li>1</rdf:li></rdf:Bag></own:p>",
            "<own:p><rdf:Bag own:a='1'/></own:p>",
            "<own:p own:a='1'><rdf:Bag/></own:p>",
            "<own:p><rdf:Description rdf:about='urn:a' own:a='1'/></own:p>",
            "<own:p rdf:parseType='Resource' own:a='1'/>",
            "<own:p rdf:parseType='Resource'>text</own:p>",
            "<own:p rdf:parseType='Resource'><rdf:value>1</rdf:value><rdf:value>2</rdf:value></own:p>",
            "<own:p rdf:parseType='Resource'><rdf:other>1</rdf:other></own:p>",
            "<own:p rdf:parseType='Resource'><a>1</a></own:p>",
            "<own:p rdf:resource='urn:a' rdf:value='b'/>",
            "<own:p rdf:resource='urn:a'>text</own:p>",
            "<own:p rdf:ID='a'>text</own:p>",
            "<own:p rdf:nodeID='a'/>",
            "<own:p plain='a'>text</own:p>",
            "<own:p xml:space='preserve'>text</own:p>",
            "<rdf:type rdf:resource='urn:a'/>",
        ] {
            let property = only(form);
            assert!(
                matches!(property.value, Value::Unsupported(_)),
                "{form}: {:?}",
                property.value
            );
            assert_eq!(property.inside, None);
            let text = with(form);
            let packet = parse(&text);
            // It is a property, so the rest of the packet is known.
            assert!(packet.is_editable(), "{form}");
            assert_eq!(&text[packet.properties[0].range.clone()], form);
            let [(_, MetadataValue::Unsupported(what))] = &tags(&text)[..] else {
                unreachable!("{form}")
            };
            assert!(what.ends_with(&format!(", {} bytes", form.len())), "{what}");
        }
        // Inside of another value it makes that value one that is not a plain list.
        let inside = with("<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li own:q='b'>c</rdf:li></rdf:Bag></dc:subject>");
        assert!(matches!(&tags(&inside)[..], [(tag, MetadataValue::Structured(json))]
                if tag == "XMP-dc:Subject" && json.contains("(not decoded)")));
    }

    #[test]
    fn what_is_outside_of_every_property_is_listed_and_makes_the_packet_read_only() {
        let plain = with("<dc:format>f</dc:format>");
        assert!(parse(&plain).is_editable());
        let description = "<rdf:Description rdf:about=''";
        for (at, added) in [
            ("<dc:format>", "stray"),
            ("<dc:format>", "<![CDATA[ ]]>"),
            ("<dc:format>", "&#32;"),
            ("<dc:format>", "<?note a?>"),
            ("<dc:format>", "<plain>x</plain>"),
            ("</rdf:RDF>", "stray"),
            ("</rdf:RDF>", "<own:Thing xmlns:own='urn:o'/>"),
            ("</x:xmpmeta>", "<x:other/>"),
            (
                "</x:xmpmeta>",
                "<rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'/>",
            ),
            ("<x:xmpmeta", "<?adobe-xap-filters esc=\"CR\"?>"),
            // What starts as the wrapper does, and holds something else.
            ("<x:xmpmeta", "<?xpacket<own:a>b</own:a>?>"),
            ("<x:xmpmeta", "<?xpacket\tend='w'?>"),
            (description, ""),
        ] {
            let text = match added {
                "" => plain.replace(description, "<rdf:Description rdf:about='' plain='a'"),
                added => plain.replacen(at, &format!("{added}{at}"), 1),
            };
            let packet = parse(&text);
            assert!(!packet.is_editable(), "{added}");
            assert_eq!(packet.properties.len(), 2, "{added}");
            let unsupported = |o: &TagOccurrence| matches!(o.value, MetadataValue::Unsupported(_));
            assert!(packet.snapshot("here").occurrences.iter().any(unsupported), "{added}");
        }
        for attribute in ["rdf:ID='a'", "rdf:nodeID='a'", "xml:lang='de'", "rdf:value='a'"] {
            let text = plain.replace(description, &format!("{description} {attribute}"));
            assert!(!parse(&text).is_editable(), "{attribute}");
        }
        // Comments and white space between the parts are known.
        let commented = plain
            .replace("<dc:format>", "<!-- a -->\n\t<dc:format>")
            .replace("</x:xmpmeta>", "<!-- b --> </x:xmpmeta>");
        assert!(parse(&commented).is_editable());
    }

    #[test]
    fn a_packet_that_cannot_be_read_is_refused_with_its_reason() {
        let plain = with("<dc:format>f</dc:format>");
        let wide = |order: fn(u16) -> [u8; 2], mark: &str| -> Vec<u8> {
            format!("{mark}{plain}").encode_utf16().flat_map(order).collect()
        };
        let mut latin = plain.clone().into_bytes();
        let at = plain.find(">f<").unwrap() + 1;
        latin[at] = 0xe5;
        let end = plain.find("</rdf:RDF>").unwrap();
        let cases: Vec<(Vec<u8>, Unreadable)> = vec![
            (plain.as_bytes()[..end].to_vec(), Unreadable::NotWellFormed),
            (
                plain.replace("</dc:format>", "").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace(">f<", ">&other;<").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (plain.replace(">f<", ">\u{1}<").into_bytes(), Unreadable::NotWellFormed),
            (plain.replace(">f<", ">&#0;<").into_bytes(), Unreadable::NotWellFormed),
            (
                plain.replace("dc:format", "nowhere:format").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("<dc:format>", "<dc:format a='1' a='2'>").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain
                    .replace("<dc:format>", "<dc:format xmlns='a' xmlns='b'>")
                    .into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("<dc:format>", "<dc:format xmlns:q=''>").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("rdf:about=''", "rdf:about='' :about=''").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("<dc:format>", "<dc:format dc:='a'>").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("dc:format", "dc:for:mat").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (
                plain.replace("<x:xmpmeta", "x<x:xmpmeta").into_bytes(),
                Unreadable::NotWellFormed,
            ),
            (plain.replace(">f<", ">\0<").into_bytes(), Unreadable::NotWellFormed),
            (format!("{plain}{plain}").into_bytes(), Unreadable::NotWellFormed),
            (Vec::new(), Unreadable::NotWellFormed),
            (b"not xml".to_vec(), Unreadable::NotWellFormed),
            (
                plain.replace("<x:xmpmeta", "<!DOCTYPE x><x:xmpmeta").into_bytes(),
                Unreadable::DocumentType,
            ),
            (
                plain
                    .replace("<x:xmpmeta", "<!DOCTYPE x [<!ENTITY e 'f'>]><x:xmpmeta")
                    .into_bytes(),
                Unreadable::DocumentType,
            ),
            (wide(u16::to_be_bytes, "\u{feff}"), Unreadable::Encoding),
            (wide(u16::to_le_bytes, "\u{feff}"), Unreadable::Encoding),
            (wide(u16::to_be_bytes, ""), Unreadable::Encoding),
            (wide(u16::to_le_bytes, ""), Unreadable::Encoding),
            (latin, Unreadable::Encoding),
            (
                format!("<?xml version='1.0' encoding='ISO-8859-1'?>{plain}").into_bytes(),
                Unreadable::Encoding,
            ),
            (
                plain.replace("id='W5M", "encoding='UTF-16' id='W5M").into_bytes(),
                Unreadable::Encoding,
            ),
            (b"<html/>".to_vec(), Unreadable::NotXmp),
            (b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>".to_vec(), Unreadable::NotXmp),
            (vec![b' '; MAX_BYTES + 1], Unreadable::TooLarge),
        ];
        for (packet, reason) in cases {
            let start = String::from_utf8_lossy(&packet[..packet.len().min(400)]).into_owned();
            assert_eq!(Packet::parse(&packet).err(), Some(reason), "{start}");
            let refusal = Refusal::from(reason);
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(refusal.message.starts_with("This photo is read-only: its XMP "));
        }
    }

    #[test]
    fn the_bounds_hold_and_the_worst_case_within_them_is_short() {
        let nested = |levels: usize| {
            let (open, close) = ("<own:s rdf:parseType='Resource'>", "</own:s>");
            with(&format!("{}{}", open.repeat(levels), close.repeat(levels)))
        };
        // The envelope, RDF and the description are three levels.
        assert!(Packet::parse(nested(MAX_NESTING - 3).as_bytes()).is_ok());
        assert_eq!(
            Packet::parse(nested(MAX_NESTING - 2).as_bytes()).err(),
            Some(Unreadable::NestedTooDeep)
        );
        assert_eq!(
            Packet::parse(nested(200_000).as_bytes()).err(),
            Some(Unreadable::NestedTooDeep)
        );
        let attributes = |count: usize| -> String { (0..count).map(|n| format!(" own:a{n}='{n}'")).collect() };
        let one = |count: usize| with(&format!("<own:s{}/>", attributes(count)));
        assert!(Packet::parse(one(MAX_ATTRIBUTES).as_bytes()).is_ok());
        assert_eq!(
            Packet::parse(one(MAX_ATTRIBUTES + 1).as_bytes()).err(),
            Some(Unreadable::TooManyParts)
        );
        let many = |count: usize| with(&"<own:e/>".repeat(count));
        // What the packet has without them: its tags that are no end tags, its instructions, and its
        // attributes and declarations (each has the one equals sign).
        let empty = with("");
        let own = empty.matches('<').count() - empty.matches("</").count() + {
            let instructions = empty.split("<?").skip(1).filter_map(|rest| rest.split("?>").next());
            empty.matches('=').count() - instructions.map(|i| i.matches('=').count()).sum::<usize>()
        };
        for (what, part) in [
            ("elements", "<own:e/>"),
            ("comments", "<!---->"),
            ("instructions", "<?a?>"),
            ("sections", "<![CDATA[]]>"),
        ] {
            let held = |count: usize| Packet::parse(with(&part.repeat(count)).as_bytes()).err();
            assert_eq!(held(MAX_PARTS - own), None, "{what}");
            assert_eq!(held(MAX_PARTS - own + 1), Some(Unreadable::TooManyParts), "{what}");
        }
        let declared = |count: usize| {
            let all: String = (0..count).map(|n| format!(" xmlns:p{n}='urn:{n}'")).collect();
            Packet::parse(with(&format!("<own:e{all}/>")).as_bytes()).err()
        };
        let own = empty.matches("xmlns:").count();
        assert_eq!(declared(MAX_NAMESPACES - own), None);
        assert_eq!(declared(MAX_NAMESPACES - own + 1), Some(Unreadable::TooManyParts));
        let named = |name: &str, text: &Form, bytes: usize| {
            let long = "n".repeat(bytes - name.len());
            Packet::parse(with(&text(&long)).as_bytes()).err()
        };
        type Form = fn(&str) -> String;
        let forms: [(&str, Form); 4] = [
            ("own:", |long| format!("<own:{long}/>")),
            ("own:", |long| format!("<own:e own:{long}='a'/>")),
            ("urn:", |long| format!("<own:e xmlns:p='urn:{long}'/>")),
            ("xmlns:", |long| format!("<own:e xmlns:{long}='urn:p'/>")),
        ];
        for (n, (name, text)) in forms.iter().enumerate() {
            assert_eq!(named(name, text, MAX_NAME), None, "{n}");
            assert_eq!(named(name, text, MAX_NAME + 1), Some(Unreadable::TooManyParts), "{n}");
        }
        let of_size = |size: usize| {
            let text = with("<own:e>x</own:e>");
            let more = " ".repeat(size - text.len());
            Packet::parse(format!("{text}{more}").as_bytes()).err()
        };
        assert_eq!(of_size(MAX_BYTES), None);
        assert_eq!(of_size(MAX_BYTES + 1), Some(Unreadable::TooLarge));
        // Within the bounds: as many as they allow of what costs the most.
        let long = "n".repeat(MAX_NAME - 10);
        let long_attributes: String = (0..MAX_ATTRIBUTES - 1).map(|n| format!(" l:a{n}=''")).collect();
        let qualified = format!("<own:{long} rdf:parseType='Resource'><rdf:value/>");
        let qualifiers = format!("<own:{}/>", &long[..60]).repeat(MAX_PARTS / 2);
        let parts = MAX_PARTS - MAX_NAMESPACES - 100;
        let full = format!("<own:s{}/>", attributes(MAX_ATTRIBUTES));
        let namespaces: String = (0..MAX_NAMESPACES - 10)
            .map(|n| format!(" xmlns:p{n}='urn:{n}'"))
            .collect();
        let with_namespaces = |inner: &str| {
            rdf(&format!(
                "<rdf:Description {NAMES_USED}{namespaces}>{inner}</rdf:Description>"
            ))
        };
        let item = "<rdf:li xml:lang='de'>a</rdf:li>";
        for (what, text) in [
            ("elements", many(parts)),
            (
                "attributes",
                with_namespaces(&full.repeat(parts / (MAX_ATTRIBUTES + 1))),
            ),
            (
                "one structure of equal parts",
                with(&format!(
                    "<own:s rdf:parseType='Resource'>{}</own:s>",
                    "<own:e/>".repeat(parts)
                )),
            ),
            (
                "languages",
                with(&format!(
                    "<dc:title><rdf:Alt>{}</rdf:Alt></dc:title>",
                    item.repeat(parts / 2)
                )),
            ),
            (
                "references",
                with(&format!("<own:e>{}</own:e>", "&lt;".repeat(MAX_BYTES / 5))),
            ),
            (
                "sections",
                with(&format!(
                    "<own:e>{}</own:e>",
                    format!("<![CDATA[{}]]>", "\r".repeat(150)).repeat(parts)
                )),
            ),
            ("comments and texts in front of them", with(&"x<!---->".repeat(parts))),
            ("instructions", with(&"x<?a?>".repeat(parts))),
            (
                "elements with one of many long prefixes",
                rdf(&format!(
                    "<rdf:Description xmlns:own='http://example.com/own/'{}>{}</rdf:Description>",
                    (0..MAX_NAMESPACES - 10)
                        .map(|n| format!(" xmlns:{n:p>400}='urn:{n}'"))
                        .collect::<String>(),
                    format!("<{:p>400}:e/>", MAX_NAMESPACES - 11).repeat(MAX_BYTES / 406 - 600)
                )),
            ),
            (
                "attributes of one long namespace",
                rdf(&format!(
                    "<rdf:Description xmlns:l='urn:{long}'>{}</rdf:Description>",
                    format!("<l:s{long_attributes}/>").repeat(parts / (MAX_ATTRIBUTES + 1))
                )),
            ),
            (
                "qualifiers of one long name",
                with(&format!("{qualified}{qualifiers}</own:{long}>")),
            ),
        ] {
            let start = Instant::now();
            let packet = Packet::parse(text.as_bytes()).unwrap();
            let snapshot = packet.snapshot("here");
            let taken = start.elapsed();
            println!(
                "{what}: {} bytes, {} tags, {taken:?}",
                text.len(),
                snapshot.occurrences.len()
            );
            assert!(taken < Duration::from_secs(60), "{what}: {taken:?}");
        }
    }

    // -----------------------------------------------------------------------------------------
    // Every byte of the packet

    /// Deterministic: every run on every machine makes the same cases.
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit.max(1) as u64) as usize
        }

        fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.below(from.len())]
        }
    }

    fn spaces(random: &mut Random) -> &'static str {
        random.pick(&["", " ", "\n", "\r\n\t", "<!-- c -->", " <!-- <a> -->\n"])
    }

    fn text(random: &mut Random) -> String {
        let parts = [
            "a",
            " ",
            "ø",
            "&amp;",
            "&#10;",
            "<![CDATA[<x>]]>",
            "<!-- c -->",
            ">",
            "\n",
            "☃",
        ];
        (0..random.below(4)).map(|_| random.pick(&parts)).collect()
    }

    /// The forms of the content of a property, with and without an element of its own.
    fn property(random: &mut Random, name: &str, depth: usize) -> String {
        let s = |random: &mut Random| spaces(random);
        match random.below(if depth > 3 { 3 } else { 8 }) {
            0 => format!("<{name}>{}</{name}>", text(random)),
            1 => format!("<{name} xml:lang='de'>{}</{name}>", text(random)),
            2 => format!("<{name} rdf:resource='urn:a'/>"),
            3 | 4 => {
                let kind = random.pick(&["Bag", "Seq", "Alt"]);
                let items: String = (0..random.below(4))
                    .map(|_| format!("{}{}", s(random), property(random, "rdf:li", depth + 1)))
                    .collect();
                let (a, b) = (s(random), s(random));
                format!("<{name}>{a}<rdf:{kind}>{items}</rdf:{kind}>{b}</{name}>")
            }
            5 => format!("<{name}\n own:a='1'  own:b = \"&lt;>\" />"),
            6 => {
                let fields = fields(random, depth);
                format!("<{name} rdf:parseType='Resource'>{fields}</{name}>")
            }
            _ => {
                let fields = fields(random, depth);
                format!("<{name}><rdf:Description own:q='1'>{fields}</rdf:Description></{name}>")
            }
        }
    }

    fn fields(random: &mut Random, depth: usize) -> String {
        let names = ["own:a", "own:b", "dc:title", "rdf:value"];
        (0..random.below(3))
            .map(|_| {
                let name = random.pick(&names);
                format!("{}{}", spaces(random), property(random, name, depth + 1))
            })
            .collect()
    }

    fn generated(random: &mut Random) -> String {
        let names = [
            "dc:subject",
            "dc:title",
            "photoshop:City",
            "own:thing",
            "lr:hierarchicalSubject",
        ];
        let mut descriptions = String::new();
        for _ in 0..random.below(3) + 1 {
            let mut properties = String::new();
            for _ in 0..random.below(4) {
                let name = random.pick(&names);
                properties += spaces(random);
                properties += &property(random, name, 0);
            }
            let attribute = random.pick(&["", " photoshop:Country='x'", " rdf:about='urn:a'", " own:x=\"'\""]);
            descriptions += spaces(random);
            let start = format!("<rdf:Description {NAMES_USED}{attribute}");
            descriptions += &match properties.is_empty() && random.below(2) == 0 {
                true => format!("{start}{}/>", random.pick(&["", " ", "\n"])),
                false => format!("{start}>{properties}</rdf:Description>"),
            };
        }
        rdf(&descriptions)
    }

    /// What the kinds of the pieces say, checked on their text.
    fn pieces_are_what_they_say(packet: &Packet, text: &str) {
        for piece in &packet.pieces {
            let part = &text[piece.range.clone()];
            match piece.kind {
                PieceKind::WhiteSpace => assert!(part.chars().all(|c| " \t\r\n".contains(c)), "{part:?}"),
                PieceKind::Comment => assert!(part.starts_with("<!--") && part.ends_with("-->"), "{part:?}"),
                PieceKind::Wrapper => assert!(
                    part.starts_with("<?x") || part == "\u{feff}" || part.bytes().all(|b| b == 0),
                    "{part:?}"
                ),
                // Parts of tags: without the quoted values there is nothing but these names.
                PieceKind::Scaffolding => {
                    let mut rest = part.to_string();
                    for quote in ['\'', '"'] {
                        let parts: Vec<&str> = rest.split(quote).step_by(2).collect();
                        rest = parts.join(" ");
                    }
                    for word in rest.split(|c: char| c.is_whitespace() || "<>/=".contains(c)) {
                        let known = ["", "x:xmpmeta", "rdf:RDF", "rdf:Description", "rdf:about", "about"];
                        assert!(
                            known.contains(&word) || word.starts_with("xmlns"),
                            "{word:?} of {part:?}"
                        );
                    }
                }
                PieceKind::Property(_) | PieceKind::Unknown(_) => {}
            }
        }
    }

    #[test]
    fn every_byte_of_a_packet_belongs_to_a_known_piece_or_the_packet_is_not_editable() {
        let mut random = Random(0x5eed_0ff7);
        let mut kinds = std::collections::HashSet::new();
        for _ in 0..600 {
            let text = generated(&mut random);
            let packet = parse(&text);
            assert!(packet.is_editable(), "{text}");
            pieces_are_what_they_say(&packet, &text);
            // Against the parser's own view of the texts (it has no line ends to change here).
            if !text.contains('\r') {
                let document = Document::parse(&text).unwrap();
                for property in &packet.properties {
                    let is_it = |n: &Node<'_, '_>| n.is_element() && n.range() == property.range;
                    let Some(node) = document.descendants().find(is_it) else {
                        assert_eq!(property.form, Form::Attribute);
                        continue;
                    };
                    if let (Value::Text(value), false) = (&property.value, node.children().any(|n| n.is_element())) {
                        let texts: String = node
                            .children()
                            .filter_map(|n| n.text().filter(|_| n.is_text()))
                            .collect();
                        assert_eq!(*value, texts);
                    }
                }
            }
            let values = packet.properties.iter().map(|p| &p.value);
            kinds.extend(values.map(std::mem::discriminant));
        }
        assert_eq!(kinds.len(), 5, "every kind of value was met");
    }

    #[test]
    fn a_character_put_anywhere_into_a_packet_is_noticed() {
        // Every namespace that is declared is used, so a change of a declaration shows in a name.
        let text = "\u{feff}<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?>\n<x:xmpmeta xmlns:x='adobe:ns:meta/' x:xmptk='t'>\n\
             <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n <rdf:Description rdf:about=''\n \
             xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:own='urn:own' own:x='1'>\n  <!-- a -->\n\
             <dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>\n </rdf:Description>\n</rdf:RDF>\n</x:xmpmeta>\n \n<?xpacket end='w'?>";
        let before = parse(text);
        assert!(before.is_editable());
        // The names with their namespaces too: the snapshot shows an unknown one by its prefix.
        let contents = |packet: &Packet| -> (Snapshot, Vec<Name>) {
            let names = packet.properties.iter().map(|p| p.name.clone());
            (packet.snapshot("here"), names.collect())
        };
        let contents_before = contents(&before);
        let (mut refused, mut unknown, mut inside) = (0, 0, 0);
        let places: Vec<usize> = (0..=text.len()).filter(|n| text.is_char_boundary(*n)).collect();
        for added in [
            "Q",
            "&#32;",
            "<q/>",
            "<?q?>",
            "\u{a0}",
            "<![CDATA[]]>",
            "<!DOCTYPE q>",
            "]]>",
            "\"",
            "\0",
        ] {
            for at in &places {
                let changed = format!("{}{added}{}", &text[..*at], &text[*at..]);
                let Ok(packet) = Packet::parse(changed.as_bytes()) else {
                    refused += 1;
                    continue;
                };
                covers(&packet, changed.len());
                if !packet.is_editable() {
                    unknown += 1;
                    continue;
                }
                let here = |p: &&Piece| p.range.start < at + added.len() && p.range.end > *at;
                let known =
                    |p: &Piece| matches!(p.kind, PieceKind::Property(_) | PieceKind::Comment | PieceKind::Wrapper);
                let noticed = packet.pieces.iter().filter(here).all(known) || contents(&packet) != contents_before;
                assert!(noticed, "{added:?} at {at}: {changed}");
                inside += 1;
            }
        }
        assert!(
            refused > 1000 && unknown > 50 && inside > 100,
            "{refused} {unknown} {inside}"
        );
    }

    #[test]
    fn damaged_packets_are_read_or_refused_and_never_panic() {
        let mut random = Random(0x0dd_ba11);
        let marks = [
            "<",
            ">",
            "/",
            "'",
            "\"",
            "&",
            ";",
            "]]>",
            "<!--",
            "-->",
            "<![CDATA[",
            "<?",
            "?>",
            "xmlns:",
            "=",
            "\0",
            "é",
            "rdf:",
        ];
        let (mut read, mut refused) = (0, 0);
        for round in 0..6_000 {
            let mut bytes = generated(&mut random).into_bytes();
            for _ in 0..random.below(3) + 1 {
                let at = random.below(bytes.len());
                match round % 4 {
                    0 => bytes[at] = random.below(256) as u8,
                    1 => bytes.truncate(at.max(1)),
                    2 => {
                        let end = (at + random.below(40)).min(bytes.len());
                        bytes.drain(at..end);
                        bytes.push(b' ');
                    }
                    _ => {
                        let mark = random.pick(&marks);
                        bytes.splice(at..at, mark.bytes());
                    }
                }
            }
            match Packet::parse(&bytes) {
                Ok(packet) => {
                    covers(&packet, bytes.len());
                    packet.snapshot("here");
                    read += 1;
                }
                Err(_) => refused += 1,
            }
        }
        assert!(read > 300 && refused > 300, "{read} {refused}");
    }

    #[test]
    fn the_packets_of_the_tests_are_read_as_they_were_made() {
        let text = synth::xmp_packet(&["a & b", "ø"]);
        assert_eq!(tags(&text), [list("XMP-dc:Subject", &["a & b", "ø"])]);
        assert!(parse(&text).is_editable());
    }

    // -----------------------------------------------------------------------------------------
    // The editor

    type Planned<'a> = &'a [(&'a str, &'a [&'a str])];

    fn footprint(planned: Planned<'_>) -> Footprint {
        let effect = |(name, values): &(&str, &[&str])| {
            let tag = PHYSICAL_TAGS.iter().find(|t| t.family0 == "XMP" && t.name == *name);
            let tag = tag.unwrap();
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            Effect {
                tag: tag.id(),
                container: tag.container,
                kind: tag.kind,
                value: Some(values).filter(|v| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            }
        };
        Footprint {
            version: crate::plan::FOOTPRINT_VERSION,
            effects: planned.iter().map(effect).collect(),
            notes: Vec::new(),
            renew_digest: false,
            declare_utf8: false,
            empties_application_record: false,
            outdates_digest: false,
            containers: vec![Container::Xmp],
            side_effects: Vec::new(),
            risks: Vec::new(),
        }
    }

    fn try_edit(text: &str, planned: Planned<'_>) -> Result<Edited, Refusal> {
        let edited = edit(Some(text.as_bytes()), &footprint(planned));
        if let Ok(edited) = &edited {
            passes_the_comparison(Some(text.as_bytes()), edited, planned);
        }
        edited
    }

    /// Every edit of these tests is also held against the comparisons that the transaction makes:
    /// inside the packet and of what is read, which share no code with the editor (SPEC.md §9.3).
    fn passes_the_comparison(source: Option<&[u8]>, edited: &Edited, planned: Planned<'_>) {
        let mut footprint = footprint(planned);
        let after = match edited {
            Edited::Unchanged => source,
            Edited::Content(new) => Some(new.as_slice()),
            Edited::Removed => None,
        };
        let effects: Vec<&Effect> = footprint.effects.iter().collect();
        let mut found = crate::jpeg::compare_xmp(source, after, &effects);
        let read = |packet: Option<&[u8]>| {
            let read = packet.map(|packet| Packet::parse(packet).unwrap().snapshot("here"));
            read.unwrap_or_default()
        };
        let (before, now) = (read(source), read(after));
        footprint.notes = crate::plan::notes_after(&footprint.effects, &before);
        let moves = Moves::default();
        found.extend(crate::plan::verify_snapshot(&before, &now, &footprint, None, moves));
        let text = |packet: Option<&[u8]>| packet.map(String::from_utf8_lossy).unwrap_or_default().into_owned();
        assert_eq!(
            found,
            Vec::<String>::new(),
            "{planned:?}\n{}\n{}",
            text(source),
            text(after)
        );
    }

    /// The packet after an edit; an empty text for one that was removed.
    fn after(text: &str, planned: Planned<'_>) -> String {
        match try_edit(text, planned) {
            Ok(Edited::Unchanged) => text.to_string(),
            Ok(Edited::Content(new)) => {
                let new = String::from_utf8(new).unwrap();
                assert_ne!(new, text, "a change that is none");
                parse(&new);
                new
            }
            Ok(Edited::Removed) => String::new(),
            Err(refusal) => unreachable!("{}: {text}", refusal.message),
        }
    }

    /// A character of the edited packet is changed, added or taken out: the comparison finds it,
    /// unless it is white space that says nothing (around what the edit added).
    fn a_tampered_packet_is_found(random: &mut Random, source: &str, edited: &str, planned: Planned<'_>) {
        let places: Vec<(usize, char)> = edited.char_indices().collect();
        let (at, c) = places[random.below(places.len())];
        let other = random.pick(&[
            "x",
            " ",
            "<",
            ">",
            "'",
            "\n",
            "&amp;",
            "<!-- t -->",
            "<![CDATA[]]>",
            "<?t?>",
            "<own:t/>",
            "<rdf:li>t</rdf:li>",
            " own:q='1'",
            " xml:lang='x'",
            " rdf:resource='x'",
            " xmlns:dc='urn:x'",
            "/",
            ":",
        ]);
        let tampered = match random.below(3) {
            0 => format!("{}{other}{}", &edited[..at], &edited[at..]),
            1 => format!("{}{other}{}", &edited[..at], &edited[at + c.len_utf8()..]),
            _ => format!("{}{}", &edited[..at], &edited[at + c.len_utf8()..]),
        };
        let footprint = footprint(planned);
        let effects: Vec<&Effect> = footprint.effects.iter().collect();
        let found = crate::jpeg::compare_xmp(Some(source.as_bytes()), Some(tampered.as_bytes()), &effects);
        let bare = |text: &str| text.split_whitespace().collect::<String>();
        assert!(
            !found.is_empty() || bare(&tampered) == bare(edited),
            "{planned:?}\n{source}\n{edited}\n{tampered}"
        );
    }

    fn refusal(properties: &str, planned: Planned<'_>) -> String {
        let refusal = try_edit(&with(properties), planned).unwrap_err();
        assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
        refusal.message
    }

    /// An edit of the properties of one description, as they are before and after.
    fn changes(before: &str, planned: Planned<'_>, expected: &str) {
        assert_eq!(after(&with(before), planned), with(expected), "{before} {planned:?}");
    }

    /// The packet without the properties of these names. A description that is an empty-element tag
    /// as the two tags that an edit makes of it.
    fn outside(text: &str, names: &[Name]) -> String {
        let packet = parse(text);
        let is_edited = |piece: &&Piece| match piece.kind {
            PieceKind::Property(n) => names.contains(&packet.properties[n].name),
            _ => false,
        };
        let kept = packet.pieces.iter().filter(|piece| !is_edited(piece));
        let written = |piece: &Piece| {
            let part = &text[piece.range.clone()];
            match part.strip_suffix("/>") {
                Some(start) if piece.kind == PieceKind::Scaffolding => format!("{start}></rdf:Description>"),
                _ => part.to_string(),
            }
        };
        kept.map(written).collect()
    }

    fn name_of_tag(name: &str) -> Name {
        address(&footprint(&[(name, &[])]).effects[0]).unwrap().1
    }

    /// The value of a tag as a footprint says it.
    fn held_by(text: &str, name: &str) -> Option<Vec<String>> {
        let packet = parse(text);
        let footprint = footprint(&[(name, &[])]);
        let (tag, property) = address(&footprint.effects[0]).unwrap();
        packet.held(tag, &packet.all(&property))
    }

    fn xmp_tags() -> impl Iterator<Item = &'static PhysicalTag> {
        PHYSICAL_TAGS.iter().filter(|tag| tag.family0 == "XMP")
    }

    #[test]
    fn every_writable_tag_is_a_property_with_the_container_of_the_specification() {
        for tag in xmp_tags() {
            let name = name_of_tag(tag.name);
            let text = after(&with(""), &[(tag.name, &["one"])]);
            let packet = parse(&text);
            let [property] = &packet.properties[..] else {
                unreachable!("{text}")
            };
            assert_eq!(property.name, name);
            let kind = match &property.value {
                Value::List(kind, _) => Some(*kind),
                _ => None,
            };
            let expected = match tag.name {
                "Subject" | "HierarchicalSubject" => Some(ListKind::Bag),
                "Creator" => Some(ListKind::Seq),
                "Title" | "Description" | "Rights" => Some(ListKind::Alt),
                _ => None,
            };
            assert_eq!(kind, expected, "{}", tag.id());
            assert_eq!(property.has_languages(), tag.lang_alt);
            let occurrences = packet.snapshot("here").occurrences;
            assert_eq!(occurrences.len(), 1);
            assert_eq!(occurrences[0].tag, tag.id());
        }
    }

    #[test]
    fn a_text_changes_where_it_stands_in_every_form() {
        let city: Planned<'_> = &[("City", &["B & \"'<"])];
        for (before, expected) in [
            (
                "<photoshop:City>Oslo</photoshop:City ><own:a>1</own:a>",
                "<photoshop:City>B &amp; \"'&lt;</photoshop:City ><own:a>1</own:a>",
            ),
            (
                "<photoshop:City><![CDATA[O]]>s<!-- c -->lo</photoshop:City>",
                "<photoshop:City>B &amp; \"'&lt;</photoshop:City>",
            ),
            (
                "<photoshop:City />",
                "<photoshop:City >B &amp; \"'&lt;</photoshop:City>",
            ),
            (
                "<photoshop:City></photoshop:City>",
                "<photoshop:City>B &amp; \"'&lt;</photoshop:City>",
            ),
            (
                "<photoshop:City xml:lang='nb'>Oslo</photoshop:City>",
                "<photoshop:City xml:lang='nb'>B &amp; \"'&lt;</photoshop:City>",
            ),
            // The qualifiers stay.
            (
                "<photoshop:City rdf:parseType='Resource'><own:q>1</own:q> <rdf:value>Oslo</rdf:value></photoshop:City>",
                "<photoshop:City rdf:parseType='Resource'><own:q>1</own:q> <rdf:value>B &amp; \"'&lt;</rdf:value></photoshop:City>",
            ),
            (
                "<photoshop:City rdf:value='Oslo' own:q='1'/>",
                "<photoshop:City rdf:value='B &amp; \"&apos;&lt;' own:q='1'/>",
            ),
            (
                "<photoshop:City rdf:value=\"Oslo\" own:q='1'/>",
                "<photoshop:City rdf:value=\"B &amp; &quot;'&lt;\" own:q='1'/>",
            ),
            // A link becomes a text.
            (
                "<photoshop:City rdf:resource='urn:a'/>",
                "<photoshop:City >B &amp; \"'&lt;</photoshop:City>",
            ),
            (
                "<photoshop:City rdf:resource='urn:a'></photoshop:City>",
                "<photoshop:City >B &amp; \"'&lt;</photoshop:City>",
            ),
            // A container keeps its kind.
            (
                "<photoshop:City><rdf:Bag> <rdf:li xml:lang='nb'>Oslo</rdf:li></rdf:Bag></photoshop:City>",
                "<photoshop:City><rdf:Bag> <rdf:li xml:lang='nb'>B &amp; \"'&lt;</rdf:li></rdf:Bag></photoshop:City>",
            ),
            (
                "<photoshop:City><rdf:Seq/></photoshop:City>",
                "<photoshop:City><rdf:Seq><rdf:li>B &amp; \"'&lt;</rdf:li></rdf:Seq></photoshop:City>",
            ),
        ] {
            changes(before, city, expected);
            // The same again changes nothing; and it can be removed as a whole.
            changes(expected, city, expected);
            let (a, b) = (with(&format!("{before}<own:z/>")), with("<own:z/>"));
            if before.contains("own:q") {
                let refused = try_edit(&a, &[("City", &[])]).unwrap_err();
                assert!(refused.message.contains("qualifiers"), "{}", refused.message);
                continue;
            }
            let removed = after(&a, &[("City", &[])]);
            assert_eq!(removed, b.replace("<own:z/>", &before_rest(before)));
        }
        for (quote, text) in [('\'', "B &amp; \"&apos;&lt;"), ('"', "B &amp; &quot;'&lt;")] {
            let of = |value: &str| {
                rdf(&format!(
                    "<rdf:Description {NAMES_USED} own:a='1' photoshop:City = {quote}{value}{quote} own:b='2'/>"
                ))
            };
            assert_eq!(after(&of("Oslo"), city), of(text));
            assert_eq!(held_by(&of(text), "City"), Some(vec!["B & \"'<".to_string()]));
            let removed = rdf(&format!("<rdf:Description {NAMES_USED} own:a='1'  own:b='2'/>"));
            assert_eq!(after(&of("Oslo"), &[("City", &[])]), removed);
        }
    }

    /// What is left of a test's properties when the first is removed.
    fn before_rest(before: &str) -> String {
        let rest = before.find("<own:a>").map_or("", |at| &before[at..]);
        format!("{rest}<own:z/>")
    }

    #[test]
    fn the_items_of_a_list_stay_where_their_values_stay() {
        let subject = |items: &str| format!("<dc:subject>\n <rdf:Seq>{items}\n </rdf:Seq>\n</dc:subject>");
        let three =
            "\n  <rdf:li>a</rdf:li>\n  <rdf:li xml:lang='de'>b&#x62;</rdf:li>\n  <rdf:li><![CDATA[c]]></rdf:li>";
        for (values, items) in [
            // More, at each place.
            (
                &["a", "bb", "c", "d", "e"][..],
                format!("{three}\n  <rdf:li>d</rdf:li>\n  <rdf:li>e</rdf:li>"),
            ),
            (&["x", "a", "bb", "c"], format!("\n  <rdf:li>x</rdf:li>{three}")),
            (
                &["a", "x", "bb", "c"],
                three.replacen("\n  <rdf:li xml", "\n  <rdf:li>x</rdf:li>\n  <rdf:li xml", 1),
            ),
            // Fewer.
            (
                &["a", "c"],
                three.replace("\n  <rdf:li xml:lang='de'>b&#x62;</rdf:li>", ""),
            ),
            (&["bb", "c"], three.replace("\n  <rdf:li>a</rdf:li>", "")),
            (&["a"], "\n  <rdf:li>a</rdf:li>".to_string()),
            // Others: an item takes the new value, but for one whose qualifier is about the old.
            (
                &["x", "bb", "y"],
                three.replace(">a<", ">x<").replace("<![CDATA[c]]>", "y"),
            ),
            (
                &["a", "x", "c"],
                three.replace("<rdf:li xml:lang='de'>b&#x62;</rdf:li>", "<rdf:li>x</rdf:li>"),
            ),
            (
                &["c", "a"],
                "\n  <rdf:li><![CDATA[c]]></rdf:li>\n  <rdf:li>a</rdf:li>".to_string(),
            ),
        ] {
            changes(&subject(three), &[("Subject", values)], &subject(&items));
        }
        // Comments stay, also where an item next to one goes.
        changes(
            &subject("<!-- 1 --><rdf:li>a</rdf:li><!-- 2 --> <rdf:li>b</rdf:li>"),
            &[("Subject", &["b", "c"])],
            &subject("<!-- 1 --><!-- 2 --> <rdf:li>b</rdf:li><rdf:li>c</rdf:li>"),
        );
        // A value that is there twice.
        changes(
            &subject("<rdf:li>a</rdf:li><rdf:li>a</rdf:li>"),
            &[("Subject", &["a"])],
            &subject("<rdf:li>a</rdf:li>"),
        );
        // Lists without items, and a list that is a text.
        for (before, expected) in [
            ("<dc:subject><rdf:Alt></rdf:Alt></dc:subject>", "Alt"),
            ("<dc:subject><!-- c --><rdf:Alt/></dc:subject>", "Alt"),
            ("<dc:subject>a</dc:subject>", "Bag"),
            ("<dc:subject/>", "Bag"),
            ("<dc:subject rdf:resource='urn:a'/>", "Bag"),
        ] {
            let text = after(&with(before), &[("Subject", &["a", "b"])]);
            assert_eq!(tags(&text), [list("XMP-dc:Subject", &["a", "b"])], "{text}");
            assert!(text.contains(&format!("<rdf:{expected}><rdf:li>a</rdf:li>")), "{text}");
            assert!(after(&with(before), &[("Subject", &[])]).is_empty());
        }
        let text = rdf(&format!("<rdf:Description {NAMES_USED} dc:subject='a' own:a='1'/>"));
        let text = after(&text, &[("Subject", &["a", "b"])]);
        assert_eq!(
            tags(&text),
            [scalar("XMP-own:TagA", "1"), list("XMP-dc:Subject", &["a", "b"])]
        );
        // RDF without a prefix.
        let text = format!(
            "<RDF xmlns='{RDF}'><Description about='urn:a' xmlns:dc='http://purl.org/dc/elements/1.1/'>\
             <dc:subject><Bag><li>a</li></Bag></dc:subject></Description></RDF>"
        );
        let expected = text.replace("<li>a</li>", "<li>a</li><li>b</li>");
        assert_eq!(after(&text, &[("Subject", &["a", "b"])]), expected);
        let added = after(&text, &[("Creator", &["c"]), ("Title", &["t"])]);
        assert!(
            added.contains("<dc:creator><Seq><li>c</li></Seq></dc:creator><dc:title><Alt><li xml:lang=\"x-default\">"),
            "{added}"
        );
    }

    #[test]
    fn the_default_language_changes_and_the_others_stay() {
        let title = |content: &str| format!("<dc:title><rdf:Alt>{content}</rdf:Alt></dc:title>");
        let default = |text: &str| format!("<rdf:li xml:lang='x-default'>{text}</rdf:li>");
        let new = "<rdf:li xml:lang=\"x-default\">N</rdf:li>";
        let german = " <rdf:li xml:lang='de'>D</rdf:li>";
        for (before, set, removed) in [
            // The default language alone, among others, and not there.
            (title(&default("A")), title(&default("N")), String::new()),
            (
                title(&format!("{german}{}", default("A"))),
                title(&format!("{german}{}", default("N"))),
                title(german),
            ),
            (title(german), title(&format!(" {new}{german}")), title(german)),
            // An alternative without a language is the default.
            (
                title(&format!("<rdf:li>A</rdf:li>{german}")),
                title(&format!("<rdf:li>N</rdf:li>{german}")),
                title(german),
            ),
            (
                title(""),
                title("<rdf:li xml:lang=\"x-default\">N</rdf:li>"),
                String::new(),
            ),
            ("<dc:title><rdf:Alt/></dc:title>".to_string(), title(new), String::new()),
            // One text.
            (
                "<dc:title>A</dc:title>".to_string(),
                "<dc:title>N</dc:title>".to_string(),
                String::new(),
            ),
            (
                "<dc:title xml:lang='x-default'>A</dc:title>".to_string(),
                "<dc:title xml:lang='x-default'>N</dc:title>".to_string(),
                String::new(),
            ),
            (
                "<dc:title xml:lang='fr'>F&#x46;</dc:title>".to_string(),
                format!("<dc:title ><rdf:Alt>{new}<rdf:li xml:lang='fr'>F&#x46;</rdf:li></rdf:Alt></dc:title>"),
                "<dc:title xml:lang='fr'>F&#x46;</dc:title>".to_string(),
            ),
            // Another container than the specification's stays.
            (
                "<dc:title><rdf:Bag><rdf:li>A</rdf:li></rdf:Bag></dc:title>".to_string(),
                "<dc:title><rdf:Bag><rdf:li>N</rdf:li></rdf:Bag></dc:title>".to_string(),
                String::new(),
            ),
        ] {
            let other = "<own:a>1</own:a>";
            changes(
                &format!("{before}{other}"),
                &[("Title", &["N"])],
                &format!("{set}{other}"),
            );
            changes(
                &format!("{before}{other}"),
                &[("Title", &[])],
                &format!("{removed}{other}"),
            );
            changes(&set, &[("Title", &["N"])], &set);
        }
    }

    #[test]
    fn a_value_that_gets_another_place_takes_its_language_and_its_type_along() {
        let subject = |items: &str| format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>");
        let (a, b) = (
            "\n <rdf:li xml:lang='de'>a</rdf:li>",
            "\n <rdf:li rdf:datatype='urn:t'\n>b&#x21;</rdf:li>",
        );
        let plain = |value: &str| format!("\n <rdf:li>{value}</rdf:li>");
        let (x, y) = (plain("x"), plain("y"));
        for (before, values, expected) in [
            (format!("{a}{b}"), &["b!", "a"][..], format!("{b}{a}")),
            (format!("{a}{x}{b}"), &["b!", "x", "a"], format!("{b}{x}{a}")),
            // The one that stays in the order stays; the others are written anew, or moved.
            (format!("{x}{y}{a}"), &["a", "x", "y"], format!("{a}{x}{y}")),
            (format!("{a}{x}{y}"), &["x", "y", "a"], format!("{x}{y}{a}")),
            // It does not take the place of another item, which would lose it all.
            (
                format!("{a}{x}{y}"),
                &["x", "new", "a"],
                format!("{x}\n <rdf:li>new</rdf:li>{a}"),
            ),
            (
                format!("{a}{x}{y}"),
                &["x", "a", "new"],
                format!("{x}{a}\n <rdf:li>new</rdf:li>"),
            ),
            (
                format!("{x}{a}{y}"),
                &["new", "y", "a"],
                format!("\n <rdf:li>new</rdf:li>{y}{a}"),
            ),
            // Of two items with the value, the one with the language comes back.
            (format!("{}{a}{x}", plain("a")), &["x", "a"], format!("{x}{a}")),
            (format!("{a}{}{x}", plain("a")), &["x", "a"], format!("{x}{a}")),
            // It goes with its item, also where its value is there once more.
            (
                format!("{}{a}{x}", plain("a")),
                &["a", "x"],
                format!("{}{x}", plain("a")),
            ),
            (format!("{a}{}{x}", plain("a")), &["a", "x"], format!("{a}{x}")),
            (format!("{a}{x}"), &["x"], x.clone()),
            (format!("{a}{x}"), &["new"], "\n <rdf:li>new</rdf:li>".to_string()),
        ] {
            changes(&subject(&before), &[("Subject", values)], &subject(&expected));
        }
        // Any other qualifier is data, and its item is not taken out of its place.
        let data = "<rdf:li rdf:value='d' own:q='1'/>";
        for values in [&["x", "d"][..], &["x"]] {
            let refused = try_edit(&with(&subject(&format!("{data}{x}"))), &[("Subject", values)]);
            assert!(refused.unwrap_err().message.contains("qualifiers"), "{values:?}");
        }
        // It stays where the others change their places around it.
        changes(
            &subject(&format!("{x}{data}{y}")),
            &[("Subject", &["d", "x"])],
            &subject(&format!("{data}{x}")),
        );
    }

    /// What is in front of each keyword of a packet, and behind the last.
    fn between_the_keywords(text: &str) -> Vec<Range<usize>> {
        let packet = parse(text);
        let found = packet.all(&name_of_tag("Subject"));
        let Some((Value::List(_, items), Some(inside))) = found.first().map(|p| (&p.value, &p.inside)) else {
            return Vec::new();
        };
        let starts = std::iter::once(inside.start).chain(items.iter().map(|item| item.range.end));
        let ends = items.iter().map(|item| item.range.start).chain([inside.end]);
        starts.zip(ends).map(|(start, end)| start..end).collect()
    }

    /// Takes out what is at a place, and puts it in at another one (or nowhere).
    fn moved_to(text: &str, from: Range<usize>, to: Option<usize>) -> String {
        let (part, without) = (
            &text[from.clone()],
            format!("{}{}", &text[..from.start], &text[from.end..]),
        );
        match to {
            None => without,
            Some(to) if to <= from.start => format!("{}{part}{}", &without[..to], &without[to..]),
            Some(to) => {
                let to = to - part.len();
                format!("{}{part}{}", &without[..to], &without[to..])
            }
        }
    }

    /// Lists of few values, so that many are there more than once, with languages and types, and with
    /// comments and white space between them.
    #[test]
    fn every_edit_of_a_list_with_languages_and_types_is_what_the_plan_says_of_them() {
        const VALUES: [&str; 4] = ["a", "b", "c", "d"];
        let item = |random: &mut Random, value: &str| match random.below(14) {
            0 => format!("<rdf:li xml:lang='de'>{value}</rdf:li>"),
            1 => format!("<rdf:li xml:lang=\"fr\" rdf:datatype='urn:t'>{value}</rdf:li>"),
            2 => format!("<rdf:li rdf:datatype='urn:t' rdf:value='{value}'/>"),
            3 => format!(
                "<rdf:li rdf:parseType='Resource' xml:lang='nb'><rdf:value xml:lang='nn'>{value}</rdf:value></rdf:li>"
            ),
            4 => format!("<rdf:li><![CDATA[{value}]]></rdf:li>"),
            5 => format!("<rdf:li rdf:value='{value}'/>"),
            6 => format!("<rdf:li rdf:resource='{value}'/>"),
            7 => format!("<rdf:li xmlns:q='urn:q'\n>{value}</rdf:li >"),
            8 => format!("<rdf:li><!--in-->{value}</rdf:li>"),
            _ => format!("<rdf:li>{value}</rdf:li>"),
        };
        let written = |text: &str| -> Vec<(String, String, bool)> {
            let packet = parse(text);
            let Some(property) = packet.all(&name_of_tag("Subject")).first().copied().cloned() else {
                return Vec::new();
            };
            let Value::List(_, items) = property.value else {
                unreachable!("no list: {text}")
            };
            let of = |item: &Property| {
                let (Value::Text(value) | Value::Uri(value)) = &item.value else {
                    unreachable!("no text: {text}")
                };
                let is_noted = !item.qualifiers.is_empty();
                (value.clone(), text[item.range.clone()].to_string(), is_noted)
            };
            items.iter().map(of).collect()
        };
        // The keywords, and a field that also writes them, with the list of another tag (a Remove
        // keeps the repeats of that one).
        let field = |tags: &[&str]| FieldDefinition {
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            flat_field: None,
            ..default_fields().remove(0)
        };
        let keywords = field(&["XMP:XMP-dc:Subject"]);
        let both = field(&["XMP:XMP-lr:HierarchicalSubject", "XMP:XMP-dc:Subject"]);
        let list = |random: &mut Random, least: usize| -> Vec<String> {
            let count = random.below(6) + least;
            (0..count).map(|_| random.pick(&VALUES).to_string()).collect()
        };
        let mut random = Random(0x5eed_0d72);
        let (mut edited, mut moved, mut gone, mut tampered) = (0, 0, 0, 0);
        let (mut repeated, mut kept, mut misplaced) = (0, 0, 0);
        for _ in 0..8_000 {
            let stored = list(&mut random, 1);
            let values: Vec<String> = match random.below(5) {
                // Any list, as a field with two tags may have it, and the same in another order.
                0 => list(&mut random, 0),
                1 => {
                    let mut values = stored.clone();
                    for last in (1..values.len()).rev() {
                        values.swap(last, random.below(last + 1));
                    }
                    values
                }
                // What the plan makes of one or two entries.
                n => {
                    let field = if n == 2 { &both } else { &keywords };
                    let of_another_tag = n == 2 && random.below(2) == 0;
                    let first = if of_another_tag {
                        list(&mut random, 1)
                    } else {
                        stored.clone()
                    };
                    let mut value = FieldValue::List(first);
                    for _ in 0..random.below(2) + 1 {
                        let sign = random.pick(&["", "+++", "---"]);
                        let entry = format!("{sign}{}", list(&mut random, 1).join("; "));
                        let action = parse_entry(&entry, TagKind::List).unwrap();
                        value = apply(&action, &value, field).unwrap();
                    }
                    match value {
                        FieldValue::List(values) => values,
                        _ => Vec::new(),
                    }
                }
            };
            let values: Vec<&str> = values.iter().map(String::as_str).collect();
            let gaps = [
                &["\n\t"][..],
                &["", " ", "\n"],
                &["<!--#-->", "<!--<a>#-->\n", " <!--#--> <!--b#-->", " ", ""],
            ][random.below(3)];
            let mut items = String::new();
            for (n, value) in stored.iter().enumerate() {
                items += &random.pick(gaps).replace('#', &n.to_string());
                items += &item(&mut random, value);
            }
            items += &random.pick(gaps).replace('#', "last");
            let of_all = random.pick(&["", "", " xml:lang='en'"]);
            // A property of its own with the name of the notes stays whatever happens.
            let own = random.pick(&["", "<dc:subjectLang>de</dc:subjectLang>"]);
            let text = with(&format!(
                "{own}<dc:subject{of_all}><rdf:Seq>{items}</rdf:Seq></dc:subject><own:z/>"
            ));
            let planned: Planned<'_> = &[("Subject", &values)];
            // Nothing of this is refused, and each result passes both comparisons.
            let new = after(&text, planned);
            let (before, now) = (written(&text), written(&new));
            let held: Vec<&str> = now.iter().map(|(value, _, _)| value.as_str()).collect();
            assert_eq!(held, values, "{text}");

            // Of the items with a value, the next one stays, as it is written. Each comment stays
            // between the same two of them, and the white space where nothing came or went.
            let (was, is) = (between_the_keywords(&text), between_the_keywords(&new));
            let mut stays: Vec<(usize, usize)> = Vec::new();
            for (j, value) in values.iter().enumerate() {
                let next = stays.last().map_or(0, |(i, _)| i + 1);
                let found = stored.iter().skip(next).position(|old| old == value);
                stays.extend(found.map(|n| (next + n, j)));
            }
            let is_repeated = stored.iter().collect::<BTreeSet<_>>().len() < stored.len();
            repeated += usize::from(is_repeated && text.contains("<!--") && new != text);
            if !values.is_empty() {
                let all = |text: &str, gaps: &[Range<usize>]| -> String {
                    gaps.iter().map(|gap| &text[gap.clone()]).collect()
                };
                let comments =
                    |text: &str, gaps: &[Range<usize>]| all(text, gaps).split_whitespace().collect::<String>();
                let (mut i, mut j) = (0, 0);
                for (next_i, next_j) in stays.iter().copied().chain([(stored.len(), values.len())]) {
                    let (old_gaps, new_gaps) = (&was[i..=next_i], &is[j..=next_j]);
                    assert_eq!(comments(&text, old_gaps), comments(&new, new_gaps), "{text}\n{new}");
                    assert_eq!(before.get(next_i), now.get(next_j), "{text}\n{new}");
                    if (next_i, next_j) == (i, j) {
                        assert_eq!(all(&text, old_gaps), all(&new, new_gaps), "{text}\n{new}");
                        kept += 1;
                    }
                    (i, j) = (next_i + 1, next_j + 1);
                }
            }
            // The controls: a comment that is lost, that comes, and that moves over an item that
            // stays, to either side.
            let footprint_of_it = footprint(planned);
            let effects: Vec<&Effect> = footprint_of_it.effects.iter().collect();
            let mut is_found = |other: &str, what: &str| {
                let found = crate::jpeg::compare_xmp(Some(text.as_bytes()), Some(other.as_bytes()), &effects);
                let says_it = |words: &String| words.contains("something between the items was changed");
                assert!(found.iter().any(says_it), "{what}: {found:?}\n{text}\n{new}\n{other}");
                misplaced += 1;
            };
            for (n, gap) in is.iter().enumerate().filter(|_| !values.is_empty() && new != text) {
                let within = &new[gap.clone()];
                let added = format!("{}<!--new-->{}", &new[..gap.start], &new[gap.start..]);
                is_found(&added, "a comment that is new");
                let (Some(first), Some(last)) = (within.find("<!--"), within.rfind("<!--")) else {
                    continue;
                };
                let comment = |at: usize| {
                    let length = within[at..].find("-->").unwrap() + 3;
                    gap.start + at..gap.start + at + length
                };
                is_found(&moved_to(&new, comment(first), None), "a comment that is lost");
                let stays_there = |j: usize| stays.iter().any(|(_, stay)| *stay == j);
                if n < values.len() && stays_there(n) {
                    let behind = is[n + 1].start;
                    is_found(&moved_to(&new, comment(last), Some(behind)), "over the item behind it");
                }
                if n > 0 && stays_there(n - 1) {
                    let before = is[n - 1].end;
                    is_found(&moved_to(&new, comment(first), Some(before)), "over the item before it");
                }
            }
            // A note that is there was there, at its value; and where as many of a value are planned
            // as there were, no note of that value is lost.
            for value in VALUES {
                let noted = |items: &[(String, String, bool)]| -> Vec<String> {
                    let of_it = items.iter().filter(|(v, _, is_noted)| v == value && *is_noted);
                    let mut all: Vec<String> = of_it.map(|(_, written, _)| written.clone()).collect();
                    all.sort();
                    all
                };
                let (was, is) = (noted(&before), noted(&now));
                let mut rest = was.clone();
                for one in &is {
                    let at = rest.iter().position(|w| w == one);
                    rest.remove(at.unwrap_or_else(|| unreachable!("a new note: {text} {new}")));
                }
                let count = |items: &[(String, String, bool)]| items.iter().filter(|(v, _, _)| v == value).count();
                assert!(rest.is_empty() || count(&now) < count(&before), "{text}\n{new}");
                gone += rest.len();
            }
            let places = |items: &[(String, String, bool)]| -> Vec<String> {
                let noted = items.iter().filter(|(_, _, is_noted)| *is_noted);
                noted.map(|(_, written, _)| written.clone()).collect()
            };
            let (was, is) = (places(&before), places(&now));
            let in_order = is.iter().try_fold(0, |at, one| {
                let found = was.get(at..)?.iter().position(|w| w == one)?;
                Some(at + found + 1)
            });
            moved += usize::from(in_order.is_none());
            edited += usize::from(new != text);

            // The controls: a note that its value loses, one that comes, one that changes, and one
            // that a property takes over.
            let mut footprint = footprint(planned);
            let source = parse(&text).snapshot("here");
            footprint.notes = crate::plan::notes_after(&footprint.effects, &source);
            let check = |other: &str| {
                let prepared = parse(other).snapshot("here");
                crate::plan::verify_snapshot(&source, &prepared, &footprint, None, Moves::default())
            };
            assert_eq!(check(&new), Vec::<String>::new(), "{text}\n{new}");
            for (from, to) in [
                ("<rdf:li xml:lang='de'>", "<rdf:li>"),
                ("<rdf:li xml:lang='de'>", "<rdf:li xml:lang='da'>"),
                ("<rdf:li>", "<rdf:li xml:lang='de'>"),
                ("<rdf:li>", "<rdf:li rdf:datatype='urn:t'>"),
                (" xml:lang='en'><rdf:Seq>", "><rdf:Seq>"),
                ("<dc:subject><rdf:Seq>", "<dc:subject xml:lang='en'><rdf:Seq>"),
                ("<rdf:li rdf:datatype='urn:t' ", "<rdf:li "),
                ("<rdf:value xml:lang='nn'>", "<rdf:value>"),
                ("<dc:subjectLang>de</dc:subjectLang>", ""),
                ("<own:z/>", "<own:z/><dc:subjectLang>de</dc:subjectLang>"),
                ("<own:z/>", "<own:z/><dc:SubjectDatatype>urn:t</dc:SubjectDatatype>"),
            ] {
                if let Some(at) = new.find(from) {
                    let other = format!("{}{to}{}", &new[..at], &new[at + from.len()..]);
                    let found = check(&other);
                    let is_about_it = |v: &String| {
                        ["SubjectLang changed outside", "SubjectDatatype changed outside"]
                            .iter()
                            .any(|words| v.contains(words))
                    };
                    assert!(found.iter().any(is_about_it), "{from} {to} {found:?}\n{text}\n{other}");
                    tampered += 1;
                }
            }
            // The note of a value that goes, taken over by a property.
            if own.is_empty() && new.contains("<rdf:li xml:lang='de'>") {
                let other = new.replacen("<rdf:li xml:lang='de'>", "<rdf:li>", 1);
                let other = other.replace("<own:z/>", "<own:z/><dc:subjectLang>de</dc:subjectLang>");
                assert!(check(&other).iter().any(|v| v.contains("SubjectLang changed outside")));
                tampered += 1;
            }
        }
        assert!(
            edited > 5_000 && moved > 200 && gone > 1_000 && tampered > 10_000,
            "{edited} {moved} {gone} {tampered}"
        );
        assert!(
            repeated > 1_000 && kept > 2_000 && misplaced > 10_000,
            "{repeated} {kept} {misplaced}"
        );
    }

    #[test]
    fn a_property_is_added_with_its_namespace_and_no_prefix_gets_a_second_meaning() {
        let dc = "http://purl.org/dc/elements/1.1/";
        let headline: Planned<'_> = &[("Headline", &["H"])];
        let photoshop = "http://ns.adobe.com/photoshop/1.0/";
        let declared = format!("<photoshop:Headline xmlns:photoshop=\"{photoshop}\">H</photoshop:Headline>");
        for (before, expected) in [
            // A description where the namespace has a prefix, whatever it is and wherever it is.
            (
                format!(
                    "<rdf:Description xmlns:dc='{dc}'></rdf:Description><rdf:Description xmlns:p='{photoshop}'> </rdf:Description>"
                ),
                format!(
                    "<rdf:Description xmlns:dc='{dc}'></rdf:Description><rdf:Description xmlns:p='{photoshop}'> <p:Headline>H</p:Headline></rdf:Description>"
                ),
            ),
            // Declared on what is added.
            (
                format!("<rdf:Description xmlns:dc='{dc}' dc:format='f'>\n</rdf:Description>"),
                format!("<rdf:Description xmlns:dc='{dc}' dc:format='f'>\n{declared}</rdf:Description>"),
            ),
            // The default namespace is for elements only, and may be changed in between.
            (
                format!("<rdf:Description xmlns='{photoshop}'></rdf:Description>"),
                format!("<rdf:Description xmlns='{photoshop}'>{declared}</rdf:Description>"),
            ),
            // The usual prefix stands for something else, here or elsewhere.
            (
                "<rdf:Description xmlns:photoshop='urn:a'><photoshop:x xmlns:photoshop1='urn:b'/></rdf:Description>"
                    .to_string(),
                format!(
                    "<rdf:Description xmlns:photoshop='urn:a'><photoshop:x xmlns:photoshop1='urn:b'/>\
                     <photoshop2:Headline xmlns:photoshop2=\"{photoshop}\">H</photoshop2:Headline></rdf:Description>"
                ),
            ),
            // No description with an end tag: the tag of one becomes two, and nothing else of it.
            (
                format!("<rdf:Description rdf:about='urn:&lt;' xmlns:dc='{dc}' dc:format='f'/>"),
                format!(
                    "<rdf:Description rdf:about='urn:&lt;' xmlns:dc='{dc}' dc:format='f'>{declared}</rdf:Description>"
                ),
            ),
            (
                "<rdf:Description/>".to_string(),
                format!("<rdf:Description>{declared}</rdf:Description>"),
            ),
            // Of several the one where the namespace has a prefix, or else the first.
            (
                format!(
                    "<rdf:Description about='urn:a' dc:format='f' xmlns:dc='{dc}'/>\n<rdf:Description about='urn:a' xmlns:p='{photoshop}' p:City='C'\n/>"
                ),
                format!(
                    "<rdf:Description about='urn:a' dc:format='f' xmlns:dc='{dc}'/>\n<rdf:Description about='urn:a' xmlns:p='{photoshop}' p:City='C'\n><p:Headline>H</p:Headline></rdf:Description>"
                ),
            ),
            (
                "<rdf:Description rdf:about='urn:a'/><rdf:Description rdf:about='urn:a'/>".to_string(),
                format!(
                    "<rdf:Description rdf:about='urn:a'>{declared}</rdf:Description><rdf:Description rdf:about='urn:a'/>"
                ),
            ),
            // One with an end tag goes before one where the namespace has a prefix.
            (
                format!("<rdf:Description xmlns:p='{photoshop}' p:City='C'/><rdf:Description></rdf:Description>"),
                format!(
                    "<rdf:Description xmlns:p='{photoshop}' p:City='C'/><rdf:Description>{declared}</rdf:Description>"
                ),
            ),
            // No description at all: a new one.
            (
                String::new(),
                format!("<rdf:Description rdf:about=\"\">{declared}</rdf:Description>"),
            ),
        ] {
            let text = after(&rdf(&before), headline);
            assert_eq!(text, rdf(&expected));
            // What a description is about is there as often as it was, and stays when the property
            // goes again.
            let abouts = |text: &str| {
                let about = TagId::new("XMP-rdf", "About");
                parse(text).snapshot("here").all(&about).count()
            };
            let urns = before.matches("about='urn:").count();
            assert_eq!((abouts(&rdf(&before)), abouts(&text)), (urns, urns));
            let without = after(&text, &[("Headline", &[])]);
            if !without.is_empty() {
                assert_eq!(abouts(&without), urns);
                assert_eq!(after(&without, headline), text);
            }
        }
        let empty = format!("<rdf:RDF xmlns:rdf='{RDF}'/>\0\0");
        let expected = format!(
            "<rdf:RDF xmlns:rdf='{RDF}'><rdf:Description rdf:about=\"\">{declared}</rdf:Description></rdf:RDF>\0\0"
        );
        assert_eq!(after(&empty, headline), expected);
        // Several at once, in the order of the plan.
        let all: Planned<'_> = &[("Creator", &["c"]), ("Headline", &["H"]), ("City", &["C"])];
        let text = after(&rdf(&format!("<rdf:Description xmlns:dc='{dc}' dc:format='f'/>")), all);
        assert_eq!(
            tags(&text),
            [
                scalar("XMP-dc:Format", "f"),
                list("XMP-dc:Creator", &["c"]),
                scalar("XMP-photoshop:Headline", "H"),
                scalar("XMP-photoshop:City", "C")
            ]
        );
        // In two descriptions, and one that was an attribute: each has one place.
        let before = format!(
            "<rdf:Description rdf:about='urn:a' xmlns:p='{photoshop}' p:City='A' p:Country='N' />\
             <rdf:Description rdf:about='urn:a' xmlns:dc='{dc}' dc:subject='s'/>"
        );
        let planned: Planned<'_> = &[
            ("Headline", &["H"]),
            ("Subject", &["s", "t"]),
            ("City", &[]),
            ("Creator", &["c"]),
        ];
        let expected = format!(
            "<rdf:Description rdf:about='urn:a' xmlns:p='{photoshop}'  p:Country='N' ><p:Headline>H</p:Headline></rdf:Description>\
             <rdf:Description rdf:about='urn:a' xmlns:dc='{dc}' >\
             <dc:subject><rdf:Bag><rdf:li>s</rdf:li><rdf:li>t</rdf:li></rdf:Bag></dc:subject>\
             <dc:creator><rdf:Seq><rdf:li>c</rdf:li></rdf:Seq></dc:creator></rdf:Description>"
        );
        assert_eq!(after(&rdf(&before), planned), rdf(&expected));
        // RDF without a prefix.
        let before = format!("<RDF xmlns='{RDF}'><Description about='urn:a' xmlns:dc='{dc}' dc:format='f'/></RDF>");
        let expected = before.replace("/><", "><dc:creator><Seq><li>c</li></Seq></dc:creator></Description><");
        assert_eq!(after(&before, &[("Creator", &["c"])]), expected);
    }

    #[test]
    fn a_photo_without_xmp_gets_a_minimal_packet_and_an_empty_packet_goes() {
        let none = |planned: Planned<'_>| edit(None, &footprint(planned)).unwrap();
        assert_eq!(none(&[]), Edited::Unchanged);
        assert_eq!(none(&[("City", &[]), ("Subject", &[])]), Edited::Unchanged);
        let Edited::Content(new) = none(&[("City", &["Oslo"]), ("Subject", &["a", "b"])]) else {
            unreachable!("no packet")
        };
        let new = String::from_utf8(new).unwrap();
        assert!(new.starts_with("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"));
        assert!(new.ends_with("<?xpacket end=\"w\"?>"));
        assert_eq!(
            tags(&new),
            [
                scalar("XMP-x:XMPToolkit", TOOLKIT),
                scalar("XMP-photoshop:City", "Oslo"),
                list("XMP-dc:Subject", &["a", "b"])
            ]
        );
        // What was created goes with its last property.
        assert_ne!(after(&new, &[("City", &[])]), "");
        assert_eq!(after(&new, &[("City", &[]), ("Subject", &[])]), "");
        // So does a packet of another program, with its note. Anything else in it keeps it.
        let city = "<photoshop:City>Oslo</photoshop:City>";
        let noted = with(city).replace("<x:xmpmeta", "<x:xmpmeta x:xmptk='Mine'");
        assert_eq!(after(&noted, &[("City", &[])]), "");
        assert_eq!(after(&with(city), &[("City", &[])]), "");
        for more in ["<!-- c -->", "<own:a/>"] {
            assert_eq!(after(&with(&format!("{more}{city}")), &[("City", &[])]), with(more));
        }
        let about = with(city).replace("rdf:about=''", "rdf:about='urn:a'");
        assert_eq!(after(&about, &[("City", &[])]), about.replace(city, ""));
        // An empty packet that an edit does not change stays.
        assert_eq!(try_edit(&with(""), &[("City", &[])]).unwrap(), Edited::Unchanged);
    }

    #[test]
    fn what_cannot_be_changed_safely_is_refused_with_its_reason() {
        let city: Planned<'_> = &[("City", &["B"])];
        // More than once, or in two forms; a value that would not change does not help.
        for twice in [
            "<photoshop:City>A</photoshop:City><photoshop:City>B</photoshop:City>",
            "<photoshop:City>B</photoshop:City><photoshop:City>B</photoshop:City>",
        ] {
            assert!(refusal(twice, city).contains("more than once"));
            assert!(refusal(twice, &[("City", &[])]).contains("more than once"));
        }
        let text = rdf(&format!(
            "<rdf:Description {NAMES_USED} photoshop:City='A'><photoshop:City>B</photoshop:City></rdf:Description>"
        ));
        assert!(try_edit(&text, city).unwrap_err().message.contains("more than once"));
        let two_defaults =
            "<dc:title><rdf:Alt><rdf:li>A</rdf:li><rdf:li xml:lang='x-default'>B</rdf:li></rdf:Alt></dc:title>";
        assert!(refusal(two_defaults, &[("Title", &["N"])]).contains("more than once"));
        // Forms that are not the tag's, or not known. Nothing of them is removed either.
        for (properties, tag) in [
            (
                "<photoshop:City rdf:parseType='Resource'><own:a>1</own:a></photoshop:City>",
                "City",
            ),
            ("<photoshop:City own:q='1'>A</photoshop:City>", "City"),
            ("<photoshop:City><own:Typed/></photoshop:City>", "City"),
            (
                "<dc:subject><rdf:Bag><rdf:li rdf:parseType='Resource'><own:a>1</own:a></rdf:li></rdf:Bag></dc:subject>",
                "Subject",
            ),
            (
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'><rdf:Bag/></rdf:li></rdf:Alt></dc:title>",
                "Title",
            ),
            // Shown as the default language, and written otherwise.
            (
                "<dc:title><rdf:Alt><rdf:li xml:lang='&lt;x-default'>A</rdf:li></rdf:Alt></dc:title>",
                "Title",
            ),
            ("<dc:title xml:lang='x-def.ault'>A</dc:title>", "Title"),
        ] {
            for planned in [&["N"][..], &[]] {
                let message = refusal(properties, &[(tag, planned)]);
                assert!(
                    message.contains("in a form that FastTagger does not change"),
                    "{message}"
                );
            }
        }
        // Only a change of the form is refused.
        for (properties, tag) in [
            ("<dc:subject xml:lang='de'>a</dc:subject>", "Subject"),
            ("<dc:title rdf:value='F' xml:lang='fr'/>", "Title"),
            ("<photoshop:City rdf:resource='urn:a' own:q='1'/>", "City"),
            (
                "<photoshop:City rdf:parseType='Resource'><rdf:value/></photoshop:City>",
                "City",
            ),
        ] {
            assert!(refusal(properties, &[(tag, &["N"])]).contains("in a form"));
            let removed = try_edit(&with(properties), &[(tag, &[])]);
            assert_eq!(removed.is_ok(), !properties.contains("own:q"), "{properties}");
        }
        // Qualifiers that would go with the value they are about. Its language and type may go.
        let item = "<rdf:li rdf:parseType='Resource'><rdf:value>a</rdf:value><own:q>1</own:q></rdf:li>";
        let subject = format!("<dc:subject><rdf:Bag>{item}<rdf:li>b</rdf:li></rdf:Bag></dc:subject>");
        for values in [&["b"][..], &["x", "b"], &[]] {
            assert!(refusal(&subject, &[("Subject", values)]).contains("qualifiers"));
        }
        assert!(after(&with(&subject), &[("Subject", &["a", "c"])]).contains(item));
        let quiet = "<dc:subject><rdf:Bag><rdf:li xml:lang='de'>a</rdf:li></rdf:Bag></dc:subject>";
        assert_eq!(after(&with(quiet), &[("Subject", &[])]), "");
        let title = "<dc:title><rdf:Alt><rdf:li xml:lang='x-default' own:q='1' rdf:value='a'/></rdf:Alt></dc:title>";
        assert!(refusal(title, &[("Title", &[])]).contains("qualifiers"));
        assert!(after(&with(title), &[("Title", &["b"])]).contains("own:q='1' rdf:value='b'"));
        // A name in other capitals is another property, which not every program knows.
        for other in [
            "<photoshop:CITY>A</photoshop:CITY>",
            "<photoshop:city/><photoshop:City/>",
        ] {
            for planned in [&["N"][..], &[]] {
                assert!(refusal(other, &[("City", planned)]).contains("other capitals"));
            }
            assert!(try_edit(&with(other), &[("Country", &["N"])]).is_ok());
        }
        // A packet with something unknown in it, and one that cannot be read.
        assert!(refusal("stray", city).contains("does not know"));
        for bad in ["<x", "", "<a/>", "<!DOCTYPE a><a/>"] {
            assert!(try_edit(bad, city).is_err());
        }
        assert!(edit(Some(b"\xff\xfe<\0"), &footprint(city)).is_err());
        // A tag that is not FastTagger's to write.
        let mut foreign = footprint(city);
        foreign.effects[0].tag = TagId::new("XMP-xmp", "Label");
        let refused = edit(None, &foreign).unwrap_err();
        assert_eq!(refused.code, RefusalCode::UnverifiedMapping);
        // Values that XML or the tag cannot hold.
        for value in ["", "a\0", "\u{1}", "a\u{b}", "\u{1f}", "\u{fffe}", "\u{ffff}"] {
            let refused = edit(None, &footprint(&[("City", &[value])])).unwrap_err();
            assert_eq!(refused.code, RefusalCode::InvalidValue, "{value:?}");
        }
        assert!(can_hold(
            "\t\n\r \u{7f}\u{85}\u{d7ff}\u{e000}\u{fffd}\u{10000}\u{10ffff}"
        ));
        let two = edit(None, &footprint(&[("City", &["a", "b"])])).unwrap_err();
        assert_eq!(two.code, RefusalCode::InvalidValue);
        // An edit of another container is none of this one's business.
        let mut iptc = footprint(city);
        iptc.effects[0].container = Container::Iptc;
        assert_eq!(edit(Some(b"<x"), &iptc).unwrap(), Edited::Unchanged);
    }

    #[test]
    fn a_packet_about_several_resources_is_not_edited() {
        let packet = |first: &str, second: &str| {
            rdf(&format!(
                "<rdf:Description {first} {NAMES_USED} dc:format='f'/>\
                 <rdf:Description {second} {NAMES_USED}><photoshop:City>A</photoshop:City></rdf:Description>"
            ))
        };
        let edits: [Planned<'_>; 4] = [
            &[("City", &["B"])],
            &[("City", &["A"])],
            &[("City", &[])],
            &[("Headline", &["H"])],
        ];
        for (first, second) in [
            ("rdf:about='urn:a'", "rdf:about='urn:b'"),
            ("rdf:about='urn:a'", "about='urn:b'"),
            ("about='urn:a'", "rdf:about='urn:b'"),
            ("rdf:about='urn:a'", "rdf:about='URN:A'"),
            ("rdf:about='urn:a'", "rdf:about=' '"),
            ("rdf:about='urn:a' about='urn:b'", ""),
            ("", "rdf:about='urn:a' about='urn:b'"),
        ] {
            for planned in edits {
                let refused = try_edit(&packet(first, second), planned).unwrap_err();
                assert_eq!(refused.code, RefusalCode::UnsupportedProfile, "{first} {second}");
                assert!(refused.message.contains("several resources"), "{}", refused.message);
            }
            let mut iptc = footprint(&[("City", &["B"])]);
            iptc.effects[0].container = Container::Iptc;
            let done = edit(Some(packet(first, second).as_bytes()), &iptc);
            assert_eq!(done.unwrap(), Edited::Unchanged);
        }
        let third = packet("rdf:about='urn:a'", "").replace(
            "</rdf:RDF>",
            "<rdf:Description rdf:about='urn:a'/><rdf:Description rdf:about='urn:b'/></rdf:RDF>",
        );
        assert!(try_edit(&third, &[("City", &["B"])]).is_err());

        // One resource, also where some descriptions do not name it.
        for (first, second) in [
            ("rdf:about='urn:a'", "rdf:about='urn:a'"),
            ("rdf:about='urn:a'", "about='urn:&#97;'"),
            ("rdf:about='urn:a' about='urn:a'", "rdf:about='urn:a'"),
            ("rdf:about='urn:a'", "rdf:about=''"),
            ("rdf:about=''", "rdf:about='urn:a'"),
            ("rdf:about='urn:a'", "about=''"),
            ("rdf:about='urn:a'", ""),
            ("", "rdf:about='urn:a'"),
            ("rdf:about=''", ""),
        ] {
            let text = packet(first, second);
            for planned in edits {
                assert!(try_edit(&text, planned).is_ok(), "{first} {second}");
            }
            assert_eq!(after(&text, edits[0]), text.replace(">A<", ">B<"));
        }
    }

    /// What does not fit a JPEG's segment is refused where that is made (`native`); here is how long
    /// the packets come out.
    #[test]
    fn a_packet_is_as_long_as_its_values_make_it() {
        let limit = MetadataSegment::Xmp.limit();
        let text = with("<photoshop:City>a</photoshop:City>");
        let room = limit - text.len() + 1;
        let value = "x".repeat(room);
        let fitting = after(&text, &[("City", &[&value])]);
        assert_eq!(fitting.len(), limit);
        assert_eq!(MetadataSegment::Xmp.check_length(fitting.len()), Ok(()));
        for value in [format!("{value}x"), format!("{}&", "x".repeat(room - 1))] {
            let too_long = after(&text, &[("City", &[&value])]);
            let refused = MetadataSegment::Xmp.check_length(too_long.len()).unwrap_err();
            assert_eq!(refused.code, RefusalCode::InvalidValue);
            assert!(refused.message.contains("holds at most"), "{}", refused.message);
        }
        // The padding of a packet is not used up.
        let padded = text.replace("\n  \n", &format!("\n{}\n", " ".repeat(limit - text.len())));
        assert!(padded.len() <= limit && padded.len() > limit - 10);
        let too_long = after(&padded, &[("City", &["a longer name"])]);
        assert!(MetadataSegment::Xmp.check_length(too_long.len()).is_err());
    }

    /// Values that look like markup, a packet end or an entity.
    const HOSTILE: [&str; 20] = [
        "</rdf:li><rdf:li>x",
        "</photoshop:City></rdf:Description>",
        "<?xpacket end='w'?>",
        "<!-- a -->",
        "<!--",
        "-->",
        "<![CDATA[a]]>",
        "]]>",
        "&amp;",
        "&lt;b&gt;",
        "&#0;&#x41;",
        "&undefined;",
        "'\"' xmlns:dc=\"urn:a\" '",
        "\"/><own:a own:b='",
        "<!DOCTYPE a [<!ENTITY e 'x'>]>",
        "a\r\nb\rc\nd\te",
        "  two  spaces  ",
        "\u{feff}\u{a0}\u{85}\u{2028}☃𝄞",
        "a;b|c\\d",
        "http://ns.adobe.com/xap/1.0/",
    ];

    #[test]
    fn a_value_that_looks_like_markup_is_a_value_at_every_place() {
        let attribute = |quote: &str| {
            rdf(&format!(
                "<rdf:Description {NAMES_USED} photoshop:City={quote}a{quote}><own:a>1</own:a></rdf:Description>"
            ))
        };
        let elements = with(
            "<photoshop:City>a</photoshop:City><photoshop:Headline rdf:value='a' own:q='1'/><photoshop:Country/>\
             <dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject><dc:rights>a</dc:rights>\
             <dc:title><rdf:Alt><rdf:li xml:lang='de'>D</rdf:li></rdf:Alt></dc:title><own:a>1</own:a>",
        );
        let places = [
            elements,
            attribute("'"),
            attribute("\""),
            with("<own:a>1</own:a>"),
            new_packet(),
        ];
        for (text, value) in places.iter().flat_map(|text| HOSTILE.map(|value| (text, value))) {
            let one = [value];
            let planned: Vec<(&str, &[&str])> = xmp_tags().map(|tag| (tag.name, &one[..])).collect();
            let edited = after(text, &planned);
            let names: Vec<Name> = xmp_tags().map(|tag| name_of_tag(tag.name)).collect();
            assert_eq!(outside(&edited, &names), outside(text, &names), "{value:?}");
            for tag in xmp_tags() {
                let held = held_by(&edited, tag.name);
                assert_eq!(held, Some(vec![value.to_string()]), "{} {value:?}", tag.id());
            }
            // Several values, and what is added behind one.
            let more = after(&edited, &[("Subject", &HOSTILE), ("Creator", &[value, value])]);
            assert_eq!(held_by(&more, "Subject"), Some(HOSTILE.map(str::to_string).to_vec()));
            assert_eq!(outside(&more, &names), outside(text, &names), "{value:?}");
        }
    }

    #[test]
    fn every_byte_outside_of_the_edited_properties_stays() {
        let mut random = Random(0x5eed_0007);
        let values = ["a", "ø & ☃", "<b>", "x|y", "\"'", "]]>"];
        let (mut edited, mut refused, mut unchanged, mut appended) = (0, 0, 0, 0);
        for _ in 0..4_000 {
            let text = generated(&mut random);
            let packet = parse(&text);
            // Saying what is there already changes nothing.
            let mut same: Vec<(&str, Vec<String>)> = Vec::new();
            for tag in xmp_tags() {
                let name = name_of_tag(tag.name);
                let found = packet.all(&name);
                let plain = packet.snapshot("here").all(&tag.id()).count() == found.len();
                if let (true, [property], Some(held)) = (plain, found.as_slice(), packet.held(tag, &found))
                    && !held.is_empty()
                    && held.iter().all(|v| !v.is_empty())
                    && (tag.kind == TagKind::List || held.len() == 1)
                    && !matches!(property.value, Value::Structure(_) | Value::Unsupported(_))
                {
                    same.push((tag.name, held));
                }
            }
            for (name, held) in &same {
                let held: Vec<&str> = held.iter().map(String::as_str).collect();
                match try_edit(&text, &[(name, &held)]) {
                    Ok(done) => {
                        assert_eq!(done, Edited::Unchanged, "{name} {text}");
                        unchanged += 1;
                    }
                    Err(refusal) => assert!(refusal.message.contains("in a form"), "{}", refusal.message),
                }
                // A list with something added to it, and the same list again.
                let property = &packet.all(&name_of_tag(name))[0];
                if let Value::List(_, items) = &property.value
                    && !items.is_empty()
                    && ["Subject", "HierarchicalSubject"].contains(name)
                {
                    let more = [held.as_slice(), &["one more", "and more"]].concat();
                    if let Ok(Edited::Content(new)) = try_edit(&text, &[(name, &more)]) {
                        let new = String::from_utf8(new).unwrap();
                        assert_eq!(after(&new, &[(name, &held)]), text);
                        appended += 1;
                    }
                }
            }
            // Any edit.
            let tags: Vec<&PhysicalTag> = xmp_tags().collect();
            let mut planned: Vec<(&str, Vec<&str>)> = Vec::new();
            for _ in 0..random.below(3) + 1 {
                let tag = tags[random.below(tags.len())];
                let most = if tag.kind == TagKind::Text { 2 } else { 4 };
                let new = (0..random.below(most)).map(|_| random.pick(&values)).collect();
                if planned.iter().all(|(name, _)| *name != tag.name) {
                    planned.push((tag.name, new));
                }
            }
            let planned: Vec<(&str, &[&str])> = planned.iter().map(|(n, v)| (*n, v.as_slice())).collect();
            let names: Vec<Name> = planned.iter().map(|(name, _)| name_of_tag(name)).collect();
            match try_edit(&text, &planned) {
                Err(refusal) => {
                    assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
                    refused += 1;
                }
                Ok(Edited::Content(new)) => {
                    let new = String::from_utf8(new).unwrap();
                    assert_eq!(outside(&new, &names), outside(&text, &names), "{planned:?}");
                    for (name, values) in &planned {
                        let wanted =
                            Some(values.iter().map(|v| v.to_string()).collect()).filter(|v: &Vec<_>| !v.is_empty());
                        assert_eq!(held_by(&new, name), wanted, "{planned:?} {text}");
                    }
                    for _ in 0..10 {
                        a_tampered_packet_is_found(&mut random, &text, &new, &planned);
                    }
                    edited += 1;
                }
                Ok(Edited::Removed) => {
                    assert!(planned.iter().all(|(_, values)| values.is_empty()), "{planned:?}");
                    assert!(!text.contains("own:x="), "{text}");
                }
                Ok(Edited::Unchanged) => {}
            }
        }
        assert!(
            edited > 1500 && refused > 300 && unchanged > 300 && appended > 50,
            "{edited} {refused} {unchanged} {appended}"
        );
    }

    /// Where the values are written as FastTagger writes them, another value and the first one
    /// again give the first bytes, in each form.
    #[test]
    fn an_edit_and_its_inverse_give_the_first_bytes_back() {
        let mut random = Random(0x0b5e_55ed);
        let pick = |random: &mut Random| HOSTILE[random.below(HOSTILE.len())];
        for _ in 0..3_000 {
            let first = [(); 3].map(|()| format!("{}{}", pick(&mut random), random.below(1000)));
            let second = [(); 3].map(|()| format!("{}{}", pick(&mut random), random.below(1000)));
            let (first, second) = (
                first.each_ref().map(String::as_str),
                second.each_ref().map(String::as_str),
            );
            let (a, quote) = (escaped(first[0]), ['\'', '"'][random.below(2)]);
            let quoted = escaped_in_quotes(first[0], quote);
            let s = || spaces(&mut Random(first[1].len() as u64 + 1));
            let items: String = first.map(|v| format!("\n <rdf:li>{}</rdf:li>", escaped(v))).concat();
            let (properties, attributes) = match random.below(7) {
                0 => (format!("<photoshop:City>{a}</photoshop:City>"), String::new()),
                1 => (String::new(), format!(" photoshop:City={quote}{quoted}{quote}")),
                2 => (
                    format!("<photoshop:City rdf:value={quote}{quoted}{quote} own:q='1'/>"),
                    String::new(),
                ),
                3 => (
                    format!("<photoshop:City xml:lang='nb'>{a}</photoshop:City>"),
                    String::new(),
                ),
                4 => (
                    format!(
                        "<dc:title><rdf:Alt>{}<rdf:li xml:lang='x-default'>{a}</rdf:li>{}<rdf:li xml:lang='de'>D</rdf:li></rdf:Alt></dc:title>",
                        s(),
                        s()
                    ),
                    String::new(),
                ),
                _ => (
                    format!("<dc:subject>{}<rdf:Bag>{items}\n</rdf:Bag></dc:subject>", s()),
                    String::new(),
                ),
            };
            let text = rdf(&format!(
                "<rdf:Description {NAMES_USED}{attributes}>{}{properties}{}<own:a>1</own:a></rdf:Description>",
                s(),
                s()
            ));
            let name = ["City", "Title", "Subject"]
                .into_iter()
                .find(|name| held_by(&text, name).is_some())
                .unwrap();
            let (there, back): (&[&str], &[&str]) = match name {
                // Any other list, also a shorter one.
                "Subject" => (&second[..random.below(3) + 1], &first),
                _ => (&second[..1], &first[..1]),
            };
            let edited = after(&text, &[(name, there)]);
            let there: Vec<String> = there.iter().map(|v| v.to_string()).collect();
            assert_eq!(held_by(&edited, name), Some(there));
            assert_eq!(after(&edited, &[(name, back)]), text);
            // Adding what is not there, and removing it again.
            for added in ["Headline", "Creator", "Rights", "HierarchicalSubject"] {
                let edited = after(&text, &[(added, &first[..1])]);
                assert_eq!(after(&edited, &[(added, &[])]), text);
            }
        }
    }

    #[test]
    fn an_edit_of_a_damaged_packet_is_refused_or_exact_and_never_panics() {
        let mut random = Random(0x00dd_5eed);
        let (mut edited, mut refused) = (0, 0);
        for round in 0..4_000 {
            let mut bytes = generated(&mut random).into_bytes();
            let at = random.below(bytes.len());
            match round % 3 {
                0 => bytes[at] = b"<>/'\"&=: \0"[random.below(10)],
                1 => {
                    let end = (at + random.below(30)).min(bytes.len());
                    bytes.drain(at..end);
                }
                _ => {
                    bytes.splice(at..at, "<rdf:li>".bytes().take(random.below(8) + 1));
                }
            }
            let planned: Planned<'_> = &[("Subject", &["a", "b"]), ("City", &["c"]), ("Title", &[])];
            let edited_bytes = edit(Some(&bytes), &footprint(planned));
            if let Ok(edited) = &edited_bytes {
                passes_the_comparison(Some(&bytes), edited, planned);
            }
            match edited_bytes {
                Ok(Edited::Content(new)) => {
                    let (old, new) = (String::from_utf8(bytes).unwrap(), String::from_utf8(new).unwrap());
                    let names = ["Subject", "City", "Title"].map(name_of_tag);
                    assert_eq!(outside(&new, &names), outside(&old, &names));
                    assert_eq!(held_by(&new, "City"), Some(vec!["c".to_string()]));
                    edited += 1;
                }
                Ok(_) => unreachable!("there is something to change"),
                Err(_) => refused += 1,
            }
        }
        assert!(edited > 200 && refused > 200, "{edited} {refused}");
    }

    #[test]
    fn the_worst_packet_for_the_editor_takes_a_short_time() {
        let limit = MetadataSegment::Xmp.limit();
        // As many items as fit, all of them other ones; and as many namespaces and prefixes in use.
        let mut items = String::new();
        while items.len() < limit - 1000 {
            items.push_str("<rdf:li>0000</rdf:li>");
        }
        let full = with(&format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>"));
        let values: Vec<String> = (1..3_000).map(|n| format!("{n:04}")).collect();
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        let declared: String = (1..400).map(|n| format!(" xmlns:photoshop{n}='urn:{n}'")).collect();
        // With end tags, and the more of them without.
        let crowded = ["></rdf:Description>", "/>"].map(|end| {
            let description = format!("<rdf:Description{end}");
            let more = description.repeat((limit - 20_000) / description.len());
            rdf(&format!(
                "<rdf:Description xmlns:photoshop='urn:0'{declared}{end}{more}"
            ))
        });
        let started = Instant::now();
        assert!(try_edit(&full, &[("Subject", &values)]).is_ok());
        for crowded in crowded {
            assert!(try_edit(&crowded, &[("City", &["c"]), ("Headline", &["h"])]).is_ok());
        }
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }
}
