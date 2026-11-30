//! Fields, write footprints and plans (SPEC.md §5): pure functions from what was read to what
//! will be written. Nothing here touches a file.
//!
//! - A **field** is what the user sees: a label and one or more tags. The first tag is shown, all
//!   are written (FPT's rule).
//! - A tag resolves to a **physical tag** that FastTagger can write and verify, to the composite
//!   `MWG:Keywords`, or to nothing verified. A field with an unverified tag is shown read-only.
//! - A **plan** resolves all staged operations of one file into one final value per field and one
//!   set of physical effects, the **write footprint**. The same physical target with the same
//!   value is coalesced; two different values for one target are refused. No outcome depends on
//!   an order of the effects, because every physical tag is written at most once.
//!
//! `MWG:Keywords` is expanded here, and the expansion is tested against the oracle's MWG module.

use crate::inspect::{self, Structure};
use crate::jpeg::{Container, IptcText, Moves, Risk};
use crate::model::{
    Conflict, ConflictCode, EditAction, FieldValue, MetadataValue, NOTES, NoteOf, Refusal, RefusalCode, Snapshot,
    TagId, TagOccurrence, VerifiedRevision, hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// The version of the footprint rules of this file. It is recorded with every transaction.
/// Version 2 knows that the start of a further image moves with the data after the first image.
/// Version 3 knows the UTF-8 declaration of an IPTC block: it may appear, and it goes with the
/// block.
/// Version 4 knows that the version of the IPTC application record may go with the last tag of
/// that record, and that a matching digest that the edit does not renew no longer fits.
/// Version 5 knows that the positions that an EXIF block gives move with the block.
/// Version 6 knows that the language and the type of an XMP value go where the value goes.
/// Version 7 knows that the places of further images may move with their index, where it was announced
/// to lead elsewhere.
/// Version 8 knows IPTC blocks that are not UTF-8: they keep their text and their declaration, or one
/// of an older code page in which nothing of it stays declares UTF-8.
/// Version 9 knows the EXIF orientation: it is changed in place, in a copy of the first directory, or in a new
/// block, and a new block has a byte order.
/// Version 10 knows the turn of a HEIC: the rotation of its picture, with those of its thumbnails and of the
/// auxiliary pictures that share it.
pub const FOOTPRINT_VERSION: u32 = 10;

/// FPT's display of a field whose selected files differ. A display state, never a value.
pub const MULTIPLE_VALUES: &str = "***multiple_values***";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagKind {
    /// An ordered list of items (keywords).
    List,
    /// One text.
    Text,
}

/// A physical tag that FastTagger writes, with what it knows about it. Every entry has fixture
/// tests of its write footprint; a tag that is not here is never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalTag {
    pub family0: &'static str,
    pub group: &'static str,
    pub name: &'static str,
    pub container: Container,
    pub kind: TagKind,
    /// The longest value in bytes that the format stores (IPTC datasets have fixed limits).
    pub max_bytes: Option<usize>,
    /// An XMP text with language alternatives. FastTagger reads and writes the default
    /// language (`x-default`) and leaves the others as they are.
    pub lang_alt: bool,
    /// The only values that FastTagger writes to the tag; empty where any text is one.
    pub allowed: &'static [&'static str],
    /// FastTagger removes the tag where a field is emptied. The EXIF orientation is never removed: its
    /// value is changed in place.
    pub removable: bool,
}

/// The values of `xmp:Rating` in the XMP specification: rejected, not rated, one to five stars.
const RATINGS: &[&str] = &["-1", "0", "1", "2", "3", "4", "5"];

/// The values of the EXIF orientation (TIFF 6.0, tag 274): how the stored picture is turned and
/// mirrored to be shown.
const ORIENTATIONS: &[&str] = &["1", "2", "3", "4", "5", "6", "7", "8"];

const fn xmp(group: &'static str, name: &'static str, kind: TagKind, lang_alt: bool) -> PhysicalTag {
    PhysicalTag {
        family0: "XMP",
        group,
        name,
        container: Container::Xmp,
        kind,
        max_bytes: None,
        lang_alt,
        allowed: &[],
        removable: true,
    }
}

const fn iptc(name: &'static str, kind: TagKind, max_bytes: usize) -> PhysicalTag {
    PhysicalTag {
        family0: "IPTC",
        group: "IPTC",
        name,
        container: Container::Iptc,
        kind,
        max_bytes: Some(max_bytes),
        lang_alt: false,
        allowed: &[],
        removable: true,
    }
}

/// The first three entries are what `MWG:Keywords` expands to and are used by position.
pub const PHYSICAL_TAGS: &[PhysicalTag] = &[
    xmp("XMP-dc", "Subject", TagKind::List, false),
    xmp("XMP-lr", "HierarchicalSubject", TagKind::List, false),
    iptc("Keywords", TagKind::List, 64),
    xmp("XMP-dc", "Title", TagKind::Text, true),
    xmp("XMP-dc", "Description", TagKind::Text, true),
    xmp("XMP-dc", "Rights", TagKind::Text, true),
    xmp("XMP-dc", "Creator", TagKind::List, false),
    xmp("XMP-photoshop", "City", TagKind::Text, false),
    xmp("XMP-photoshop", "Country", TagKind::Text, false),
    xmp("XMP-photoshop", "Headline", TagKind::Text, false),
    iptc("ObjectName", TagKind::Text, 64),
    iptc("Caption-Abstract", TagKind::Text, 2000),
    iptc("By-line", TagKind::List, 32),
    iptc("CopyrightNotice", TagKind::Text, 128),
    iptc("City", TagKind::Text, 32),
    iptc("Country-PrimaryLocationName", TagKind::Text, 64),
    iptc("Headline", TagKind::Text, 256),
    PhysicalTag {
        allowed: RATINGS,
        ..xmp("XMP-xmp", "Rating", TagKind::Text, false)
    },
    // Changed in place where the photo has it (SPEC.md §10.9).
    PhysicalTag {
        family0: "EXIF",
        group: "IFD0",
        name: "Orientation",
        container: Container::Exif,
        kind: TagKind::Text,
        max_bytes: None,
        lang_alt: false,
        allowed: ORIENTATIONS,
        removable: false,
    },
];

/// The ID of the field that FPT's Rotate left and Rotate right stage (SPEC.md §3.2). It is no
/// field of the settings, and no ID that [`new_field_id`] gives.
pub const ORIENTATION_FIELD: &str = "~orientation";

/// The field that Rotate left and Rotate right stage: the EXIF orientation of the photo. It is not
/// shown in the Metadata panel.
pub fn orientation_field() -> &'static FieldDefinition {
    static FIELD: std::sync::LazyLock<FieldDefinition> = std::sync::LazyLock::new(|| FieldDefinition {
        id: ORIENTATION_FIELD.to_string(),
        label: "Orientation".to_string(),
        tags: vec!["EXIF:IFD0:Orientation".to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "default".to_string(),
    });
    &FIELD
}

/// The field with this ID among `fields`, or the field of the rotation.
pub fn field_by_id<'f>(fields: &'f [FieldDefinition], id: &str) -> Option<&'f FieldDefinition> {
    match id {
        ORIENTATION_FIELD => Some(orientation_field()),
        _ => fields.iter().find(|field| field.id == id),
    }
}

/// A quarter turn of the picture as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    /// Counter-clockwise.
    Left,
    /// Clockwise.
    Right,
}

/// The orientation that shows the picture of `value` turned by a quarter (FPT's Rotate left and
/// right, SPEC.md §3.2). The stored picture stays as it is: of a mirrored one the mirror stays too.
/// A photo without an orientation is shown as stored (value 1). Refused is a value that is none of the eight.
pub fn turned(value: &FieldValue, turn: Turn) -> Result<FieldValue, Refusal> {
    // Clockwise, each value is followed by the next of its four (TIFF 6.0: 6 is "rotate 90 CW", 7
    // "mirror horizontal and rotate 90 CW").
    const RIGHT: [(u8, u8); 8] = [(1, 6), (6, 3), (3, 8), (8, 1), (2, 7), (7, 4), (4, 5), (5, 2)];
    let now = match value {
        FieldValue::Missing => 1,
        FieldValue::Text(text) => match text.trim().parse::<u8>() {
            Ok(number) if (1..=8).contains(&number) => number,
            _ => return Err(not_an_orientation()),
        },
        FieldValue::Unsupported(why) => {
            return Err(Refusal::new(
                RefusalCode::UnsupportedProfile,
                format!(
                    "The orientation of this photo cannot be read ({why}), so it is not known how a turn would show it."
                ),
            ));
        }
        FieldValue::List(_) => return Err(not_an_orientation()),
    };
    let next = RIGHT.iter().find_map(|&(from, to)| match turn {
        Turn::Right => (from == now).then_some(to),
        Turn::Left => (to == now).then_some(from),
    });
    next.map(|next| FieldValue::Text(next.to_string()))
        .ok_or_else(not_an_orientation)
}

/// How many quarter turns clockwise (0 to 3) show the picture of the orientation `from` as that of `to`;
/// `None` where the two are not of the same four (a mirror between them), or either is none of the eight.
pub fn quarter_turns(from: &FieldValue, to: &FieldValue) -> Option<u8> {
    let mut now = turned(from, Turn::Right).ok()?;
    let to = turned(to, Turn::Right).ok()?;
    for quarters in 0..4 {
        if now == to {
            return Some(quarters);
        }
        now = turned(&now, Turn::Right).ok()?;
    }
    None
}

fn not_an_orientation() -> Refusal {
    Refusal::new(
        RefusalCode::InvalidValue,
        "The orientation of this photo is none of the eight that EXIF knows, so it is not known how a turn would show it.",
    )
}

/// The rotation of a HEIC's picture (`irot`, ISO/IEC 23008-12 6.5.10): so many quarter turns anticlockwise,
/// by ExifTool's name and number for it (`QuickTime:Rotation`, read with `-n`). In a HEIC the field Orientation
/// is shown and written by it, and by the mirror ([`heic_mirroring`]): readers turn a HEIC by these and not by its
/// EXIF orientation. It is no tag that a field of the settings writes.
pub const HEIC_ROTATION: PhysicalTag = PhysicalTag {
    family0: "QuickTime",
    group: "QuickTime",
    name: "Rotation",
    container: Container::ItemProperties,
    kind: TagKind::Text,
    max_bytes: None,
    lang_alt: false,
    allowed: &["0", "1", "2", "3"],
    removable: false,
};

/// The mirror of a HEIC's picture (`imir`): 0 where top and bottom change places, 1 where left and right do
/// (ExifTool's `QuickTime:Mirroring`, read with `-n`). It is read, and never written: a turn keeps it.
pub fn heic_mirroring() -> TagId {
    TagId::new("QuickTime", "Mirroring")
}

/// How the picture is shown, as a mirror of left and right first (or none) and then so many quarter turns
/// clockwise. Each EXIF orientation is one of these eight.
type Shown = (bool, u8);

/// The EXIF orientations by what they show (TIFF 6.0): 2 is the mirror of left and right, 5 that mirror and
/// then a turn of 270° clockwise, 7 that mirror and then 90°.
const SHOWN: [(u8, Shown); 8] = [
    (1, (false, 0)),
    (6, (false, 1)),
    (3, (false, 2)),
    (8, (false, 3)),
    (2, (true, 0)),
    (7, (true, 1)),
    (4, (true, 2)),
    (5, (true, 3)),
];

/// What a picture shows after the turns and mirrors of a HEIC, in their order (ISO/IEC 23008-12 6.5.10, 6.5.12):
/// `irot` turns anticlockwise, `imir` 1 changes left and right, `imir` 0 top and bottom (as libheif and WIC
/// read it; `heic::Turn`).
fn shown_after(turns: &[(&str, u8)]) -> Shown {
    turns
        .iter()
        .fold((false, 0), |(mirrored, quarters), (kind, value)| match *kind {
            "Rotation" => (mirrored, (quarters + 4 - value % 4) % 4),
            // A mirror after a turn turns the other way: M R(q) = R(-q) M. Top and bottom are left and right turned
            // by a half.
            _ if *value % 2 == 1 => (!mirrored, (4 - quarters) % 4),
            _ => (!mirrored, (6 - quarters) % 4),
        })
}

fn orientation_of(shown: Shown) -> u8 {
    SHOWN.iter().find(|(_, of)| *of == shown).map_or(1, |(value, _)| *value)
}

/// The turns of a HEIC's picture in a snapshot, in their order. `Err` with what is wrong where they cannot be
/// known: not read, there more than once, or no number of theirs.
fn heic_turns(snapshot: &Snapshot) -> Result<Vec<(&'static str, u8)>, String> {
    if let Some(what) = snapshot.not_decoded(HEIC_ROTATION.family0) {
        return Err(what.to_string());
    }
    let mirroring = heic_mirroring();
    let mut turns = Vec::new();
    for occurrence in &snapshot.occurrences {
        let (kind, most) = if occurrence.tag == HEIC_ROTATION.id() {
            ("Rotation", 3)
        } else if occurrence.tag == mirroring {
            ("Mirroring", 1)
        } else {
            continue;
        };
        if turns.iter().any(|(had, _)| *had == kind) {
            return Err("the picture is turned or mirrored more than once".to_string());
        }
        let number = match &occurrence.value {
            MetadataValue::Scalar(text) => text.parse::<u8>().ok().filter(|number| *number <= most),
            _ => None,
        };
        turns.push((kind, number.ok_or("a turn of the picture is no number that it can be")?));
    }
    Ok(turns)
}

/// The orientation (1 to 8) that a HEIC's picture is shown in by its turns: the value of the field Orientation
/// there. One without turns is shown as stored, which is no orientation.
fn heic_orientation(snapshot: &Snapshot) -> FieldValue {
    match heic_turns(snapshot) {
        Ok(turns) if turns.is_empty() => FieldValue::Missing,
        Ok(turns) => FieldValue::Text(orientation_of(shown_after(&turns)).to_string()),
        Err(why) => FieldValue::Unsupported(why),
    }
}

/// The rotation of a HEIC's picture that shows it in the orientation `to`, with the mirror that it has. A rotation
/// that it does not have yet comes in front of its mirror, where it belongs (ISO/IEC 23008-12 6.5.1: rotation,
/// then mirror). `None` where none does: `to` mirrors otherwise.
fn heic_rotation_for(snapshot: &Snapshot, to: &FieldValue) -> Option<u8> {
    let FieldValue::Text(to) = to else { return None };
    let to = to.trim().parse::<u8>().ok()?;
    let mut turns = heic_turns(snapshot).ok()?;
    if !turns.iter().any(|(kind, _)| *kind == "Rotation") {
        let place = turns
            .iter()
            .position(|(kind, _)| *kind == "Mirroring")
            .unwrap_or(turns.len());
        turns.insert(place, ("Rotation", 0));
    }
    (0..4).find(|angle| {
        let with: Vec<(&str, u8)> = turns
            .iter()
            .map(|(kind, value)| (*kind, if *kind == "Rotation" { *angle } else { *value }))
            .collect();
        orientation_of(shown_after(&with)) == to
    })
}

/// Whether a target is the EXIF orientation, which a HEIC has in the turns of its picture.
fn is_orientation(target: &Target) -> bool {
    let (Target::Physical(tag) | Target::Family0(tag)) = target else {
        return false;
    };
    tag.container == Container::Exif && tag.name == "Orientation"
}

/// The list tags above that FPT calls MWG-linked: Append and Remove drop their repeats (SPEC.md §3.6).
const MWG_LINKED_LISTS: &[(&str, &str)] = &[
    ("XMP-dc", "Subject"),
    ("XMP-dc", "Creator"),
    ("IPTC", "Keywords"),
    ("IPTC", "By-line"),
];

impl PhysicalTag {
    pub fn id(&self) -> TagId {
        TagId::new(self.group, self.name)
    }
}

/// The physical tag with this group and name, if FastTagger writes it. A tag of an IPTC block after the
/// first ([`iptc_group`]) is that tag of the first block, in the group of its own block.
pub fn physical(tag: &TagId) -> Option<&'static PhysicalTag> {
    let group = match iptc_block(&tag.group) {
        Some(_) => "IPTC",
        None => tag.group.as_str(),
    };
    PHYSICAL_TAGS
        .iter()
        .find(|known| known.group == group && known.name == tag.name)
}

/// The group that names the IPTC block with this number, counted from 1 in the order of the file:
/// `IPTC`, `IPTC2`, `IPTC3` and so on, as ExifTool names them (observed with the pinned 13.64). A photo
/// with several holds the tags of each in its own group, and an edit writes each, as ExifTool does
/// (SPEC.md §10.5).
pub fn iptc_group(number: usize) -> String {
    match number {
        0 | 1 => "IPTC".to_string(),
        number => format!("IPTC{number}"),
    }
}

/// The number of the IPTC block that this group names ([`iptc_group`]), from 1; `None` for every other
/// group.
pub fn iptc_block(group: &str) -> Option<usize> {
    match group.strip_prefix("IPTC")? {
        "" => Some(1),
        digits if digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0') => {
            digits.parse().ok().filter(|number| *number >= 2)
        }
        _ => None,
    }
}

/// What a configured tag means to FastTagger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Physical(&'static PhysicalTag),
    /// A tag named by its family 0 group alone (`XMP:Title`). FPT's writer, ExifTool, writes this
    /// physical tag for it, and every other tag of that family and name that the photo holds
    /// already (observed with the oracle; tests/fields.rs). So it is this tag only in a photo
    /// that holds no other: see [`FieldDefinition::refusal_in`].
    Family0(&'static PhysicalTag),
    /// `MWG:Keywords`: XMP-dc:Subject and IPTC:Keywords. Keywords create the IPTC block where there
    /// is none; a removal creates nothing.
    MwgKeywords,
    /// Not a tag FastTagger can write with a known footprint. The text says why.
    Unverified(String),
}

impl Target {
    /// Whether a Remove from this tag's list drops the repeats of the items that stay
    /// (FPT's MWG-linked dedupe, SPEC.md §3.6). Any other list keeps what is not named.
    fn remove_drops_repeats(&self) -> bool {
        match self {
            Target::Physical(tag) | Target::Family0(tag) => MWG_LINKED_LISTS.contains(&(tag.group, tag.name)),
            Target::MwgKeywords => true,
            Target::Unverified(_) => false,
        }
    }
}

/// Resolves a tag as FPT's settings write it: `Name`, `Group0:Name`, `Group1:Name` or
/// `Group0:Group1:Name`, without regard to case (SPEC.md §10.2 "Names").
pub fn resolve(tag: &str) -> Target {
    let parts: Vec<&str> = tag.trim().split(':').map(str::trim).collect();
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let found = match parts.as_slice() {
        [name] => {
            return Target::Unverified(format!(
                "the tag {name} names no group, so the places it would be written to are not known"
            ));
        }
        [group, name] if same(group, "MWG") => {
            return if same(name, "Keywords") {
                Target::MwgKeywords
            } else {
                Target::Unverified(format!(
                    "the composite tag MWG:{name} has no verified write footprint yet"
                ))
            };
        }
        [group, name] => {
            let found = PHYSICAL_TAGS
                .iter()
                .find(|t| same(t.group, group) && same(t.name, name));
            let mut of_family = PHYSICAL_TAGS
                .iter()
                .filter(|t| same(t.family0, group) && same(t.name, name));
            match (found, of_family.next(), of_family.next()) {
                // Two tags of one name: which one is meant is not guessed.
                (None, Some(tag), None) => return Target::Family0(tag),
                (found, _, _) => found,
            }
        }
        [family0, group, name] => PHYSICAL_TAGS
            .iter()
            .find(|t| same(t.family0, family0) && same(t.group, group) && same(t.name, name)),
        _ => None,
    };
    match found {
        Some(tag) => Target::Physical(tag),
        None => Target::Unverified(format!("the tag {} has no verified write footprint yet", tag.trim())),
    }
}

/// One field of the Metadata panel (SPEC.md §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDefinition {
    /// Stable across renames of the label.
    pub id: String,
    pub label: String,
    /// The tags as configured. The first is the read target; all are write targets.
    pub tags: Vec<String>,
    /// A large entry box (FPT's size "large").
    pub multiline: bool,
    /// FPT's size word and database flag, kept from an import (SPEC.md §3.10: inactive data).
    pub legacy_size: Option<String>,
    pub legacy_db: Option<bool>,
    /// For a hierarchical keyword field: the field that receives the flattened keywords.
    pub flat_field: Option<String>,
    /// `default`, `user`, or `import:<report id>`.
    pub provenance: String,
}

impl FieldDefinition {
    /// A fingerprint of everything that decides what a staged edit of this field writes. A
    /// staged operation carries it; a different fingerprint at write time means the definition
    /// changed, and the plan needs a review (SPEC.md §5.6).
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        for tag in &self.tags {
            hasher.update(tag.trim().to_ascii_lowercase().as_bytes());
            hasher.update([0]);
        }
        hasher.update([1]);
        hasher.update(self.flat_field.as_deref().unwrap_or("").as_bytes());
        hex(&hasher.finalize())
    }

    fn targets(&self) -> Vec<Target> {
        self.tags.iter().map(|t| resolve(t)).collect()
    }

    /// List or text: decided by the first tag, never by how many items a file happens to hold.
    pub fn kind(&self) -> TagKind {
        match self.targets().first() {
            Some(Target::Physical(tag) | Target::Family0(tag)) => tag.kind,
            Some(Target::MwgKeywords) => TagKind::List,
            _ => TagKind::Text,
        }
    }

    /// Whether the field holds keywords and nothing else: each of its tags is one for keywords.
    pub fn holds_keywords(&self) -> bool {
        // What `MWG:Keywords` expands to.
        let keywords = &PHYSICAL_TAGS[..3];
        !self.tags.is_empty()
            && self.targets().iter().all(|target| match target {
                Target::Physical(tag) | Target::Family0(tag) => keywords.contains(tag),
                Target::MwgKeywords => true,
                Target::Unverified(_) => false,
            })
    }

    /// Whether one of the field's tags holds hierarchical keywords, as paths.
    pub fn holds_paths(&self) -> bool {
        self.targets().iter().any(|target| match target {
            Target::Physical(tag) | Target::Family0(tag) => tag.name == "HierarchicalSubject",
            Target::MwgKeywords | Target::Unverified(_) => false,
        })
    }

    /// What the field's `IPTC:Keywords` or `IPTC:Caption-Abstract` is in a photo whose format has no place for
    /// IPTC, a HEIC (SPEC.md §6.5): `xmp`, the XMP tag of
    /// [`in_xmp_instead`], read and written, where the field has no XMP tag. `None` where it has one: the IPTC tag
    /// is then left out, and the XMP tags are written, as ExifTool writes them.
    pub fn instead_of_iptc(&self, xmp: &'static PhysicalTag) -> Option<&'static PhysicalTag> {
        (!self.targets().iter().any(is_xmp)).then_some(xmp)
    }

    /// `Ok` when every tag of the field has a verified footprint; otherwise why the field is
    /// read-only (SPEC.md §5.3: "No imported field becomes writable until its mapping is
    /// validated").
    pub fn writable(&self) -> Result<(), Refusal> {
        if self.tags.is_empty() {
            return Err(Refusal::new(
                RefusalCode::UnverifiedMapping,
                format!("The field {} has no tag.", self.label),
            ));
        }
        let kind = self.kind();
        for target in self.targets() {
            let target_kind = match &target {
                Target::Physical(tag) | Target::Family0(tag) => tag.kind,
                Target::MwgKeywords => TagKind::List,
                Target::Unverified(why) => {
                    return Err(Refusal::new(
                        RefusalCode::UnverifiedMapping,
                        format!("The field {} is read-only: {why}.", self.label),
                    ));
                }
            };
            if target_kind != kind {
                return Err(Refusal::new(
                    RefusalCode::UnverifiedMapping,
                    format!(
                        "The field {} is read-only: it mixes list tags and text tags.",
                        self.label
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Refuses `+++` and `---` for a field with a tag that takes only certain values: there is
    /// nothing to add to such a value or to take out of it.
    pub fn refuses_action(&self, action: &EditAction) -> Option<Refusal> {
        let (EditAction::Append(_) | EditAction::Remove(_)) = action else {
            return None;
        };
        self.targets().into_iter().find_map(|target| {
            let (Target::Physical(tag) | Target::Family0(tag)) = target else {
                return None;
            };
            (!tag.allowed.is_empty()).then(|| {
                Refusal::new(
                    RefusalCode::InvalidValue,
                    format!(
                        "+++ and --- cannot be used with {}. Type one of its values: {}. Or empty the field to remove it.",
                        tag.id(),
                        tag.allowed.join(", ")
                    ),
                )
            })
        })
    }

    /// Why the EXIF tags of this field are not written in a photo of this structure, said when the edit is
    /// staged (the plan says it again before the write). `None` for a field without one.
    pub fn refusal_in_structure(&self, structure: &Structure) -> Option<Refusal> {
        let is_exif = |target: &Target| match target {
            Target::Physical(tag) | Target::Family0(tag) => tag.container == Container::Exif,
            Target::MwgKeywords | Target::Unverified(_) => false,
        };
        // The orientation of a HEIC is in the turns of its picture.
        let turns = structure.is_turned_by_properties();
        let targets = self.targets();
        let containers =
            targets
                .iter()
                .filter(|target| is_exif(target))
                .map(|target| match turns && is_orientation(target) {
                    true => Container::ItemProperties,
                    false => Container::Exif,
                });
        let containers: Vec<Container> = containers.collect();
        match containers.is_empty() {
            false => structure.refusal_for(&containers),
            true => None,
        }
    }

    /// Why this field cannot be edited in a photo that holds this: its tags have no verified
    /// footprint, or one of them is an IPTC tag with no XMP tag in its place ([`in_xmp_instead`]) and the
    /// format has no place for IPTC (a HEIC; SPEC.md §6.5, §3.7 "unsupported items stay visible"), or one of them
    /// is named by its family 0 group alone and the photo holds another tag of that family and name, which
    /// ExifTool would write too.
    pub fn refusal_in(&self, snapshot: &Snapshot, profile: &Profile) -> Option<Refusal> {
        if let Err(refusal) = self.writable() {
            return Some(refusal);
        }
        let iptc_without_place = |target: &Target| match target {
            Target::Physical(tag) | Target::Family0(tag) => {
                tag.container == Container::Iptc && in_xmp_instead(target).is_none()
            }
            Target::MwgKeywords | Target::Unverified(_) => false,
        };
        if !profile.takes_iptc && self.targets().iter().any(iptc_without_place) {
            return Some(crate::heic::no_place_for_iptc());
        }
        // Another orientation, in the XMP packet, would say something else after the write, and which of the
        // two a reader takes is not known.
        let is_exif = |target: &Target| match target {
            Target::Physical(tag) | Target::Family0(tag) => tag.container == Container::Exif,
            Target::MwgKeywords | Target::Unverified(_) => false,
        };
        let other_orientation =
            |o: &&TagOccurrence| o.family0 == "XMP" && o.tag.name.eq_ignore_ascii_case("Orientation");
        if self.targets().iter().any(is_exif)
            && let Some(other) = snapshot.occurrences.iter().find(other_orientation)
        {
            return Some(Refusal::new(
                RefusalCode::UnsupportedProfile,
                format!(
                    "This photo is not turned: it holds a second orientation ({}), which FastTagger does not write. After the turn, it would not agree with the EXIF orientation.",
                    other.tag
                ),
            ));
        }
        self.targets().into_iter().find_map(|target| {
            let Target::Family0(tag) = target else { return None };
            let other = snapshot.occurrences.iter().find(|o| is_rival(o, tag))?;
            Some(Refusal::new(
                RefusalCode::UnverifiedMapping,
                format!(
                    "The field {} is read-only in this photo: its tag {}:{} may also stand for {}, which the photo holds. A field with the tag {} can be edited.",
                    self.label,
                    tag.family0,
                    tag.name,
                    other.tag,
                    tag.id()
                ),
            ))
        })
    }
}

/// Whether this is another tag of the family and the name of `tag`, in any language. Also one
/// that ExifTool would leave as it is (a namespace it does not know): which of the two is meant
/// is not guessed.
fn is_rival(occurrence: &TagOccurrence, tag: &PhysicalTag) -> bool {
    let name = occurrence.tag.name.as_str();
    let of_the_name = match (name.get(..tag.name.len()), name.get(tag.name.len()..)) {
        (Some(start), Some(rest)) => start.eq_ignore_ascii_case(tag.name) && (rest.is_empty() || rest.starts_with('-')),
        _ => false,
    };
    of_the_name
        && occurrence.family0.eq_ignore_ascii_case(tag.family0)
        && !occurrence.tag.group.eq_ignore_ascii_case(tag.group)
}

/// An ID for a new field: its label in lower case, with `-` for what is neither a letter nor a
/// digit, and with a number at its end when another field has that ID. The ID stays when the
/// label is changed later.
pub fn new_field_id(label: &str, taken: &[&str]) -> String {
    let mut slug = String::new();
    for c in label.trim().chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let base = match slug.trim_end_matches('-') {
        "" => "field",
        slug => slug,
    };
    std::iter::once(base.to_string())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|candidate| !taken.contains(&candidate.as_str()))
        .unwrap_or_else(|| base.to_string())
}

/// The fields of a new installation (SPEC.md §5.3). FPT's own defaults are not documented, so
/// these are FastTagger's: keywords as FPT recommends them (`MWG:Keywords`, and the Lightroom
/// hierarchy with its flat list), and for the texts the XMP tags, which every file can take
/// without touching its EXIF block. A migrated installation uses its imported fields instead.
pub fn default_fields() -> Vec<FieldDefinition> {
    let field = |id: &str, label: &str, tag: &str, multiline: bool| FieldDefinition {
        id: id.to_string(),
        label: label.to_string(),
        tags: vec![tag.to_string()],
        multiline,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "default".to_string(),
    };
    vec![
        field("title", "Title", "XMP:XMP-dc:Title", false),
        field("caption", "Caption", "XMP:XMP-dc:Description", true),
        field("keywords", "Keywords", "MWG:Keywords", true),
        FieldDefinition {
            flat_field: Some("keywords".to_string()),
            ..field(
                "hierarchical-keywords",
                "Hierarchical Keywords",
                "XMP:XMP-lr:HierarchicalSubject",
                true,
            )
        },
        field("creator", "Creator", "XMP:XMP-dc:Creator", false),
        field("copyright", "Copyright", "XMP:XMP-dc:Rights", false),
        field("city", "City", "XMP:XMP-photoshop:City", false),
        field("country", "Country", "XMP:XMP-photoshop:Country", false),
    ]
}

/// Whether the IPTC digest of a file says that its IPTC block is the one the digest was made of. Of
/// several digests, the last of the file counts, as for the oracle's reader (observed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestState {
    Absent,
    Matching,
    Stale,
    /// The format has none that readers go by (PNG, HEIC): none is made, and one that is there stays.
    Unused,
}

/// The few facts of a file that decide a footprint (SPEC.md §5.4 "MetadataProfile").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub has_iptc: bool,
    /// Whether the format has a place for an IPTC block. In one that has none (HEIC), `IPTC:Keywords` is
    /// XMP keywords and `IPTC:Caption-Abstract` the XMP description ([`in_xmp_instead`]).
    pub takes_iptc: bool,
    /// Whether the picture is turned by the properties of its item and not by its EXIF orientation (a HEIC): the
    /// field Orientation is then those turns ([`HEIC_ROTATION`]).
    #[serde(default)]
    pub is_turned_by_properties: bool,
    pub digest: DigestState,
    /// Names of XMP sidecars associated with the photo. Not empty means: not editable.
    pub sidecars: Vec<String>,
    /// How many IPTC blocks the photo has that an edit writes: one mostly, and each of several with the edit
    /// (SPEC.md §10.5). Their tags are in the groups of [`iptc_group`].
    #[serde(default)]
    pub iptc_blocks: usize,
}

fn digest_tag() -> TagId {
    TagId::new("Photoshop", "IPTCDigest")
}

/// The value of `IPTC:CodedCharacterSet` that declares UTF-8 (ESC % G).
const DECLARES_UTF8: &str = "\u{1b}%G";

fn charset_tag() -> TagId {
    TagId::new("IPTC", "CodedCharacterSet")
}

/// Whether an IPTC tag other than the version of the application record (record 2) may be one of
/// that record. A name that says nothing about its record may be.
fn may_be_in_application_record(name: &str) -> bool {
    name != "ApplicationRecordVersion" && crate::iptc::record_of(name).is_none_or(|record| record == 2)
}

/// What the review says of a photo in which a field's `IPTC:Keywords` is written as XMP keywords
/// ([`in_xmp_instead`]).
pub const KEYWORDS_IN_XMP: &str = "IPTC cannot be stored in a HEIC; written as XMP keywords.";

/// What the review says of a photo in which a field's `IPTC:Caption-Abstract` is written as the XMP description
/// ([`in_xmp_instead`]).
pub const CAPTION_IN_XMP: &str = "IPTC cannot be stored in a HEIC; written as XMP description.";

/// The XMP tag that a target's IPTC tag is read and written as in a format without a place for IPTC, a HEIC, and
/// what the review says of such a photo (SPEC.md §6.5): `IPTC:Keywords` is `XMP-dc:Subject`, and
/// `IPTC:Caption-Abstract` is `XMP-dc:Description` in the default language. `None` for any other target; another
/// IPTC tag is refused there, at staging ([`FieldDefinition::refusal_in`]) and again at the write
/// (`HeicStructure::refusal_for`).
pub fn in_xmp_instead(target: &Target) -> Option<(&'static PhysicalTag, &'static str)> {
    let (Target::Physical(tag) | Target::Family0(tag)) = target else {
        return None;
    };
    let (xmp, note) = match (tag.container, tag.name) {
        (Container::Iptc, "Keywords") => (TagId::new("XMP-dc", "Subject"), KEYWORDS_IN_XMP),
        (Container::Iptc, "Caption-Abstract") => (TagId::new("XMP-dc", "Description"), CAPTION_IN_XMP),
        _ => return None,
    };
    Some((physical(&xmp)?, note))
}

/// What the oracle says about a file whose IPTC digest is not the digest of its block.
const DIGEST_NOT_CURRENT: &str = "IPTCDigest is not current. XMP may be out of sync";

fn current_digest_tag() -> TagId {
    TagId::new("File", "CurrentIPTCDigest")
}

pub fn profile(structure: &Structure, snapshot: &Snapshot, sidecars: Vec<String>) -> Profile {
    Profile {
        has_iptc: structure.has_iptc(),
        takes_iptc: structure.takes_iptc(),
        is_turned_by_properties: structure.is_turned_by_properties(),
        digest: digest_state(structure.has_digest(), snapshot),
        sidecars,
        iptc_blocks: structure.iptc_blocks(),
    }
}

/// The IPTC blocks that the tags of a snapshot name: the number of the last of their groups ([`iptc_group`]).
fn blocks_named(snapshot: &Snapshot) -> usize {
    let iptc = snapshot.occurrences.iter().filter(|o| o.family0 == "IPTC");
    iptc.filter_map(|o| iptc_block(&o.tag.group)).max().unwrap_or(0)
}

/// The profile of a photo as far as reading its fields needs it ([`read_field`]): without the
/// structure of the file, which nothing that is read depends on. `start` are the first bytes of the photo.
pub fn reading_profile(start: &[u8], snapshot: &Snapshot) -> Profile {
    Profile {
        has_iptc: snapshot.has_family("IPTC"),
        takes_iptc: inspect::takes_iptc(start),
        is_turned_by_properties: inspect::is_turned_by_properties(start),
        digest: digest_state(inspect::has_digest(start), snapshot),
        sidecars: Vec::new(),
        iptc_blocks: blocks_named(snapshot),
    }
}

fn digest_state(has_digest: bool, snapshot: &Snapshot) -> DigestState {
    if !has_digest {
        return DigestState::Unused;
    }
    let scalar = |tag: TagId| match snapshot.all(&tag).last().map(|o| &o.value) {
        Some(MetadataValue::Scalar(s)) => Some(s.clone()),
        _ => None,
    };
    match (scalar(digest_tag()), scalar(current_digest_tag())) {
        (None, _) => DigestState::Absent,
        (Some(stored), Some(current)) if stored == current => DigestState::Matching,
        (Some(_), _) => DigestState::Stale,
    }
}

/// Everything the planner needs to know about one file. It is gathered by reading; the planner
/// itself reads nothing.
#[derive(Debug, Clone)]
pub struct FileFacts {
    pub path: String,
    pub revision: VerifiedRevision,
    pub structure: Structure,
    pub snapshot: Snapshot,
    pub profile: Profile,
    /// Why the backend can write nothing in this photo, if so (SPEC.md §5.9).
    pub refusal: Option<Refusal>,
    /// The toolkit note of a backend that rewrites whole packets and signs each of them. `None`
    /// for one that edits in place.
    pub rewrites_whole_packets: Option<String>,
}

fn list_of(value: &MetadataValue) -> Option<Vec<String>> {
    match value {
        MetadataValue::Scalar(s) => Some(vec![s.clone()]),
        MetadataValue::OrderedList(items) => Some(items.clone()),
        _ => None,
    }
}

fn physical_value(snapshot: &Snapshot, tag: &PhysicalTag) -> FieldValue {
    tag_value(snapshot, tag, &tag.id())
}

/// The value of a physical tag in the group of `id`: its own, or that of an IPTC block after the first.
fn tag_value(snapshot: &Snapshot, tag: &PhysicalTag, id: &TagId) -> FieldValue {
    let Some(occurrence) = snapshot.first(id) else {
        // What is not found in a container that was not read is unknown, not missing.
        return match snapshot.not_decoded(tag.family0) {
            Some(what) => FieldValue::Unsupported(what.to_string()),
            None => FieldValue::Missing,
        };
    };
    match (tag.kind, &occurrence.value) {
        (_, MetadataValue::Unsupported(what)) => FieldValue::Unsupported(what.clone()),
        (TagKind::List, value) => match list_of(value) {
            Some(items) => FieldValue::List(items),
            None => FieldValue::Unsupported("the tag holds a structure".to_string()),
        },
        (TagKind::Text, MetadataValue::Scalar(text)) => FieldValue::Text(text.clone()),
        (TagKind::Text, _) => FieldValue::Unsupported("the tag holds more than one text".to_string()),
    }
}

/// The value of a field in a file: the value of its first tag.
pub fn read_field(field: &FieldDefinition, snapshot: &Snapshot, profile: &Profile) -> FieldValue {
    let first = field.tags.first();
    first.map_or(FieldValue::Missing, |tag| read_tag(field, tag, snapshot, profile))
}

/// The value of each tag of a field in a file, in the order of its tags. The field shows the first. In
/// a photo with several IPTC blocks, the values of the field's IPTC tags in each block after the first
/// follow ([`further_tags`]), so that `+++` and `---` change each by its own value, and a replace gives
/// each the new one, as ExifTool writes them (SPEC.md §5.6, §10.5).
pub fn read_tags(field: &FieldDefinition, snapshot: &Snapshot, profile: &Profile) -> Vec<FieldValue> {
    let read = |tag: &String| read_tag(field, tag, snapshot, profile);
    let mut values: Vec<FieldValue> = field.tags.iter().map(read).collect();
    if profile.takes_iptc {
        let further = further_tags(field, profile.iptc_blocks);
        values.extend(further.iter().map(|(tag, id)| tag_value(snapshot, tag, id)));
    }
    values
}

/// The IPTC tags of a field, in its order.
fn iptc_tags_of(field: &FieldDefinition) -> Vec<&'static PhysicalTag> {
    let tags = field.targets().into_iter().filter_map(|target| match target {
        Target::Physical(tag) | Target::Family0(tag) => Some(tag),
        Target::MwgKeywords | Target::Unverified(_) => None,
    });
    tags.filter(|tag| tag.container == Container::Iptc).collect()
}

/// The tags of a field in the IPTC blocks of a photo after the first, each by the group of its block
/// ([`iptc_group`]): of each block in its order, the field's IPTC tags in their order. `MWG:Keywords`
/// has one value, which it writes to each block ([`plan_for`]).
fn further_tags(field: &FieldDefinition, blocks: usize) -> Vec<(&'static PhysicalTag, TagId)> {
    let tags = iptc_tags_of(field);
    let of_block = |number: usize| {
        let group = iptc_group(number);
        tags.iter().map(move |tag| (*tag, TagId::new(&group, tag.name)))
    };
    (2..=blocks).flat_map(of_block).collect()
}

/// Whether a target writes XMP in a photo without IPTC (`MWG:Keywords` does).
fn is_xmp(target: &Target) -> bool {
    match target {
        Target::Physical(tag) | Target::Family0(tag) => tag.container == Container::Xmp,
        Target::MwgKeywords => true,
        Target::Unverified(_) => false,
    }
}

/// `MWG:Keywords` follows what the oracle's MWG module shows (tested against it): the IPTC
/// keywords when the file has IPTC keywords and either no XMP subject or a stale IPTC digest
/// (an application that does not know XMP changed the IPTC block last); otherwise the XMP
/// subject. In a format without IPTC, `IPTC:Keywords` and `IPTC:Caption-Abstract` are what the field writes in
/// their place ([`in_xmp_instead`]).
fn read_tag(field: &FieldDefinition, tag: &str, snapshot: &Snapshot, profile: &Profile) -> FieldValue {
    let iptc = &PHYSICAL_TAGS[2];
    let xmp = &PHYSICAL_TAGS[0];
    let target = resolve(tag);
    // A HEIC is shown turned by its picture's turns, not by its EXIF orientation.
    if profile.is_turned_by_properties && is_orientation(&target) {
        return heic_orientation(snapshot);
    }
    if !profile.takes_iptc
        && let Some((instead, _)) = in_xmp_instead(&target)
    {
        return match field.instead_of_iptc(instead) {
            Some(instead) => physical_value(snapshot, instead),
            None => {
                let first_xmp = field.tags.iter().find(|tag| is_xmp(&resolve(tag)));
                first_xmp.map_or(FieldValue::Missing, |tag| read_tag(field, tag, snapshot, profile))
            }
        };
    }
    match target {
        Target::Physical(tag) => physical_value(snapshot, tag),
        // Only another tag of the name is there: it is shown, as FPT shows it, and the field is
        // read-only in this photo.
        Target::Family0(physical) => match physical_value(snapshot, physical) {
            FieldValue::Missing => unverified_value(tag, snapshot),
            value => value,
        },
        Target::MwgKeywords => {
            let (from_iptc, from_xmp) = (physical_value(snapshot, iptc), physical_value(snapshot, xmp));
            // Which of the two counts is not known where the IPTC block was not read.
            let unknown = snapshot.not_decoded(iptc.family0).is_some();
            let iptc_first = from_iptc != FieldValue::Missing
                && (from_xmp == FieldValue::Missing || profile.digest == DigestState::Stale || unknown);
            if iptc_first { from_iptc } else { from_xmp }
        }
        Target::Unverified(_) => unverified_value(tag, snapshot),
    }
}

/// The value of a tag of a group that FastTagger does not read: a composite, a tag of a maker note
/// or of another structure, what the file system says. It is unknown, which is not missing (SPEC.md
/// §10.2).
const NOT_READ: &str = "FastTagger does not read this tag";

/// A best-effort display value for a tag FastTagger does not write: the first occurrence whose
/// name (and groups, as far as they are given) match.
fn unverified_value(tag: &str, snapshot: &Snapshot) -> FieldValue {
    let parts: Vec<&str> = tag.trim().split(':').map(str::trim).collect();
    let Some((name, groups)) = parts.split_last() else {
        return FieldValue::Missing;
    };
    let matches = |o: &&TagOccurrence| {
        o.tag.name.eq_ignore_ascii_case(name)
            && !o.is_derived()
            && groups
                .iter()
                .all(|g| o.family0.eq_ignore_ascii_case(g) || o.tag.group.eq_ignore_ascii_case(g))
    };
    // The containers in which a tag of this name would be: those that its groups name, or any.
    const CONTAINERS: [(&str, &[&str]); 4] = [
        ("EXIF", &["EXIF", "IFD", "GPS", "Interop"]),
        ("IPTC", &["IPTC"]),
        ("Photoshop", &["Photoshop"]),
        ("XMP", &["XMP"]),
    ];
    let may_be_in = |starts: &[&str]| {
        let named = |group: &&str| {
            let is_start = |start: &&str| group.get(..start.len()).is_some_and(|g| g.eq_ignore_ascii_case(start));
            starts.iter().any(is_start)
        };
        groups.is_empty() || groups.iter().any(named)
    };
    let unknown = || {
        let mut containers = CONTAINERS.iter().filter(|(_, starts)| may_be_in(starts)).peekable();
        match containers.peek() {
            None => Some(NOT_READ),
            Some(_) => containers.find_map(|(family0, _)| snapshot.not_decoded(family0)),
        }
    };
    match snapshot.occurrences.iter().find(matches).map(|o| &o.value) {
        None => match unknown() {
            Some(what) => FieldValue::Unsupported(what.to_string()),
            None => FieldValue::Missing,
        },
        Some(MetadataValue::Scalar(text)) => FieldValue::Text(text.clone()),
        Some(MetadataValue::OrderedList(items)) => FieldValue::List(items.clone()),
        Some(MetadataValue::Structured(_)) => FieldValue::Unsupported("the tag holds a structure".to_string()),
        Some(MetadataValue::Unsupported(what)) => FieldValue::Unsupported(what.clone()),
    }
}

/// How a field's value is shown and typed: a list as `a; b;` (FPT shows the trailing semicolon).
pub fn display(value: &FieldValue) -> String {
    match value {
        FieldValue::Missing => String::new(),
        FieldValue::Text(text) => text.clone(),
        FieldValue::List(items) => items
            .iter()
            .map(|i| format!("{i}; "))
            .collect::<String>()
            .trim_end()
            .to_string(),
        FieldValue::Unsupported(what) => format!("({what})"),
    }
}

/// One space for each line break: CR LF counts as one break, a lone CR or LF as one each (as in
/// FPT, where a line break never reaches the file).
pub(crate) fn line_breaks_to_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push(' ');
            }
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn clean_items(text: &str) -> Vec<String> {
    text.split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Refuses a text that can be no value: the mixed-value marker is a display state, and a NUL
/// character can be stored nowhere.
fn check_text(text: &str) -> Result<(), Refusal> {
    if text.contains(MULTIPLE_VALUES) {
        return Err(Refusal::new(
            RefusalCode::InvalidValue,
            format!("{MULTIPLE_VALUES} is not a value. Type a new value, or +++ to append, or --- to remove."),
        ));
    }
    if text.contains('\0') {
        return Err(Refusal::new(
            RefusalCode::InvalidValue,
            "A value cannot hold a NUL character.",
        ));
    }
    Ok(())
}

/// Turns what the user typed into an action (FPT's Change, Append and Remove, SPEC.md §3.6): `+++` appends,
/// `---` removes, anything else replaces, and an emptied field clears. Each line break (CR LF, CR
/// or LF) becomes one space, then the entry is trimmed. The mixed-value marker is refused: it is a
/// display state, not a value.
pub fn parse_entry(text: &str, kind: TagKind) -> Result<EditAction, Refusal> {
    let text = line_breaks_to_spaces(text);
    let text = text.trim();
    check_text(text)?;
    let values = |rest: &str| match kind {
        TagKind::List => clean_items(rest),
        TagKind::Text => Some(rest.trim().to_string())
            .filter(|t| !t.is_empty())
            .into_iter()
            .collect(),
    };
    let needs_value = |items: Vec<String>, what: &str| {
        if items.is_empty() {
            Err(Refusal::new(
                RefusalCode::InvalidValue,
                format!("Type what to {what} after the prefix."),
            ))
        } else {
            Ok(items)
        }
    };
    if let Some(rest) = text.strip_prefix("+++") {
        return Ok(EditAction::Append(needs_value(values(rest), "append")?));
    }
    if let Some(rest) = text.strip_prefix("---") {
        return Ok(EditAction::Remove(needs_value(values(rest), "remove")?));
    }
    let items = values(text);
    Ok(match (kind, items.is_empty()) {
        (_, true) => EditAction::Clear,
        (TagKind::List, false) => EditAction::Set(FieldValue::List(dedupe(items))),
        (TagKind::Text, false) => EditAction::Set(FieldValue::Text(text.to_string())),
    })
}

/// Refuses an action with a value that no entry can hold ([`parse_entry`]). Taking such a value out
/// of a photo is allowed.
pub fn check_values(action: &EditAction) -> Result<(), Refusal> {
    let values = match action {
        EditAction::Set(FieldValue::Text(text)) => std::slice::from_ref(text),
        EditAction::Set(FieldValue::List(items)) | EditAction::Append(items) => items.as_slice(),
        EditAction::Set(_) | EditAction::Remove(_) | EditAction::Clear => &[],
    };
    values.iter().try_for_each(|value| check_text(value))
}

/// An action as the user would type it (the reverse of [`parse_entry`]), for the Pending Changes
/// table: `+++a; b`, `---a`, `a; b;`, a text, or nothing for a cleared field.
pub fn entry_text(action: &EditAction) -> String {
    let list = |items: &[String]| items.join("; ");
    match action {
        EditAction::Clear | EditAction::Set(FieldValue::Missing | FieldValue::Unsupported(_)) => String::new(),
        EditAction::Set(value) => display(value),
        EditAction::Append(items) => format!("+++{}", list(items)),
        EditAction::Remove(items) => format!("---{}", list(items)),
    }
}

pub(crate) fn dedupe(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

/// Expands abbreviations in what was typed (FPT's abbreviations, SPEC.md §3.2). A word that stands between
/// white space (the start and the end of the text count as white space) and is exactly an
/// abbreviation is replaced by its expansion; `abc` is not touched by the abbreviation `a`.
/// An expansion is not expanded again, and a `+++` or `---` prefix is not part of the first
/// word.
pub fn expand_abbreviations(text: &str, table: &[(String, String)]) -> String {
    let prefix = ["+++", "---"]
        .into_iter()
        .find(|prefix| text.trim_start().starts_with(prefix))
        .unwrap_or("");
    let lead = text.len() - text.trim_start().len();
    let rest = &text[lead + prefix.len()..];
    let mut expanded = format!("{}{prefix}", &text[..lead]);
    let mut word = String::new();
    let finish = |word: &mut String, expanded: &mut String| {
        let expansion = table.iter().find(|(short, _)| short == word).map(|(_, long)| long);
        expanded.push_str(expansion.map_or(word.as_str(), String::as_str));
        word.clear();
    };
    for c in rest.chars() {
        if c.is_whitespace() {
            finish(&mut word, &mut expanded);
            expanded.push(c);
        } else {
            word.push(c);
        }
    }
    finish(&mut word, &mut expanded);
    expanded
}

/// What an action on a hierarchical field finds in a photo, and what it leaves there, for
/// [`flat_actions`]. Each value is the one of one tag.
#[derive(Clone, Copy)]
pub struct PathChange<'a> {
    /// The hierarchical field, just before the action and just after it.
    pub held: &'a [FieldValue],
    pub after: &'a [FieldValue],
    /// The other hierarchical fields of the same flat field.
    pub others: &'a [FieldValue],
    /// The flat field, just before the action.
    pub flat: &'a [FieldValue],
    /// What the photo holds on disk in the flat field, and in all of its hierarchical fields.
    pub flat_on_disk: &'a [FieldValue],
    pub paths_on_disk: &'a [FieldValue],
}

/// What goes to the flat keyword field when its hierarchical field is edited, in one photo
/// (SPEC.md §7.3):
///
/// - The single keywords of the paths that the action takes out leave the flat field, but those
///   that a path that stays in the photo holds. A flat keyword that comes from no path stays: also
///   one of the same name that the photo held on disk when no path there held it.
/// - The single keywords of the paths that the field did not hold come in. A path that it held
///   brings in nothing, so a chooser that nobody touched changes nothing, as in FPT.
pub fn flat_actions(change: &PathChange) -> Vec<EditAction> {
    let all = |values: &[FieldValue]| -> Vec<String> {
        let items = values.iter().flat_map(|value| match value {
            FieldValue::List(items) => items.as_slice(),
            FieldValue::Text(text) => std::slice::from_ref(text),
            FieldValue::Missing | FieldValue::Unsupported(_) => &[],
        });
        dedupe(items.cloned().collect())
    };
    let without = |items: Vec<String>, other: &[String]| -> Vec<String> {
        items.into_iter().filter(|item| !other.contains(item)).collect()
    };
    let flatten = |paths: &[String]| crate::keywords::flatten(paths);
    let (held, after, others) = (all(change.held), all(change.after), all(change.others));
    // What the photo holds in another way is not known to be gone.
    let paths = || change.held.iter().chain(change.after).chain(change.others);
    let unknown = paths().any(|value| matches!(value, FieldValue::Unsupported(_)));
    let mut gone = if unknown {
        Vec::new()
    } else {
        flatten(&without(held.clone(), &after))
    };
    gone = without(gone, &flatten(&after));
    gone = without(gone, &flatten(&others));
    let of_no_path = without(all(change.flat_on_disk), &flatten(&all(change.paths_on_disk)));
    gone = without(gone, &of_no_path);
    // A Remove that matches nothing would still drop repeats, as in FPT.
    let flat = all(change.flat);
    gone.retain(|keyword| flat.contains(keyword));
    let new = flatten(&without(after, &held));
    let mut actions = Vec::new();
    if !gone.is_empty() {
        actions.push(EditAction::Remove(gone));
    }
    if !new.is_empty() {
        actions.push(EditAction::Append(new));
    }
    actions
}

/// Applies one action to a file's own value of a field, which is the one of its first tag
/// (FPT's Append and Remove, SPEC.md §3.6). An append or remove works on *this* file's value, never on a
/// mix of the selection.
pub fn apply(action: &EditAction, current: &FieldValue, field: &FieldDefinition) -> Result<FieldValue, Refusal> {
    let first = field.targets().into_iter().next();
    let drops_repeats = first.is_some_and(|target| target.remove_drops_repeats());
    apply_to(action, current, field, drops_repeats)
}

/// Applies one action to the values of a field's tags (see [`read_tags`]): `+++` and `---` to each
/// tag's own value, so that no value is lost, and a replace gives all of them the new one
/// (SPEC.md §3.6, §5.6; FPT computes them from the first tag alone: an `INTENTIONAL_DIFFERENCE`).
/// A replace by what the field shows changes nothing.
pub fn apply_to_tags(
    action: &EditAction,
    current: &[FieldValue],
    field: &FieldDefinition,
) -> Result<Vec<FieldValue>, Refusal> {
    let Some(shown) = current.first() else {
        return Ok(Vec::new());
    };
    match action {
        EditAction::Set(_) | EditAction::Clear => {
            let after = apply(action, shown, field)?;
            Ok(if after == *shown {
                current.to_vec()
            } else {
                vec![after; current.len()]
            })
        }
        EditAction::Append(_) | EditAction::Remove(_) => {
            // The values of the further IPTC blocks follow, each block with the field's IPTC tags.
            let further = iptc_tags_of(field).into_iter().map(Target::Physical).cycle();
            let tags = field.targets().into_iter().chain(further).zip(current);
            tags.map(|(target, own)| apply_to(action, own, field, target.remove_drops_repeats()))
                .collect()
        }
    }
}

fn apply_to(
    action: &EditAction,
    current: &FieldValue,
    field: &FieldDefinition,
    drops_repeats: bool,
) -> Result<FieldValue, Refusal> {
    let uneditable = |what: &str| {
        Refusal::new(
            RefusalCode::InvalidValue,
            format!("The stored value cannot be changed this way: {what}."),
        )
    };
    let normal = |value: FieldValue| match value {
        FieldValue::List(items) if items.is_empty() => FieldValue::Missing,
        FieldValue::Text(text) if text.is_empty() => FieldValue::Missing,
        other => other,
    };
    match (action, field.kind()) {
        (EditAction::Clear, _) | (EditAction::Set(FieldValue::Missing), _) => Ok(FieldValue::Missing),
        (EditAction::Set(FieldValue::List(items)), TagKind::List) => Ok(normal(FieldValue::List(items.clone()))),
        (EditAction::Set(FieldValue::Text(text)), TagKind::Text) => Ok(normal(FieldValue::Text(text.clone()))),
        (EditAction::Set(_), _) => Err(uneditable("the new value does not fit the field")),
        (EditAction::Append(items), TagKind::List) => match current {
            FieldValue::Missing => Ok(normal(FieldValue::List(dedupe(items.clone())))),
            FieldValue::List(old) => Ok(FieldValue::List(dedupe(old.iter().chain(items).cloned().collect()))),
            FieldValue::Unsupported(what) => Err(uneditable(what)),
            FieldValue::Text(_) => Err(uneditable("it is not a list")),
        },
        (EditAction::Remove(items), TagKind::List) => match current {
            FieldValue::Missing => Ok(FieldValue::Missing),
            FieldValue::List(old) => {
                let left: Vec<String> = old.iter().filter(|o| !items.contains(o)).cloned().collect();
                Ok(normal(FieldValue::List(if drops_repeats {
                    dedupe(left)
                } else {
                    left
                })))
            }
            FieldValue::Unsupported(what) => Err(uneditable(what)),
            FieldValue::Text(_) => Err(uneditable("it is not a list")),
        },
        (EditAction::Append(items), TagKind::Text) => {
            let addition = items.join(" ");
            match current {
                FieldValue::Missing => Ok(normal(FieldValue::Text(addition))),
                FieldValue::Text(old) => Ok(FieldValue::Text(format!("{old} {addition}"))),
                FieldValue::Unsupported(what) => Err(uneditable(what)),
                FieldValue::List(_) => Err(uneditable("it is not a text")),
            }
        }
        (EditAction::Remove(items), TagKind::Text) => match current {
            FieldValue::Missing => Ok(FieldValue::Missing),
            FieldValue::Text(old) => {
                let mut text = old.clone();
                for item in items {
                    text = text.replace(item.as_str(), "");
                }
                Ok(normal(FieldValue::Text(text.trim().to_string())))
            }
            FieldValue::Unsupported(what) => Err(uneditable(what)),
            FieldValue::List(_) => Err(uneditable("it is not a text")),
        },
    }
}

/// One staged operation as the planner needs it (the store keeps more).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedOperation {
    pub id: String,
    pub field_id: String,
    pub field_fingerprint: String,
    pub action: EditAction,
}

/// What a write does to one physical tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Effect {
    pub tag: TagId,
    pub container: Container,
    pub kind: TagKind,
    /// The tag's value after the write: its items (one for a text), or `None` to delete it.
    pub value: Option<Vec<String>>,
    /// The value in the source file, for the before/after view.
    pub before: Option<Vec<String>>,
    /// The labels of the fields that cause this effect.
    pub fields: Vec<String>,
}

/// A language or a type of a value in the XMP packet, which is a tag of its own (see [`NoteOf`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub tag: TagId,
    /// Where in the file it is.
    pub path: String,
    pub value: MetadataValue,
    pub of: NoteOf,
}

/// The complete permitted change of one write (SPEC.md §5.5 "WriteFootprint"). Everything that
/// is not named here must be the same after the write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Footprint {
    pub version: u32,
    pub effects: Vec<Effect>,
    /// The languages and the types that the values of the effects' tags have after the write: those
    /// of the values that stay, each at its value. The others go with their values, and none is new.
    pub notes: Vec<Note>,
    /// Write a new IPTC digest (an edit of `MWG:Keywords` that writes IPTC, where the photo's digest
    /// is not stale). Of several digests the native writer renews each; the oracle leaves one.
    pub renew_digest: bool,
    /// The IPTC block may get a declaration that its text is UTF-8 (`1:90`): it has none, and its
    /// text is edited, or the block is new (SPEC.md §10.5). The native writer does it; the oracle
    /// leaves the block undeclared.
    pub declare_utf8: bool,
    /// The edit removes the last tag of the IPTC application record, so the version of that record
    /// may go too while the block stays (the oracle's writer; the native one keeps it).
    pub empties_application_record: bool,
    /// The IPTC digest matches, the block changes, and no effect renews the digest: it stays as it
    /// is and no longer fits. That is how a program that only writes IPTC tags leaves it, and what
    /// tells the readers of the MWG rules that the IPTC tags are newer than the XMP packet.
    pub outdates_digest: bool,
    /// The metadata containers that may change, appear or disappear.
    pub containers: Vec<Container>,
    /// The expected side effects, in words, for the review.
    pub side_effects: Vec<String>,
    /// What the edit may make wrong in the file although it changes no byte of it, in words, for the
    /// review (SPEC.md §6.1). The check after the write holds the file against it.
    #[serde(default)]
    pub risks: Vec<String>,
}

impl Footprint {
    /// A write that changes nothing.
    pub fn nothing() -> Footprint {
        Footprint {
            version: FOOTPRINT_VERSION,
            effects: Vec::new(),
            notes: Vec::new(),
            renew_digest: false,
            declare_utf8: false,
            empties_application_record: false,
            outdates_digest: false,
            containers: Vec::new(),
            side_effects: Vec::new(),
            risks: Vec::new(),
        }
    }
}

/// What a field shows before and after a write: the value of its first tag. It is the same where
/// only another tag of the field changes (the effects say which).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldChange {
    pub field_id: String,
    pub label: String,
    pub before: FieldValue,
    pub after: FieldValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum PlanState {
    /// The file will be written.
    Change,
    /// The file already holds what the operations ask for. No transaction, no backup.
    NoOp,
    Refused(Refusal),
    Conflict(Conflict),
}

/// What all staged operations of one file amount to (SPEC.md §5.6 "ChangeSet", §5.7 "MetadataPatch").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub path: String,
    pub source: VerifiedRevision,
    pub operation_ids: Vec<String>,
    pub changes: Vec<FieldChange>,
    pub footprint: Footprint,
    pub state: PlanState,
}

fn refuse(code: RefusalCode, message: String) -> PlanState {
    PlanState::Refused(Refusal::new(code, message))
}

/// The values of a field's tags before and after the staged operations of one file.
struct Projected<'a> {
    field: &'a FieldDefinition,
    before: Vec<FieldValue>,
    after: Vec<FieldValue>,
    /// A replace gave all tags one value (the operations after it may have changed it again).
    replaced: bool,
}

impl Projected<'_> {
    /// Replaced by what the field shows anyway, in one step or in several, is no change.
    fn is_changed(&self) -> bool {
        // Turned back to how it was: a photo without an orientation is shown as one with the first.
        let upright = [FieldValue::Text("1".to_string())];
        if self.field.id == ORIENTATION_FIELD && self.before == [FieldValue::Missing] && self.after == upright {
            return false;
        }
        if self.replaced {
            self.before.first() != self.after.first()
        } else {
            self.before != self.after
        }
    }
}

/// Builds the plan of one file from its facts, the current field definitions and its staged
/// operations in staging order.
pub fn plan_for(facts: &FileFacts, fields: &[FieldDefinition], operations: &[PlannedOperation]) -> Plan {
    let mut plan = Plan {
        path: facts.path.clone(),
        source: facts.revision.clone(),
        operation_ids: operations.iter().map(|o| o.id.clone()).collect(),
        changes: Vec::new(),
        footprint: Footprint::nothing(),
        state: PlanState::NoOp,
    };

    // The semantic result: one final value per tag of a field, each operation applied to this
    // file's own projected values.
    let mut values: Vec<Projected> = Vec::new();
    for operation in operations {
        let Some(field) = field_by_id(fields, &operation.field_id) else {
            plan.state = PlanState::Conflict(Conflict::new(
                ConflictCode::FieldDefinitionChanged,
                "The field of a staged edit no longer exists. Review the edit: discard it, or stage it again.",
            ));
            return plan;
        };
        if field.fingerprint() != operation.field_fingerprint {
            plan.state = PlanState::Conflict(Conflict::new(
                ConflictCode::FieldDefinitionChanged,
                format!(
                    "The tags of the field {} changed after this edit was staged. Review the edit: discard it, or stage it again.",
                    field.label
                ),
            ));
            return plan;
        }
        let refusal = field.refusal_in(&facts.snapshot, &facts.profile);
        if let Some(refusal) = refusal.or_else(|| field.refuses_action(&operation.action)) {
            plan.state = PlanState::Refused(refusal);
            return plan;
        }
        let at = match values.iter().position(|v| v.field.id == field.id) {
            Some(at) => at,
            None => {
                let before = read_tags(field, &facts.snapshot, &facts.profile);
                values.push(Projected {
                    field,
                    after: before.clone(),
                    before,
                    replaced: false,
                });
                values.len() - 1
            }
        };
        let Some(entry) = values.get_mut(at) else { continue };
        match apply_to_tags(&operation.action, &entry.after, field) {
            Ok(after) => {
                let replaces = matches!(operation.action, EditAction::Set(_) | EditAction::Clear);
                entry.replaced |= replaces && after != entry.after;
                entry.after = after;
            }
            Err(refusal) => {
                plan.state = PlanState::Refused(refusal);
                return plan;
            }
        }
    }

    // The physical result: the changed tags of every changed field, composites expanded for this
    // file. A replace writes all tags of the field. Of several IPTC blocks, each has its tags.
    let blocks = if facts.profile.takes_iptc {
        facts.profile.iptc_blocks
    } else {
        0
    };
    let mut effects: Vec<Effect> = Vec::new();
    // A field's IPTC keywords or caption are XMP in this photo, which the review says.
    let mut in_xmp: Vec<&'static str> = Vec::new();
    for projected in &values {
        let Projected {
            field, before, after, ..
        } = projected;
        if !projected.is_changed() {
            continue;
        }
        plan.changes.push(FieldChange {
            field_id: field.id.clone(),
            label: field.label.clone(),
            before: before.first().cloned().unwrap_or(FieldValue::Missing),
            after: after.first().cloned().unwrap_or(FieldValue::Missing),
        });
        // The field's tags, and those of each IPTC block after the first ([`read_tags`]).
        let further = further_tags(field, blocks).into_iter();
        let further = further.map(|(tag, id)| (Target::Physical(tag), Some(id)));
        let slots = field.targets().into_iter().map(|target| (target, None)).chain(further);
        let mut wanted: Vec<(&'static PhysicalTag, TagId, Option<Vec<String>>)> = Vec::new();
        for (((target, id), before), after) in slots.zip(before).zip(after) {
            if before == after && !projected.replaced {
                continue;
            }
            let value = match after {
                FieldValue::Missing => None,
                FieldValue::List(items) => Some(items.clone()),
                FieldValue::Text(text) => Some(vec![text.clone()]),
                FieldValue::Unsupported(_) => None,
            };
            // A HEIC is turned by the rotation of its picture, which keeps its mirror.
            if facts.profile.is_turned_by_properties && is_orientation(&target) {
                let Some(angle) = heic_rotation_for(&facts.snapshot, after) else {
                    plan.state = refuse(
                        RefusalCode::InvalidValue,
                        "A HEIC is turned and never mirrored: its new orientation must show its picture as it is now, turned by quarters.".to_string(),
                    );
                    return plan;
                };
                wanted.push((&HEIC_ROTATION, HEIC_ROTATION.id(), Some(vec![angle.to_string()])));
                continue;
            }
            // A format without a place for IPTC: its IPTC keywords and caption are XMP (SPEC.md §6.5).
            if !facts.profile.takes_iptc
                && let Some((instead, note)) = in_xmp_instead(&target)
            {
                if !in_xmp.contains(&note) {
                    in_xmp.push(note);
                }
                let instead = field.instead_of_iptc(instead);
                wanted.extend(instead.map(|instead| (instead, instead.id(), value)));
                continue;
            }
            match target {
                Target::Physical(tag) | Target::Family0(tag) => {
                    wanted.push((tag, id.unwrap_or_else(|| tag.id()), value))
                }
                Target::MwgKeywords => {
                    let (xmp, iptc) = (&PHYSICAL_TAGS[0], &PHYSICAL_TAGS[2]);
                    wanted.push((xmp, xmp.id(), value.clone()));
                    // Without an IPTC block, keywords create one, as FPT does; there is nothing to
                    // remove from a block that is not there (SPEC.md §5.5). In a format that has no
                    // place for one, they are the XMP tag alone. The one value of the composite goes
                    // into each block.
                    if facts.structure.takes_iptc() && (facts.profile.has_iptc || value.is_some()) {
                        for number in 1..=blocks.max(1) {
                            wanted.push((iptc, TagId::new(&iptc_group(number), iptc.name), value.clone()));
                        }
                        let stays = matches!(facts.profile.digest, DigestState::Stale | DigestState::Unused);
                        plan.footprint.renew_digest |= !stays;
                    }
                }
                Target::Unverified(_) => {}
            }
        }
        for (tag, id, value) in wanted {
            let before = match tag_value(&facts.snapshot, tag, &id) {
                FieldValue::List(items) => Some(items),
                FieldValue::Text(text) => Some(vec![text]),
                _ => None,
            };
            match effects.iter_mut().find(|e| e.tag == id) {
                // The same target with the same value: one effect.
                Some(existing) if existing.value == value => existing.fields.push(field.label.clone()),
                // The field names the tag twice, as a composite and by itself, and they differ.
                Some(existing) if existing.fields.contains(&field.label) => {
                    plan.state = refuse(
                        RefusalCode::IncompatibleEffects,
                        format!(
                            "The field {} names the tag {} more than once, and this edit would write different values to it. Replace the whole value.",
                            field.label, id
                        ),
                    );
                    return plan;
                }
                Some(existing) => {
                    plan.state = refuse(
                        RefusalCode::IncompatibleEffects,
                        format!(
                            "The fields {} and {} both write the tag {}, with different values. Change one of them so that they agree.",
                            existing.fields.join(", "),
                            field.label,
                            id
                        ),
                    );
                    return plan;
                }
                None => effects.push(Effect {
                    tag: id,
                    container: tag.container,
                    kind: tag.kind,
                    value: value.clone(),
                    before,
                    fields: vec![field.label.clone()],
                }),
            }
        }
    }
    if effects.is_empty() {
        return plan;
    }
    effects.sort_by(|a, b| a.tag.cmp(&b.tag));
    let mut containers: Vec<Container> = effects.iter().map(|e| e.container).collect();
    containers.sort();
    containers.dedup();
    plan.footprint.effects = effects;
    plan.footprint.containers = containers;
    plan.footprint.notes = notes_after(&plan.footprint.effects, &facts.snapshot);
    let iptc = iptc_after(&plan.footprint, &facts.snapshot);
    // Each block that is edited and declares nothing (of several, each is UTF-8: the JpegInspector refuses
    // others).
    let after = blocks_after(&plan.footprint, &facts.snapshot);
    let undeclared = |group: &str| facts.snapshot.first(&TagId::new(group, &charset_tag().name)).is_none();
    let edited_undeclared = after
        .iter()
        .any(|(group, after)| *after == IptcAfter::Edited && undeclared(group));
    let becomes_utf8 = stays_in(&facts.structure, &plan.footprint.effects).is_none();
    plan.footprint.declare_utf8 = edited_undeclared && becomes_utf8;
    plan.footprint.empties_application_record = after.iter().any(|(group, after)| {
        *after != IptcAfter::Unchanged && empties_application_record(&plan.footprint, &facts.snapshot, group)
    });
    plan.footprint.outdates_digest =
        iptc != IptcAfter::Unchanged && !plan.footprint.renew_digest && facts.profile.digest == DigestState::Matching;
    plan.footprint.side_effects = side_effects(&plan.footprint, facts, iptc);
    plan.footprint
        .side_effects
        .extend(in_xmp.into_iter().map(str::to_string));
    // Several segments may have the same to say. It is said once.
    for said in facts
        .structure
        .risks_for(&plan.footprint.containers)
        .iter()
        .map(Risk::sentence)
    {
        if !plan.footprint.risks.contains(&said) {
            plan.footprint.risks.push(said);
        }
    }
    plan.state = match check(facts, &plan.footprint) {
        Some(refusal) => PlanState::Refused(refusal),
        None => PlanState::Change,
    };
    plan
}

/// The languages and the types of values in a snapshot.
fn value_notes(snapshot: &Snapshot) -> impl Iterator<Item = Note> + '_ {
    snapshot.occurrences.iter().filter_map(|o| {
        Some(Note {
            tag: o.tag.clone(),
            path: o.path.clone(),
            value: o.value.clone(),
            of: o.note_of.clone()?,
        })
    })
}

/// Whether an effect is about the value that a note is of.
fn is_edited(effects: &[Effect], note: &NoteOf) -> bool {
    effects.iter().any(|e| e.tag.same_as(&note.tag))
}

/// Which item of a list each of its planned items is: one that stays where it is, in the order of
/// the list; or one with a note that gets another place, and takes its notes along; or none of them.
fn origins(before: &[String], planned: &[String], noted: &[usize]) -> Vec<Option<usize>> {
    let mut at = 0;
    let stays = |value: &String| {
        let found = before.get(at..)?.iter().position(|old| old == value)?;
        at += found + 1;
        Some(at - 1)
    };
    let mut origins: Vec<Option<usize>> = planned.iter().map(stays).collect();
    let mut left: Vec<usize> = noted.to_vec();
    left.retain(|n| !origins.contains(&Some(*n)));
    for (origin, value) in origins.iter_mut().zip(planned) {
        if origin.is_none() {
            let back = left.iter().position(|n| before.get(*n) == Some(value));
            *origin = back.map(|n| left.remove(n));
        }
    }
    origins
}

/// What the edits leave of the notes of the values that they edit (see [`Footprint::notes`]).
pub(crate) fn notes_after(effects: &[Effect], snapshot: &Snapshot) -> Vec<Note> {
    let mut after = Vec::new();
    for effect in effects {
        let is_its_own = |note: &Note| effect.tag.same_as(&note.of.tag);
        let its_own: Vec<Note> = value_notes(snapshot).filter(is_its_own).collect();
        // Without a value there is nothing left that a note could be of.
        let planned = effect.value.as_deref().unwrap_or(&[]);
        if its_own.is_empty() || planned.is_empty() {
            continue;
        }
        let stored = snapshot.first(&effect.tag).and_then(|o| list_of(&o.value));
        let before = stored.unwrap_or_default();
        let mut noted: Vec<usize> = its_own.iter().filter_map(|note| note.of.item).collect();
        noted.dedup();
        let origins = match (effect.kind, before.len()) {
            // The one text takes another value where it stands.
            (TagKind::Text, 1) => vec![Some(0)],
            _ => origins(&before, planned, &noted),
        };
        for note in its_own {
            let item = match note.of.item {
                None => None,
                // With its item, or with nothing.
                was => match origins.iter().position(|origin| *origin == was) {
                    None => continue,
                    is => is,
                },
            };
            let of = NoteOf { item, ..note.of };
            after.push(Note { of, ..note });
        }
    }
    after
}

/// The tags of the notes that go with their values.
fn gone_notes(footprint: &Footprint, snapshot: &Snapshot) -> BTreeSet<TagId> {
    let before = value_notes(snapshot).filter(|note| is_edited(&footprint.effects, &note.of));
    let mut before: Vec<TagId> = before.map(|note| note.tag).collect();
    for note in &footprint.notes {
        if let Some(n) = before.iter().position(|tag| *tag == note.tag) {
            before.swap_remove(n);
        }
    }
    before.into_iter().collect()
}

/// The coding of the photo's IPTC text where it is not UTF-8 and stays so with these effects. Such a
/// block takes only characters whose code is known there ([`has_known_code`]), and what a tag holds
/// stays as it is. `None` where the values are written as UTF-8: also to a block of an older code
/// page in which no text of unknown characters stays (SPEC.md §10.5).
fn stays_in(structure: &Structure, effects: &[Effect]) -> Option<IptcText> {
    let text = structure.iptc_text()?;
    let stays = match text {
        IptcText::DeclaredUtf8 | IptcText::Ascii | IptcText::UndeclaredUtf8 => false,
        IptcText::Legacy8Bit => {
            let mut iptc = effects.iter().filter(|e| e.container == Container::Iptc);
            structure.keeps_iptc_text_beyond_ascii(effects)
                || iptc.any(|e| {
                    e.value
                        .iter()
                        .flatten()
                        .any(|item| is_only_shown(text, effects, e, item))
                })
        }
        IptcText::DeclaredLatin1 | IptcText::DeclaredOther | IptcText::DeclaredUnknown => true,
    };
    stays.then_some(text)
}

/// Whether the code of every character of a text is known in an IPTC block with this coding, which
/// is not UTF-8.
fn has_known_code(text: IptcText, item: &str) -> bool {
    let of_latin_1 = |c: char| text == IptcText::DeclaredLatin1 && ('\u{a0}'..='\u{ff}').contains(&c);
    item.chars().all(|c| c.is_ascii() || of_latin_1(c))
}

fn holds(value: Option<&Vec<String>>, item: &str) -> bool {
    value.is_some_and(|items| items.iter().any(|held| held == item))
}

/// Whether nothing but the reading of an IPTC tag, whose characters nobody knows, says that the
/// photo holds this value: an XMP tag of the same field does not hold it.
fn is_only_shown(text: IptcText, effects: &[Effect], iptc: &Effect, item: &str) -> bool {
    let confirms = |e: &Effect| {
        let of_the_field = e.fields.iter().any(|field| iptc.fields.contains(field));
        e.container == Container::Xmp && of_the_field && holds(e.before.as_ref(), item)
    };
    !has_known_code(text, item) && holds(iptc.before.as_ref(), item) && !effects.iter().any(confirms)
}

/// Why a value cannot be written to a photo whose IPTC block stays in this coding: it would be a
/// guess (SPEC.md §10.5).
fn would_be_a_guess(text: IptcText, effects: &[Effect], effect: &Effect, item: &str) -> Option<Refusal> {
    if has_known_code(text, item) {
        return None;
    }
    let reason = match (effect.container, text) {
        // What the tag holds stays as it is there.
        (Container::Iptc, _) if holds(effect.before.as_ref(), item) => return None,
        (Container::Iptc, IptcText::Legacy8Bit) => format!(
            "its IPTC text is in an older 8-bit code page that the photo does not name. \"{item}\" is not plain ASCII, so its bytes there would be a guess"
        ),
        (Container::Iptc, IptcText::DeclaredLatin1) => {
            format!("its IPTC block declares the character set ISO 8859-1, which cannot hold \"{item}\"")
        }
        (Container::Iptc, _) => format!(
            "its IPTC block declares a character set that FastTagger does not write. \"{item}\" is not plain ASCII"
        ),
        _ => {
            let shown_by = |e: &Effect| {
                let of_the_field = e.fields.iter().any(|field| effect.fields.contains(field));
                of_the_field && is_only_shown(text, effects, e, item)
            };
            if !effects.iter().any(shown_by) {
                return None;
            }
            format!(
                "\"{item}\" is how FastTagger shows a text of its IPTC block, whose character set is not known. Writing it to {} would be a guess",
                effect.tag
            )
        }
    };
    Some(Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only for this edit: {reason}."),
    ))
}

/// What the IPTC effects of a footprint do to the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IptcAfter {
    /// Nothing is planned there, or the tags hold it already.
    Unchanged,
    Edited,
    /// Nothing but the record versions and a UTF-8 declaration is left, so the block goes.
    Emptied,
}

/// What the IPTC effects of a footprint do to the photo's IPTC blocks together: unchanged where each stays
/// as it is, emptied where each goes.
fn iptc_after(footprint: &Footprint, snapshot: &Snapshot) -> IptcAfter {
    let blocks: Vec<IptcAfter> = blocks_after(footprint, snapshot)
        .into_iter()
        .map(|(_, after)| after)
        .collect();
    if blocks.iter().all(|after| *after == IptcAfter::Unchanged) {
        IptcAfter::Unchanged
    } else if blocks.iter().all(|after| *after == IptcAfter::Emptied) {
        IptcAfter::Emptied
    } else {
        IptcAfter::Edited
    }
}

/// The groups of the IPTC blocks of a photo ([`iptc_group`]) that its tags or the effects of a footprint name,
/// in their order, the first also where there is none; each with what the effects of its group do to it.
fn blocks_after(footprint: &Footprint, snapshot: &Snapshot) -> Vec<(String, IptcAfter)> {
    let of_effects = footprint.effects.iter().filter(|e| e.container == Container::Iptc);
    let of_effects = of_effects.filter_map(|e| iptc_block(&e.tag.group)).max().unwrap_or(0);
    let count = blocks_named(snapshot).max(of_effects).max(1);
    // Of several blocks that readers show, one with an envelope stays (as the writer, and ExifTool).
    let shown: BTreeSet<&str> = snapshot
        .occurrences
        .iter()
        .filter(|o| o.family0 == "IPTC" && iptc_block(&o.tag.group).is_some())
        .map(|o| o.tag.group.as_str())
        .collect();
    let several = shown.len() > 1;
    let groups = (1..=count).map(iptc_group);
    groups
        .map(|group| {
            let after = block_after(footprint, snapshot, &group, several);
            (group, after)
        })
        .collect()
}

/// What becomes of the group of each IPTC block of a photo with several ([`blocks_after`]): the group that it has
/// after the edit, or `None` for one that the edit empties, which goes. Those behind it come one place forward,
/// as ExifTool writes them (observed). Empty for a photo with one block or none, whose block keeps its group.
fn groups_after(footprint: &Footprint, source: &Snapshot) -> Vec<(String, Option<String>)> {
    let blocks = blocks_after(footprint, source);
    if blocks.len() < 2 {
        return Vec::new();
    }
    let mut number = 0;
    let after = blocks.into_iter().map(|(group, after)| {
        let stays = after != IptcAfter::Emptied;
        number += usize::from(stays);
        (group, stays.then(|| iptc_group(number)))
    });
    after.collect()
}

/// What the IPTC effects of a footprint that are of this block's group do to it.
/// Of `several` blocks, one with an envelope (record 1) stays, also where nothing else is left in it.
fn block_after(footprint: &Footprint, snapshot: &Snapshot, group: &str, several: bool) -> IptcAfter {
    let mut effects = footprint
        .effects
        .iter()
        .filter(|e| e.container == Container::Iptc && e.tag.group == group);
    let holds = |effect: &Effect| {
        let stored: Vec<&TagOccurrence> = snapshot.all(&effect.tag).collect();
        match (&effect.value, stored.as_slice()) {
            (None, []) => true,
            (Some(items), [one]) => list_of(&one.value).as_ref() == Some(items),
            _ => false,
        }
    };
    if effects.clone().all(holds) {
        return IptcAfter::Unchanged;
    }
    let says_something = |o: &TagOccurrence| {
        o.family0 == "IPTC"
            && o.tag.group == group
            && !effects.clone().any(|e| e.tag.same_as(&o.tag))
            && match o.tag.name.as_str() {
                "ApplicationRecordVersion" => false,
                "EnvelopeRecordVersion" => several,
                // Another declaration stays with its block.
                "CodedCharacterSet" => several || o.value != MetadataValue::Scalar(DECLARES_UTF8.to_string()),
                _ => true,
            }
    };
    if snapshot.occurrences.iter().any(says_something) || effects.any(|e| e.value.is_some()) {
        IptcAfter::Edited
    } else {
        IptcAfter::Emptied
    }
}

/// Whether the edit leaves nothing of the application record of the IPTC block of this group but its
/// version. (Every IPTC tag that FastTagger writes is in that record.)
fn empties_application_record(footprint: &Footprint, snapshot: &Snapshot, group: &str) -> bool {
    let edited = |tag: &TagId| {
        let mut effects = footprint.effects.iter();
        effects.find(|e| e.container == Container::Iptc && e.tag.same_as(tag))
    };
    let in_block = |o: &TagOccurrence| o.family0 == "IPTC" && o.tag.group == group;
    let stays =
        |o: &TagOccurrence| in_block(o) && may_be_in_application_record(&o.tag.name) && edited(&o.tag).is_none();
    let removes = |o: &TagOccurrence| in_block(o) && edited(&o.tag).is_some();
    let adds = |e: &Effect| e.container == Container::Iptc && e.tag.group == group && e.value.is_some();
    snapshot.occurrences.iter().any(removes)
        && !snapshot.occurrences.iter().any(stays)
        && !footprint.effects.iter().any(adds)
}

fn side_effects(footprint: &Footprint, facts: &FileFacts, iptc: IptcAfter) -> Vec<String> {
    let mut notes = Vec::new();
    if footprint.containers.contains(&Container::Xmp) {
        let effects = || footprint.effects.iter().filter(|e| e.container == Container::Xmp);
        let left = |o: &TagOccurrence| {
            let goes = |note: &NoteOf| is_edited(&footprint.effects, note);
            o.family0 == "XMP"
                && o.tag.group != "XMP-x"
                && !effects().any(|e| e.tag.same_as(&o.tag))
                && !o.note_of.as_ref().is_some_and(goes)
        };
        match &facts.rewrites_whole_packets {
            Some(note) => notes.push(format!(
                "The XMP packet is rewritten; its toolkit note becomes the writer's ({note})."
            )),
            None if !facts.structure.has_xmp() => {
                notes.push("An XMP packet is created, with FastTagger's toolkit note.".to_string());
            }
            None if effects().all(|e| e.value.is_none()) && !facts.snapshot.occurrences.iter().any(left) => {
                notes.push(match facts.structure.removes_empty_xmp() {
                    true => "The XMP packet is removed when nothing is left in it.".to_string(),
                    false => "The XMP packet stays, also when nothing is left in it.".to_string(),
                });
            }
            None if facts.structure.has_old_form_of_xmp() => {
                notes.push("The XMP packet goes into the chunk that the XMP specification gives it.".to_string());
            }
            None => {}
        }
        let gone = gone_notes(footprint, &facts.snapshot);
        if !gone.is_empty() {
            let tags: Vec<String> = gone.iter().map(TagId::to_string).collect();
            notes.push(format!(
                "The language or the type that the XMP packet gives for a removed value goes with it ({}).",
                tags.join(", ")
            ));
        }
    }
    if footprint.containers.contains(&Container::Iptc) {
        let blocks = facts.profile.iptc_blocks;
        // Of several blocks, each gets the edit, as ExifTool writes them (SPEC.md §10.5); some go.
        let after = blocks_after(footprint, &facts.snapshot);
        let goes = after.iter().filter(|(_, after)| *after == IptcAfter::Emptied).count();
        let stay = blocks.saturating_sub(goes);
        if !facts.profile.has_iptc {
            notes.push("An IPTC block is created.".to_string());
        }
        if blocks > 1 {
            notes.push(format!(
                "The photo has {blocks} IPTC blocks, and each of them gets the edit; readers show the tags of the first."
            ));
        }
        if footprint.declare_utf8 && blocks > 1 {
            notes.push(
                "Each IPTC block that the edit changes and that declares nothing gets the declaration that its text is UTF-8."
                    .to_string(),
            );
        } else if footprint.declare_utf8 {
            notes.push("The IPTC block gets the declaration that its text is UTF-8.".to_string());
        }
        if iptc == IptcAfter::Edited {
            notes.extend(match stays_in(&facts.structure, &footprint.effects) {
                None => None,
                Some(IptcText::Legacy8Bit) => {
                    Some("The IPTC block keeps its old text in an 8-bit code page that the photo does not name.".into())
                }
                Some(_) => Some("The IPTC block keeps the character set that it declares.".into()),
            });
        }
        let emptied = iptc == IptcAfter::Emptied;
        if emptied && blocks > 1 {
            notes.push("The IPTC blocks are removed with their last tags.".to_string());
        } else if emptied {
            notes.push("The IPTC block is removed with its last tag.".to_string());
        } else if goes > 0 {
            notes.push(
                "An IPTC block that the edit empties is removed with its last tag, and the blocks behind it come one place forward."
                    .to_string(),
            );
        }
        // Which lists of image resources change: the one with the block, also by a new digest, and those
        // with a digest that is renewed or goes, which may be others.
        let digest_tag = digest_tag();
        let digests: Vec<&MetadataValue> = facts.snapshot.all(&digest_tag).map(|o| &o.value).collect();
        let current_digest = facts.snapshot.first(&current_digest_tag()).map(|o| &o.value);
        let is_edited = iptc != IptcAfter::Unchanged;
        let is_changed = is_edited || (footprint.renew_digest && facts.profile.digest == DigestState::Absent);
        let is_outdated = digests.iter().any(|digest| Some(*digest) != current_digest);
        let is_renewed = footprint.renew_digest && (is_edited || is_outdated);
        // The most that the edit adds: the datasets of its values, and what goes with them (the versions
        // of two records, the declaration, the heads of two resources, the digest, a padding byte, and
        // what another digest may lack of its length).
        let effects = footprint.effects.iter().filter(|e| e.container == Container::Iptc);
        let values = effects.flat_map(|effect| effect.value.iter().flatten());
        let others = 17 * digests.len().saturating_sub(1) as u64;
        let more = 7 + 7 + 8 + 12 + 12 + 16 + 1 + others + values.map(|value| 5 + value.len() as u64).sum::<u64>();
        let structure = &facts.structure;
        if structure.has_split_photoshop(is_changed, is_renewed) {
            notes.push(
                "The photo's Photoshop data is split over several segments; what stays of it is joined, and cut again only where a segment is full."
                    .to_string(),
            );
        } else if !emptied && structure.is_photoshop_too_long_with(more, is_changed, is_renewed) {
            notes.push(
                "The photo's Photoshop data may not fit one segment; what does not fit is stored in the next one."
                    .to_string(),
            );
        }
        let several = digests.len() > 1;
        // A renewed digest is that of the last block, and readers compare it with the first (observed).
        let of_the_last = stay > 1;
        let digest = match (footprint.renew_digest, facts.profile.digest) {
            (true, _) if emptied && several => "The photo's IPTC digests are removed with their block.",
            (true, _) if emptied => "The IPTC digest is removed with its block.",
            (true, _) if of_the_last && several => {
                "The photo has more than one IPTC digest; each of them is renewed as the digest of the last IPTC block. Readers compare it with the first block. Programs that follow the MWG rules may then take the IPTC keywords as newer than the XMP keywords."
            }
            (true, _) if of_the_last => {
                "The IPTC digest is renewed as the digest of the last IPTC block. Readers compare it with the first block. Programs that follow the MWG rules may then take the IPTC keywords as newer than the XMP keywords."
            }
            (true, _) if several => "The photo has more than one IPTC digest; each of them is renewed.",
            (true, _) => "The IPTC digest is renewed.",
            (false, DigestState::Stale) if several => {
                "The last of the photo's IPTC digests was stale, and all of them stay as they are."
            }
            (false, DigestState::Stale) => "The IPTC digest was stale and stays as it is.",
            (false, _) if footprint.outdates_digest && emptied && several => {
                "The photo's IPTC digests stay as they are, also without their block."
            }
            (false, _) if footprint.outdates_digest && emptied => {
                "The IPTC digest stays as it is, also without its block."
            }
            (false, _) if footprint.outdates_digest && several => {
                "The photo's IPTC digests stay as they are, and the last one no longer matches the IPTC block. Programs that compare them then take the IPTC tags as newer than the XMP packet."
            }
            (false, _) if footprint.outdates_digest => {
                "The IPTC digest stays as it is and no longer matches the IPTC block. Programs that compare them then take the IPTC tags as newer than the XMP packet."
            }
            (false, _) => "The IPTC digest is not written.",
        };
        if facts.profile.digest != DigestState::Unused {
            notes.push(digest.to_string());
        }
    }
    if footprint.containers.contains(&Container::Exif) && !facts.structure.has_exif() {
        notes.push("An EXIF block is created, with the orientation alone.".to_string());
    }
    notes
}

/// Why this photo cannot be edited at all, whatever the edit (for the Metadata panel). `None`
/// does not promise that every edit is possible: a footprint adds its own rules.
pub fn read_only_reason(facts: &FileFacts) -> Option<Refusal> {
    check(facts, &Footprint::nothing())
}

/// Why a photo with an associated XMP sidecar is not edited (SPEC.md §2).
pub fn sidecar_refusal() -> Refusal {
    Refusal::new(
        RefusalCode::AssociatedSidecar,
        "This photo has an XMP sidecar file. Another program may read the sidecar instead of the photo, so FastTagger does not change the photo.",
    )
}

/// Refuses a text with a character that XML cannot hold for a tag of the XMP packet (SPEC.md §10.6),
/// and one that is not among the values of a tag that takes only certain ones.
fn unstorable_in(tag: &PhysicalTag, text: &str) -> Option<Refusal> {
    if !tag.allowed.is_empty() && !tag.allowed.contains(&text) {
        return Some(Refusal::new(
            RefusalCode::InvalidValue,
            format!(
                "The value for {} must be one of these: {}.",
                tag.id(),
                tag.allowed.join(", ")
            ),
        ));
    }
    (tag.container == Container::Xmp && !crate::xmp::can_hold(text)).then(|| {
        Refusal::new(
            RefusalCode::InvalidValue,
            format!("The value for {} holds a character that XMP cannot store.", tag.id()),
        )
    })
}

/// Why a tag that is not removed stays where its field is emptied.
fn not_removed(tag: &PhysicalTag) -> Refusal {
    Refusal::new(
        RefusalCode::InvalidValue,
        format!(
            "FastTagger does not remove {}. Type one of its values: {}.",
            tag.id(),
            tag.allowed.join(", ")
        ),
    )
}

/// Refuses a value that a tag of the field cannot store, when it is staged (SPEC.md §10.6).
/// `values` are the new ones of the field's tags. In a photo without a place for IPTC, `IPTC:Keywords` and
/// `IPTC:Caption-Abstract` are what is written in their place ([`in_xmp_instead`]).
pub fn unstorable(field: &FieldDefinition, values: &[FieldValue], profile: &Profile) -> Option<Refusal> {
    field.targets().into_iter().zip(values).find_map(|(target, value)| {
        let instead = in_xmp_instead(&target).filter(|_| !profile.takes_iptc);
        let tag = match target {
            _ if instead.is_some() => field.instead_of_iptc(instead?.0)?,
            Target::Physical(tag) | Target::Family0(tag) => tag,
            Target::MwgKeywords => PHYSICAL_TAGS.first()?,
            Target::Unverified(_) => return None,
        };
        let texts = match value {
            FieldValue::Text(text) => std::slice::from_ref(text),
            FieldValue::List(items) => items.as_slice(),
            FieldValue::Missing if !tag.removable => return Some(not_removed(tag)),
            FieldValue::Missing | FieldValue::Unsupported(_) => &[],
        };
        texts.iter().find_map(|text| unstorable_in(tag, text))
    })
}

/// The hard refusals of a footprint for a file, checked before anything is written (SPEC.md
/// §9.1). They are checked again by the transaction on what is then on disk.
fn check(facts: &FileFacts, footprint: &Footprint) -> Option<Refusal> {
    let refusal = |code, message: String| Some(Refusal::new(code, message));
    if !facts.revision.identity.regular {
        return refusal(
            RefusalCode::NotAPlainFile,
            "This is a link or a special file; FastTagger writes only real files.".to_string(),
        );
    }
    if facts.revision.identity.links > 1 {
        return refusal(
            RefusalCode::NotAPlainFile,
            "This photo has more than one name (hard links). Replacing it would detach the other names, so it is read-only.".to_string(),
        );
    }
    if !facts.profile.sidecars.is_empty() {
        return Some(sidecar_refusal());
    }
    // Where the replace keeps the replaced photo next to its place (Windows), the photo's name
    // must leave room for the mark and the transaction ID (SPEC.md §9.4).
    if crate::fsops::REPLACE_KEEPS_REPLACED
        && crate::commit::api_backup_path(std::path::Path::new(&facts.path), &"0".repeat(32)).is_none()
    {
        return Some(crate::commit::name_too_long());
    }
    if let Some(refusal) = facts.structure.refusal_of_name(&facts.path) {
        return Some(refusal);
    }
    if let Some(refusal) = facts.structure.refusal_for(&footprint.containers) {
        return Some(refusal);
    }
    // Such a writer takes the extended part into the packet, or makes a new one (observed with
    // the oracle); it must stay as it is (SPEC.md §10.6).
    if facts.rewrites_whole_packets.is_some() && facts.structure.has_extended_xmp() {
        return refusal(
            RefusalCode::UnsupportedProfile,
            "This photo is read-only: its XMP continues in extended segments, which the metadata writer would rewrite."
                .to_string(),
        );
    }
    if let Some(refusal) = &facts.refusal {
        return Some(refusal.clone());
    }
    let stays_in = stays_in(&facts.structure, &footprint.effects);
    for effect in &footprint.effects {
        // (A tag of an IPTC block after the first is that tag of the first.)
        let rotation = (HEIC_ROTATION.id() == effect.tag).then_some(&HEIC_ROTATION);
        let Some(tag) = physical(&effect.tag).or(rotation) else {
            return refusal(
                RefusalCode::UnverifiedMapping,
                format!("The tag {} has no verified write footprint.", effect.tag),
            );
        };
        if effect.value.is_none() && !tag.removable {
            return Some(not_removed(tag));
        }
        if facts.snapshot.all(&effect.tag).count() > 1 {
            return refusal(
                RefusalCode::UnsupportedProfile,
                format!(
                    "This photo holds the tag {} more than once; FastTagger cannot tell which one to change.",
                    effect.tag
                ),
            );
        }
        for item in effect.value.iter().flatten() {
            if let Some(refusal) = unstorable_in(tag, item) {
                return Some(refusal);
            }
            // A text may keep the line breaks it already has (what is typed has none); a list
            // item never has one.
            let line_break = tag.kind == TagKind::List && item.contains(['\r', '\n']);
            if item.is_empty() || item.contains('\0') || line_break {
                return refusal(
                    RefusalCode::InvalidValue,
                    format!("A value for {} is empty or holds a line break.", effect.tag),
                );
            }
            let guess = stays_in.and_then(|text| would_be_a_guess(text, &footprint.effects, effect, item));
            if guess.is_some() {
                return guess;
            }
            // A block that is not UTF-8 stores one byte for each character.
            let stored = stays_in.map_or(item.len(), |_| item.chars().count());
            if tag.max_bytes.is_some_and(|max| stored > max) {
                return refusal(
                    RefusalCode::InvalidValue,
                    format!(
                        "\"{item}\" is too long for {}: the IPTC format stores at most {} bytes there, and FastTagger does not shorten values.",
                        effect.tag,
                        tag.max_bytes.unwrap_or(0)
                    ),
                );
            }
        }
    }
    None
}

/// A read-only summary of a batch, derived only from the final per-file plans (SPEC.md §5.7
/// "BatchImpact").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchImpact {
    pub will_change: usize,
    pub no_op: usize,
    pub conflict: usize,
    pub unsupported: usize,
    pub invalid: usize,
    /// Each physical tag that will be written, with the number of files.
    pub targets: BTreeMap<String, usize>,
    /// Bytes of the files that will change: each gets a retained original of this size.
    pub bytes_to_retain: u64,
    /// The largest file that will change: its prepared file exists next to it for a moment.
    pub largest_file: u64,
    /// How many of the files that will change hold something that the edit may make wrong: the review
    /// of each says what ([`Footprint::risks`]).
    #[serde(default)]
    pub at_risk: usize,
}

impl BatchImpact {
    /// A conservative estimate of the peak space the batch needs on the photos' file system
    /// (SPEC.md §8.8): every retained original, one prepared file in flight, and a margin.
    pub fn peak_bytes(&self) -> u64 {
        let in_flight = self.largest_file + 256 * 1024;
        let margin = self.bytes_to_retain / 20 + 16 * 1024 * 1024;
        self.bytes_to_retain + in_flight + margin
    }
}

pub fn impact(plans: &[Plan]) -> BatchImpact {
    let mut impact = BatchImpact::default();
    for plan in plans {
        match &plan.state {
            PlanState::Change => {
                impact.will_change += 1;
                impact.bytes_to_retain += plan.source.identity.size;
                impact.largest_file = impact.largest_file.max(plan.source.identity.size);
                impact.at_risk += usize::from(!plan.footprint.risks.is_empty());
                for effect in &plan.footprint.effects {
                    *impact.targets.entry(effect.tag.to_string()).or_default() += 1;
                }
            }
            PlanState::NoOp => impact.no_op += 1,
            PlanState::Conflict(_) => impact.conflict += 1,
            PlanState::Refused(refusal) => match refusal.code {
                RefusalCode::InvalidValue | RefusalCode::IncompatibleEffects => impact.invalid += 1,
                _ => impact.unsupported += 1,
            },
        }
    }
    impact
}

type Key = (String, String, String, String);

/// Every tag but the derived ones, and but the notes of values (see [`changed_notes`]).
fn by_place(snapshot: &Snapshot) -> BTreeMap<Key, Vec<&MetadataValue>> {
    let mut map: BTreeMap<Key, Vec<&MetadataValue>> = BTreeMap::new();
    let is_own = |o: &&TagOccurrence| !o.is_derived() && o.note_of.is_none();
    for o in snapshot.occurrences.iter().filter(is_own) {
        map.entry((
            o.family0.clone(),
            o.tag.group.clone(),
            o.tag.name.clone(),
            o.path.clone(),
        ))
        .or_default()
        .push(&o.value);
    }
    map
}

/// The tags of the notes that are not as they must be after a write: those of the edited values as
/// the footprint has them, and all others as they were. Every note is compared with its value and
/// with what it is of.
fn changed_notes(source: &Snapshot, prepared: &Snapshot, footprint: &Footprint) -> Vec<TagId> {
    fn by_tag(notes: impl Iterator<Item = Note>) -> BTreeMap<TagId, Vec<Note>> {
        let mut map: BTreeMap<TagId, Vec<Note>> = BTreeMap::new();
        for note in notes {
            map.entry(note.tag.clone()).or_default().push(note);
        }
        // The order of the properties is not the notes' business, and the order of the notes of one
        // value stays.
        for notes in map.values_mut() {
            notes.sort_by(|a, b| (&a.path, &a.of).cmp(&(&b.path, &b.of)));
        }
        map
    }
    let others = value_notes(source).filter(|note| !is_edited(&footprint.effects, &note.of));
    let expected = by_tag(others.chain(footprint.notes.iter().cloned()));
    let found = by_tag(value_notes(prepared));
    let tags: BTreeSet<&TagId> = expected.keys().chain(found.keys()).collect();
    let changed = tags.into_iter().filter(|tag| expected.get(tag) != found.get(tag));
    changed.cloned().collect()
}

fn warnings(snapshot: &Snapshot) -> Vec<&MetadataValue> {
    let is_warning = |o: &&TagOccurrence| o.family0 == NOTES && o.tag.name == "Warning";
    snapshot
        .occurrences
        .iter()
        .filter(is_warning)
        .map(|o| &o.value)
        .collect()
}

/// The EXIF tags whose value is a place in the EXIF block, which the oracle and the native reader
/// show as a position in the file. (The oracle has other names for some of them in other directories.)
const EXIF_POSITIONS: [&str; 14] = [
    "StripOffsets",
    "PreviewImageStart",
    "FreeOffsets",
    "TileOffsets",
    "ThumbnailOffset",
    "OtherImageStart",
    "JpgFromRawStart",
    "JPEGQTables",
    "JPEGDCTables",
    "JPEGACTables",
    "SharedData",
    "SamsungRawPointersOffset",
    "ImageOffset",
    "AlphaOffset",
];

/// Whether the positions of a tag, one after the other, are those of before as `moved` has them:
/// every number of every occurrence. `other` says whether two values that are no numbers match.
fn follow(
    before: Option<&Vec<&MetadataValue>>,
    after: Option<&Vec<&MetadataValue>>,
    moved: impl Fn(i64) -> Option<i64>,
    other: impl Fn(&MetadataValue, &MetadataValue) -> bool,
) -> bool {
    let numbers = |value: &MetadataValue| -> Option<Vec<i64>> {
        match value {
            MetadataValue::Scalar(text) => text.split(' ').map(|number| number.parse().ok()).collect(),
            _ => None,
        }
    };
    let one = |(old, new): (&&MetadataValue, &&MetadataValue)| match (numbers(old), numbers(new)) {
        (Some(old), Some(new)) => {
            let expected: Option<Vec<i64>> = old.into_iter().map(&moved).collect();
            expected.as_ref() == Some(&new)
        }
        (None, None) => other(old, new),
        _ => false,
    };
    match (before, after) {
        (Some(before), Some(after)) => before.len() == after.len() && before.iter().zip(after).all(one),
        _ => false,
    }
}

/// Compares the physical read of a prepared file with the source and the footprint (SPEC.md
/// §9.3): every effect is there exactly as planned, the expected side effects are what
/// they should be, and nothing else differs. `whole_packets` is the toolkit note of a backend that
/// rewrites whole XMP packets and signs each of them; without it, the note of a packet stays, and
/// only a packet that is new has FastTagger's. `moves` is how far the parts of the file moved that
/// tags give a position of (the JpegInspector measures it).
/// Returns the violations, naming tags and never values.
pub fn verify_snapshot(
    source: &Snapshot,
    prepared: &Snapshot,
    footprint: &Footprint,
    whole_packets: Option<&str>,
    moves: Moves,
) -> Vec<String> {
    let mut violations = Vec::new();
    // Of several IPTC blocks, one that the edit empties goes, and those behind it come forward (SPEC.md
    // §10.5): the source and the effects are held against the prepared file by the groups that their blocks
    // have after the edit, and the tags of one that goes are gone with it.
    let groups = groups_after(footprint, source);
    let group_after = |group: &str| -> Option<String> {
        match groups.iter().find(|(old, _)| old == group) {
            Some((_, new)) => new.clone(),
            None => Some(group.to_string()),
        }
    };
    let renumbered;
    let source = match groups.is_empty() {
        true => source,
        false => {
            let occurrences = source.occurrences.iter().filter_map(|o| match o.family0 == "IPTC" {
                true => {
                    let tag = TagId::new(&group_after(&o.tag.group)?, &o.tag.name);
                    Some(TagOccurrence { tag, ..o.clone() })
                }
                false => Some(o.clone()),
            });
            renumbered = Snapshot {
                occurrences: occurrences.collect(),
            };
            &renumbered
        }
    };
    let effects: Vec<Effect> = footprint
        .effects
        .iter()
        .filter_map(|effect| match effect.container {
            Container::Iptc => {
                let tag = TagId::new(&group_after(&effect.tag.group)?, &effect.tag.name);
                Some(Effect { tag, ..effect.clone() })
            }
            _ => Some(effect.clone()),
        })
        .collect();
    let effect_of = |group: &str, name: &str| effects.iter().find(|e| e.tag.same_as(&TagId::new(group, name)));

    for effect in &effects {
        let found: Vec<Vec<String>> = prepared.all(&effect.tag).filter_map(|o| list_of(&o.value)).collect();
        let as_planned = match &effect.value {
            None => prepared.all(&effect.tag).next().is_none(),
            Some(items) => found.len() == 1 && found.first() == Some(items),
        };
        if !as_planned {
            violations.push(format!("the tag {} does not hold the planned value", effect.tag));
        }
    }

    // A planned digest renewal must have happened: the stored digest, and each of several, is the
    // digest of the IPTC block that is there now, or the block and its digests are gone. Of several
    // blocks that stay, it is the digest of the last, which the reading does not show: then each is the
    // same, and the JpegInspector holds it against the block (SPEC.md §9.3).
    let several = groups.iter().filter(|(_, new)| new.is_some()).count() > 1;
    let (digest_tag, current_digest_tag) = (digest_tag(), current_digest_tag());
    let digests: Vec<&MetadataValue> = prepared.all(&digest_tag).map(|o| &o.value).collect();
    let current_digest = prepared.first(&current_digest_tag).map(|o| &o.value);
    let is_current = |digest: &&MetadataValue| match several {
        true => digests.first() == Some(digest),
        false => Some(*digest) == current_digest,
    };
    let is_renewed = digests.is_empty() == current_digest.is_none() && digests.iter().all(is_current);
    if footprint.renew_digest && !is_renewed {
        violations.push("the IPTC digest was not renewed".to_string());
    }

    let (before, after) = (by_place(source), by_place(prepared));
    let toolkit_note = MetadataValue::Scalar(whole_packets.unwrap_or(crate::xmp::TOOLKIT).to_string());
    let source_has = |family0: &str| before.keys().any(|k| k.0 == family0);
    let prepared_has = |family0: &str| after.keys().any(|k| k.0 == family0);
    let keys: BTreeSet<&Key> = before.keys().chain(after.keys()).collect();
    for key in keys {
        let (family0, group, name, _) = key;
        // The oracle shows where an image of the multi-picture index starts as a position in the
        // file: 0 for the first image, which stays where it is. A further image moves with
        // everything after the first image, so its start must have moved by exactly that much. Where
        // the edit is announced to make the index lead elsewhere, the start moves with the index.
        // (Where the index really leads is the JpegInspector's check, and the two must agree: a
        // start that stayed although it should not means that the index does not lead to its image.)
        if family0 == "MPF" && name == "MPImageStart" {
            let with_the_image = |old: i64| {
                if old == 0 {
                    Some(0)
                } else {
                    old.checked_add(moves.images)
                }
            };
            if !follow(before.get(key), after.get(key), with_the_image, |_, _| false) {
                violations.push(format!(
                    "the tag {family0}:{group}:{name} does not follow the picture it stands for"
                ));
            }
            continue;
        }
        // The places that the EXIF block gives (of a thumbnail, of the strips of a picture) count
        // from the block's own header, and are shown as positions in the file: each must have moved
        // by exactly as much as the block. One that stayed although the block moved is none that
        // the block gives. What is shown as anything but numbers is the same as before.
        if family0 == "EXIF" && EXIF_POSITIONS.contains(&name.as_str()) {
            let with_the_block = |old: i64| old.checked_add(moves.exif);
            if !follow(before.get(key), after.get(key), with_the_block, |old, new| old == new) {
                violations.push(format!(
                    "the tag {family0}:{group}:{name} does not follow the EXIF block"
                ));
            }
            continue;
        }
        if before.get(key) == after.get(key) || effect_of(group, name).is_some() {
            continue;
        }
        let new = after.get(key).map(Vec::as_slice);
        let xmp = footprint.containers.contains(&Container::Xmp);
        let iptc = footprint.containers.contains(&Container::Iptc);
        let expected = match (group.as_str(), name.as_str()) {
            // The writer signs the XMP packet that it writes as a whole; a removed packet has no
            // note.
            ("XMP-x", "XMPToolkit") => {
                let signed = new.is_some_and(|v| v.len() == 1 && v.first().copied() == Some(&toolkit_note));
                let may_sign = whole_packets.is_some() || !source_has("XMP");
                xmp && ((signed && may_sign) || (new.is_none() && !prepared_has("XMP")))
            }
            // The renewed digest must be the digest of the IPTC block that is now there. When the
            // edit removed the last IPTC tag, the block and its digest are gone together. Of several
            // digests the oracle leaves one; none is added to those that there are.
            ("Photoshop", "IPTCDigest") => {
                let most = before.get(key).map_or(1, Vec::len);
                let renewed = new.is_some_and(|v| v.len() <= most && v.iter().all(is_current));
                footprint.renew_digest && (renewed || (new.is_none() && !prepared_has("IPTC")))
            }
            ("File", "CurrentIPTCDigest") => iptc,
            // A new EXIF block has a byte order, which the oracle shows.
            ("File", "ExifByteOrder") => {
                let exif = footprint.containers.contains(&Container::Exif);
                exif && !before.contains_key(key) && new.is_some_and(|v| v.len() == 1)
            }
            // A rewritten IPTC block gets the version dataset of each of its records where it
            // was missing (the oracle writes version 4; observed on a real file that has an
            // envelope record without one). The versions go with the block when it is removed. The
            // version of the application record may go with the record's last tag, if the plan
            // says that the edit removes that, and nothing of the record is left.
            // (Of each IPTC block, in its group.)
            (block, "ApplicationRecordVersion" | "EnvelopeRecordVersion") if iptc_block(block).is_some() => {
                let version = MetadataValue::Scalar("4".to_string());
                let added = !before.contains_key(key)
                    && new.is_some_and(|v| v.len() == 1 && v.first().copied() == Some(&version));
                let record_is_gone = name == "ApplicationRecordVersion"
                    && footprint.empties_application_record
                    && !after
                        .keys()
                        .any(|k| k.0 == "IPTC" && k.1 == block && may_be_in_application_record(&k.2));
                iptc && (added || (new.is_none() && (!prepared_has("IPTC") || record_is_gone)))
            }
            // A block that declared nothing may declare UTF-8 where the plan says so, and the
            // declaration of UTF-8 goes with the block.
            (block, "CodedCharacterSet") if iptc_block(block).is_some() => {
                let utf8 = MetadataValue::Scalar(DECLARES_UTF8.to_string());
                let is_utf8 =
                    |values: Option<&[&MetadataValue]>| values.is_some_and(|v| matches!(v, [one] if **one == utf8));
                let added = !before.contains_key(key) && is_utf8(new);
                let gone = new.is_none() && is_utf8(before.get(key).map(Vec::as_slice));
                iptc && ((added && footprint.declare_utf8) || (gone && !prepared_has("IPTC")))
            }
            _ => false,
        };
        if !expected {
            violations.push(format!("the tag {family0}:{group}:{name} changed outside the edit"));
        }
    }
    for tag in changed_notes(source, prepared, footprint) {
        violations.push(format!("the tag XMP:{tag} changed outside the edit"));
    }

    // The one new note that a plan may expect: that the digest, which stayed as it was (checked
    // above), is not the digest of the block that is there now. It must be true. Of several blocks, the
    // renewed digest is that of the last, and readers compare it with the first (observed).
    let digest = digests.last().copied();
    let not_current = digest.is_some() && current_digest.is_some() && digest != current_digest;
    let outdated = (footprint.outdates_digest || (footprint.renew_digest && several)) && not_current;
    let expected_note = outdated.then(|| MetadataValue::Scalar(DIGEST_NOT_CURRENT.to_string()));
    let known = warnings(source);
    let unexpected = |w: &&MetadataValue| !known.contains(w) && Some(*w) != expected_note.as_ref();
    if warnings(prepared).iter().any(unexpected) {
        violations.push("the prepared file has a warning that the original does not have".to_string());
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileIdentity;

    fn occurrence(family0: &str, group: &str, name: &str, path: &str, value: MetadataValue) -> TagOccurrence {
        TagOccurrence {
            family0: family0.to_string(),
            tag: TagId::new(group, name),
            copy: 0,
            path: path.to_string(),
            value,
            note_of: None,
        }
    }

    fn list(items: &[&str]) -> MetadataValue {
        MetadataValue::OrderedList(items.iter().map(|i| i.to_string()).collect())
    }

    fn scalar(text: &str) -> MetadataValue {
        MetadataValue::Scalar(text.to_string())
    }

    fn xmp_subject(items: &[&str]) -> TagOccurrence {
        occurrence("XMP", "XMP-dc", "Subject", "JPEG-APP1-XMP", list(items))
    }

    fn iptc_keywords(items: &[&str]) -> TagOccurrence {
        occurrence("IPTC", "IPTC", "Keywords", "JPEG-APP13-Photoshop-IPTC", list(items))
    }

    /// The structure of a photo that is a JPEG.
    fn jpeg_of(facts: &mut FileFacts) -> &mut crate::jpeg::JpegStructure {
        match &mut facts.structure {
            Structure::Jpeg(jpeg) => jpeg,
            Structure::Png(_) | Structure::Heic(_) => panic!("the photo is no JPEG"),
        }
    }

    /// Bytes after the end of the image that the inspector does not recognise.
    fn unknown_trailer(length: u64) -> crate::jpeg::TrailerItem {
        crate::jpeg::TrailerItem {
            kind: crate::jpeg::TrailerKind::Unknown,
            offset: 0,
            length,
        }
    }

    fn facts(occurrences: Vec<TagOccurrence>, has_iptc: bool, digest: DigestState) -> FileFacts {
        let bytes = crate::synth::jpeg(&crate::synth::JpegSpec::default()).unwrap();
        FileFacts {
            path: "/photos/2026/IMG_0001.jpg".to_string(),
            revision: VerifiedRevision {
                identity: FileIdentity {
                    volume: 1,
                    file: 2,
                    links: 1,
                    size: 1000,
                    mtime_ns: 5,
                    mode: 0o100644,
                    regular: true,
                },
                sha256: "00".repeat(32),
            },
            structure: Structure::of(&bytes),
            profile: Profile {
                has_iptc,
                takes_iptc: true,
                is_turned_by_properties: false,
                digest,
                sidecars: Vec::new(),
                iptc_blocks: usize::from(has_iptc).max(blocks_named(&Snapshot {
                    occurrences: occurrences.clone(),
                })),
            },
            snapshot: Snapshot { occurrences },
            refusal: None,
            rewrites_whole_packets: Some("T".to_string()),
        }
    }

    fn op(id: &str, field: &FieldDefinition, text: &str) -> PlannedOperation {
        PlannedOperation {
            id: id.to_string(),
            field_id: field.id.clone(),
            field_fingerprint: field.fingerprint(),
            action: parse_entry(text, field.kind()).unwrap(),
        }
    }

    fn default_field(id: &str) -> FieldDefinition {
        default_fields()
            .into_iter()
            .find(|field| field.id == id)
            .unwrap_or_else(|| unreachable!("no default field {id}"))
    }

    fn keywords() -> FieldDefinition {
        default_field("keywords")
    }

    /// The keywords in the XMP packet alone.
    fn subject() -> FieldDefinition {
        FieldDefinition {
            tags: vec!["XMP-dc:Subject".to_string()],
            ..keywords()
        }
    }

    fn effects(plan: &Plan) -> Vec<(String, Option<Vec<String>>)> {
        plan.footprint
            .effects
            .iter()
            .map(|e| (e.tag.to_string(), e.value.clone()))
            .collect()
    }

    fn items(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|i| i.to_string()).collect())
    }

    #[test]
    fn an_action_is_shown_as_it_would_be_typed() {
        for (typed, kind, shown) in [
            ("a; b", TagKind::List, "a; b;"),
            ("+++a; b;", TagKind::List, "+++a; b"),
            ("---a", TagKind::List, "---a"),
            ("", TagKind::List, ""),
            ("A title; with a semicolon", TagKind::Text, "A title; with a semicolon"),
            ("+++more", TagKind::Text, "+++more"),
        ] {
            let action = parse_entry(typed, kind).unwrap();
            assert_eq!(entry_text(&action), shown, "{typed}");
            // Typed again, it is the same action.
            assert_eq!(parse_entry(&entry_text(&action), kind).unwrap(), action, "{typed}");
        }
    }

    #[test]
    fn tags_resolve_as_fpt_writes_them() {
        assert_eq!(resolve("MWG:Keywords"), Target::MwgKeywords);
        assert_eq!(resolve("mwg:KEYWORDS"), Target::MwgKeywords);
        assert_eq!(
            resolve("XMP:XMP-LR:HierarchicalSubject"),
            Target::Physical(&PHYSICAL_TAGS[1])
        );
        assert_eq!(resolve("xmp-dc:subject"), Target::Physical(&PHYSICAL_TAGS[0]));
        assert_eq!(resolve(" IPTC:Keywords "), Target::Physical(&PHYSICAL_TAGS[2]));
        // A family 0 group alone: the one tag of that family and name, and never a guess.
        for tag in PHYSICAL_TAGS.iter().filter(|tag| tag.family0 != tag.group) {
            assert_eq!(
                resolve(&format!(" {}:{}", tag.family0.to_lowercase(), tag.name)),
                Target::Family0(tag),
                "{}",
                tag.id()
            );
        }
        for unverified in [
            "Keywords",
            "MWG:Description",
            "XMP-dc:Nonsense",
            "XMP:Nonsense",
            "XMP:Keywords",
            "XMP:Title-de",
            "IPTC:Title",
            "EXIF:Title",
            "EXIF:XMP-dc:Subject",
            "a:b:c:d",
            "",
        ] {
            assert!(matches!(resolve(unverified), Target::Unverified(_)), "{unverified}");
        }
    }

    #[test]
    fn a_family_0_tag_is_refused_where_another_tag_has_its_name() {
        let title = |tags: &[&str]| FieldDefinition {
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            ..default_field("title")
        };
        let by_family = title(&["XMP:Title"]);
        let held = |group: &str, name: &str, text: &str| {
            let family0 = group.split('-').next().unwrap_or(group);
            occurrence(family0, group, name, "JPEG-APP1-XMP", scalar(text))
        };
        let plan = |field: &FieldDefinition, held: Vec<TagOccurrence>, text: &str| {
            let facts = facts(held, false, DigestState::Absent);
            plan_for(&facts, std::slice::from_ref(field), &[op("1", field, text)])
        };
        // The tag alone, its other languages, and tags of other names and families.
        for others in [
            vec![],
            vec![held("XMP-dc", "Title", "old"), held("XMP-dc", "Title-de", "alt")],
            vec![held("XMP-pdf", "Subject", "x"), held("XMP-own", "Titles", "x")],
            vec![held("IPTC", "Title", "x"), held("XMP-own", "Titæ", "x")],
        ] {
            let plan = plan(&by_family, others, "new");
            assert_eq!(plan.state, PlanState::Change);
            assert_eq!(effects(&plan), [("XMP-dc:Title".to_string(), items(&["new"]))]);
        }
        for rival in [
            held("XMP-pdf", "Title", "x"),
            held("XMP-xmp", "Title-de", "x"),
            held("XMP-own", "title", "x"),
        ] {
            let name = rival.tag.to_string();
            for (field, refused) in [
                (title(&["XMP:Title"]), true),
                (title(&["IPTC:ObjectName", "XMP:Title"]), true),
                (title(&["XMP-dc:Title", "IPTC:ObjectName"]), false),
            ] {
                // Whatever is asked for, a removal and a no-op too.
                for text in ["new", "+++more", "", "old"] {
                    let held = vec![held("XMP-dc", "Title", "old"), rival.clone()];
                    let state = plan(&field, held, text).state;
                    let PlanState::Refused(refusal) = state else {
                        assert!(!refused, "{name}, {:?}, {text}: {state:?}", field.tags);
                        continue;
                    };
                    assert!(refused, "{name}, {:?}: {}", field.tags, refusal.message);
                    assert_eq!(refusal.code, RefusalCode::UnverifiedMapping);
                    assert!(refusal.message.contains(&name), "{}", refusal.message);
                }
            }
        }
        // The panel shows the tag, and the other one where the tag is not there.
        let shown = |held: Vec<TagOccurrence>| {
            let f = facts(held, false, DigestState::Absent);
            display(&read_field(&by_family, &f.snapshot, &f.profile))
        };
        let pdf = || held("XMP-pdf", "Title", "PDF");
        assert_eq!(shown(vec![pdf(), held("XMP-dc", "Title", "DC")]), "DC");
        assert_eq!(shown(vec![pdf()]), "PDF");
        assert_eq!(shown(vec![held("XMP-xmp", "Title-de", "x")]), "");
    }

    #[test]
    fn typed_text_becomes_an_action() {
        let list = |text| parse_entry(text, TagKind::List);
        assert_eq!(
            list("a; b;").unwrap(),
            EditAction::Set(FieldValue::List(vec!["a".into(), "b".into()]))
        );
        assert_eq!(
            list(" a ;; b ; a").unwrap(),
            EditAction::Set(FieldValue::List(vec!["a".into(), "b".into()]))
        );
        assert_eq!(
            list("+++c; d").unwrap(),
            EditAction::Append(vec!["c".into(), "d".into()])
        );
        assert_eq!(list("--- old ;").unwrap(), EditAction::Remove(vec!["old".into()]));
        assert_eq!(list("  ").unwrap(), EditAction::Clear);
        assert_eq!(list("+++").unwrap_err().code, RefusalCode::InvalidValue);
        assert_eq!(list(MULTIPLE_VALUES).unwrap_err().code, RefusalCode::InvalidValue);
        assert_eq!(
            list("+++***multiple_values***").unwrap_err().code,
            RefusalCode::InvalidValue
        );
        let text = |text| parse_entry(text, TagKind::Text);
        assert_eq!(
            text("A title; with a semicolon").unwrap(),
            EditAction::Set(FieldValue::Text("A title; with a semicolon".into()))
        );
        assert_eq!(text("+++more").unwrap(), EditAction::Append(vec!["more".into()]));
        assert_eq!(text("").unwrap(), EditAction::Clear);
    }

    #[test]
    fn a_line_break_in_an_entry_becomes_one_space() {
        let list = |text: &str| parse_entry(text, TagKind::List);
        let text = |text: &str| parse_entry(text, TagKind::Text);
        for (name, br) in [("LF", "\n"), ("CR LF", "\r\n"), ("CR", "\r")] {
            assert_eq!(
                text(&format!("red{br}barn")).unwrap(),
                EditAction::Set(FieldValue::Text("red barn".into())),
                "text field, {name}"
            );
            assert_eq!(
                list(&format!("red{br}barn; old{br}mill")).unwrap(),
                EditAction::Set(FieldValue::List(vec!["red barn".into(), "old mill".into()])),
                "list field, {name}"
            );
            assert_eq!(
                list(&format!("+++red{br}barn")).unwrap(),
                EditAction::Append(vec!["red barn".into()]),
                "append, {name}"
            );
            // The trim at the start and the end stays, and a break beside a `;` adds nothing.
            assert_eq!(
                text(&format!("{br}red barn{br}")).unwrap(),
                EditAction::Set(FieldValue::Text("red barn".into())),
                "trim, {name}"
            );
            assert_eq!(
                list(&format!("red{br}; barn{br};{br}old")).unwrap(),
                EditAction::Set(FieldValue::List(vec!["red".into(), "barn".into(), "old".into()])),
                "around a semicolon, {name}"
            );
        }
        assert_eq!(list("\r\n").unwrap(), EditAction::Clear);
        // As in FPT 4.3: a line break never reaches the file; one space for each break, whatever is beside it.
        assert_eq!(
            text("a\n\nb").unwrap(),
            EditAction::Set(FieldValue::Text("a  b".into()))
        );
    }

    #[test]
    fn actions_work_on_the_files_own_value() {
        let apply = |action: &EditAction, current: &FieldValue, kind| {
            let field = default_field(if kind == TagKind::List { "keywords" } else { "title" });
            apply(action, current, &field)
        };
        let l = |items: &[&str]| FieldValue::List(items.iter().map(|i| i.to_string()).collect());
        let append = EditAction::Append(vec!["b".into(), "c".into()]);
        assert_eq!(
            apply(&append, &l(&["a", "b"]), TagKind::List).unwrap(),
            l(&["a", "b", "c"])
        );
        assert_eq!(
            apply(&append, &FieldValue::Missing, TagKind::List).unwrap(),
            l(&["b", "c"])
        );
        let remove = EditAction::Remove(vec!["a".into(), "zz".into()]);
        assert_eq!(apply(&remove, &l(&["a", "b", "a"]), TagKind::List).unwrap(), l(&["b"]));
        assert_eq!(
            apply(&remove, &l(&["a"]), TagKind::List).unwrap(),
            FieldValue::Missing,
            "an emptied list is no tag"
        );
        assert_eq!(
            apply(&remove, &FieldValue::Missing, TagKind::List).unwrap(),
            FieldValue::Missing
        );
        assert_eq!(
            apply(&EditAction::Clear, &l(&["a"]), TagKind::List).unwrap(),
            FieldValue::Missing
        );
        let unsupported = FieldValue::Unsupported("a structure".into());
        assert_eq!(
            apply(&append, &unsupported, TagKind::List).unwrap_err().code,
            RefusalCode::InvalidValue
        );

        let t = |s: &str| FieldValue::Text(s.to_string());
        assert_eq!(
            apply(&EditAction::Append(vec!["two".into()]), &t("one"), TagKind::Text).unwrap(),
            t("one two")
        );
        assert_eq!(
            apply(
                &EditAction::Remove(vec!["one".into()]),
                &t("one two one"),
                TagKind::Text
            )
            .unwrap(),
            t("two")
        );
        assert_eq!(
            apply(&EditAction::Remove(vec!["x".into()]), &t("x"), TagKind::Text).unwrap(),
            FieldValue::Missing
        );
    }

    /// FPT's MWG-linked dedupe (SPEC.md §3.6), for every writable list tag and each spelling of its name.
    #[test]
    fn a_remove_drops_the_repeats_of_the_mwg_linked_lists_only() {
        let l = |items: &[&str]| FieldValue::List(items.iter().map(|i| i.to_string()).collect());
        let field = |tags: &[&str]| FieldDefinition {
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            ..keywords()
        };
        let remove = |item: &str| EditAction::Remove(vec![item.to_string()]);
        let held = l(&["b", "a", "b", "B", "a", "c"]);
        let linked: &[&[&str]] = &[
            &["MWG:Keywords"],
            &["XMP-dc:Subject"],
            &["XMP:Subject"],
            &["XMP:XMP-dc:Subject"],
            &["XMP-dc:Creator"],
            &["XMP:Creator"],
            &["IPTC:Keywords"],
            &["IPTC:By-line"],
            &["IPTC:Keywords", "XMP-lr:HierarchicalSubject"],
        ];
        let hierarchical: &[&[&str]] = &[
            &["XMP-lr:HierarchicalSubject"],
            &["XMP:HierarchicalSubject"],
            &["XMP-lr:HierarchicalSubject", "IPTC:Keywords"],
        ];
        for tags in linked {
            let field = field(tags);
            field.writable().unwrap();
            let removed = |item| apply(&remove(item), &held, &field).unwrap();
            assert_eq!(removed("a"), l(&["b", "B", "c"]), "{tags:?}");
            assert_eq!(removed("zz"), l(&["b", "a", "B", "c"]), "{tags:?}: nothing matches");
        }
        for tags in hierarchical {
            let field = field(tags);
            field.writable().unwrap();
            let removed = |item| apply(&remove(item), &held, &field).unwrap();
            assert_eq!(removed("a"), l(&["b", "b", "B", "c"]), "{tags:?}");
            assert_eq!(removed("zz"), held, "{tags:?}");
        }
        for tags in linked.iter().chain(hierarchical) {
            let distinct = l(&["b", "a", "B"]);
            assert_eq!(
                apply(&remove("zz"), &distinct, &field(tags)).unwrap(),
                distinct,
                "{tags:?}: without repeats, a Remove that matches nothing is a no-op"
            );
        }
        // Each writable list tag is in one of the two groups above.
        for tag in PHYSICAL_TAGS.iter().filter(|tag| tag.kind == TagKind::List) {
            let name = tag.id().to_string();
            let known = linked.iter().chain(hierarchical).any(|tags| tags == &[name.as_str()]);
            assert!(known, "{name}: its duplicate rule is not decided");
        }
        // In a plan: the repeats go from both tags; without repeats there is nothing to write.
        let subject = keywords();
        let plan_of = |held: &[&str]| {
            let f = facts(vec![xmp_subject(held), iptc_keywords(held)], true, DigestState::Absent);
            plan_for(&f, std::slice::from_ref(&subject), &[op("1", &subject, "---zz")])
        };
        let plan = plan_of(&["a", "b", "a"]);
        assert_eq!(plan.state, PlanState::Change);
        assert_eq!(
            effects(&plan),
            [
                ("IPTC:Keywords".to_string(), items(&["a", "b"])),
                ("XMP-dc:Subject".to_string(), items(&["a", "b"]))
            ]
        );
        assert_eq!(plan_of(&["a", "b"]).state, PlanState::NoOp);
    }

    /// The keywords of a PNG: the XMP subject counts, also where a digest says that the IPTC
    /// block is newer, because no reader of a PNG compares it; the IPTC tag counts where there is no
    /// subject, so that it is not lost unseen. Both are written, and no digest is.
    #[test]
    fn keywords_of_a_png_are_read_from_xmp_first_and_have_no_digest() {
        let field = keywords();
        let stored = vec![occurrence(
            "Photoshop",
            "Photoshop",
            "IPTCDigest",
            "PNG-IPTC_Profile-Photoshop",
            MetadataValue::Scalar("11".repeat(16)),
        )];
        let of = |chunks: Vec<Vec<u8>>, occurrences: Vec<TagOccurrence>| {
            let spec = crate::synth::PngSpec {
                chunks,
                ..Default::default()
            };
            let mut f = facts(occurrences, false, DigestState::Absent);
            f.path = "/photos/a.png".to_string();
            f.structure = Structure::of(&crate::synth::png(&spec).unwrap());
            f.profile = profile(&f.structure, &f.snapshot, Vec::new());
            f.rewrites_whole_packets = None;
            f
        };
        let block = || crate::synth::png_iptc_chunk(&["old"]).unwrap();
        let both = vec![xmp_subject(&["a"]), iptc_keywords(&["b"])];
        for (f, shown, has_iptc) in [
            (of(vec![], vec![]), FieldValue::Missing, false),
            (
                of(vec![], vec![xmp_subject(&["a"])]),
                FieldValue::List(vec!["a".to_string()]),
                false,
            ),
            (
                of(vec![block()], vec![iptc_keywords(&["b"])]),
                FieldValue::List(vec!["b".to_string()]),
                true,
            ),
            (
                of(vec![block()], [both, stored].concat()),
                FieldValue::List(vec!["a".to_string()]),
                true,
            ),
        ] {
            assert_eq!((f.profile.has_iptc, f.profile.digest), (has_iptc, DigestState::Unused));
            assert_eq!(read_field(&field, &f.snapshot, &f.profile), shown);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
            assert_eq!(plan.state, PlanState::Change);
            assert_eq!(
                effects(&plan),
                [
                    ("IPTC:Keywords".to_string(), items(&["new"])),
                    ("XMP-dc:Subject".to_string(), items(&["new"]))
                ]
            );
            assert!(!plan.footprint.renew_digest && !plan.footprint.outdates_digest);
            let notes = plan.footprint.side_effects.concat();
            assert!(!notes.contains("digest"), "{notes}");
            assert_eq!(notes.contains("An IPTC block is created."), !has_iptc, "{notes}");
        }
        // A packet in an old form goes into the standard chunk, and the review says so.
        let packet = crate::synth::xmp_packet(&["a"]);
        let old = crate::synth::png_text_chunk("XML:com.adobe.xmp", packet.as_bytes()).unwrap();
        let f = of(vec![old], vec![xmp_subject(&["a"])]);
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
        let said = "The XMP packet goes into the chunk that the XMP specification gives it.";
        assert!(plan.footprint.side_effects.iter().any(|note| note == said));
    }

    #[test]
    fn mwg_keywords_expand_by_profile() {
        let field = keywords();
        // No IPTC block: it is created with the same list, its declaration and its digest, and the
        // review says so. A digest without a block is stale, and stays as it is (ExifTool does so).
        for (digest, renew) in [(DigestState::Absent, true), (DigestState::Stale, false)] {
            let f = facts(vec![xmp_subject(&["old"])], false, digest);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "a; b")]);
            assert_eq!(plan.state, PlanState::Change);
            assert_eq!(
                effects(&plan),
                [
                    ("IPTC:Keywords".to_string(), items(&["a", "b"])),
                    ("XMP-dc:Subject".to_string(), items(&["a", "b"]))
                ]
            );
            assert_eq!(plan.footprint.renew_digest, renew, "{digest:?}");
            assert!(plan.footprint.declare_utf8);
            assert_eq!(plan.footprint.containers, [Container::Iptc, Container::Xmp]);
            let notes = &plan.footprint.side_effects;
            assert!(notes.iter().any(|n| n == "An IPTC block is created."), "{notes:?}");
        }
        // Removing all keywords, or an edit of an XMP tag, creates no block.
        for (field, text) in [(&field, ""), (&field, "---old"), (&subject(), "a; b")] {
            let f = facts(vec![xmp_subject(&["old"])], false, DigestState::Absent);
            let plan = plan_for(&f, std::slice::from_ref(field), &[op("1", field, text)]);
            assert_eq!(plan.state, PlanState::Change);
            assert_eq!(plan.footprint.containers, [Container::Xmp], "{text:?}");
            assert!(!plan.footprint.renew_digest, "{text:?}");
        }

        // An IPTC block: both, and a new digest unless the old one is stale.
        for (digest, renew) in [
            (DigestState::Absent, true),
            (DigestState::Matching, true),
            (DigestState::Stale, false),
        ] {
            let f = facts(vec![iptc_keywords(&["old"])], true, digest);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "a; b")]);
            assert_eq!(
                effects(&plan),
                [
                    ("IPTC:Keywords".to_string(), items(&["a", "b"])),
                    ("XMP-dc:Subject".to_string(), items(&["a", "b"]))
                ]
            );
            assert_eq!(plan.footprint.renew_digest, renew, "{digest:?}");
            assert_eq!(plan.footprint.containers, [Container::Iptc, Container::Xmp]);
            assert_eq!(plan.changes[0].before, FieldValue::List(vec!["old".into()]));
        }
    }

    /// An edit that changes a split list of image resources joins it, and the review says so; one that
    /// changes nothing of the list does not. Nor is a list in one segment cut without a word.
    #[test]
    fn that_a_split_list_is_joined_or_a_long_one_is_cut_is_a_side_effect() {
        let with_data = |id, data: &[u8]| {
            let resource = crate::synth::photoshop_resource(id, data).unwrap();
            crate::synth::segment(0xed, &[&b"Photoshop 3.0\0"[..], &resource].concat()).unwrap()
        };
        let part = |id| with_data(id, b"data");
        let of = |segments: Vec<Vec<u8>>| {
            let spec = crate::synth::JpegSpec {
                segments,
                ..Default::default()
            };
            Structure::of(&crate::synth::jpeg(&spec).unwrap())
        };
        let (one, split) = (of(vec![part(0x03ed)]), of(vec![part(0x03ed), part(0x040a)]));
        assert!(!one.has_split_photoshop(true, true) && split.has_split_photoshop(true, false));
        let says = |structure: &Structure, digest, field: &FieldDefinition, text: &str| {
            let mut f = facts(vec![xmp_subject(&["other"]), iptc_keywords(&["old"])], true, digest);
            f.structure = structure.clone();
            let plan = plan_for(&f, std::slice::from_ref(field), &[op("1", field, text)]);
            assert!(!plan.footprint.effects.is_empty(), "{text}");
            let effects = plan.footprint.side_effects.concat();
            let (joined, cut) = ("what stays of it is joined", "may not fit one segment");
            (effects.contains(joined), effects.contains(cut))
        };
        let (absent, matching) = (DigestState::Absent, DigestState::Matching);
        let (joined, cut, neither) = ((true, false), (false, true), (false, false));
        assert_eq!(says(&split, matching, &keywords(), "new"), joined);
        assert_eq!(says(&split, matching, &keywords(), ""), joined);
        assert_eq!(says(&one, matching, &keywords(), "new"), neither);
        assert_eq!(says(&split, matching, &subject(), "new"), neither);
        // The IPTC block holds the value already: only a digest that is new changes the list.
        assert_eq!(says(&split, matching, &keywords(), "old"), neither);
        assert_eq!(says(&split, absent, &keywords(), "old"), joined);

        // A list in one segment with some room, and with less than a value needs.
        let room = |bytes: usize| of(vec![with_data(0x040a, &vec![7; 65_519 - 12 - bytes])]);
        assert_eq!(says(&room(72), matching, &keywords(), "new"), neither);
        assert_eq!(says(&room(91), matching, &keywords(), "four; more; of; them"), cut);
        assert_eq!(says(&room(97), matching, &keywords(), "four; more; of; them"), neither);
        let iptc_alone = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string()],
            ..keywords()
        };
        assert_eq!(says(&room(91), matching, &iptc_alone, "four; more; of; them"), cut);
        assert_eq!(says(&room(40), matching, &keywords(), "new"), cut);
        assert_eq!(says(&room(1), absent, &keywords(), "old"), cut);
        assert_eq!(says(&room(1), matching, &keywords(), "old"), neither);
        assert_eq!(says(&room(1), matching, &keywords(), ""), neither);
        assert_eq!(says(&room(1), matching, &subject(), "new"), neither);
        // Long and split: said once.
        let long = of(vec![with_data(0x040a, &[7; 65_400]), with_data(0x040a, &[7; 65_400])]);
        assert_eq!(says(&long, matching, &keywords(), "new"), joined);
        // A list that is created.
        let many: Vec<String> = (0..2000).map(|n| format!("{n:060}")).collect();
        assert_eq!(says(&of(vec![]), matching, &keywords(), &many.join("; ")), cut);

        // Of several lists, those that the edit changes: the one with the block, and the one that has the
        // digest where that is renewed.
        let comment = || crate::synth::segment(0xfe, b"between").unwrap();
        let block = || crate::synth::iptc_segment(&["old"]).unwrap();
        let full = || with_data(0x040a, &[7; 65_518 - 12]);
        for (segments, renewed, not_renewed) in [
            (vec![part(0x03ed), part(0x040a), comment(), block()], neither, neither),
            (vec![part(0x0bb7), comment(), part(0x03ed), block()], joined, joined),
            (vec![block(), comment(), part(0x0425), part(0x03ed)], joined, neither),
            (vec![full(), comment(), block()], neither, neither),
            (vec![full(), comment(), part(0x03ed)], cut, cut),
        ] {
            let structure = of(segments);
            assert_eq!(structure.jpeg().unwrap().photoshop.len(), 2);
            assert_eq!(says(&structure, matching, &keywords(), "new"), renewed);
            assert_eq!(says(&structure, matching, &iptc_alone, "new"), not_renewed);
            assert_eq!(says(&structure, matching, &subject(), "new"), neither);
            assert_eq!(says(&structure, matching, &keywords(), "old"), neither);
            let emptied = if renewed == cut { neither } else { renewed };
            assert_eq!(says(&structure, matching, &keywords(), ""), emptied);
        }

        // Several digests: also those that are renewed although the block stays as it is.
        let with_digests = |segments: &[Vec<u8>], stored: [&str; 2], text: &str| {
            let of_digest = |stored: &&str| digests(stored, "").swap_remove(0);
            let current = digests("", "aaaa").swap_remove(1);
            let held = [vec![xmp_subject(&["other"]), iptc_keywords(&["old"]), current]].concat();
            let held = [held, stored.iter().map(of_digest).collect()].concat();
            let mut f = facts(held, true, matching);
            f.structure = of(segments.to_vec());
            let field = keywords();
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, text)]);
            let effects = plan.footprint.side_effects.concat();
            (
                effects.contains("what stays of it is joined"),
                effects.contains("may not fit one segment"),
            )
        };
        let digest = || part(0x0425);
        let split = [block(), comment(), digest(), comment(), part(0x03ed), digest()];
        let (both, one) = (["aaaa", "aaaa"], ["cccc", "aaaa"]);
        assert_eq!(with_digests(&split, one, "new"), joined);
        assert_eq!(with_digests(&split, one, "old"), joined);
        assert_eq!(with_digests(&split, both, "new"), joined);
        assert_eq!(with_digests(&split, both, "old"), neither);
        let block_split = [digest(), comment(), part(0x03ed), block(), comment(), digest()];
        assert_eq!(with_digests(&block_split, one, "new"), joined);
        assert_eq!(with_digests(&block_split, one, "old"), neither);
        // Another digest may be shorter than a new one.
        let of_room = |room: usize| [with_data(0x040a, &vec![7; 65_519 - 12 - room])];
        assert_eq!(with_digests(&of_room(89), one, "new"), neither);
        assert_eq!(with_digests(&of_room(87), one, "new"), cut);
        // A list of digests alone that is nearly full.
        let full = [block(), comment(), digest(), with_data(0x0425, &[7; 65_470])];
        assert_eq!(with_digests(&full[..3], one, "old"), neither);
        assert_eq!(with_digests(&[&full[..2], &full[3..]].concat(), one, "old"), cut);
        assert_eq!(with_digests(&[&full[..2], &full[3..]].concat(), both, "old"), neither);
    }

    #[test]
    fn the_mwg_read_prefers_iptc_only_without_xmp_or_with_a_stale_digest() {
        let field = keywords();
        let read = |occurrences: Vec<TagOccurrence>, digest| {
            let has_iptc = occurrences.iter().any(|o| o.family0 == "IPTC");
            let f = facts(occurrences, has_iptc, digest);
            display(&read_field(&field, &f.snapshot, &f.profile))
        };
        assert_eq!(read(vec![], DigestState::Absent), "");
        assert_eq!(read(vec![xmp_subject(&["x1", "x2"])], DigestState::Absent), "x1; x2;");
        assert_eq!(read(vec![iptc_keywords(&["i1"])], DigestState::Absent), "i1;");
        assert_eq!(read(vec![iptc_keywords(&["i1"])], DigestState::Stale), "i1;");
        let both = || vec![xmp_subject(&["x1"]), iptc_keywords(&["i1"])];
        assert_eq!(read(both(), DigestState::Absent), "x1;");
        assert_eq!(read(both(), DigestState::Matching), "x1;");
        assert_eq!(read(both(), DigestState::Stale), "i1;");
    }

    /// A container that is there and was not read.
    fn not_decoded(family0: &str) -> TagOccurrence {
        let what = MetadataValue::Unsupported(format!("{family0}, not decoded"));
        occurrence(family0, family0, crate::model::NOT_DECODED, "JPEG", what)
    }

    #[test]
    fn what_is_not_found_in_a_container_that_was_not_read_is_unknown_and_not_missing() {
        let read = |tag: &str, occurrences: Vec<TagOccurrence>| {
            let mut field = keywords();
            field.tags = vec![tag.to_string()];
            let f = facts(occurrences, false, DigestState::Absent);
            read_field(&field, &f.snapshot, &f.profile)
        };
        let unread = |family0: &str| FieldValue::Unsupported(format!("{family0}, not decoded"));
        for (tag, container) in [
            ("XMP-photoshop:City", "XMP"),
            ("IPTC:City", "Photoshop"),
            ("MWG:Keywords", "XMP"),
            ("MWG:Keywords", "Photoshop"),
            // Tags that FastTagger does not write.
            ("XMP:XMP-own:Thing", "XMP"),
            ("IPTC:Writer-Editor", "Photoshop"),
            ("Photoshop:IPTCDigest", "Photoshop"),
            ("EXIF:Artist", "EXIF"),
            ("IFD0:Artist", "EXIF"),
            ("GPS:GPSLatitude", "EXIF"),
            ("Artist", "EXIF"),
            ("Artist", "XMP"),
        ] {
            assert_eq!(read(tag, vec![not_decoded(container)]), unread(container), "{tag}");
            assert_eq!(read(tag, vec![]), FieldValue::Missing, "{tag}");
        }
        for (tag, container) in [
            ("XMP-photoshop:City", "Photoshop"),
            ("IPTC:City", "XMP"),
            ("EXIF:Artist", "XMP"),
        ] {
            assert_eq!(read(tag, vec![not_decoded(container)]), FieldValue::Missing, "{tag}");
        }
        // What was found counts, but for the composite where the other container could count.
        let found = FieldValue::List(vec!["x1".to_string()]);
        let with_xmp = |container: &str| vec![xmp_subject(&["x1"]), not_decoded(container)];
        assert_eq!(read("XMP-dc:Subject", with_xmp("XMP")), found);
        assert_eq!(read("MWG:Keywords", with_xmp("XMP")), found);
        assert_eq!(read("MWG:Keywords", with_xmp("Photoshop")), unread("Photoshop"));
        // Nothing is added to a value that is not known; the reason says why.
        for action in ["+++new", "---new"] {
            let action = parse_entry(action, TagKind::List).unwrap();
            let refusal = apply(&action, &unread("XMP"), &keywords()).unwrap_err();
            assert!(refusal.message.contains("XMP, not decoded"), "{}", refusal.message);
        }
    }

    #[test]
    fn what_the_backend_can_do_nothing_with_is_read_only() {
        let field = keywords();
        let mut f = facts(vec![xmp_subject(&["old"])], false, DigestState::Absent);
        assert_eq!(read_only_reason(&f), None);
        let refusal = Refusal::new(RefusalCode::UnsupportedProfile, "nothing can be written here");
        f.refusal = Some(refusal.clone());
        assert_eq!(read_only_reason(&f), Some(refusal.clone()));
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "+++new")]);
        assert_eq!(plan.state, PlanState::Refused(refusal));
        // The inspector's answer is another one, and it comes first.
        jpeg_of(&mut f).afcp = true;
        assert!(read_only_reason(&f).is_some_and(|r| r.message.contains("an AFCP trailer")));
    }

    /// What an edit may make wrong although it changes no byte of it (SPEC.md §6.1): it is
    /// announced in the review of the edit, not for the photo as it is, and the photo is not read-only.
    #[test]
    fn what_an_edit_may_make_wrong_is_announced_in_the_plan() {
        let field = keywords();
        let mut f = facts(vec![xmp_subject(&["old"])], false, DigestState::Absent);
        let planned = |f: &FileFacts, entry: &str| plan_for(f, std::slice::from_ref(&field), &[op("1", &field, entry)]);
        assert_eq!(planned(&f, "+++new").footprint.risks, Vec::<String>::new());
        jpeg_of(&mut f).trailer.push(unknown_trailer(9));
        assert_eq!(read_only_reason(&f), None);
        let plan = planned(&f, "+++new");
        assert_eq!(plan.state, PlanState::Change);
        assert_eq!(plan.footprint.risks.len(), 1, "{:?}", plan.footprint.risks);
        assert!(plan.footprint.risks[0].contains("9 bytes after the end of the picture data"));
        assert_eq!(impact(&[plan.clone(), plan.clone()]).at_risk, 2);
        // Nothing is announced for an edit that changes nothing, and it is no risk of the batch.
        let same = planned(&f, "old");
        assert_eq!((same.state, same.footprint.risks), (PlanState::NoOp, vec![]));
        assert_eq!(impact(&[planned(&f, "old")]).at_risk, 0);
    }

    /// The toolkit note of a packet that is edited in place is its program's, and stays; a new packet
    /// has FastTagger's. A backend that rewrites whole packets signs each of them.
    #[test]
    fn the_toolkit_note_is_the_one_of_the_writer_of_the_packet() {
        let field = subject();
        let note = |text: &str| occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar(text));
        let ours = crate::xmp::TOOLKIT;
        let changed = ["the tag XMP:XMP-x:XMPToolkit changed outside the edit"];
        let verify = |before: Option<&str>, after: Option<&str>, whole_packets: Option<&str>, new: bool| {
            let mut source: Vec<TagOccurrence> = before.map(note).into_iter().collect();
            source.extend((!new).then(|| xmp_subject(&["old"])));
            let f = facts(source, false, DigestState::Absent);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
            let mut occurrences: Vec<TagOccurrence> = after.map(note).into_iter().collect();
            occurrences.push(xmp_subject(&["new"]));
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences },
                &plan.footprint,
                whole_packets,
                Moves::default(),
            )
        };
        let none = Vec::<String>::new();
        // In place: the note stays, and is there in a new packet only.
        assert_eq!(verify(Some("T"), Some("T"), None, false), none);
        assert_eq!(verify(None, None, None, false), none);
        assert_eq!(verify(None, Some(ours), None, true), none);
        assert_eq!(verify(Some("T"), Some(ours), None, false), changed);
        assert_eq!(verify(Some("T"), None, None, false), changed);
        assert_eq!(verify(None, Some(ours), None, false), changed);
        assert_eq!(verify(None, Some("T"), None, true), changed);
        // Whole packets: each is signed.
        assert_eq!(verify(Some("T"), Some("W"), Some("W"), false), none);
        assert_eq!(verify(None, Some("W"), Some("W"), false), none);
        assert_eq!(verify(Some("T"), Some(ours), Some("W"), false), changed);
    }

    #[test]
    fn the_side_effects_on_the_packet_are_those_of_the_backend() {
        let field = subject();
        let notes = |segments: Vec<Vec<u8>>, occurrences: Vec<TagOccurrence>, whole: Option<&str>, text: &str| {
            let mut f = facts(occurrences, false, DigestState::Absent);
            f.structure = Structure::of(
                &crate::synth::jpeg(&crate::synth::JpegSpec {
                    segments,
                    ..Default::default()
                })
                .unwrap(),
            );
            f.rewrites_whole_packets = whole.map(str::to_string);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, text)]);
            plan.footprint.side_effects
        };
        let packet = || vec![crate::synth::xmp_segment(&crate::synth::xmp_packet(&["old"])).unwrap()];
        let old = || vec![xmp_subject(&["old"])];
        let more = || {
            vec![
                xmp_subject(&["old"]),
                occurrence("XMP", "XMP-xmp", "Rating", "", scalar("3")),
            ]
        };
        let whole = ["The XMP packet is rewritten; its toolkit note becomes the writer's (W)."];
        let created = ["An XMP packet is created, with FastTagger's toolkit note."];
        let removed = ["The XMP packet is removed when nothing is left in it."];
        assert_eq!(notes(packet(), old(), Some("W"), "new"), whole);
        assert_eq!(notes(packet(), old(), None, "new"), Vec::<String>::new());
        assert_eq!(notes(vec![], vec![], None, "new"), created);
        assert_eq!(notes(packet(), old(), None, ""), removed);
        assert_eq!(notes(packet(), more(), None, ""), Vec::<String>::new());
    }

    #[test]
    fn operations_are_applied_in_order_and_a_no_op_is_no_plan() {
        let field = keywords();
        let f = facts(vec![xmp_subject(&["a", "b"])], false, DigestState::Absent);
        let plan = plan_for(
            &f,
            std::slice::from_ref(&field),
            &[
                op("1", &field, "+++c"),
                op("2", &field, "---a"),
                op("3", &field, "+++d"),
            ],
        );
        assert_eq!(
            effects(&plan),
            [
                ("IPTC:Keywords".to_string(), items(&["b", "c", "d"])),
                ("XMP-dc:Subject".to_string(), items(&["b", "c", "d"]))
            ]
        );
        assert_eq!(plan.operation_ids, ["1", "2", "3"]);
        // The operations cancel out: nothing to write.
        let plan = plan_for(
            &f,
            std::slice::from_ref(&field),
            &[op("1", &field, "+++c"), op("2", &field, "---c")],
        );
        assert_eq!(plan.state, PlanState::NoOp);
        assert!(plan.footprint.effects.is_empty() && plan.changes.is_empty());
        // The same items in another order are a change (SPEC.md §3.6).
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "b; a")]);
        assert_eq!(plan.state, PlanState::Change);
    }

    #[test]
    fn overlapping_fields_coalesce_or_are_refused() {
        let mwg = keywords();
        let direct = FieldDefinition {
            id: "subject".into(),
            label: "Subject".into(),
            tags: vec!["XMP-dc:Subject".into()],
            ..keywords()
        };
        let both_tags = FieldDefinition {
            id: "pair".into(),
            label: "Pair".into(),
            tags: vec!["IPTC:Keywords".into(), "XMP-dc:Subject".into()],
            ..keywords()
        };
        let fields = [mwg.clone(), direct.clone(), both_tags.clone()];
        let f = facts(vec![], false, DigestState::Absent);
        // composite and direct, identical: one effect on the tag, both fields named.
        let plan = plan_for(&f, &fields, &[op("1", &mwg, "a"), op("2", &direct, "a")]);
        assert_eq!(plan.state, PlanState::Change);
        assert_eq!(plan.footprint.effects.len(), 2);
        assert_eq!(plan.footprint.effects[0].fields, ["Keywords"]);
        assert_eq!(plan.footprint.effects[1].fields, ["Keywords", "Subject"]);
        // composite and direct, conflicting: refused, with the fields and the tag.
        let plan = plan_for(&f, &fields, &[op("1", &mwg, "a"), op("2", &direct, "b")]);
        let PlanState::Refused(refusal) = &plan.state else {
            unreachable!("{:?}", plan.state)
        };
        assert_eq!(refusal.code, RefusalCode::IncompatibleEffects);
        assert!(
            refusal.message.contains("Keywords")
                && refusal.message.contains("Subject")
                && refusal.message.contains("XMP-dc:Subject")
        );
        // direct and direct (a two-tag field and a one-tag field), compatible: disjoint effects are combined.
        let plan = plan_for(&f, &fields, &[op("1", &both_tags, "a"), op("2", &direct, "a")]);
        assert_eq!(
            effects(&plan),
            [
                ("IPTC:Keywords".to_string(), items(&["a"])),
                ("XMP-dc:Subject".to_string(), items(&["a"]))
            ]
        );
        // composite and composite-like pair, conflicting.
        let plan = plan_for(&f, &fields, &[op("1", &both_tags, "a"), op("2", &mwg, "z")]);
        assert!(matches!(&plan.state, PlanState::Refused(r) if r.code == RefusalCode::IncompatibleEffects));
        assert_eq!(impact(&[plan]).invalid, 1);
    }

    #[test]
    fn a_changed_field_definition_is_a_conflict_that_keeps_the_intent() {
        let field = keywords();
        let staged = op("1", &field, "a");
        let changed = FieldDefinition {
            tags: vec!["XMP-dc:Subject".into()],
            ..field.clone()
        };
        let plan = plan_for(
            &facts(vec![], false, DigestState::Absent),
            &[changed],
            std::slice::from_ref(&staged),
        );
        assert!(matches!(&plan.state, PlanState::Conflict(c) if c.code == ConflictCode::FieldDefinitionChanged));
        assert_eq!(plan.operation_ids, ["1"], "the operation is still there");
        // A renamed label is not a changed definition.
        let renamed = FieldDefinition {
            label: "Stichwörter".into(),
            ..field
        };
        let plan = plan_for(&facts(vec![], false, DigestState::Absent), &[renamed], &[staged]);
        assert_eq!(plan.state, PlanState::Change);
    }

    #[test]
    fn unwritable_files_and_values_are_refused_before_anything_happens() {
        let field = keywords();
        let ops = [op("1", &field, "a")];
        let refused = |change: &dyn Fn(&mut FileFacts), ops: &[PlannedOperation]| {
            let mut f = facts(vec![iptc_keywords(&["old"])], true, DigestState::Absent);
            change(&mut f);
            match plan_for(&f, std::slice::from_ref(&field), ops).state {
                PlanState::Refused(refusal) => refusal.code,
                other => unreachable!("{other:?}"),
            }
        };
        assert_eq!(
            refused(&|f| f.revision.identity.links = 2, &ops),
            RefusalCode::NotAPlainFile
        );
        assert_eq!(
            refused(&|f| f.revision.identity.regular = false, &ops),
            RefusalCode::NotAPlainFile
        );
        assert_eq!(
            refused(&|f| f.profile.sidecars.push("IMG_0001.xmp".into()), &ops),
            RefusalCode::AssociatedSidecar
        );
        if crate::fsops::REPLACE_KEEPS_REPLACED {
            // Windows keeps the replaced photo next to it under its name with 48 more
            // characters, and a name ends at 255: 208 characters are one too many, 207 fit.
            let named = |length: usize| format!("C:\\photos\\{}.jpg", "n".repeat(length - 4));
            assert_eq!(refused(&|f| f.path = named(208), &ops), RefusalCode::NotWritable);
            let mut fits = facts(vec![iptc_keywords(&["old"])], true, DigestState::Absent);
            fits.path = named(207);
            assert_eq!(
                plan_for(&fits, std::slice::from_ref(&field), &ops).state,
                PlanState::Change
            );
        }
        // A value that XMP cannot hold, also when it was staged before that was checked.
        let mut control = op("1", &field, "a");
        control.action = EditAction::Append(vec!["a\u{1}".to_string()]);
        assert_eq!(refused(&|_| {}, &[control]), RefusalCode::InvalidValue);
        assert_eq!(
            refused(&|f| jpeg_of(f).afcp = true, &ops),
            RefusalCode::UnsupportedProfile
        );
        assert_eq!(
            refused(&|f| f.snapshot.occurrences.push(iptc_keywords(&["again"])), &ops),
            RefusalCode::UnsupportedProfile
        );
        // 65 bytes do not fit an IPTC keyword; 64 do, and a multi-byte character counts by its bytes.
        let long = [op("1", &field, &"k".repeat(65))];
        assert_eq!(refused(&|_| {}, &long), RefusalCode::InvalidValue);
        let multibyte = [op("1", &field, &"å".repeat(33))];
        assert_eq!(refused(&|_| {}, &multibyte), RefusalCode::InvalidValue);
        let fits = plan_for(
            &facts(vec![iptc_keywords(&["old"])], true, DigestState::Absent),
            std::slice::from_ref(&field),
            &[op("1", &field, &"k".repeat(64))],
        );
        assert_eq!(fits.state, PlanState::Change);
        // Without an IPTC block the same long keyword does not fit the one that would be created. XMP
        // alone has no limit.
        let without = facts(vec![], false, DigestState::Absent);
        let plan = plan_for(&without, std::slice::from_ref(&field), &long);
        assert!(matches!(&plan.state, PlanState::Refused(r) if r.code == RefusalCode::InvalidValue));
        let field = subject();
        let long = [op("1", &field, &"k".repeat(65))];
        let xmp_only = plan_for(&without, std::slice::from_ref(&field), &long);
        assert_eq!(xmp_only.state, PlanState::Change);
    }

    #[test]
    fn impact_counts_plans_and_estimates_space() {
        let field = keywords();
        let change = plan_for(
            &facts(vec![], false, DigestState::Absent),
            std::slice::from_ref(&field),
            &[op("1", &field, "a")],
        );
        let no_op = plan_for(
            &facts(vec![xmp_subject(&["a"])], false, DigestState::Absent),
            std::slice::from_ref(&field),
            &[op("1", &field, "a")],
        );
        let mut read_only = facts(vec![], false, DigestState::Absent);
        jpeg_of(&mut read_only).afcp = true;
        let unsupported = plan_for(&read_only, std::slice::from_ref(&field), &[op("1", &field, "a")]);
        let i = impact(&[change.clone(), change, no_op, unsupported]);
        assert_eq!(
            (i.will_change, i.no_op, i.unsupported, i.conflict, i.invalid),
            (2, 1, 1, 0, 0)
        );
        assert_eq!(i.targets.get("XMP-dc:Subject"), Some(&2));
        assert_eq!((i.bytes_to_retain, i.largest_file), (2000, 1000));
        assert!(i.peak_bytes() > 3000);
    }

    #[test]
    fn verification_accepts_exactly_the_footprint() {
        let field = keywords();
        let source = vec![
            xmp_subject(&["old"]),
            occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("Adobe XMP Core")),
            occurrence("XMP", "XMP-xmp", "Rating", "JPEG-APP1-XMP", scalar("3")),
            iptc_keywords(&["old"]),
            occurrence(
                "IPTC",
                "IPTC",
                "ApplicationRecordVersion",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("4"),
            ),
            occurrence(
                "File",
                "File",
                "CurrentIPTCDigest",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("aaaa"),
            ),
            occurrence("File", "System", "FileName", "System", scalar("a.jpg")),
        ];
        let f = facts(source.clone(), true, DigestState::Absent);
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
        let toolkit = "Image::ExifTool 13.64";
        let good = vec![
            xmp_subject(&["new"]),
            occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar(toolkit)),
            occurrence("XMP", "XMP-xmp", "Rating", "JPEG-APP1-XMP", scalar("3")),
            // A single item comes back as a scalar: still the planned list.
            occurrence("IPTC", "IPTC", "Keywords", "JPEG-APP13-Photoshop-IPTC", scalar("new")),
            occurrence(
                "IPTC",
                "IPTC",
                "ApplicationRecordVersion",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("4"),
            ),
            occurrence(
                "File",
                "File",
                "CurrentIPTCDigest",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("bbbb"),
            ),
            occurrence(
                "Photoshop",
                "Photoshop",
                "IPTCDigest",
                "JPEG-APP13-Photoshop",
                scalar("bbbb"),
            ),
            occurrence("File", "System", "FileName", "System", scalar("prepared.jpg")),
        ];
        let check = |prepared: Vec<TagOccurrence>| {
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                &plan.footprint,
                Some(toolkit),
                Moves::default(),
            )
        };
        assert_eq!(check(good.clone()), Vec::<String>::new());

        let mut wrong_value = good.clone();
        wrong_value[0] = xmp_subject(&["new", "extra"]);
        assert_eq!(
            check(wrong_value),
            ["the tag XMP-dc:Subject does not hold the planned value"]
        );

        let mut unrelated = good.clone();
        unrelated[2] = occurrence("XMP", "XMP-xmp", "Rating", "JPEG-APP1-XMP", scalar("5"));
        assert_eq!(
            check(unrelated),
            ["the tag XMP:XMP-xmp:Rating changed outside the edit"]
        );

        let mut lost = good.clone();
        lost.remove(2);
        assert_eq!(check(lost), ["the tag XMP:XMP-xmp:Rating changed outside the edit"]);

        let mut stale_digest = good.clone();
        stale_digest[6] = occurrence(
            "Photoshop",
            "Photoshop",
            "IPTCDigest",
            "JPEG-APP13-Photoshop",
            scalar("cccc"),
        );
        assert_eq!(
            check(stale_digest),
            [
                "the IPTC digest was not renewed",
                "the tag Photoshop:Photoshop:IPTCDigest changed outside the edit"
            ]
        );

        let mut other_toolkit = good.clone();
        other_toolkit[1] = occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("Something else"));
        assert_eq!(
            check(other_toolkit),
            ["the tag XMP:XMP-x:XMPToolkit changed outside the edit"]
        );

        let mut moved = good.clone();
        moved[2] = occurrence("XMP", "XMP-xmp", "Rating", "JPEG-APP1-XMP-elsewhere", scalar("3"));
        assert_eq!(
            check(moved).len(),
            2,
            "a tag that moved is gone from one place and new in another"
        );

        let mut warned = good;
        warned.push(occurrence(
            "ExifTool",
            "ExifTool",
            "Warning",
            "ExifTool",
            scalar("Bad XMP"),
        ));
        assert_eq!(
            check(warned),
            ["the prepared file has a warning that the original does not have"]
        );
    }

    /// No edit changes what a description of the packet is about, whichever way the backend writes.
    #[test]
    fn what_a_description_is_about_is_never_a_side_effect() {
        let field = subject();
        let about = |uri: &str| occurrence("XMP", "XMP-rdf", "About", "JPEG-APP1-XMP", scalar(uri));
        let with = |abouts: &[&str], keywords: &[&str]| -> Vec<TagOccurrence> {
            let abouts = abouts.iter().map(|uri| about(uri));
            abouts.chain([xmp_subject(keywords)]).collect()
        };
        let violation = ["the tag XMP:XMP-rdf:About changed outside the edit"];
        for (before, after, is_same) in [
            (&["uuid:a"][..], &["uuid:a"][..], true),
            (&["uuid:a", "uuid:a"], &["uuid:a", "uuid:a"], true),
            (&[], &[], true),
            // Another value, gone, or there where nothing was said.
            (&["uuid:a"], &["uuid:b"], false),
            (&["uuid:a"], &[""], false),
            (&["uuid:a"], &[], false),
            (&[], &["uuid:a"], false),
            // Once more, also with the same value, or once less.
            (&["uuid:a"], &["uuid:a", "uuid:a"], false),
            (&["uuid:a"], &["uuid:a", "uuid:b"], false),
            (&["uuid:a", "uuid:a"], &["uuid:a"], false),
            (&["uuid:a", "uuid:b"], &["uuid:b", "uuid:a"], false),
        ] {
            let f = facts(with(before, &["old"]), false, DigestState::Absent);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
            let prepared = Snapshot {
                occurrences: with(after, &["new"]),
            };
            for whole_packets in [None, Some("Image::ExifTool 13.64")] {
                let found = verify_snapshot(&f.snapshot, &prepared, &plan.footprint, whole_packets, Moves::default());
                let expected = if is_same { &[][..] } else { &violation[..] };
                assert_eq!(found, expected, "{before:?} {after:?}");
            }
        }
    }

    /// A language or a type of a value, as the reader lists it.
    fn note(group: &str, name: &str, value: &str, of: &str, item: Option<usize>) -> TagOccurrence {
        TagOccurrence {
            note_of: Some(NoteOf {
                tag: TagId::new(group, of),
                item,
            }),
            ..occurrence("XMP", group, name, "JPEG-APP1-XMP", scalar(value))
        }
    }

    fn subject_lang(value: &str, item: Option<usize>) -> TagOccurrence {
        note("XMP-dc", "SubjectLang", value, "Subject", item)
    }

    /// The plan of one entry for a photo with these tags, and the violations of what was prepared.
    struct NotesCase {
        facts: FileFacts,
        plan: Plan,
    }

    impl NotesCase {
        fn new(source: &[TagOccurrence], field: &FieldDefinition, text: &str) -> NotesCase {
            let mut facts = facts(source.to_vec(), false, DigestState::Absent);
            facts.rewrites_whole_packets = None;
            let plan = plan_for(&facts, std::slice::from_ref(field), &[op("1", field, text)]);
            assert_eq!(plan.state, PlanState::Change, "{text}");
            NotesCase { facts, plan }
        }

        fn notes(&self) -> Vec<(String, Option<usize>)> {
            let note = |note: &Note| {
                let MetadataValue::Scalar(value) = &note.value else {
                    unreachable!("{note:?}")
                };
                (value.clone(), note.of.item)
            };
            self.plan.footprint.notes.iter().map(note).collect()
        }

        fn check(&self, prepared: &[TagOccurrence]) -> Vec<String> {
            let prepared = Snapshot {
                occurrences: prepared.to_vec(),
            };
            let none = Moves::default();
            verify_snapshot(&self.facts.snapshot, &prepared, &self.plan.footprint, None, none)
        }
    }

    /// SPEC.md §9.3: a language or a type goes with the value that the edit takes out, and
    /// nothing else of that name does.
    #[test]
    fn a_language_or_a_type_goes_with_its_value_and_nothing_else_of_the_name_does() {
        let own = |value: &str| occurrence("XMP", "XMP-dc", "SubjectLang", "JPEG-APP1-XMP", scalar(value));
        let datatype = |item: usize| note("XMP-dc", "SubjectDatatype", "urn:t", "Subject", Some(item));
        let creator_lang = || note("XMP-dc", "CreatorLang", "de", "Creator", Some(0));
        let creator = || occurrence("XMP", "XMP-dc", "Creator", "JPEG-APP1-XMP", list(&["me"]));
        let source = [
            xmp_subject(&["river", "two", "see"]),
            subject_lang("de", Some(0)),
            subject_lang("de", Some(2)),
            datatype(2),
            own("de"),
            creator(),
            creator_lang(),
        ];
        let case = NotesCase::new(&source, &subject(), "---river");
        assert_eq!(
            case.notes(),
            [("de".to_string(), Some(1)), ("urn:t".to_string(), Some(1))]
        );
        assert_eq!(
            case.plan.footprint.side_effects,
            [
                "An XMP packet is created, with FastTagger's toolkit note.",
                "The language or the type that the XMP packet gives for a removed value goes with it (XMP-dc:SubjectLang)."
            ]
        );
        let good = [
            own("de"),
            xmp_subject(&["two", "see"]),
            subject_lang("de", Some(1)),
            datatype(1),
            creator(),
            creator_lang(),
        ];
        assert_eq!(case.check(&good), Vec::<String>::new());
        // What else may have happened, in the place of one of these.
        let lang = ["the tag XMP:XMP-dc:SubjectLang changed outside the edit"];
        let datatypes = ["the tag XMP:XMP-dc:SubjectDatatype changed outside the edit"];
        let creators = ["the tag XMP:XMP-dc:CreatorLang changed outside the edit"];
        let nothing: Vec<TagOccurrence> = Vec::new();
        let of_whole = || subject_lang("de", None);
        let cases: Vec<(&str, usize, Vec<TagOccurrence>, &[&str])> = vec![
            // A note whose value stays is gone, is another, or is at another value.
            ("gone", 2, nothing.clone(), &lang),
            ("another value", 2, vec![subject_lang("nb", Some(1))], &lang),
            ("at another value", 2, vec![subject_lang("de", Some(0))], &lang),
            ("where it was", 2, vec![subject_lang("de", Some(2))], &lang),
            ("of all values", 2, vec![of_whole()], &lang),
            ("the type is gone", 3, nothing.clone(), &datatypes),
            ("the type is at another value", 3, vec![datatype(0)], &datatypes),
            // One is new, or did not go.
            (
                "did not go",
                2,
                vec![subject_lang("de", Some(0)), subject_lang("de", Some(1))],
                &lang,
            ),
            (
                "twice",
                2,
                vec![subject_lang("de", Some(1)), subject_lang("de", Some(1))],
                &lang,
            ),
            ("a new one", 2, vec![subject_lang("de", Some(1)), of_whole()], &lang),
            ("a type of another value", 3, vec![datatype(1), datatype(0)], &datatypes),
            // A property with the name is none, whatever it holds, and is no edit's business.
            ("a property for it", 2, vec![own("de")], &lang),
            ("the property is gone", 0, nothing.clone(), &lang),
            ("the property changed", 0, vec![own("nb")], &lang),
            ("the property is there twice", 0, vec![own("de"), own("de")], &lang),
            ("a note for the property", 0, vec![of_whole()], &lang),
            (
                "a note of another tag",
                2,
                vec![note("XMP-dc", "SubjectLang", "de", "Creator", Some(1))],
                &lang,
            ),
            // A note of a value that is not edited.
            ("of another tag, gone", 5, nothing.clone(), &creators),
            (
                "of another tag, another",
                5,
                vec![note("XMP-dc", "CreatorLang", "nb", "Creator", Some(0))],
                &creators,
            ),
            (
                "of another tag, a property",
                5,
                vec![occurrence(
                    "XMP",
                    "XMP-dc",
                    "CreatorLang",
                    "JPEG-APP1-XMP",
                    scalar("de"),
                )],
                &creators,
            ),
        ];
        for (what, at, instead, expected) in cases {
            let mut prepared = good.to_vec();
            prepared.splice(at..=at, instead);
            let mut found = case.check(&prepared);
            found.dedup();
            assert_eq!(found, expected, "{what}");
        }
        // The same at another place of the file.
        let mut elsewhere = good.to_vec();
        elsewhere[2].path = "JPEG-APP1-XMP-elsewhere".to_string();
        assert_eq!(case.check(&elsewhere), lang);
        // Two notes of one value keep their order.
        let two = [
            xmp_subject(&["a", "b"]),
            subject_lang("de", Some(1)),
            subject_lang("fr", Some(1)),
        ];
        let case = NotesCase::new(&two, &subject(), "---a");
        let after = |first: &str, second: &str| {
            let one = |value: &str| subject_lang(value, Some(0));
            case.check(&[xmp_subject(&["b"]), one(first), one(second)])
        };
        assert_eq!(after("de", "fr"), Vec::<String>::new());
        assert_eq!(after("fr", "de"), lang);
    }

    #[test]
    fn the_notes_after_an_edit_are_those_of_the_values_that_stay() {
        let keywords = keywords();
        let all = [
            xmp_subject(&["a", "b", "c", "b"]),
            subject_lang("A", Some(0)),
            subject_lang("B", Some(1)),
            subject_lang("D", Some(3)),
            subject_lang("all", None),
        ];
        let expected = |notes: &[(&str, Option<usize>)]| -> Vec<(String, Option<usize>)> {
            notes.iter().map(|(value, item)| (value.to_string(), *item)).collect()
        };
        for (planned, notes) in [
            // Values that stay in the order of the list, the first of those that are the same.
            (&["a", "b", "c", "b"][..], "A0 B1 D3 all"),
            (&["a", "b", "c", "x"], "A0 B1 all"),
            (&["b", "c"], "B0 all"),
            (&["a", "c"], "A0 all"),
            (&["c", "b"], "D1 all"),
            (&["x", "y", "z", "b"], "B3 all"),
            // Values that get another place.
            (&["c", "b", "a"], "A2 D1 all"),
            (&["b", "c", "a"], "A2 B0 all"),
            (&["b", "b", "c", "a"], "A3 B0 D1 all"),
            (&["c", "b", "b"], "B2 D1 all"),
            (&["b", "b", "b", "b"], "B0 D1 all"),
            // Only what is said of all of them is left, or nothing.
            (&["c"], "all"),
            (&["x"], "all"),
            (&[], ""),
        ] {
            let effect = Effect {
                tag: TagId::new("XMP-dc", "Subject"),
                container: Container::Xmp,
                kind: TagKind::List,
                value: Some(planned.iter().map(|v| v.to_string()).collect()).filter(|v: &Vec<_>| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            };
            let snapshot = Snapshot {
                occurrences: all.to_vec(),
            };
            let found = notes_after(&[effect], &snapshot).into_iter().map(|note| {
                let item = note.of.item.map(|n| n.to_string()).unwrap_or_default();
                match note.value {
                    MetadataValue::Scalar(value) => format!("{value}{item}"),
                    other => unreachable!("{other:?}"),
                }
            });
            assert_eq!(found.collect::<Vec<String>>().join(" "), notes, "{planned:?}");
        }
        // A text keeps what is said of it when it gets another value, and takes it along when it
        // goes; also where it is the one item of a list.
        let city = default_field("city");
        let city_lang = |item| note("XMP-photoshop", "CityLang", "nb", "City", item);
        let of = |value: MetadataValue| occurrence("XMP", "XMP-photoshop", "City", "JPEG-APP1-XMP", value);
        let text = NotesCase::new(&[of(scalar("Oslo")), city_lang(None)], &city, "Bergen");
        assert_eq!(text.notes(), expected(&[("nb", None)]));
        let changed = ["the tag XMP:XMP-photoshop:CityLang changed outside the edit"];
        assert_eq!(
            text.check(&[of(scalar("Bergen")), city_lang(None)]),
            Vec::<String>::new()
        );
        assert_eq!(text.check(&[of(scalar("Bergen"))]), changed);
        let cleared = NotesCase::new(&[of(scalar("Oslo")), city_lang(None)], &city, "");
        assert_eq!(cleared.check(&[]), Vec::<String>::new());
        assert_eq!(cleared.check(&[city_lang(None)]), changed);
        let one = NotesCase::new(&[of(list(&["Oslo"])), city_lang(Some(0))], &city, "Bergen");
        assert_eq!(one.notes(), expected(&[("nb", Some(0))]));
        let several = [of(list(&["Oslo", "Bergen"])), city_lang(Some(0))];
        assert_eq!(NotesCase::new(&several, &city, "Bergen").notes(), expected(&[]));
        assert_eq!(
            NotesCase::new(&several, &city, "Oslo").notes(),
            expected(&[("nb", Some(0))])
        );
        // The alternatives of a text are tags of their own, and only the default language is edited.
        let title = default_field("title");
        let source = [
            occurrence("XMP", "XMP-dc", "Title", "JPEG-APP1-XMP", scalar("T")),
            note("XMP-dc", "TitleDatatype", "urn:t", "Title", None),
            occurrence("XMP", "XMP-dc", "Title-de", "JPEG-APP1-XMP", scalar("D")),
            note("XMP-dc", "TitleDatatype", "urn:d", "Title-de", None),
            note("XMP-dc", "TitleLang", "all", "Title-de", None),
        ];
        let cleared = NotesCase::new(&source, &title, "");
        assert_eq!(cleared.check(&source[2..]), Vec::<String>::new());
        let changed = ["the tag XMP:XMP-dc:TitleDatatype changed outside the edit"];
        assert_eq!(cleared.check(&source[1..]), changed);
        assert_eq!(
            cleared.check(&source[3..4])[..1],
            ["the tag XMP:XMP-dc:Title-de changed outside the edit"]
        );
        let only_the_other = [source[2].clone(), source[1].clone(), source[4].clone()];
        assert_eq!(cleared.check(&only_the_other), changed);
        assert_eq!(
            NotesCase::new(&source, &title, "N").notes(),
            expected(&[("urn:t", None)])
        );
        // Where nothing else is in the packet, it goes with the value and its note.
        let packet = crate::synth::xmp_segment(&crate::synth::xmp_packet(&["old"])).unwrap();
        let mut f = facts(
            vec![xmp_subject(&["old"]), subject_lang("de", Some(0))],
            false,
            DigestState::Absent,
        );
        f.rewrites_whole_packets = None;
        f.structure = Structure::of(
            &crate::synth::jpeg(&crate::synth::JpegSpec {
                segments: vec![packet],
                ..Default::default()
            })
            .unwrap(),
        );
        let plan = plan_for(&f, std::slice::from_ref(&keywords), &[op("1", &keywords, "")]);
        assert_eq!(
            plan.footprint.side_effects,
            [
                "The XMP packet is removed when nothing is left in it.",
                "The language or the type that the XMP packet gives for a removed value goes with it (XMP-dc:SubjectLang)."
            ]
        );
    }

    #[test]
    fn a_missing_record_version_may_appear_with_a_rewritten_iptc_block() {
        let field = keywords();
        let version =
            |name: &str, value: &str| occurrence("IPTC", "IPTC", name, "JPEG-APP13-Photoshop-IPTC", scalar(value));
        let charset = occurrence(
            "IPTC",
            "IPTC",
            "CodedCharacterSet",
            "JPEG-APP13-Photoshop-IPTC",
            scalar("\u{1b}%G"),
        );
        // An envelope record without its version dataset, as a real file has it.
        let source = vec![
            iptc_keywords(&["old"]),
            charset.clone(),
            version("ApplicationRecordVersion", "4"),
        ];
        let f = facts(source, true, DigestState::Stale);
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
        let check = |envelope: Option<&str>| {
            let mut prepared = vec![
                xmp_subject(&["new"]),
                occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("T")),
                iptc_keywords(&["new"]),
                charset.clone(),
                version("ApplicationRecordVersion", "4"),
            ];
            prepared.extend(envelope.map(|v| version("EnvelopeRecordVersion", v)));
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                &plan.footprint,
                Some("T"),
                Moves::default(),
            )
        };
        assert_eq!(check(None), Vec::<String>::new());
        assert_eq!(check(Some("4")), Vec::<String>::new());
        // Any other version is not what the writer is known to add.
        assert_eq!(
            check(Some("2")),
            ["the tag IPTC:IPTC:EnvelopeRecordVersion changed outside the edit"]
        );
    }

    #[test]
    fn an_iptc_block_may_declare_utf8_where_the_plan_says_so_and_the_declaration_goes_with_it() {
        let iptc =
            |name: &str, value: &str| occurrence("IPTC", "IPTC", name, "JPEG-APP13-Photoshop-IPTC", scalar(value));
        let declared = || iptc("CodedCharacterSet", DECLARES_UTF8);
        let envelope = || iptc("EnvelopeRecordVersion", "4");
        let version = || iptc("ApplicationRecordVersion", "4");
        let tag = |name: &str| FieldDefinition {
            id: name.to_string(),
            label: name.to_string(),
            tags: vec![format!("IPTC:{name}")],
            ..keywords()
        };
        let plan_of = |source: &[TagOccurrence], field: &FieldDefinition, text: &str| {
            let f = facts(source.to_vec(), !source.is_empty(), DigestState::Absent);
            let plan = plan_for(&f, std::slice::from_ref(field), &[op("1", field, text)]);
            assert_eq!(plan.state, PlanState::Change);
            (f, plan.footprint)
        };
        let violations = |(f, footprint): &(FileFacts, Footprint), prepared: Vec<TagOccurrence>| {
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                footprint,
                Some("T"),
                Moves::default(),
            )
        };
        let keyword = iptc_keywords;
        let charset = "the tag IPTC:IPTC:CodedCharacterSet changed outside the edit";

        // A new block, and one that declares nothing: it may declare UTF-8 or leave it.
        for source in [vec![], vec![keyword(&["old"]), version()]] {
            let planned = plan_of(&source, &tag("Keywords"), "new");
            assert!(planned.1.declare_utf8);
            let note = "The IPTC block gets the declaration that its text is UTF-8.";
            assert!(planned.1.side_effects.iter().any(|n| n == note));
            let plain = vec![keyword(&["new"]), version()];
            assert_eq!(violations(&planned, plain.clone()), Vec::<String>::new());
            let with = |more: Vec<TagOccurrence>| [plain.clone(), more].concat();
            assert_eq!(
                violations(&planned, with(vec![declared(), envelope()])),
                Vec::<String>::new()
            );
            // Not another character set, and not twice.
            let other = iptc("CodedCharacterSet", "\u{1b}-A");
            assert_eq!(violations(&planned, with(vec![other])), [charset]);
            assert_eq!(violations(&planned, with(vec![declared(), declared()])), [charset]);
        }

        // A block that declares it keeps it, and may not lose or change it.
        let source = [envelope(), declared(), version(), keyword(&["old"])];
        let planned = plan_of(&source, &tag("Keywords"), "new");
        assert!(!planned.1.declare_utf8);
        let prepared = |charset: Vec<TagOccurrence>| [charset, vec![envelope(), version(), keyword(&["new"])]].concat();
        assert_eq!(violations(&planned, prepared(vec![declared()])), Vec::<String>::new());
        assert_eq!(violations(&planned, prepared(vec![])), [charset]);
        assert_eq!(
            violations(&planned, prepared(vec![iptc("CodedCharacterSet", "x")])),
            [charset]
        );

        // With its last tag the whole block goes, its declaration with it.
        let planned = plan_of(&source, &tag("Keywords"), "");
        assert!(!planned.1.declare_utf8);
        let removed = "The IPTC block is removed with its last tag.";
        assert!(planned.1.side_effects.iter().any(|n| n == removed));
        assert_eq!(violations(&planned, vec![]), Vec::<String>::new());
        // Not while something of the block is left, and never with another tag.
        assert_eq!(violations(&planned, vec![envelope(), version()]), [charset]);
        let more = [&source[..], &[iptc("City", "Oslo")]].concat();
        let planned = plan_of(&more, &tag("Keywords"), "");
        assert!(!planned.1.side_effects.iter().any(|n| n == removed));
        let lost = "the tag IPTC:IPTC:City changed outside the edit".to_string();
        assert!(violations(&planned, vec![]).contains(&lost));

        // Where the block already holds what is planned, its text is not edited. (The XMP subject
        // is what changes here.)
        let source = [keyword(&["a", "b"]), version(), xmp_subject(&["a"])];
        let f = facts(source.to_vec(), true, DigestState::Absent);
        let field = keywords();
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "a; b")]);
        assert_eq!(plan.state, PlanState::Change);
        assert!(plan.footprint.containers.contains(&Container::Iptc) && !plan.footprint.declare_utf8);
        let mut prepared = vec![keyword(&["a", "b"]), version(), xmp_subject(&["a", "b"]), declared()];
        prepared.push(occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("T")));
        assert_eq!(violations(&(f, plan.footprint), prepared), [charset]);
    }

    #[test]
    fn the_start_of_a_further_image_may_move_only_as_far_as_the_data_after_the_first_image() {
        let field = subject();
        let start = |image: &str, at: &str| occurrence("MPF", image, "MPImageStart", "JPEG-APP2-MPF0-MPF", scalar(at));
        let length = occurrence("MPF", "MPImage2", "MPImageLength", "JPEG-APP2-MPF0-MPF", scalar("900"));
        let source = vec![
            start("MPImage1", "0"),
            start("MPImage2", "5000"),
            start("MPImage3", "5900"),
            length.clone(),
        ];
        let f = facts(source, false, DigestState::Absent);
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
        let check = |second: &str, third: &str, moved: i64| {
            let prepared = vec![
                xmp_subject(&["new"]),
                occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("T")),
                start("MPImage1", "0"),
                start("MPImage2", second),
                start("MPImage3", third),
                length.clone(),
            ];
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                &plan.footprint,
                Some("T"),
                Moves {
                    images: moved,
                    trailer: moved,
                    ..Moves::default()
                },
            )
        };
        assert_eq!(check("5120", "6020", 120), Vec::<String>::new());
        assert_eq!(check("4990", "5890", -10), Vec::<String>::new());
        // The index moves and the images do not follow it where an edit was announced to make it lead
        // elsewhere: what the index shows moves as it does, not as the data after the image.
        let off = |second: &str, third: &str, images: i64, trailer: i64| {
            let prepared = vec![
                xmp_subject(&["new"]),
                occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("T")),
                start("MPImage1", "0"),
                start("MPImage2", second),
                start("MPImage3", third),
                length.clone(),
            ];
            let moves = Moves {
                images,
                trailer,
                ..Moves::default()
            };
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                &plan.footprint,
                Some("T"),
                moves,
            )
        };
        assert_eq!(off("5005", "5905", 5, 120), Vec::<String>::new());
        assert_eq!(off("5120", "6020", 5, 120).len(), 2);
        assert_eq!(off("5005", "5905", 0, 120).len(), 2);
        assert_eq!(check("5000", "5900", 0), Vec::<String>::new());
        // A start that stayed although the image moved (an index that was left behind), one
        // that moved differently, and one that is no number.
        let changed = |image: &str| {
            vec![format!(
                "the tag MPF:{image}:MPImageStart does not follow the picture it stands for"
            )]
        };
        assert_eq!(check("5000", "6020", 120), changed("MPImage2"));
        assert_eq!(check("5120", "6021", 120), changed("MPImage3"));
        assert_eq!(check("5120", "(none)", 120), changed("MPImage3"));
        assert_eq!(check("5120", "6020", 0).len(), 2);
        // Nothing else of the index may differ.
        let mut other = f.snapshot.occurrences.clone();
        other[3] = occurrence("MPF", "MPImage2", "MPImageLength", "JPEG-APP2-MPF0-MPF", scalar("901"));
        let found = verify_snapshot(
            &f.snapshot,
            &Snapshot { occurrences: other },
            &plan.footprint,
            Some("T"),
            Moves::default(),
        );
        assert!(found.contains(&"the tag MPF:MPImage2:MPImageLength changed outside the edit".to_string()));
    }

    #[test]
    fn the_positions_that_an_exif_block_gives_may_move_only_as_far_as_the_block() {
        let field = subject();
        let exif = |name: &str, value: MetadataValue| occurrence("EXIF", "IFD1", name, "JPEG-APP1-IFD1", value);
        let verify = |before: Vec<TagOccurrence>, after: Vec<TagOccurrence>, moves: Moves| {
            let f = facts(before, false, DigestState::Absent);
            let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "new")]);
            assert_eq!(plan.state, PlanState::Change);
            let mut occurrences = vec![
                xmp_subject(&["new"]),
                occurrence("XMP", "XMP-x", "XMPToolkit", "JPEG-APP1-XMP", scalar("T")),
            ];
            occurrences.extend(after);
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences },
                &plan.footprint,
                Some("T"),
                moves,
            )
        };
        let block = |exif: i64| Moves {
            exif,
            images: 77,
            trailer: 77,
        };
        let none = Vec::<String>::new();
        for name in EXIF_POSITIONS {
            let changed = vec![format!("the tag EXIF:IFD1:{name} does not follow the EXIF block")];
            let check = |before: &str, after: &str, moved: i64| {
                let (before, after) = (exif(name, scalar(before)), exif(name, scalar(after)));
                verify(vec![before], vec![after], block(moved))
            };
            // As far as the block and no other way: not where it was, not as far as the data
            // after the image, not one byte further.
            for moved in [-300i64, -1, 0, 1, 64, 4096] {
                for by in [-301, -300, -299, -64, -2, -1, 0, 1, 2, 63, 64, 65, 77, 4095, 4096, 4097] {
                    let found = check("5000", &(5000 + by).to_string(), moved);
                    assert_eq!(found, if by == moved { none.clone() } else { changed.clone() });
                }
            }
            // Every number of a list, and no other number of them.
            assert_eq!(check("10 20 30", "110 120 130", 100), none);
            for after in [
                "110 120 30",
                "10 20 30",
                "110 120",
                "110 120 130 140",
                "110  120 130",
                "110 120 130 ",
                "",
            ] {
                assert_eq!(check("10 20 30", after, 100), changed, "{after:?}");
            }
            // A number that becomes something else, and something else that becomes a number.
            assert_eq!(check("10", "(none)", 100), changed);
            assert_eq!(check("(none)", "110", 100), changed);
            // What is no number is what it was.
            assert_eq!(check("", "", 100), none);
            assert_eq!(check("(none)", "(none)", 100), none);
            assert_eq!(check("(none)", "(other)", 100), changed);
            let not_decoded = |text: &str| exif(name, MetadataValue::Unsupported(text.to_string()));
            let verify_one = |before, after| verify(vec![before], vec![after], block(100));
            assert_eq!(verify_one(not_decoded("3 bytes"), not_decoded("3 bytes")), none);
            assert_eq!(verify_one(not_decoded("3 bytes"), not_decoded("4 bytes")), changed);
            assert_eq!(verify_one(not_decoded("3 bytes"), exif(name, scalar("110"))), changed);
            // Every occurrence, in its order; none may go and none may come.
            let two = |first: &str, second: &str| vec![exif(name, scalar(first)), exif(name, scalar(second))];
            assert_eq!(verify(two("10", "20"), two("110", "120"), block(100)), none);
            assert_eq!(verify(two("10", "20"), two("120", "110"), block(100)), changed);
            assert_eq!(verify(two("10", "20"), two("110", "20"), block(100)), changed);
            assert_eq!(
                verify(two("10", "20"), vec![exif(name, scalar("110"))], block(100)),
                changed
            );
            assert_eq!(verify(vec![exif(name, scalar("10"))], vec![], block(100)), changed);
            assert_eq!(verify(vec![], vec![exif(name, scalar("110"))], block(100)), changed);
            // Numbers at the end of their range are no panic.
            let end = i64::MAX.to_string();
            assert_eq!(check(&end, &end, 100), changed);
            assert_eq!(check(&end, &i64::MIN.to_string(), 1), changed);
        }
        // Nothing else may move with the block: no other tag of it, and no tag with such a name that
        // is none of it.
        for (family0, group, name) in [
            ("EXIF", "IFD1", "ThumbnailLength"),
            ("EXIF", "IFD1", "XResolution"),
            ("EXIF", "GPS", "GPS_0x0201"),
            ("XMP", "XMP-own", "ThumbnailOffset"),
            ("MakerNotes", "Canon", "PreviewImageStart"),
            ("MPF", "MPImage2", "ThumbnailOffset"),
        ] {
            let at = |value: &str| vec![occurrence(family0, group, name, "a place", scalar(value))];
            let changed = format!("the tag {family0}:{group}:{name} changed outside the edit");
            assert_eq!(verify(at("10"), at("110"), block(100)), [changed]);
            assert_eq!(verify(at("10"), at("10"), block(100)), none);
        }
    }

    /// An IPTC tag of a synthetic photo.
    fn iptc_tag(name: &str, value: &str) -> TagOccurrence {
        occurrence("IPTC", "IPTC", name, "JPEG-APP13-Photoshop-IPTC", scalar(value))
    }

    /// The digest that the photo holds, and the one that its block has.
    fn digests(stored: &str, current: &str) -> Vec<TagOccurrence> {
        vec![
            occurrence(
                "Photoshop",
                "Photoshop",
                "IPTCDigest",
                "JPEG-APP13-Photoshop",
                scalar(stored),
            ),
            occurrence(
                "File",
                "File",
                "CurrentIPTCDigest",
                "JPEG-APP13-Photoshop-IPTC",
                scalar(current),
            ),
        ]
    }

    /// A field with one IPTC tag.
    fn iptc_field(name: &str) -> FieldDefinition {
        FieldDefinition {
            id: name.to_string(),
            label: name.to_string(),
            tags: vec![format!("IPTC:{name}")],
            ..keywords()
        }
    }

    /// The facts of a photo with this IPTC block, the XMP keywords, and the digest of the block.
    fn facts_with_block(datasets: &[(u8, u8, &[u8])], subject: &[&str]) -> FileFacts {
        let block: Vec<u8> = datasets
            .iter()
            .flat_map(|(record, number, value)| {
                let size = u16::try_from(value.len()).unwrap().to_be_bytes();
                [&[0x1c, *record, *number], &size[..], value].concat()
            })
            .collect();
        let photoshop = [
            b"Photoshop 3.0\0".to_vec(),
            crate::synth::photoshop_resource(0x0404, &block).unwrap(),
        ];
        let mut segments = vec![crate::synth::segment(0xed, &photoshop.concat()).unwrap()];
        if !subject.is_empty() {
            segments.push(crate::synth::xmp_segment(&crate::synth::xmp_packet(subject)).unwrap());
        }
        let bytes = crate::synth::jpeg(&crate::synth::JpegSpec {
            segments,
            ..crate::synth::JpegSpec::default()
        });
        let bytes = bytes.unwrap();
        let mut facts = facts(Vec::new(), true, DigestState::Absent);
        facts.structure = Structure::of(&bytes);
        facts.snapshot = crate::native::read(&bytes).unwrap();
        facts.profile = profile(&facts.structure, &facts.snapshot, Vec::new());
        facts.rewrites_whole_packets = None;
        facts
    }

    /// SPEC.md §10.5: what is written to an IPTC block in another coding is no guess, and what is shown
    /// of text in an unknown one is written nowhere else.
    #[test]
    fn an_edit_of_iptc_text_that_is_not_utf8_writes_no_guess() {
        const LATIN: (u8, u8, &[u8]) = (2, 25, b"bl\xe5b\xe6r");
        const HILL: (u8, u8, &[u8]) = (2, 25, b"fjell");
        const CAPTION: (u8, u8, &[u8]) = (2, 120, b"caf\xe9");
        const TITLE: (u8, u8, &[u8]) = (2, 5, b"plain");
        let mwg = keywords();
        let alone = iptc_field("Keywords");
        let caption = iptc_field("Caption-Abstract");
        let edits = |f: &FileFacts, edits: &[(&FieldDefinition, &str)]| {
            let fields: Vec<FieldDefinition> = edits.iter().map(|(field, _)| (*field).clone()).collect();
            let operations = edits.iter().enumerate();
            let operations: Vec<PlannedOperation> = operations
                .map(|(n, (field, text))| op(&n.to_string(), field, text))
                .collect();
            plan_for(f, &fields, &operations)
        };
        // What is planned for a tag, and whether the block comes to declare UTF-8.
        let planned = |f: &FileFacts, staged: &[(&FieldDefinition, &str)]| {
            let plan = edits(f, staged);
            assert_eq!(plan.state, PlanState::Change, "{staged:?}");
            let note = |words: &str| plan.footprint.side_effects.iter().any(|n| n.contains(words));
            assert_eq!(
                plan.footprint.declare_utf8,
                note("gets the declaration that its text is UTF-8")
            );
            let of = |tag: TagId| -> Vec<String> {
                let effect = plan.footprint.effects.iter().find(|e| e.tag == tag);
                effect.and_then(|e| e.value.clone()).unwrap_or_default()
            };
            let iptc = of(TagId::new("IPTC", "Keywords")).join("; ");
            let xmp = of(TagId::new("XMP-dc", "Subject")).join("; ");
            (plan.footprint.declare_utf8, iptc, xmp)
        };
        let refused = |f: &FileFacts, staged: &[(&FieldDefinition, &str)], words: &str| {
            let PlanState::Refused(refusal) = edits(f, staged).state else {
                unreachable!("{staged:?}")
            };
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(refusal.message.contains(words), "{words}: {}", refusal.message);
        };
        let keeps = |list: &str| (false, list.to_string(), String::new());
        let of_both = |declare: bool, list: &str| (declare, list.to_string(), list.to_string());
        let page = "in an older 8-bit code page that the photo does not name";
        let shown = "how FastTagger shows a text of its IPTC block";

        // The keywords of the IPTC block alone: ASCII, and what it holds.
        let f = facts_with_block(&[LATIN, HILL, CAPTION], &[]);
        assert_eq!(planned(&f, &[(&alone, "+++new")]), keeps("blåbær; fjell; new"));
        assert_eq!(planned(&f, &[(&alone, "---fjell")]), keeps("blåbær"));
        assert_eq!(planned(&f, &[(&alone, "new; blåbær")]), keeps("new; blåbær"));
        assert_eq!(planned(&f, &[(&alone, "")]), keeps(""));
        let note = "The IPTC block keeps its old text in an 8-bit code page that the photo does not name.";
        let plan = edits(&f, &[(&alone, "+++new")]);
        assert!(plan.footprint.side_effects.iter().any(|n| n == note));
        for new in ["+++ørret", "+++☃", "ørret", "blåbær; fjell; café"] {
            refused(&f, &[(&alone, new)], page);
        }
        refused(&f, &[(&caption, "café!")], page);
        refused(&f, &[(&iptc_field("ObjectName"), "blåbær")], page);
        // All of the old text goes: any character, and the block declares UTF-8.
        assert_eq!(
            planned(&f, &[(&alone, "ørret; ☃"), (&caption, "né")]),
            (true, "ørret; ☃".to_string(), String::new())
        );
        assert_eq!(
            planned(&f, &[(&alone, "fjell"), (&caption, "")]),
            (true, "fjell".to_string(), String::new())
        );
        refused(&f, &[(&alone, "blåbær; ☃"), (&caption, "né")], page);
        refused(&f, &[(&alone, "+++ørret"), (&caption, "")], page);
        // Nothing to write.
        assert_eq!(edits(&f, &[(&alone, "blåbær; fjell")]).state, PlanState::NoOp);
        // The last tag goes with its block, which declares nothing then.
        let f = facts_with_block(&[LATIN], &[]);
        for field in [&alone, &mwg] {
            let plan = edits(&f, &[(field, "")]);
            assert_eq!((&plan.state, plan.footprint.declare_utf8), (&PlanState::Change, false));
            let mut notes = plan.footprint.side_effects.iter();
            assert!(notes.any(|n| n == "The IPTC block is removed with its last tag."));
            assert!(!plan.footprint.side_effects.iter().any(|n| n == note));
        }
        let f = facts_with_block(&[LATIN, HILL, CAPTION], &[]);

        // MWG:Keywords of a photo without XMP keywords would write what is shown into XMP.
        refused(&f, &[(&mwg, "+++new")], shown);
        refused(&f, &[(&mwg, "---fjell")], shown);
        refused(&f, &[(&mwg, "blåbær; new")], shown);
        assert_eq!(planned(&f, &[(&mwg, "---blåbær; fjell")]), keeps(""));
        assert_eq!(planned(&f, &[(&mwg, "one; two")]), of_both(false, "one; two"));
        // The keywords are ASCII, and only the caption is not.
        let f = facts_with_block(&[HILL, CAPTION, TITLE], &[]);
        assert_eq!(planned(&f, &[(&mwg, "+++new")]), of_both(false, "fjell; new"));
        refused(&f, &[(&mwg, "+++ørret")], page);
        assert_eq!(
            planned(&f, &[(&mwg, "+++ørret"), (&caption, "né")]),
            of_both(true, "fjell; ørret")
        );

        // XMP holds the keyword too, so it is no guess: it goes to the list again as UTF-8, or stays as
        // it is where other text stays.
        let f = facts_with_block(&[LATIN, HILL, TITLE], &["blåbær", "fjell"]);
        assert_eq!(planned(&f, &[(&mwg, "+++new")]), of_both(true, "blåbær; fjell; new"));
        assert_eq!(
            planned(&f, &[(&mwg, "+++ørret")]),
            of_both(true, "blåbær; fjell; ørret")
        );
        refused(&f, &[(&alone, "+++ørret")], page);
        let f = facts_with_block(&[LATIN, HILL, CAPTION], &["blåbær", "fjell"]);
        assert_eq!(planned(&f, &[(&mwg, "+++new")]), of_both(false, "blåbær; fjell; new"));
        refused(&f, &[(&mwg, "+++ørret")], page);
        // An XMP tag of another field says nothing, and takes what was typed there.
        let other_field = FieldDefinition {
            label: "Subject".to_string(),
            ..subject()
        };
        let f = facts_with_block(&[LATIN, HILL, TITLE], &["blåbær"]);
        refused(&f, &[(&alone, "+++ørret"), (&other_field, "+++elv")], page);
        let f = facts_with_block(&[LATIN, HILL, TITLE], &[]);
        assert_eq!(
            planned(&f, &[(&alone, "---fjell"), (&other_field, "blåbær")]),
            (false, "blåbær".to_string(), "blåbær".to_string())
        );
        // Where the block holds what is planned, nothing is said of it.
        let f = facts_with_block(&[LATIN, (2, 25, b"new"), CAPTION], &["blåbær"]);
        let plan = edits(&f, &[(&mwg, "+++new")]);
        assert_eq!(plan.state, PlanState::Change);
        assert!(!plan.footprint.side_effects.iter().any(|n| n == note));
        // The two lists say other things: the one of XMP counts, and it is written to both.
        let other: (u8, u8, &[u8]) = (2, 25, b"bl\x8cb\xber");
        let f = facts_with_block(&[other, HILL], &["blåbær", "fjell"]);
        assert_eq!(planned(&f, &[(&mwg, "+++new")]), of_both(true, "blåbær; fjell; new"));
        let f = facts_with_block(&[other, HILL, CAPTION], &["blåbær", "fjell"]);
        refused(&f, &[(&mwg, "+++new")], page);
        // A field that names both tags: each takes what it holds, and a replace is what was typed.
        let two = FieldDefinition {
            tags: vec!["XMP-dc:Subject".to_string(), "IPTC:Keywords".to_string()],
            ..iptc_field("Keywords")
        };
        let f = facts_with_block(&[LATIN, CAPTION], &["elv"]);
        assert_eq!(
            planned(&f, &[(&two, "+++new")]),
            (false, "blåbær; new".to_string(), "elv; new".to_string())
        );
        refused(&f, &[(&two, "elv; blåbær")], shown);

        // ISO 8859-1 is known: XMP gets it too, and the block what that set holds.
        for declared in [b"\x1b-A", b"\x1b.A"] {
            let declared: (u8, u8, &[u8]) = (1, 90, declared);
            let f = facts_with_block(&[declared, LATIN, CAPTION], &[]);
            assert_eq!(planned(&f, &[(&mwg, "+++ørret")]), of_both(false, "blåbær; ørret"));
            refused(
                &f,
                &[(&mwg, "+++☃")],
                "declares the character set ISO 8859-1, which cannot hold \"☃\"",
            );
            for unsure in ["€", "a\u{80}", "a\u{9f}", "Ā"] {
                refused(
                    &f,
                    &[(&mwg, &format!("ørret; {unsure}"))],
                    "ISO 8859-1, which cannot hold",
                );
            }
            assert_eq!(planned(&f, &[(&mwg, "a\u{a0}b; ÿ")]), of_both(false, "a\u{a0}b; ÿ"));
            let note = "The IPTC block keeps the character set that it declares.";
            let plan = edits(&f, &[(&alone, "")]);
            assert!(plan.footprint.side_effects.iter().any(|n| n == note));
            // The last tag goes, and the block stays with its declaration.
            let f = facts_with_block(&[declared, LATIN], &[]);
            let plan = edits(&f, &[(&mwg, "")]);
            assert!(
                !plan
                    .footprint
                    .side_effects
                    .iter()
                    .any(|n| n.contains("removed with its last tag"))
            );
            // Where the standard has control characters, what is shown is a guess.
            let f = facts_with_block(&[declared, (2, 25, b"\x93a\x94")], &[]);
            refused(&f, &[(&mwg, "+++new")], shown);
            assert_eq!(planned(&f, &[(&alone, "+++ø")]), keeps("“a”; ø"));
        }
        // Another declared set takes ASCII. What it holds beyond is not decoded, and can be replaced.
        let declared: (u8, u8, &[u8]) = (1, 90, b"\x1b-B");
        let f = facts_with_block(&[declared, HILL, CAPTION], &[]);
        assert_eq!(planned(&f, &[(&mwg, "+++new")]), of_both(false, "fjell; new"));
        refused(
            &f,
            &[(&mwg, "+++ø")],
            "declares a character set that FastTagger does not write. \"ø\"",
        );
        let f = facts_with_block(&[declared, LATIN], &[]);
        assert!(matches!(edits(&f, &[(&alone, "+++new")]).state, PlanState::Refused(_)));
        assert_eq!(planned(&f, &[(&alone, "new")]), keeps("new"));
        let f = facts_with_block(&[(1, 90, b"\x1b(J"), HILL], &[]);
        refused(&f, &[(&alone, "+++new")], "a plain letter may be another character");

        // A value is as long as its bytes: what the tag holds of 40 letters, and 64 of ISO 8859-1.
        let long = "å".repeat(40);
        let f = facts_with_block(&[(2, 25, &[0xe5; 40]), CAPTION], &[]);
        assert_eq!(planned(&f, &[(&alone, "+++new")]), keeps(&format!("{long}; new")));
        let f = facts_with_block(&[(1, 90, b"\x1b-A"), HILL], &[]);
        let letters = |n: usize| format!("+++{}", "å".repeat(n));
        assert_eq!(edits(&f, &[(&mwg, &letters(64))]).state, PlanState::Change);
        let PlanState::Refused(refusal) = edits(&f, &[(&mwg, &letters(65))]).state else {
            unreachable!()
        };
        assert_eq!(refusal.code, RefusalCode::InvalidValue);
        let f = facts_with_block(&[HILL], &[]);
        assert!(matches!(
            edits(&f, &[(&mwg, &letters(64))]).state,
            PlanState::Refused(_)
        ));
    }

    /// The facts and the footprint of an edit of `IPTC:<name>`, alone.
    fn iptc_edit(
        source: &[TagOccurrence],
        digest: DigestState,
        field: &FieldDefinition,
        text: &str,
    ) -> (FileFacts, Footprint) {
        let f = facts(source.to_vec(), true, digest);
        let plan = plan_for(&f, std::slice::from_ref(field), &[op("1", field, text)]);
        assert_eq!(plan.state, PlanState::Change);
        (f, plan.footprint)
    }

    fn violations_of((f, footprint): &(FileFacts, Footprint), prepared: &[TagOccurrence]) -> Vec<String> {
        let prepared = Snapshot {
            occurrences: prepared.to_vec(),
        };
        verify_snapshot(&f.snapshot, &prepared, footprint, Some("T"), Moves::default())
    }

    #[test]
    fn the_version_of_the_application_record_may_go_with_its_last_tag_and_nothing_else_may() {
        let declared = || iptc_tag("CodedCharacterSet", DECLARES_UTF8);
        let envelope = || iptc_tag("EnvelopeRecordVersion", "4");
        let version = || iptc_tag("ApplicationRecordVersion", "4");
        let word = || iptc_keywords(&["only"]);
        let field = iptc_field("Keywords");
        let changed = |name: &str| format!("the tag IPTC:IPTC:{name} changed outside the edit");
        let none = Vec::<String>::new;
        let removal = |source: &[TagOccurrence]| iptc_edit(source, DigestState::Absent, &field, "");

        // Beside an envelope that says nothing: the block goes, or the envelope stays alone.
        let planned = removal(&[envelope(), declared(), version(), word()]);
        assert!(planned.1.empties_application_record);
        assert_eq!(violations_of(&planned, &[]), none());
        assert_eq!(violations_of(&planned, &[envelope(), declared()]), none());
        // The envelope stays whole, and as it was.
        assert_eq!(
            violations_of(&planned, &[declared()]),
            [changed("EnvelopeRecordVersion")]
        );
        assert_eq!(violations_of(&planned, &[envelope()]), [changed("CodedCharacterSet")]);
        let other = iptc_tag("EnvelopeRecordVersion", "2");
        assert_eq!(
            violations_of(&planned, &[other, declared()]),
            [changed("EnvelopeRecordVersion")]
        );
        // The tag itself must be gone.
        let found = violations_of(&planned, &[envelope(), declared(), word()]);
        assert!(found.contains(&changed("ApplicationRecordVersion")), "{found:?}");
        // A tag that appears is a change, and it needs the version of its record.
        let found = violations_of(&planned, &[envelope(), declared(), iptc_tag("City", "Oslo")]);
        assert_eq!(found, [changed("ApplicationRecordVersion"), changed("City")]);
        // The version may go and not change.
        let found = violations_of(
            &planned,
            &[envelope(), declared(), iptc_tag("ApplicationRecordVersion", "2")],
        );
        assert_eq!(found, [changed("ApplicationRecordVersion")]);

        // An envelope without its version may get one (the oracle's writer).
        let planned = removal(&[declared(), version(), word()]);
        assert_eq!(violations_of(&planned, &[envelope(), declared()]), none());

        // Beside other records: the version may go or stay, and they stay.
        for other in ["ServiceIdentifier", "IPTCPictureNumber", "IPTC_Record4_1"] {
            let other = iptc_tag(other, "x");
            let planned = removal(&[other.clone(), version(), word()]);
            assert!(planned.1.empties_application_record, "{}", other.tag);
            assert_eq!(violations_of(&planned, std::slice::from_ref(&other)), none());
            assert_eq!(violations_of(&planned, &[other.clone(), version()]), none());
            assert_eq!(violations_of(&planned, &[version()]), [changed(&other.tag.name)]);
        }

        // With another tag of the record, or one that may be, the version stays.
        for other in ["City", "IPTC_ApplicationRecord_99", "NoNameThatIsKnown"] {
            let other = iptc_tag(other, "x");
            let planned = removal(&[other.clone(), version(), word()]);
            assert!(!planned.1.empties_application_record, "{}", other.tag);
            assert_eq!(violations_of(&planned, &[other.clone(), version()]), none());
            assert_eq!(
                violations_of(&planned, std::slice::from_ref(&other)),
                [changed("ApplicationRecordVersion")]
            );
            let found = violations_of(&planned, &[envelope()]);
            assert!(found.contains(&changed(&other.tag.name)), "{found:?}");
        }

        // An edit that leaves a tag there, or that puts one where none was, removes no version.
        let planned = iptc_edit(
            &[envelope(), declared(), version(), word()],
            DigestState::Absent,
            &field,
            "new",
        );
        assert!(!planned.1.empties_application_record);
        let found = violations_of(&planned, &[envelope(), declared(), iptc_keywords(&["new"])]);
        assert_eq!(found, [changed("ApplicationRecordVersion")]);
        let planned = iptc_edit(&[envelope(), declared(), version()], DigestState::Absent, &field, "new");
        assert!(!planned.1.empties_application_record);
    }

    #[test]
    fn a_matching_digest_that_the_edit_does_not_renew_stays_and_may_be_reported_as_outdated() {
        let version = || iptc_tag("ApplicationRecordVersion", "4");
        let note = |text: &str| occurrence("ExifTool", "ExifTool", "Warning", "ExifTool", scalar(text));
        let stale = || note(DIGEST_NOT_CURRENT);
        let field = iptc_field("Keywords");
        let source = [vec![version(), iptc_keywords(&["old"])], digests("aaaa", "aaaa")].concat();
        let prepared = |stored: &str, current: &str, more: Vec<TagOccurrence>| {
            [vec![version(), iptc_keywords(&["new"])], digests(stored, current), more].concat()
        };
        let none = Vec::<String>::new;
        let warned = "the prepared file has a warning that the original does not have";
        let digest_changed = "the tag Photoshop:Photoshop:IPTCDigest changed outside the edit";

        let planned = iptc_edit(&source, DigestState::Matching, &field, "new");
        assert!(planned.1.outdates_digest && !planned.1.renew_digest);
        let says = |words: &str| planned.1.side_effects.iter().any(|n| n.contains(words));
        assert!(says("no longer matches the IPTC block"));
        assert_eq!(
            violations_of(&planned, &prepared("aaaa", "bbbb", vec![stale()])),
            none()
        );
        // A reader need not say it.
        assert_eq!(violations_of(&planned, &prepared("aaaa", "bbbb", vec![])), none());
        // It must be true, and it is the only new note that is expected.
        assert_eq!(
            violations_of(&planned, &prepared("aaaa", "aaaa", vec![stale()])),
            [warned]
        );
        let bad = || note("Bad IPTC data");
        assert_eq!(
            violations_of(&planned, &prepared("aaaa", "bbbb", vec![stale(), bad()])),
            [warned]
        );
        assert_eq!(
            violations_of(&planned, &prepared("aaaa", "bbbb", vec![bad()])),
            [warned]
        );
        // The digest stays as it was: not another one, not renewed, not lost.
        assert_eq!(
            violations_of(&planned, &prepared("cccc", "bbbb", vec![stale()])),
            [digest_changed]
        );
        assert_eq!(
            violations_of(&planned, &prepared("bbbb", "bbbb", vec![])),
            [digest_changed]
        );
        let mut lost = prepared("aaaa", "bbbb", vec![]);
        lost.retain(|o| o.tag.name != "IPTCDigest");
        assert_eq!(violations_of(&planned, &lost), [digest_changed]);
        lost.push(stale());
        assert_eq!(violations_of(&planned, &lost), [digest_changed, warned]);

        // Where the digest is renewed, and where there is none, nothing of this is expected.
        let renewed = iptc_edit(&source, DigestState::Matching, &keywords(), "new");
        assert!(renewed.1.renew_digest && !renewed.1.outdates_digest);
        let found = violations_of(&renewed, &prepared("aaaa", "bbbb", vec![stale()]));
        assert!(found.contains(&warned.to_string()), "{found:?}");
        let absent = iptc_edit(&source[..2], DigestState::Absent, &field, "new");
        assert!(!absent.1.outdates_digest);
        // Nor where the digest was stale already: then the reader says so of the source too.
        let source = [source.clone(), vec![stale()]].concat();
        let known = iptc_edit(&source, DigestState::Stale, &field, "new");
        assert!(!known.1.outdates_digest);
        assert_eq!(violations_of(&known, &prepared("aaaa", "bbbb", vec![stale()])), none());

        // An edit of the XMP packet alone does not outdate it.
        let title = default_field("title");
        let packet = iptc_edit(&source, DigestState::Matching, &title, "new");
        assert!(!packet.1.outdates_digest);

        // The digest outlives the block that goes with its last tag, and what is left of it.
        let source = [vec![version(), iptc_keywords(&["old"])], digests("aaaa", "aaaa")].concat();
        let removal = iptc_edit(&source, DigestState::Matching, &field, "");
        let says = |words: &str| removal.1.side_effects.iter().any(|n| n.contains(words));
        assert!(removal.1.outdates_digest && says("also without its block"));
        assert_eq!(violations_of(&removal, &digests("aaaa", "aaaa")[..1]), none());
        assert_eq!(violations_of(&removal, &[]), [digest_changed]);
    }

    /// Several digests: the last of the photo counts, as for the oracle's reader, wherever the
    /// block is. An edit that renews the digest leaves none that is not the block's (the oracle leaves one
    /// of them), and one that does not leaves each as it is.
    #[test]
    fn of_several_digests_the_last_counts_and_each_is_renewed_or_stays() {
        let digest = |stored: &str| digests(stored, "").swap_remove(0);
        let current = |now: &str| digests("", now).swap_remove(1);
        let photo = |word: &str, stored: &[&str], now: &str| -> Vec<TagOccurrence> {
            let block = [
                iptc_tag("ApplicationRecordVersion", "4"),
                iptc_keywords(&[word]),
                current(now),
            ];
            let digests = stored.iter().map(|stored| digest(stored));
            block.into_iter().chain(digests).collect()
        };
        let structure = facts(vec![], false, DigestState::Absent).structure;
        let state = |mut occurrences: Vec<TagOccurrence>| {
            let of = |occurrences| profile(&structure, &Snapshot { occurrences }, vec![]).digest;
            let state = of(occurrences.clone());
            occurrences.reverse();
            (state, of(occurrences))
        };
        let (absent, matching, stale) = (DigestState::Absent, DigestState::Matching, DigestState::Stale);
        // The photo, and the one with its digests and its block the other way round.
        assert_eq!(state(photo("old", &[], "aaaa")), (absent, absent));
        assert_eq!(state(photo("old", &["aaaa"], "aaaa")), (matching, matching));
        assert_eq!(state(photo("old", &["aaaa", "cccc"], "aaaa")), (stale, matching));
        assert_eq!(state(photo("old", &["cccc", "aaaa"], "aaaa")), (matching, stale));
        assert_eq!(
            state(photo("old", &["aaaa", "cccc", "aaaa"], "aaaa")),
            (matching, matching)
        );
        assert_eq!(state(photo("old", &["cccc", "aaaa", "dddd"], "aaaa")), (stale, stale));
        assert_eq!(state(photo("old", &["cccc", ""], "aaaa")), (stale, stale));
        assert_eq!(state(vec![digest("aaaa"), digest("cccc")]), (stale, stale));

        // What the checks say of the digests.
        let of_digests = |planned: &(FileFacts, Footprint), prepared: &[TagOccurrence]| -> Vec<String> {
            let found = violations_of(planned, prepared).into_iter();
            found.filter(|v| v.contains("igest")).collect()
        };
        let none = Vec::<String>::new;
        let not_renewed = "the IPTC digest was not renewed".to_string();
        let changed = "the tag Photoshop:Photoshop:IPTCDigest changed outside the edit".to_string();
        let both = [not_renewed, changed];
        let says = |planned: &(FileFacts, Footprint), words: &str| {
            let effects = planned.1.side_effects.iter();
            let of_digests: Vec<&String> = effects.filter(|n| n.contains("digest")).collect();
            assert!(
                matches!(of_digests.as_slice(), [one] if one.contains(words)),
                "{words}: {of_digests:?}"
            );
        };
        let source = photo("old", &["cccc", "aaaa"], "aaaa");
        let renewed = iptc_edit(&source, matching, &keywords(), "new");
        assert!(renewed.1.renew_digest && !renewed.1.outdates_digest);
        says(&renewed, "each of them is renewed");
        for right in [&["bbbb", "bbbb"][..], &["bbbb"]] {
            assert_eq!(of_digests(&renewed, &photo("new", right, "bbbb")), none(), "{right:?}");
        }
        for wrong in [
            &["cccc", "aaaa"][..],
            &["cccc", "bbbb"],
            &["bbbb", "aaaa"],
            &["bbbb", "dddd"],
            &["aaaa"],
            &[],
        ] {
            // (Those that are as they were are no change, and not renewed.)
            let expected = match wrong {
                ["cccc", "aaaa"] => &both[..1],
                _ => &both[..],
            };
            assert_eq!(
                of_digests(&renewed, &photo("new", wrong, "bbbb")),
                expected,
                "{wrong:?}"
            );
        }
        let more = photo("new", &["bbbb"; 3], "bbbb");
        assert_eq!(of_digests(&renewed, &more), both[1..]);
        // The block goes, and with it all of them.
        let removal = iptc_edit(&source, matching, &keywords(), "");
        says(&removal, "IPTC digests are removed with their block");
        assert_eq!(of_digests(&removal, &[]), none());
        assert_eq!(of_digests(&removal, &[digest("cccc")]), both);
        assert_eq!(of_digests(&removal, &[digest("cccc"), digest("aaaa")]), both[..1]);

        // Where the last is stale, and where the edit is none of keywords, each stays.
        let of_first = photo("old", &["aaaa", "cccc"], "aaaa");
        let field = iptc_field("Keywords");
        let unrenewed = iptc_edit(&of_first, stale, &keywords(), "new");
        says(&unrenewed, "was stale, and all of them stay as they are");
        let outdating = iptc_edit(&source, matching, &field, "new");
        says(&outdating, "the last one no longer matches the IPTC block");
        for (planned, stored) in [(&unrenewed, ["aaaa", "cccc"]), (&outdating, ["cccc", "aaaa"])] {
            assert!(!planned.1.renew_digest);
            assert_eq!(of_digests(planned, &photo("new", &stored, "bbbb")), none());
            let [first, last] = stored;
            for wrong in [
                &[last, first][..],
                &["bbbb", last],
                &[first, "bbbb"],
                &["bbbb", "bbbb"],
                &[first],
                &[last],
                &[first, last, last],
                &[],
            ] {
                let prepared = photo("new", wrong, "bbbb");
                assert_eq!(of_digests(planned, &prepared), both[1..], "{wrong:?}");
            }
        }
        // Only the last tells the reader that it is not current.
        let note = || {
            occurrence(
                "ExifTool",
                "ExifTool",
                "Warning",
                "ExifTool",
                scalar(DIGEST_NOT_CURRENT),
            )
        };
        let warned = |stored: &[&str]| {
            let prepared = [photo("new", stored, "bbbb"), vec![note()]].concat();
            let found = violations_of(&outdating, &prepared);
            found.iter().any(|v| v.contains("has a warning"))
        };
        assert!(!warned(&["cccc", "aaaa"]) && !warned(&["bbbb", "aaaa"]));
        assert!(warned(&["cccc", "bbbb"]) && warned(&[]));
        let left = iptc_edit(&source, matching, &field, "");
        says(&left, "IPTC digests stay as they are, also without their block");
        assert_eq!(of_digests(&left, &[digest("cccc"), digest("aaaa")]), none());
        assert_eq!(of_digests(&left, &[digest("cccc")]), both[1..]);
    }

    #[test]
    fn removing_the_last_iptc_tag_removes_the_block_and_its_digest_together() {
        let field = keywords();
        let digest = |value: &str| {
            occurrence(
                "Photoshop",
                "Photoshop",
                "IPTCDigest",
                "JPEG-APP13-Photoshop",
                scalar(value),
            )
        };
        let source = vec![
            iptc_keywords(&["only"]),
            occurrence(
                "IPTC",
                "IPTC",
                "ApplicationRecordVersion",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("4"),
            ),
            occurrence(
                "File",
                "File",
                "CurrentIPTCDigest",
                "JPEG-APP13-Photoshop-IPTC",
                scalar("aaaa"),
            ),
            digest("aaaa"),
        ];
        let f = facts(source, true, DigestState::Matching);
        let plan = plan_for(&f, std::slice::from_ref(&field), &[op("1", &field, "")]);
        assert_eq!(plan.state, PlanState::Change);
        assert!(plan.footprint.renew_digest);
        let check = |prepared: Vec<TagOccurrence>| {
            verify_snapshot(
                &f.snapshot,
                &Snapshot { occurrences: prepared },
                &plan.footprint,
                Some("Image::ExifTool 13.64"),
                Moves::default(),
            )
        };
        // What the oracle leaves: nothing of the IPTC block, nothing of the digest.
        assert_eq!(check(vec![]), Vec::<String>::new());
        // A digest that outlives its block was not renewed.
        assert_eq!(check(vec![digest("aaaa")]), ["the IPTC digest was not renewed"]);
        // The keywords must really be gone.
        assert!(
            check(vec![iptc_keywords(&["only"])])
                .contains(&"the tag IPTC:Keywords does not hold the planned value".to_string())
        );
    }

    fn list_value(items: &[&str]) -> FieldValue {
        FieldValue::List(items.iter().map(|item| item.to_string()).collect())
    }

    fn append(items: &[&str]) -> EditAction {
        EditAction::Append(items.iter().map(|item| item.to_string()).collect())
    }

    fn remove(items: &[&str]) -> EditAction {
        EditAction::Remove(items.iter().map(|item| item.to_string()).collect())
    }

    #[test]
    fn the_flat_field_follows_the_paths_that_come_in_and_that_go() {
        // SPEC.md §7.3. The photo's flat field holds each keyword of
        // its paths, and one that comes from no path.
        let list = list_value;
        let fields = default_fields();
        let field = fields.iter().find(|f| f.flat_field.is_some()).unwrap();
        let held = [list(&["USA", "USA|California"])];
        let flat = [list(&["holiday", "USA", "California"])];
        let after = |action: &EditAction| {
            let after = apply_to_tags(action, &held, field).unwrap();
            flat_actions(&PathChange {
                held: &held,
                after: &after,
                others: &[],
                flat: &flat,
                flat_on_disk: &flat,
                paths_on_disk: &held,
            })
        };
        let set = |items: &[&str]| EditAction::Set(list(items));
        // An untouched chooser: the whole value again, nothing new and nothing gone.
        assert_eq!(after(&set(&["USA", "USA|California"])), []);
        // One new tick: only its single keywords (the held ones come with it, and are not new).
        let ticked = set(&["USA", "USA|California", "USA|Texas"]);
        assert_eq!(after(&ticked), [append(&["USA", "Texas"])]);
        // An unticked keyword goes; `USA` is in the path that stays.
        assert_eq!(after(&set(&["USA"])), [remove(&["California"])]);
        // A replace that repeats a held path: `USA` is a part of it.
        let typed = set(&["USA|California", "Peru|Lima"]);
        assert_eq!(after(&typed), [append(&["Peru", "Lima"])]);
        // One with other paths.
        let other = set(&["Peru|Lima", "Mexico|California"]);
        let mexico = append(&["Peru", "Lima", "Mexico", "California"]);
        assert_eq!(after(&other), [remove(&["USA"]), mexico]);
        // `+++` of a held path brings in nothing; of a new one, its keywords.
        assert_eq!(after(&append(&["USA|California"])), []);
        assert_eq!(after(&append(&["USA|California", "Peru"])), [append(&["Peru"])]);
        // `---`: `USA` stays with the longer path, and goes with the last one. A path that the
        // photo does not hold takes nothing out, also one of which the parts are in others.
        assert_eq!(after(&remove(&["USA"])), []);
        assert_eq!(after(&remove(&["USA|California"])), [remove(&["California"])]);
        assert_eq!(
            after(&remove(&["USA|California", "USA"])),
            [remove(&["USA", "California"])]
        );
        assert_eq!(after(&remove(&["California|USA", "holiday"])), []);
        // An emptied field.
        assert_eq!(after(&EditAction::Clear), [remove(&["USA", "California"])]);
    }

    #[test]
    fn a_flat_keyword_that_a_path_holds_or_that_no_path_brought_stays() {
        let list = list_value;
        let fields = default_fields();
        let field = fields.iter().find(|f| f.flat_field.is_some()).unwrap();
        let held = [list(&["USA|California"])];
        let flat = [list(&["USA", "California"])];
        let cleared = apply_to_tags(&EditAction::Clear, &held, field).unwrap();
        let change = PathChange {
            held: &held,
            after: &cleared,
            others: &[],
            flat: &flat,
            flat_on_disk: &flat,
            paths_on_disk: &held,
        };
        assert_eq!(flat_actions(&change), [remove(&["USA", "California"])]);
        // Another hierarchical field of the photo holds a path with the keyword.
        let others = [FieldValue::Missing, list(&["Mexico|California"])];
        let with_others = PathChange {
            others: &others,
            paths_on_disk: &[held[0].clone(), others[1].clone()],
            ..change
        };
        assert_eq!(flat_actions(&with_others), [remove(&["USA"])]);
        // What another one holds cannot be told: nothing is taken out.
        let unknown = [FieldValue::Unsupported("not read".to_string())];
        let unknown = PathChange {
            others: &unknown,
            ..change
        };
        assert_eq!(flat_actions(&unknown), []);
        // The path was only staged. The photo holds one of its keywords, and no path.
        let staged = PathChange {
            flat_on_disk: &[list(&["USA"])],
            paths_on_disk: &[FieldValue::Missing],
            ..change
        };
        assert_eq!(flat_actions(&staged), [remove(&["California"])]);
        // What the flat field does not hold is not removed from it.
        let lacks = PathChange {
            flat: &[list(&["California", "a", "a"])],
            ..change
        };
        assert_eq!(flat_actions(&lacks), [remove(&["California"])]);
        let lacks = PathChange {
            flat: &[list(&["a", "a"])],
            ..change
        };
        assert_eq!(flat_actions(&lacks), []);
    }

    #[test]
    fn a_plan_keeps_what_only_one_tag_of_a_field_holds() {
        // SPEC.md §3.6: the first tag is shown and all are written, and `+++` and `---` work on
        // each tag's own list.
        let both = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string(), "XMP-dc:Subject".to_string()],
            ..keywords()
        };
        let f = facts(
            vec![iptc_keywords(&["a", "x"]), xmp_subject(&["b", "y"])],
            true,
            DigestState::Absent,
        );
        let plan_of = |field: &FieldDefinition, texts: &[&str]| {
            let typed = texts.iter().enumerate();
            let ops: Vec<PlannedOperation> = typed.map(|(n, text)| op(&n.to_string(), field, text)).collect();
            plan_for(&f, std::slice::from_ref(field), &ops)
        };
        let (iptc, xmp) = ("IPTC:Keywords".to_string(), "XMP-dc:Subject".to_string());
        let plan = plan_of(&both, &["+++c", "---x"]);
        assert_eq!(
            effects(&plan),
            [
                (iptc.clone(), items(&["a", "c"])),
                (xmp.clone(), items(&["b", "y", "c"]))
            ]
        );
        // Only one of the tags changes: the shown one, or the other.
        assert_eq!(
            effects(&plan_of(&both, &["+++b"])),
            [(iptc.clone(), items(&["a", "x", "b"]))]
        );
        let plan = plan_of(&both, &["---y"]);
        assert_eq!(plan.state, PlanState::Change);
        assert_eq!(effects(&plan), [(xmp.clone(), items(&["b"]))]);
        assert_eq!(plan.changes[0].before, plan.changes[0].after, "the shown tag stays");
        // A replace writes both, and what the field shows anyway writes nothing.
        let replaced = [(iptc.clone(), items(&["z"])), (xmp.clone(), items(&["z"]))];
        assert_eq!(effects(&plan_of(&both, &["z"])), replaced);
        assert_eq!(effects(&plan_of(&both, &["+++c", "z"])), replaced);
        assert_eq!(plan_of(&both, &["a; x"]).state, PlanState::NoOp);
        assert_eq!(plan_of(&both, &["z", "a; x"]).state, PlanState::NoOp);
        // `MWG:Keywords` is one tag with one value, which goes to all of its places.
        let mwg = plan_of(&keywords(), &["+++c"]);
        let of_xmp = items(&["b", "y", "c"]);
        assert_eq!(effects(&mwg), [(iptc, of_xmp.clone()), (xmp, of_xmp)]);
        // A field that names one of them by itself too cannot have both.
        let twice = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string(), "MWG:Keywords".to_string()],
            ..keywords()
        };
        let plan = plan_of(&twice, &["+++c"]);
        let PlanState::Refused(refusal) = &plan.state else {
            unreachable!("{:?}", plan.state)
        };
        assert_eq!(refusal.code, RefusalCode::IncompatibleEffects);
        assert!(refusal.message.contains("IPTC:Keywords"), "{}", refusal.message);
        assert_eq!(plan_of(&twice, &["z"]).state, PlanState::Change);
    }

    /// The tag of an IPTC block after the first, in its group.
    fn of_block(group: &str, name: &str, value: MetadataValue) -> TagOccurrence {
        occurrence("IPTC", group, name, "JPEG-APP13-Photoshop-IPTC", value)
    }

    #[test]
    fn each_of_several_iptc_blocks_gets_the_edit_by_its_own_value() {
        // As ExifTool writes them (SPEC.md §10.5): the pinned ExifTool adds to and takes
        // out of each block's own list, and a replace gives each the same (docs/COMPATIBILITY.md).
        let iptc = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string()],
            ..keywords()
        };
        let caption = FieldDefinition {
            id: "caption".to_string(),
            label: "Caption".to_string(),
            tags: vec!["IPTC:Caption-Abstract".to_string()],
            ..default_field("caption")
        };
        let mut f = facts(
            vec![
                xmp_subject(&["x1"]),
                iptc_keywords(&["one", "both"]),
                of_block("IPTC2", "Keywords", list(&["two", "both"])),
                of_block("IPTC2", "Caption-Abstract", scalar("second")),
            ],
            true,
            DigestState::Matching,
        );
        f.profile.iptc_blocks = 2;
        let plan_of = |f: &FileFacts, field: &FieldDefinition, texts: &[&str]| {
            let typed = texts.iter().enumerate();
            let ops: Vec<PlannedOperation> = typed.map(|(n, text)| op(&n.to_string(), field, text)).collect();
            plan_for(f, std::slice::from_ref(field), &ops)
        };
        let (first, second) = ("IPTC:Keywords".to_string(), "IPTC2:Keywords".to_string());
        assert_eq!(
            effects(&plan_of(&f, &iptc, &["+++delta"])),
            [
                (first.clone(), items(&["one", "both", "delta"])),
                (second.clone(), items(&["two", "both", "delta"]))
            ]
        );
        assert_eq!(
            effects(&plan_of(&f, &iptc, &["---both"])),
            [(first.clone(), items(&["one"])), (second.clone(), items(&["two"]))]
        );
        assert_eq!(
            effects(&plan_of(&f, &iptc, &["a; b"])),
            [
                (first.clone(), items(&["a", "b"])),
                (second.clone(), items(&["a", "b"]))
            ]
        );
        // Where only the second block changes, it is written alone, and the field shows the first.
        let plan = plan_of(&f, &iptc, &["+++one"]);
        assert_eq!(effects(&plan), [(second.clone(), items(&["two", "both", "one"]))]);
        assert_eq!(plan.changes[0].before, plan.changes[0].after);
        assert_eq!(plan_of(&f, &iptc, &["+++both"]).state, PlanState::NoOp);
        // What the field shows anyway writes nothing, as for one block.
        assert_eq!(plan_of(&f, &iptc, &["one; both"]).state, PlanState::NoOp);
        // A text: the first block has none, the second its own.
        assert_eq!(
            effects(&plan_of(&f, &caption, &["new"])),
            [
                ("IPTC:Caption-Abstract".to_string(), items(&["new"])),
                ("IPTC2:Caption-Abstract".to_string(), items(&["new"]))
            ]
        );
        assert_eq!(
            effects(&plan_of(&f, &caption, &["+++more"])),
            [
                ("IPTC:Caption-Abstract".to_string(), items(&["more"])),
                ("IPTC2:Caption-Abstract".to_string(), items(&["second more"]))
            ]
        );
        // `MWG:Keywords` has one value, which goes into each block, and the digest is renewed.
        let plan = plan_of(&f, &keywords(), &["+++delta"]);
        let of_xmp = items(&["x1", "delta"]);
        assert_eq!(
            effects(&plan),
            [
                (first.clone(), of_xmp.clone()),
                (second.clone(), of_xmp.clone()),
                ("XMP-dc:Subject".to_string(), of_xmp)
            ]
        );
        assert!(plan.footprint.renew_digest);
        // The review says that there are two, and what the digest of the last tells readers.
        let said = plan.footprint.side_effects.join(" ");
        assert!(
            said.contains("The photo has 2 IPTC blocks, and each of them gets the edit"),
            "{said}"
        );
        assert!(said.contains("renewed as the digest of the last IPTC block"), "{said}");
        assert!(
            said.contains("Programs that follow the MWG rules may then take the IPTC keywords as newer"),
            "{said}"
        );
        // A block that the edit empties goes, and the review says so.
        let mut g = facts(
            vec![
                iptc_keywords(&["one"]),
                of_block("IPTC2", "Keywords", list(&["two"])),
                of_block("IPTC2", "City", scalar("Oslo")),
            ],
            true,
            DigestState::Absent,
        );
        g.profile.iptc_blocks = 2;
        let plan = plan_of(&g, &iptc, &["---one; two"]);
        assert_eq!(effects(&plan), [(first.clone(), None), (second.clone(), None)]);
        let said = plan.footprint.side_effects.join(" ");
        assert!(
            said.contains("An IPTC block that the edit empties is removed"),
            "{said}"
        );
        assert_eq!(
            groups_after(&plan.footprint, &g.snapshot),
            [
                ("IPTC".to_string(), None),
                ("IPTC2".to_string(), Some("IPTC".to_string()))
            ]
        );
        // A photo with one block keeps its group whatever happens to it.
        let one_block = Snapshot {
            occurrences: vec![iptc_keywords(&["one"])],
        };
        let emptied = plan_of(
            &facts(one_block.occurrences.clone(), true, DigestState::Absent),
            &iptc,
            &[""],
        );
        assert_eq!(groups_after(&emptied.footprint, &one_block), []);
        // In a photo with one block, nothing of this.
        let mut one = facts(vec![iptc_keywords(&["one"])], true, DigestState::Matching);
        one.profile.iptc_blocks = 1;
        let plan = plan_of(&one, &keywords(), &["+++delta"]);
        assert_eq!(effects(&plan).len(), 2);
        let said = plan.footprint.side_effects.join(" ");
        assert!(
            !said.contains("IPTC blocks") && !said.contains("last IPTC block"),
            "{said}"
        );
    }

    #[test]
    fn the_check_after_the_write_follows_the_blocks_that_stay_and_the_digest_of_the_last() {
        let iptc = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string()],
            ..keywords()
        };
        let digest = |text: &str| {
            occurrence(
                "Photoshop",
                "Photoshop",
                "IPTCDigest",
                "JPEG-APP13-Photoshop",
                scalar(text),
            )
        };
        let current = |text: &str| {
            occurrence(
                "File",
                "File",
                "CurrentIPTCDigest",
                "JPEG-APP13-Photoshop-IPTC",
                scalar(text),
            )
        };
        let version = |group: &str| of_block(group, "ApplicationRecordVersion", scalar("4"));
        let source = vec![
            version("IPTC"),
            iptc_keywords(&["one"]),
            current("d1"),
            digest("d1"),
            version("IPTC2"),
            of_block("IPTC2", "Keywords", list(&["two"])),
            of_block("IPTC2", "City", scalar("Oslo")),
        ];
        let mut f = facts(source.clone(), true, DigestState::Matching);
        f.profile.iptc_blocks = 2;
        let ops = [op("1", &iptc, "+++delta")];
        let plan = plan_for(&f, std::slice::from_ref(&iptc), &ops);
        let mut footprint = plan.footprint.clone();
        footprint.renew_digest = true;
        let check = |prepared: Vec<TagOccurrence>, footprint: &Footprint| {
            verify_snapshot(
                &Snapshot {
                    occurrences: source.clone(),
                },
                &Snapshot { occurrences: prepared },
                footprint,
                None,
                Moves::default(),
            )
        };
        // Each block with its edit; the digest of the last, which is not that of the first.
        let written = |digests: &[&str]| -> Vec<TagOccurrence> {
            let mut all = vec![
                version("IPTC"),
                iptc_keywords(&["one", "delta"]),
                current("d1new"),
                version("IPTC2"),
                of_block("IPTC2", "Keywords", list(&["two", "delta"])),
                of_block("IPTC2", "City", scalar("Oslo")),
            ];
            all.extend(digests.iter().map(|d| digest(d)));
            all
        };
        assert_eq!(check(written(&["d2new"]), &footprint), Vec::<String>::new());
        let violations = check(written(&[]), &footprint);
        assert!(
            violations.contains(&"the IPTC digest was not renewed".to_string()),
            "{violations:?}"
        );
        // Of several, each is the same.
        let violations = check(written(&["d2new", "d1new"]), &footprint);
        assert!(
            violations.contains(&"the IPTC digest was not renewed".to_string()),
            "{violations:?}"
        );
        // The oracle says that the digest is not current: expected where the blocks differ.
        let mut noted = written(&["d2new"]);
        noted.push(occurrence(NOTES, "ExifTool", "Warning", "", scalar(DIGEST_NOT_CURRENT)));
        assert_eq!(check(noted, &footprint), Vec::<String>::new());
        // A block that is not edited, or that is edited with the other's values.
        let mut unedited = written(&["d2new"]);
        unedited[4] = of_block("IPTC2", "Keywords", list(&["two"]));
        assert_eq!(
            check(unedited, &footprint),
            ["the tag IPTC2:Keywords does not hold the planned value"]
        );
        // The first block goes with its last tag: the second is the first then.
        let ops = [op("1", &iptc, "---one; two")];
        let emptied = plan_for(&f, std::slice::from_ref(&iptc), &ops).footprint;
        // (The digest is not renewed here: it stays.)
        let left = vec![
            version("IPTC"),
            of_block("IPTC", "City", scalar("Oslo")),
            current("d3"),
            digest("d1"),
        ];
        assert_eq!(check(left.clone(), &emptied), Vec::<String>::new());
        // Not where both stay.
        let both = vec![
            version("IPTC"),
            version("IPTC2"),
            of_block("IPTC2", "City", scalar("Oslo")),
            current("d3"),
            digest("d1"),
        ];
        assert!(!check(both, &emptied).is_empty());
        let mut lost = left;
        lost.remove(1);
        assert_eq!(
            check(lost, &emptied),
            ["the tag IPTC:IPTC:City changed outside the edit"]
        );
    }

    #[test]
    fn append_and_remove_work_on_each_tags_own_list() {
        // SPEC.md §3.6: each tag's own list, and FPT's MWG-linked dedupe.
        let list = list_value;
        let mut field = FieldDefinition {
            tags: vec!["IPTC:Keywords".to_string(), "XMP-lr:HierarchicalSubject".to_string()],
            ..default_fields()[2].clone()
        };
        let current = [list(&["a", "x", "a", "b"]), list(&["b", "c", "c"])];
        let apply = |action: &EditAction, field: &FieldDefinition| apply_to_tags(action, &current, field).unwrap();
        assert_eq!(
            apply(&append(&["c", "d"]), &field),
            [list(&["a", "x", "b", "c", "d"]), list(&["b", "c", "d"])]
        );
        // Each list keeps or drops its repeats by the rule of its own tag.
        assert_eq!(apply(&remove(&["x", "b"]), &field), [list(&["a"]), list(&["c", "c"])]);
        assert_eq!(
            apply(&remove(&["c", "b"]), &field),
            [list(&["a", "x"]), FieldValue::Missing]
        );
        // A replace gives both the same list, unless the field shows it already.
        assert_eq!(
            apply(&EditAction::Set(list(&["z"])), &field),
            [list(&["z"]), list(&["z"])]
        );
        let same = EditAction::Set(current[0].clone());
        assert_eq!(apply(&same, &field), current);
        assert_eq!(
            apply(&EditAction::Clear, &field),
            [FieldValue::Missing, FieldValue::Missing]
        );
        // A list that cannot be read cannot keep its values: the edit is refused.
        let unknown = [list(&["a"]), FieldValue::Unsupported("a structure".to_string())];
        assert!(apply_to_tags(&append(&["b"]), &unknown, &field).is_err());
        // A text too.
        field.tags = vec!["XMP-dc:Title".to_string(), "IPTC:ObjectName".to_string()];
        let texts = [FieldValue::Text("one".to_string()), FieldValue::Text("two".to_string())];
        assert_eq!(
            apply_to_tags(&append(&["x"]), &texts, &field).unwrap(),
            [
                FieldValue::Text("one x".to_string()),
                FieldValue::Text("two x".to_string())
            ]
        );
    }
}
