//! The Photoshop image resources and the IPTC IIM block among them (SPEC.md §10.5): reader and
//! writer of the native backend ([`crate::native`]).
//!
//! Pure functions on the photo's lists of image resources (the bytes behind `Photoshop 3.0\0` in a
//! Photoshop segment; of a list that is split over several segments, what they hold together). A
//! photo with Photoshop segments that other segments lie between has several lists, and each is read
//! on its own, as ExifTool does; [`crate::native::Container::contents`] gives them:
//!
//! - [`read`] gives every dataset and every resource as tag occurrences, in their stored order.
//! - [`edit`] applies the IPTC effects of a footprint and renews the digest. It replaces, adds or
//!   removes only the datasets that the footprint names; every other dataset and resource stays
//!   byte for byte, in its list and in its order. A list in which nothing changes is
//!   [`Edited::Unchanged`].
//!
//! A photo may hold more than one IPTC block, and it is read and written as ExifTool does it (SPEC.md
//! §10.5). Each is read and edited on its own, under the group that names it, as ExifTool names them
//! (observed with the pinned 13.64): `IPTC` for the first in the order of the file, `IPTC2` for the
//! second, and so on ([`crate::plan::iptc_group`]). The digest of the photo is compared with the first
//! block, and a renewed one is the digest of the last.
//!
//! Both parse the whole content or refuse it: every byte belongs to a resource or its padding, and
//! every byte of the IPTC block to a dataset or to the zeros at its end. What the writer may do
//! besides the planned values is fixed (SPEC.md §10.5):
//!
//! - a block that FastTagger creates, and one that declares no character set and whose text is
//!   edited, declares UTF-8 (`1:90`), if the footprint says so;
//! - a block in an older 8-bit code page and one that declares another character set keep their text
//!   and their declaration. New there are only characters whose code is known, and a value that a tag
//!   holds keeps its bytes. Where nothing of an older code page stays, the footprint makes the block
//!   one that declares UTF-8;
//! - a record that FastTagger creates gets its version dataset; a record that exists is not
//!   completed;
//! - a block in which an edit leaves nothing but record versions and the UTF-8 declaration is
//!   removed, and with the last of them its digest (each one of several), if the footprint renews the
//!   digest. Of several blocks, one goes only where nothing but the version of its application record
//!   is left, and one with an envelope stays, as with ExifTool; the blocks behind one that goes come one
//!   place forward in the order.
//!
//! The formats are those of the public IPTC-IIM and Photoshop file format documents; the names of
//! the datasets are the documented ExifTool names. The JpegInspector shares no code with this.

use crate::jpeg::Container;
use crate::model::{MetadataValue, Refusal, RefusalCode, TagId, TagOccurrence, hex};
use crate::native::{self, Edited};
use crate::plan::{Footprint, TagKind, iptc_group, physical};
use md5::{Digest, Md5};
use std::borrow::Cow;
use std::collections::HashMap;

const IPTC_BLOCK: u16 = 0x0404;
const IPTC_DIGEST: u16 = 0x0425;

/// The value of `1:90` that declares UTF-8: ESC % G.
const UTF8: &[u8] = b"\x1b%G";
const DECLARATION: (u8, u8) = (1, 90);

/// The value of a record version dataset that FastTagger writes.
const RECORD_VERSION: &[u8] = &[0, 4];

/// Longer datasets have another, extended form of header, which is refused.
const DATASET_LIMIT: usize = 0x7fff;

/// The most IPTC blocks that a photo's lists of image resources hold and that are read: each is a group
/// of tags of its own, and an edit writes each.
pub const BLOCKS: usize = 16;

/// Where the oracle places the tags of the two containers inside a JPEG.
const PHOTOSHOP_PATH: &str = "JPEG-APP13-Photoshop";
const IPTC_PATH: &str = "JPEG-APP13-Photoshop-IPTC";

// ---------------------------------------------------------------------------------------------
// The names

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    /// A text of which the format allows several.
    List,
    /// A whole number, the most significant byte first.
    Number,
    Binary,
}

use Kind::{Binary, List, Number, Text};

/// The datasets with a name: record, number, name, kind. The names and kinds are those that the
/// pinned ExifTool documents (`-listx`).
const NAMES: &[(u8, u8, &str, Kind)] = &[
    (1, 0, "EnvelopeRecordVersion", Number),
    (1, 5, "Destination", List),
    (1, 20, "FileFormat", Number),
    (1, 22, "FileVersion", Number),
    (1, 30, "ServiceIdentifier", Text),
    (1, 40, "EnvelopeNumber", Text),
    (1, 50, "ProductID", List),
    (1, 60, "EnvelopePriority", Text),
    (1, 70, "DateSent", Text),
    (1, 80, "TimeSent", Text),
    (1, 90, "CodedCharacterSet", Text),
    (1, 100, "UniqueObjectName", Text),
    (1, 120, "ARMIdentifier", Number),
    (1, 122, "ARMVersion", Number),
    (2, 0, "ApplicationRecordVersion", Number),
    (2, 3, "ObjectTypeReference", Text),
    (2, 4, "ObjectAttributeReference", List),
    (2, 5, "ObjectName", Text),
    (2, 7, "EditStatus", Text),
    (2, 8, "EditorialUpdate", Text),
    (2, 10, "Urgency", Text),
    (2, 12, "SubjectReference", List),
    (2, 15, "Category", Text),
    (2, 20, "SupplementalCategories", List),
    (2, 22, "FixtureIdentifier", Text),
    (2, 25, "Keywords", List),
    (2, 26, "ContentLocationCode", List),
    (2, 27, "ContentLocationName", List),
    (2, 30, "ReleaseDate", Text),
    (2, 35, "ReleaseTime", Text),
    (2, 37, "ExpirationDate", Text),
    (2, 38, "ExpirationTime", Text),
    (2, 40, "SpecialInstructions", Text),
    (2, 42, "ActionAdvised", Text),
    (2, 45, "ReferenceService", List),
    (2, 47, "ReferenceDate", List),
    (2, 50, "ReferenceNumber", List),
    (2, 55, "DateCreated", Text),
    (2, 60, "TimeCreated", Text),
    (2, 62, "DigitalCreationDate", Text),
    (2, 63, "DigitalCreationTime", Text),
    (2, 65, "OriginatingProgram", Text),
    (2, 70, "ProgramVersion", Text),
    (2, 75, "ObjectCycle", Text),
    (2, 80, "By-line", List),
    (2, 85, "By-lineTitle", List),
    (2, 90, "City", Text),
    (2, 92, "Sub-location", Text),
    (2, 95, "Province-State", Text),
    (2, 100, "Country-PrimaryLocationCode", Text),
    (2, 101, "Country-PrimaryLocationName", Text),
    (2, 103, "OriginalTransmissionReference", Text),
    (2, 105, "Headline", Text),
    (2, 110, "Credit", Text),
    (2, 115, "Source", Text),
    (2, 116, "CopyrightNotice", Text),
    (2, 118, "Contact", List),
    (2, 120, "Caption-Abstract", Text),
    (2, 121, "LocalCaption", Text),
    (2, 122, "Writer-Editor", List),
    (2, 125, "RasterizedCaption", Binary),
    (2, 130, "ImageType", Text),
    (2, 131, "ImageOrientation", Text),
    (2, 135, "LanguageIdentifier", Text),
    (2, 150, "AudioType", Text),
    (2, 151, "AudioSamplingRate", Text),
    (2, 152, "AudioSamplingResolution", Text),
    (2, 153, "AudioDuration", Text),
    (2, 154, "AudioOutcue", Text),
    (2, 184, "JobID", Text),
    (2, 185, "MasterDocumentID", Text),
    (2, 186, "ShortDocumentID", Text),
    (2, 187, "UniqueDocumentID", Text),
    (2, 188, "OwnerID", Text),
    (2, 200, "ObjectPreviewFileFormat", Number),
    (2, 201, "ObjectPreviewFileVersion", Number),
    (2, 202, "ObjectPreviewData", Binary),
    (2, 221, "Prefs", Text),
    (2, 225, "ClassifyState", Text),
    (2, 228, "SimilarityIndex", Text),
    (2, 230, "DocumentNotes", Text),
    (2, 231, "DocumentHistory", Text),
    (2, 232, "ExifCameraInfo", Text),
    (2, 255, "CatalogSets", List),
    (3, 0, "NewsPhotoVersion", Number),
    (3, 10, "IPTCPictureNumber", Text),
    (3, 20, "IPTCImageWidth", Number),
    (3, 30, "IPTCImageHeight", Number),
    (3, 40, "IPTCPixelWidth", Number),
    (3, 50, "IPTCPixelHeight", Number),
    (3, 55, "SupplementalType", Number),
    (3, 60, "ColorRepresentation", Number),
    (3, 64, "InterchangeColorSpace", Number),
    (3, 65, "ColorSequence", Number),
    (3, 66, "ICC_Profile", Binary),
    (3, 70, "ColorCalibrationMatrix", Binary),
    (3, 80, "LookupTable", Binary),
    (3, 84, "NumIndexEntries", Number),
    (3, 85, "ColorPalette", Binary),
    (3, 86, "IPTCBitsPerSample", Number),
    (3, 90, "SampleStructure", Number),
    (3, 100, "ScanningDirection", Number),
    (3, 102, "IPTCImageRotation", Number),
    (3, 110, "DataCompressionMethod", Number),
    (3, 120, "QuantizationMethod", Number),
    (3, 125, "EndPoints", Binary),
    (3, 130, "ExcursionTolerance", Number),
    (3, 135, "BitsPerComponent", Number),
    (3, 140, "MaximumDensityRange", Number),
    (3, 145, "GammaCompensatedValue", Number),
    (7, 10, "SizeMode", Number),
    (7, 20, "MaxSubfileSize", Number),
    (7, 90, "ObjectSizeAnnounced", Number),
    (7, 95, "MaximumObjectSize", Number),
    (8, 10, "SubFile", Binary),
    (9, 10, "ConfirmedObjectSize", Number),
];

fn known(record: u8, number: u8) -> Option<(&'static str, Kind)> {
    let found = NAMES.iter().find(|(r, n, _, _)| (*r, *n) == (record, number));
    found.map(|(_, _, name, kind)| (*name, *kind))
}

/// The records with a name.
const RECORDS: &[(u8, &str)] = &[
    (1, "EnvelopeRecord"),
    (2, "ApplicationRecord"),
    (3, "NewsPhoto"),
    (7, "PreObjectData"),
    (8, "ObjectData"),
    (9, "PostObjectData"),
    (240, "FotoStation"),
];

/// The name of a dataset that has none in the table: its record and its number.
fn unnamed(record: u8, number: u8) -> String {
    match RECORDS.iter().find(|(known, _)| *known == record) {
        Some((_, name)) => format!("IPTC_{name}_{number}"),
        None => format!("IPTC_Record{record}_{number}"),
    }
}

/// The record of the dataset that is shown under this name, or none if the name does not tell it.
pub(crate) fn record_of(name: &str) -> Option<u8> {
    if let Some((record, _, _, _)) = NAMES.iter().find(|(_, _, known, _)| *known == name) {
        return Some(*record);
    }
    let (record, _) = name.strip_prefix("IPTC_")?.rsplit_once('_')?;
    match RECORDS.iter().find(|(_, known)| *known == record) {
        Some((number, _)) => Some(*number),
        None => record.strip_prefix("Record")?.parse().ok(),
    }
}

// ---------------------------------------------------------------------------------------------
// The image resources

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

fn too_much() -> Refusal {
    read_only(&format!(
        "its Photoshop data has more than {} bytes",
        native::PHOTOSHOP_JOINED
    ))
}

struct Resource<'a> {
    id: u16,
    /// The signature, the ID and the name, up to the length of the data.
    head: Cow<'a, [u8]>,
    data: Cow<'a, [u8]>,
    /// The byte that makes the length of the data even. The last resource of a segment may lack
    /// it.
    padding: &'a [u8],
}

impl<'a> Resource<'a> {
    fn new(id: u16, data: Vec<u8>) -> Resource<'a> {
        let [high, low] = id.to_be_bytes();
        let mut resource = Resource {
            id,
            head: Cow::Owned(vec![b'8', b'B', b'I', b'M', high, low, 0, 0]),
            data: Cow::Borrowed(&[]),
            padding: &[],
        };
        resource.set(data);
        resource
    }

    fn set(&mut self, data: Vec<u8>) {
        if *self.data != *data {
            self.padding = if data.len() % 2 == 1 { &[0] } else { &[] };
            self.data = Cow::Owned(data);
        }
    }

    /// The padding that the length of the data asks for is not there.
    fn is_cut_short(&self) -> bool {
        self.data.len() % 2 != self.padding.len()
    }
}

/// The image resources of a list that is complete: every byte belongs to a resource or its
/// padding.
fn parse(content: &[u8]) -> Result<Vec<Resource<'_>>, Refusal> {
    if content.len() > native::PHOTOSHOP_JOINED {
        return Err(too_much());
    }
    let damaged = || read_only("its Photoshop data is not a complete list of image resources");
    let mut resources = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let (head, data, padding, behind) = split_resource(rest).ok_or_else(damaged)?;
        let id = head.get(4..6).and_then(|b| b.first_chunk()).ok_or_else(damaged)?;
        resources.push(Resource {
            id: u16::from_be_bytes(*id),
            head: Cow::Borrowed(head),
            data: Cow::Borrowed(data),
            padding,
        });
        rest = behind;
    }
    Ok(resources)
}

/// The head, the data and the padding of the first resource, and what lies behind it.
type Split<'a> = (&'a [u8], &'a [u8], &'a [u8], &'a [u8]);

fn split_resource(bytes: &[u8]) -> Option<Split<'_>> {
    if !bytes.starts_with(b"8BIM") {
        return None;
    }
    // The name is a length byte and that many bytes, together padded to an even length.
    let name = usize::from(*bytes.get(6)?);
    let (head, rest) = bytes.split_at_checked(6 + (name + 1).next_multiple_of(2))?;
    let (size, rest) = rest.split_first_chunk()?;
    let size = usize::try_from(u32::from_be_bytes(*size)).ok()?;
    let (data, rest) = rest.split_at_checked(size)?;
    let (padding, behind) = rest.split_at((size % 2).min(rest.len()));
    Some((head, data, padding, behind))
}

fn encode(resources: &[Resource<'_>]) -> Result<Vec<u8>, Refusal> {
    let mut out = Vec::new();
    for resource in resources {
        let size = u32::try_from(resource.data.len()).map_err(|_| too_much())?;
        out.extend_from_slice(&resource.head);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&resource.data);
        out.extend_from_slice(resource.padding);
    }
    Ok(out)
}

/// Whether this is a complete list of image resources.
pub(crate) fn is_list(content: &[u8]) -> bool {
    parse(content).is_ok()
}

/// Whether this list of image resources holds an IPTC block.
pub(crate) fn has_block(content: &[u8]) -> bool {
    blocks(content) > 0
}

/// How many IPTC blocks this list of image resources holds; none where it is no list.
pub(crate) fn blocks(content: &[u8]) -> usize {
    let resources = parse(content).unwrap_or_default();
    resources.iter().filter(|resource| resource.id == IPTC_BLOCK).count()
}

fn parse_all<'a>(lists: &[&'a [u8]]) -> Result<Vec<Vec<Resource<'a>>>, Refusal> {
    lists.iter().map(|content| parse(content)).collect()
}

/// The places of the IPTC blocks in all the lists of a photo, in the order of the file: the list, and
/// the resource in it.
fn places_of(lists: &[Vec<Resource<'_>>]) -> Result<Vec<(usize, usize)>, Refusal> {
    let all = lists.iter().enumerate();
    let all = all.flat_map(|(list, resources)| resources.iter().enumerate().map(move |(at, r)| (list, at, r.id)));
    let places: Vec<(usize, usize)> = all
        .filter(|(_, _, id)| *id == IPTC_BLOCK)
        .map(|(l, at, _)| (l, at))
        .collect();
    if places.len() > BLOCKS {
        return Err(read_only(&format!("it has more than {BLOCKS} IPTC blocks")));
    }
    Ok(places)
}

// ---------------------------------------------------------------------------------------------
// The IPTC block

#[derive(Debug, Clone, PartialEq, Eq)]
struct Dataset<'a> {
    record: u8,
    number: u8,
    value: Cow<'a, [u8]>,
}

impl Dataset<'_> {
    fn is(&self, (record, number): (u8, u8)) -> bool {
        (self.record, self.number) == (record, number)
    }

    /// Record 2 holds the editorial text. A dataset without a name may hold text too.
    fn is_text(&self) -> bool {
        let kind = known(self.record, self.number).map(|(_, kind)| kind);
        self.record == 2 && !matches!(kind, Some(Number | Binary))
    }
}

/// An IPTC block: its datasets, and the zeros behind them.
struct Block<'a> {
    datasets: Vec<Dataset<'a>>,
    zeros: &'a [u8],
}

/// How the text of a block is coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Coding {
    DeclaredUtf8,
    /// No declaration, and the text is ASCII or valid UTF-8.
    UndeclaredUtf8,
    /// No declaration, and some text is not UTF-8: an older 8-bit code page. It is shown as
    /// Windows Latin 1.
    Undeclared8Bit,
    /// ISO 8859-1. It is shown as Windows Latin 1, which has the same characters where the standard
    /// has any.
    DeclaredLatin1,
    /// Another character set, beside which ASCII is what it always is.
    DeclaredOther,
    /// A declaration that says nothing known, or several that contradict each other: a plain letter
    /// may be another character.
    DeclaredUnknown,
}

impl Coding {
    /// The bytes of a text that is new in a block with this coding: where the code of each of its
    /// characters is known there (SPEC.md §10.5). (Nothing is written to a block with an unknown one.)
    fn encode(self, text: &str) -> Option<Cow<'_, [u8]>> {
        let known = |c: char| matches!(c, '\0'..='\x7f' | '\u{a0}'..='\u{ff}');
        match self {
            Coding::DeclaredUtf8 | Coding::UndeclaredUtf8 => Some(Cow::Borrowed(text.as_bytes())),
            _ if text.is_ascii() => Some(Cow::Borrowed(text.as_bytes())),
            Coding::DeclaredLatin1 if text.chars().all(known) => {
                Some(text.chars().filter_map(|c| u8::try_from(c).ok()).collect())
            }
            _ => None,
        }
    }

    /// The text of a dataset as it is shown, or none where it is not decoded.
    fn decode(self, bytes: &[u8]) -> Option<String> {
        match self {
            Coding::Undeclared8Bit | Coding::DeclaredLatin1 => {
                Some(bytes.iter().map(|b| windows_latin_1(*b)).collect())
            }
            Coding::DeclaredOther | Coding::DeclaredUnknown if !bytes.is_ascii() => None,
            _ => std::str::from_utf8(bytes).ok().map(str::to_string),
        }
    }
}

/// A declaration that is a list of ISO 2022 designations of sets for G1, G2 and G3 (three bytes each),
/// or of ASCII for G0: ASCII keeps its codes.
fn keeps_ascii(declaration: &[u8]) -> bool {
    let mut rest = declaration;
    loop {
        rest = match rest {
            [0x1b, b'(', b'B', rest @ ..] => rest,
            [0x1b, b')'..=b'+' | b'-'..=b'/', 0x40..=0x7e, rest @ ..] => rest,
            [] => return !declaration.is_empty(),
            _ => return false,
        };
    }
}

impl<'a> Block<'a> {
    fn empty() -> Block<'a> {
        Block {
            datasets: Vec::new(),
            zeros: &[],
        }
    }

    fn parse(bytes: &'a [u8]) -> Result<Block<'a>, Refusal> {
        let damaged = || read_only("its IPTC block is not a complete list of datasets");
        let mut datasets = Vec::new();
        let mut rest = bytes;
        loop {
            let (record, number, length, behind) = match rest {
                [] => break,
                [0, ..] if rest.iter().all(|b| *b == 0) => break,
                [0x1c, record, number, high, low, behind @ ..] => {
                    (*record, *number, usize::from(u16::from_be_bytes([*high, *low])), behind)
                }
                _ => return Err(damaged()),
            };
            if length > DATASET_LIMIT {
                return Err(read_only("its IPTC block holds an extended dataset"));
            }
            let (value, behind) = behind.split_at_checked(length).ok_or_else(damaged)?;
            datasets.push(Dataset {
                record,
                number,
                value: Cow::Borrowed(value),
            });
            rest = behind;
        }
        Ok(Block { datasets, zeros: rest })
    }

    fn encode(&self) -> Result<Vec<u8>, Refusal> {
        let mut out = Vec::new();
        for dataset in &self.datasets {
            let length = u16::try_from(dataset.value.len())
                .ok()
                .filter(|length| usize::from(*length) <= DATASET_LIMIT)
                .ok_or_else(|| Refusal::new(RefusalCode::InvalidValue, "A value is too long for an IPTC dataset."))?;
            out.extend_from_slice(&[0x1c, dataset.record, dataset.number]);
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(&dataset.value);
        }
        out.extend_from_slice(self.zeros);
        Ok(out)
    }

    fn coding(&self) -> Coding {
        let mut declarations = self.datasets.iter().filter(|d| d.is(DECLARATION));
        if let Some(Dataset { value, .. }) = declarations.next() {
            let agree = declarations.all(|d| d.value == *value);
            return match &**value {
                _ if !agree => Coding::DeclaredUnknown,
                UTF8 => Coding::DeclaredUtf8,
                b"\x1b-A" | b"\x1b.A" => Coding::DeclaredLatin1,
                other if keeps_ascii(other) => Coding::DeclaredOther,
                _ => Coding::DeclaredUnknown,
            };
        }
        let mut texts = self.datasets.iter().filter(|d| d.is_text());
        if texts.all(|d| std::str::from_utf8(&d.value).is_ok()) {
            Coding::UndeclaredUtf8
        } else {
            Coding::Undeclared8Bit
        }
    }

    /// Nothing but the versions of the first two records and the UTF-8 declaration.
    fn holds_nothing(&self) -> bool {
        let says_nothing = |d: &Dataset<'_>| d.is((1, 0)) || d.is((2, 0)) || (d.is(DECLARATION) && *d.value == *UTF8);
        self.datasets.iter().all(says_nothing)
    }

    /// Nothing but the version of the application record. Of several blocks, one that an edit leaves so goes,
    /// as ExifTool removes it (observed); one with an envelope stays, as there, so that the blocks behind it
    /// keep their places and readers take the same one first.
    fn holds_nothing_but_its_version(&self) -> bool {
        self.datasets.iter().all(|d| d.is((2, 0)))
    }

    /// Where a new dataset goes: behind the datasets of its record with the same or a smaller
    /// number, and a new record behind the records with a smaller number.
    fn place(&self, (record, number): (u8, u8)) -> usize {
        let all = &self.datasets;
        match all.iter().rposition(|d| d.record == record && d.number <= number) {
            Some(last) => last + 1,
            None => {
                let first_of_record = all.iter().position(|d| d.record == record);
                let behind = first_of_record.or_else(|| all.iter().position(|d| d.record > record));
                behind.unwrap_or(all.len())
            }
        }
    }

    /// Gives a tag these values. The stored ones are replaced one by one where they are; further
    /// ones follow the last. Returns whether anything changed.
    fn set(&mut self, tag: (u8, u8), values: Vec<Cow<'a, [u8]>>) -> bool {
        let dataset = |(record, number): (u8, u8), value: Cow<'a, [u8]>| Dataset { record, number, value };
        let stored = self.datasets.iter().filter(|d| d.is(tag)).count();
        let mut changed = stored != values.len();
        // Replaced and removed where they are.
        let mut left = values.into_iter();
        self.datasets.retain_mut(|d| {
            if !d.is(tag) {
                return true;
            }
            let Some(value) = left.next() else { return false };
            if d.value != value {
                d.value = value;
                changed = true;
            }
            true
        });
        let mut further = left.peekable();
        if further.peek().is_some() {
            let place = self.place(tag);
            let new_record = !self.datasets.iter().any(|d| d.record == tag.0);
            let version = new_record.then(|| dataset((tag.0, 0), Cow::Borrowed(RECORD_VERSION)));
            let new = version.into_iter().chain(further.map(|value| dataset(tag, value)));
            self.datasets.splice(place..place, new);
        }
        changed
    }
}

// ---------------------------------------------------------------------------------------------
// Reading

/// How the text of the IPTC block is coded, or none if there is no block; of several, of the first,
/// whose tags readers take. `lists` are the photo's lists of image resources. The tests hold it against
/// the JpegInspector's own judgement.
pub fn coding(lists: &[&[u8]]) -> Result<Option<Coding>, Refusal> {
    Ok(codings(lists)?.first().copied())
}

/// How the text of each IPTC block is coded, in the order of the file; empty if there is no block.
pub fn codings(lists: &[&[u8]]) -> Result<Vec<Coding>, Refusal> {
    let resources = parse_all(lists)?;
    let places = places_of(&resources)?;
    let block = |(list, at): (usize, usize)| resources.get(list).and_then(|r| r.get(at));
    let coded = places
        .into_iter()
        .filter_map(block)
        .map(|b| Ok(Block::parse(&b.data)?.coding()));
    coded.collect()
}

/// Every dataset of each IPTC block, by the group that names the block, and every image resource of the
/// photo's lists, in their stored order. What has no tag of its own is listed with its size.
pub fn read(lists: &[&[u8]]) -> Result<Vec<TagOccurrence>, Refusal> {
    let resources = parse_all(lists)?;
    places_of(&resources)?;
    let mut found = Vec::new();
    let mut number = 0;
    for resource in resources.iter().flatten() {
        match resource.id {
            IPTC_BLOCK => {
                number += 1;
                found.extend(occurrences(&Block::parse(&resource.data)?, &iptc_group(number)));
                // What a digest is compared with: the first block (observed).
                if number == 1 {
                    let digest = MetadataValue::Scalar(hex(&Md5::digest(&resource.data)));
                    found.push(occurrence("File", "CurrentIPTCDigest", IPTC_PATH, digest));
                }
            }
            IPTC_DIGEST => {
                let digest = MetadataValue::Scalar(hex(&resource.data));
                found.push(occurrence("Photoshop", "IPTCDigest", PHOTOSHOP_PATH, digest));
            }
            id => {
                let size = resource.data.len();
                let what = MetadataValue::Unsupported(format!("image resource, not decoded, {size} bytes"));
                found.push(occurrence(
                    "Photoshop",
                    &format!("Resource_0x{id:04x}"),
                    PHOTOSHOP_PATH,
                    what,
                ));
            }
        }
    }
    let mut seen: HashMap<(String, String), u32> = HashMap::new();
    for o in &mut found {
        let copies = seen.entry((o.family0.clone(), o.tag.name.clone())).or_default();
        o.copy = *copies;
        *copies += 1;
    }
    Ok(found)
}

fn occurrence(family: &str, name: &str, path: &str, value: MetadataValue) -> TagOccurrence {
    occurrence_in(family, family, name, path, value)
}

fn occurrence_in(family: &str, group: &str, name: &str, path: &str, value: MetadataValue) -> TagOccurrence {
    TagOccurrence {
        family0: family.to_string(),
        tag: TagId::new(group, name),
        copy: 0,
        path: path.to_string(),
        value,
        note_of: None,
    }
}

/// The datasets of one block as tags of the group that names it.
fn occurrences(block: &Block<'_>, group: &str) -> Vec<TagOccurrence> {
    let coding = block.coding();
    let mut lists: HashMap<(u8, u8), usize> = HashMap::new();
    let mut found: Vec<TagOccurrence> = Vec::new();
    for dataset in &block.datasets {
        let key = (dataset.record, dataset.number);
        let named = known(key.0, key.1);
        let value = value_of(dataset, named.map(|(_, kind)| kind), coding);
        if matches!(named, Some((_, List))) {
            // All datasets of a list are one occurrence, at the place of the first.
            let item = match value {
                MetadataValue::Scalar(text) => MetadataValue::OrderedList(vec![text]),
                other => other,
            };
            match lists.get(&key).and_then(|index| found.get_mut(*index)) {
                Some(list) => {
                    join(&mut list.value, item);
                    continue;
                }
                None => {
                    lists.insert(key, found.len());
                    let name = named.map_or("", |(name, _)| name);
                    found.push(occurrence_in("IPTC", group, name, IPTC_PATH, item));
                }
            }
            continue;
        }
        let name = named.map_or_else(|| unnamed(key.0, key.1), |(name, _)| name.to_string());
        found.push(occurrence_in("IPTC", group, &name, IPTC_PATH, value));
    }
    found
}

/// Adds an item to a list. A list with an item that cannot be decoded is not decoded.
fn join(list: &mut MetadataValue, item: MetadataValue) {
    match (list, item) {
        (MetadataValue::OrderedList(items), MetadataValue::OrderedList(more)) => items.extend(more),
        (list @ MetadataValue::OrderedList(_), other) => *list = other,
        _ => {}
    }
}

fn value_of(dataset: &Dataset<'_>, kind: Option<Kind>, coding: Coding) -> MetadataValue {
    let bytes = &*dataset.value;
    let binary = || MetadataValue::Unsupported(format!("binary data, {} bytes", bytes.len()));
    match kind {
        Some(Binary) => binary(),
        Some(Number) => match bytes.len() {
            1..=8 => {
                let number = bytes.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b));
                MetadataValue::Scalar(number.to_string())
            }
            length => MetadataValue::Unsupported(format!("a number of {length} bytes")),
        },
        // Nobody says what it holds: shown when it is plain text.
        None => match std::str::from_utf8(bytes) {
            Ok(text) if !text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')) => {
                MetadataValue::Scalar(text.to_string())
            }
            _ => binary(),
        },
        Some(Text | List) => {
            let coding = match coding {
                // The envelope's text is ASCII by the format, whatever the rest is coded in.
                Coding::Undeclared8Bit | Coding::DeclaredLatin1 if dataset.record == 1 => Coding::UndeclaredUtf8,
                coding => coding,
            };
            let undecoded = match coding {
                Coding::DeclaredOther | Coding::DeclaredUnknown => "text in a character set other than UTF-8",
                _ => "text that is not UTF-8",
            };
            let undecoded = || MetadataValue::Unsupported(format!("{undecoded}, {} bytes", bytes.len()));
            coding.decode(bytes).map_or_else(undecoded, MetadataValue::Scalar)
        }
    }
}

/// Windows Latin 1 (code page 1252). Its five unassigned bytes are the control characters of the
/// same number.
fn windows_latin_1(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘',
        '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    let high = byte.checked_sub(0x80).and_then(|index| HIGH.get(usize::from(index)));
    high.copied().unwrap_or(char::from(byte))
}

// ---------------------------------------------------------------------------------------------
// Writing

/// Applies the IPTC effects of a footprint and its rule for the digest to the photo's lists of image
/// resources, and gives what becomes of each of them; of a photo without one, what becomes of the
/// list that it gets. Each block is edited where it is by the effects of the group that names it, or the
/// first is made in the first list; one that is emptied goes. The digest is renewed where it is, also in
/// another list, and each one of several, as the digest of the last block that is there then, which is
/// what other programs write (observed); a new one goes into the list of that block, behind the others.
/// No other list is changed. (Whether the new content is too long is checked
/// where its segments are made, [`native::Container::with`].)
pub fn edit(lists: &[&[u8]], footprint: &Footprint) -> Result<Vec<Edited>, Refusal> {
    let none: &[&[u8]] = &[&[]];
    let contents = if lists.is_empty() { none } else { lists };
    let mut lists = parse_all(contents)?;
    let places = places_of(&lists)?;
    // A photo without a block gets the first.
    let count = places.len().max(1);
    let unknown = footprint.effects.iter().filter(|e| e.container == Container::Iptc);
    if let Some(effect) = unknown
        .clone()
        .find(|e| !(1..=count).any(|n| e.tag.group == iptc_group(n)))
    {
        return Err(not_for_this_edit(&format!(
            "the tag {} is of an IPTC block that it does not have",
            effect.tag
        )));
    }
    // The blocks are taken out of their resources while they are edited.
    let sources: Vec<Cow<'_, [u8]>> = places
        .iter()
        .filter_map(|(list, at)| lists.get(*list)?.get(*at))
        .map(|resource| resource.data.clone())
        .collect();
    let mut blocks: Vec<Block<'_>> = sources
        .iter()
        .map(|bytes| Block::parse(bytes))
        .collect::<Result<_, _>>()?;
    if blocks.is_empty() {
        blocks.push(Block::empty());
    }
    // Several blocks that readers show (one without datasets they do not) are written only where each is
    // UTF-8: what an older code page would keep, or a block would declare, is decided for one block.
    let several = blocks.iter().filter(|block| !block.datasets.is_empty()).count() > 1;
    let mut edited: Vec<(bool, Option<Vec<u8>>)> = Vec::new();
    for (number, block) in (1..).zip(&mut blocks) {
        let utf8 = matches!(block.coding(), Coding::DeclaredUtf8 | Coding::UndeclaredUtf8);
        if places.len() > 1 && !utf8 && unknown.clone().next().is_some() {
            return Err(not_for_this_edit(
                "it has more than one IPTC block, and the text of one of them is not UTF-8",
            ));
        }
        let changed = apply(block, footprint, &iptc_group(number))?;
        let emptied = changed
            && match several {
                true => block.holds_nothing_but_its_version(),
                false => block.holds_nothing(),
            };
        edited.push((changed, if emptied { None } else { Some(block.encode()?) }));
    }
    let changed = edited.iter().any(|(changed, _)| *changed);
    // Each where it is, from the last, so that the places in front of it stay what they are.
    for (number, (is_changed, data)) in edited.into_iter().enumerate().rev() {
        let Some(resources) = places.get(number).and_then(|(list, _)| lists.get_mut(*list)) else {
            // The new block.
            if let (Some(data), Some(resources)) = (data.filter(|_| is_changed), lists.first_mut()) {
                put_behind(resources, Resource::new(IPTC_BLOCK, data));
            }
            continue;
        };
        let at = places.get(number).map_or(0, |(_, at)| *at);
        match (is_changed, data) {
            (false, _) => {}
            (true, Some(data)) => {
                if let Some(resource) = resources.get_mut(at) {
                    resource.set(data);
                }
            }
            (true, None) => {
                resources.remove(at);
            }
        }
    }
    if footprint.renew_digest && (!places.is_empty() || changed) {
        let is_block = |resource: &Resource<'_>| resource.id == IPTC_BLOCK;
        let last = lists.iter().flatten().rfind(|resource| is_block(resource));
        let digest = last.map(|block| Md5::digest(&block.data).to_vec());
        let home = lists.iter().rposition(|resources| resources.iter().any(is_block));
        put(&mut lists, home.unwrap_or(0), IPTC_DIGEST, digest.as_deref());
    }

    let edited = lists.iter().zip(contents).map(|(resources, content)| {
        let new = encode(resources)?;
        Ok(if new == *content {
            Edited::Unchanged
        } else if new.is_empty() {
            Edited::Removed
        } else {
            Edited::Content(new)
        })
    });
    edited.collect()
}

/// Replaces or removes every resource with this ID; where there is none, a new one goes into the list
/// `home`, behind the others. But a last one without its padding stays the last, so that its bytes
/// stay as they are.
fn put(lists: &mut [Vec<Resource<'_>>], home: usize, id: u16, data: Option<&[u8]>) {
    let Some(data) = data else {
        for resources in lists {
            resources.retain(|resource| resource.id != id);
        }
        return;
    };
    let mut is_there = false;
    for resource in lists.iter_mut().flatten().filter(|resource| resource.id == id) {
        resource.set(data.to_vec());
        is_there = true;
    }
    if let (false, Some(resources)) = (is_there, lists.get_mut(home)) {
        put_behind(resources, Resource::new(id, data.to_vec()));
    }
}

/// Puts a new resource behind the others of a list; but a last one without its padding stays the last.
fn put_behind<'a>(resources: &mut Vec<Resource<'a>>, new: Resource<'a>) {
    let cut_short = resources.last().is_some_and(Resource::is_cut_short);
    resources.insert(resources.len() - usize::from(cut_short), new);
}

/// Applies the IPTC effects of the footprint that are of this block's group to the block, with what
/// goes with them. Returns whether the block changed.
fn apply<'a>(block: &mut Block<'a>, footprint: &'a Footprint, group: &str) -> Result<bool, Refusal> {
    let mut effects = footprint
        .effects
        .iter()
        .filter(|e| e.container == Container::Iptc && e.tag.group == group)
        .peekable();
    if effects.peek().is_none() {
        return Ok(false);
    }
    let coding = block.coding();
    if coding == Coding::DeclaredUnknown {
        return Err(not_for_this_edit(
            "its IPTC block declares a character set in which a plain letter may be another character",
        ));
    }
    // Where the plan says so, nothing of unknown characters stays in a block of an older code page.
    let becomes_utf8 = coding == Coding::Undeclared8Bit && footprint.declare_utf8;
    let written = if becomes_utf8 { Coding::UndeclaredUtf8 } else { coding };
    let mut changed = false;
    let mut edited: Vec<(u8, u8)> = Vec::new();
    for effect in effects {
        let dataset = NAMES.iter().find(|(_, _, name, _)| *name == effect.tag.name);
        let (Some(tag), Some((record, number, _, _))) = (physical(&effect.tag), dataset) else {
            return Err(Refusal::new(
                RefusalCode::UnverifiedMapping,
                format!("The tag {} has no verified write footprint.", effect.tag),
            ));
        };
        let dataset = (*record, *number);
        if tag.kind == TagKind::Text && block.datasets.iter().filter(|d| d.is(dataset)).count() > 1 {
            return Err(not_for_this_edit(&format!(
                "it holds the tag {} more than once",
                effect.tag
            )));
        }
        // In a block that is not UTF-8, a value that the tag holds keeps its bytes.
        let held = |item: &String| {
            let mut stored = block.datasets.iter().filter(|d| d.is(dataset));
            let is_it = |d: &&Dataset<'_>| coding.decode(&d.value).as_ref() == Some(item);
            stored.find(is_it).map(|d| d.value.clone())
        };
        let stored_as = |item: &'a String| written.encode(item).or_else(|| held(item));
        let values: Option<Vec<Cow<'a, [u8]>>> = effect.value.iter().flatten().map(stored_as).collect();
        let Some(values) = values else {
            return Err(not_for_this_edit(&format!(
                "a new value for {} has a character whose code in the IPTC block is not known",
                effect.tag
            )));
        };
        let too_long = |value: &[u8]| value.len() > tag.max_bytes.unwrap_or(0).min(DATASET_LIMIT);
        let several = tag.kind == TagKind::Text && values.len() > 1;
        if several || values.iter().any(|v| v.is_empty() || v.contains(&0) || too_long(v)) {
            return Err(Refusal::new(
                RefusalCode::InvalidValue,
                format!("The value for {} cannot be stored as it is.", effect.tag),
            ));
        }
        changed |= block.set(dataset, values);
        edited.push(dataset);
    }
    if changed && coding == Coding::Undeclared8Bit {
        let stays = |d: &&Dataset<'_>| !edited.contains(&(d.record, d.number)) && !d.value.is_ascii();
        // (The envelope's text is ASCII by the format.)
        let is_read_so = |d: &Dataset<'_>| {
            let kind = known(d.record, d.number).map(|(_, kind)| kind);
            d.is_text() || (d.record != 1 && matches!(kind, Some(Text | List)))
        };
        if becomes_utf8 && block.datasets.iter().filter(stays).any(is_read_so) {
            return Err(not_for_this_edit(
                "its IPTC block would declare that text in an older 8-bit code page is UTF-8",
            ));
        }
        // What stays must not read as other characters than before.
        if !becomes_utf8 && block.coding() != coding && !block.holds_nothing() {
            return Err(not_for_this_edit(
                "the text that would stay in its IPTC block would be read in another character set",
            ));
        }
    }
    if changed && written == Coding::UndeclaredUtf8 && !block.holds_nothing() {
        if !footprint.declare_utf8 {
            return Err(not_for_this_edit(
                "its IPTC block would have to declare UTF-8, and the plan of this edit does not say so",
            ));
        }
        block.set(DECLARATION, vec![Cow::Borrowed(UTF8)]);
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Effect, FOOTPRINT_VERSION, PHYSICAL_TAGS};
    use crate::synth::{self, JpegSpec};

    type Raw = (u8, u8, Vec<u8>);
    /// Tags of the `IPTC` group with their planned values.
    type Planned<'a> = &'a [(&'a str, &'a [&'a str])];

    const VERSION: (u8, u8, &[u8]) = (2, 0, &[0, 4]);
    const ENVELOPE: (u8, u8, &[u8]) = (1, 0, &[0, 4]);
    const DECLARED: (u8, u8, &[u8]) = (1, 90, b"\x1b%G");

    fn iim(datasets: &[(u8, u8, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (record, number, value) in datasets {
            out.extend_from_slice(&[0x1c, *record, *number]);
            out.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
            out.extend_from_slice(value);
        }
        out
    }

    fn resource(id: u16, data: &[u8]) -> Vec<u8> {
        synth::photoshop_resource(id, data).unwrap()
    }

    fn block(datasets: &[(u8, u8, &[u8])]) -> Vec<u8> {
        resource(0x0404, &iim(datasets))
    }

    fn md5(bytes: &[u8]) -> Vec<u8> {
        Md5::digest(bytes).to_vec()
    }

    /// Where the length of the data of the first resource is, and that length.
    fn size_of(content: &[u8]) -> (usize, usize) {
        let at = 6 + (usize::from(content[6]) + 2) / 2 * 2;
        let size = u32::from_be_bytes(content[at..at + 4].try_into().unwrap());
        (at, size as usize)
    }

    /// A second, independent reading of a segment's content: the bytes of every resource, as they
    /// are.
    fn walk(mut content: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        while !content.is_empty() {
            assert_eq!(&content[..4], b"8BIM");
            let (at, size) = size_of(content);
            let end = (at + 4 + size + size % 2).min(content.len());
            let id = u16::from_be_bytes([content[4], content[5]]);
            out.push((id, content[..end].to_vec()));
            content = &content[end..];
        }
        out
    }

    fn data_of(content: &[u8], id: u16) -> Option<Vec<u8>> {
        let found = walk(content).into_iter().find(|(i, _)| *i == id)?.1;
        let (at, size) = size_of(&found);
        Some(found[at + 4..at + 4 + size].to_vec())
    }

    /// The datasets of a content, and the zeros behind them.
    fn stored(content: &[u8]) -> (Vec<Raw>, Vec<u8>) {
        let mut rest: &[u8] = &data_of(content, 0x0404).unwrap_or_default();
        let mut out = Vec::new();
        while rest.first() == Some(&0x1c) {
            let length = usize::from(u16::from_be_bytes([rest[3], rest[4]]));
            out.push((rest[1], rest[2], rest[5..5 + length].to_vec()));
            rest = &rest[5 + length..];
        }
        (out, rest.to_vec())
    }

    fn raw(list: &[(u8, u8, &[u8])]) -> Vec<Raw> {
        list.iter().map(|(r, n, v)| (*r, *n, v.to_vec())).collect()
    }

    fn footprint(effects: Planned<'_>, renew_digest: bool) -> Footprint {
        let effects = effects.iter().map(|(name, values)| {
            let tag = physical(&TagId::new("IPTC", name)).unwrap();
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            Effect {
                tag: tag.id(),
                container: tag.container,
                kind: tag.kind,
                value: Some(values).filter(|v| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            }
        });
        Footprint {
            version: FOOTPRINT_VERSION,
            effects: effects.collect(),
            notes: Vec::new(),
            renew_digest,
            declare_utf8: true,
            empties_application_record: false,
            outdates_digest: false,
            containers: vec![Container::Iptc],
            side_effects: Vec::new(),
            risks: Vec::new(),
        }
    }

    /// What is read of a photo with one list.
    fn read(content: &[u8]) -> Result<Vec<TagOccurrence>, Refusal> {
        super::read(&[content])
    }

    /// The edit of a photo with one list, or with none.
    fn edit(content: Option<&[u8]>, footprint: &Footprint) -> Result<Edited, Refusal> {
        let lists: Vec<&[u8]> = content.into_iter().collect();
        let mut edited = super::edit(&lists, footprint)?;
        assert_eq!(edited.len(), 1);
        Ok(edited.remove(0))
    }

    /// The footprint for this content: with what a reader shows of the tags.
    fn footprint_for(content: &[u8], effects: Planned<'_>, renew_digest: bool, declare_utf8: bool) -> Footprint {
        let mut footprint = footprint(effects, renew_digest);
        footprint.declare_utf8 = declare_utf8;
        let read = read(content).unwrap();
        for effect in &mut footprint.effects {
            let mut shown = read.iter().filter(|o| o.tag == effect.tag);
            effect.before = match shown.next().map(|o| &o.value) {
                Some(MetadataValue::Scalar(text)) => Some(vec![text.clone()]),
                Some(MetadataValue::OrderedList(items)) => Some(items.clone()),
                _ => None,
            };
        }
        footprint
    }

    /// The edit of a content; an empty one stands for a photo without the segment.
    fn edited(content: &[u8], effects: Planned<'_>, renew: bool) -> Edited {
        edited_as(content, &footprint(effects, renew)).unwrap()
    }

    fn edited_as(content: &[u8], footprint: &Footprint) -> Result<Edited, Refusal> {
        let content = Some(content).filter(|c| !c.is_empty());
        let edited = edit(content, footprint)?;
        passes_the_comparison(content, &edited, footprint);
        Ok(edited)
    }

    /// Every edit of these tests is also held against the comparison that the transaction makes,
    /// which shares no code with the writer (SPEC.md §9.3).
    fn passes_the_comparison(source: Option<&[u8]>, edited: &Edited, footprint: &Footprint) {
        let after = match edited {
            Edited::Unchanged => source,
            Edited::Content(new) => Some(new.as_slice()),
            Edited::Removed => None,
        };
        let effects: Vec<&Effect> = footprint.effects.iter().collect();
        let (before, now) = ([source.unwrap_or(&[])], [after.unwrap_or(&[])]);
        let found = crate::jpeg::compare_photoshop(&before, &now, &effects, footprint);
        assert_eq!(
            found,
            Vec::<String>::new(),
            "{source:?}\n{after:?}\n{:?}",
            footprint.effects
        );
    }

    fn after(content: &[u8], effects: Planned<'_>, renew: bool) -> Vec<u8> {
        match edited(content, effects, renew) {
            Edited::Unchanged => content.to_vec(),
            Edited::Content(new) => {
                assert_ne!(new, content, "a change that is none");
                new
            }
            Edited::Removed => Vec::new(),
        }
    }

    fn values(content: &[u8], name: &str) -> Vec<MetadataValue> {
        let all = read(content).unwrap().into_iter();
        all.filter(|o| o.tag.name == name).map(|o| o.value).collect()
    }

    fn scalar(text: &str) -> MetadataValue {
        MetadataValue::Scalar(text.to_string())
    }

    fn list(items: &[&str]) -> MetadataValue {
        MetadataValue::OrderedList(items.iter().map(|i| i.to_string()).collect())
    }

    fn unsupported(what: &str) -> MetadataValue {
        MetadataValue::Unsupported(what.to_string())
    }

    /// A small generator of test data; the same numbers in every run.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, bound: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(self.0 >> 33).unwrap() % bound
        }

        fn byte(&mut self) -> u8 {
            u8::try_from(self.below(256)).unwrap()
        }

        fn bytes(&mut self, most: usize) -> Vec<u8> {
            (0..self.below(most + 1)).map(|_| self.byte()).collect()
        }

        fn text(&mut self) -> &'static str {
            let words = [
                "fjell",
                "blåbær",
                "☃",
                "a;b|c",
                "\u{1c}\u{2}\u{19}x",
                "8BIM",
                "Oslo",
                "line\rtwo",
            ];
            words[self.below(words.len())]
        }

        /// A block that the writer edits: text of record 2 in UTF-8, anything else anywhere.
        fn datasets(&mut self, declared: bool, sorted: bool) -> Vec<Raw> {
            let mut out = Vec::new();
            if declared {
                out.extend(raw(&[ENVELOPE, DECLARED]));
            }
            out.push((2, 0, vec![0, 2]));
            let texts = [5u8, 90, 101, 105, 116, 120];
            let lists = [25u8, 25, 25, 80];
            let others = [40u8, 55, 200, 202, 231, 254];
            let mut used = Vec::new();
            for _ in 0..self.below(12) {
                match self.below(4) {
                    0 => out.push((2, others[self.below(others.len())], self.text().into())),
                    1 => {
                        let record = [1u8, 3, 4, 7, 9, 240][self.below(6)];
                        let number = 1 + u8::try_from(self.below(89)).unwrap();
                        out.push((record, number, self.bytes(6)));
                    }
                    2 => out.push((2, lists[self.below(lists.len())], self.text().into())),
                    _ => {
                        let number = texts[self.below(texts.len())];
                        if !used.contains(&number) {
                            used.push(number);
                            out.push((2, number, self.text().into()));
                        }
                    }
                }
            }
            if sorted {
                out.sort_by_key(|(record, number, _)| (*record, *number));
            }
            out
        }

        /// The content of a segment around the block: other resources, names, padding, a digest.
        fn content(&mut self, datasets: &[Raw]) -> Vec<u8> {
            let refs: Vec<(u8, u8, &[u8])> = datasets.iter().map(|(r, n, v)| (*r, *n, v.as_slice())).collect();
            let mut data = iim(&refs);
            data.extend(vec![0; [0, 0, 1, 4][self.below(4)]]);
            let mut resources = Vec::new();
            for _ in 0..self.below(4) {
                let id = [0x03ed, 0x040a, 0x0421, 0x0bb7][self.below(4)];
                let mut other = resource(id, &self.bytes(9));
                if self.below(3) == 0 {
                    // A name, with its own padding.
                    other.splice(6..8, *b"\x03abc");
                }
                resources.push(other);
            }
            let at = self.below(resources.len() + 1);
            resources.insert(at, resource(0x0404, &data));
            match self.below(5) {
                0 => resources.push(resource(0x0425, &md5(&data))),
                1 => resources.insert(0, resource(0x0425, &[0x11; 16])),
                // Two or three of them.
                2 => {
                    for _ in 0..2 + self.below(2) {
                        let digest = match self.below(3) {
                            0 => md5(&data),
                            1 => vec![0x11; 16],
                            _ => self.bytes(5),
                        };
                        let at = self.below(resources.len() + 1);
                        resources.insert(at, resource(0x0425, &digest));
                    }
                }
                _ => {}
            }
            let mut content = resources.concat();
            let (_, last) = size_of(resources.last().unwrap());
            if last % 2 == 1 && self.below(2) == 0 {
                content.pop();
            }
            content
        }
    }

    const ROUNDS: u64 = 3000;

    // -----------------------------------------------------------------------------------------
    // Reading

    #[test]
    fn every_dataset_and_every_resource_is_read_in_order_with_its_shape() {
        let data = iim(&[
            ENVELOPE,
            DECLARED,
            VERSION,
            (2, 25, b"one"),
            (2, 90, b"Oslo"),
            (2, 25, "blå".as_bytes()),
            (2, 90, b"Bergen"),
            (2, 231, b"\x01"),
            (2, 254, b"plain"),
            (2, 254, b"\x01\x02"),
            (2, 202, b"abc"),
            (3, 20, &[1, 2]),
            (4, 5, b"own"),
            (2, 105, b""),
        ]);
        let content = [
            resource(0x040a, &[1]),
            resource(0x0404, &data),
            resource(0x0425, &[0x11; 16]),
        ]
        .concat();
        let found: Vec<(String, u32, MetadataValue)> = read(&content)
            .unwrap()
            .into_iter()
            .map(|o| (format!("{}:{}", o.family0, o.tag), o.copy, o.value))
            .collect();
        let expected = [
            (
                "Photoshop:Photoshop:Resource_0x040a",
                0,
                unsupported("image resource, not decoded, 1 bytes"),
            ),
            ("IPTC:IPTC:EnvelopeRecordVersion", 0, scalar("4")),
            ("IPTC:IPTC:CodedCharacterSet", 0, scalar("\u{1b}%G")),
            ("IPTC:IPTC:ApplicationRecordVersion", 0, scalar("4")),
            ("IPTC:IPTC:Keywords", 0, list(&["one", "blå"])),
            ("IPTC:IPTC:City", 0, scalar("Oslo")),
            ("IPTC:IPTC:City", 1, scalar("Bergen")),
            ("IPTC:IPTC:DocumentHistory", 0, scalar("\u{1}")),
            ("IPTC:IPTC:IPTC_ApplicationRecord_254", 0, scalar("plain")),
            (
                "IPTC:IPTC:IPTC_ApplicationRecord_254",
                1,
                unsupported("binary data, 2 bytes"),
            ),
            ("IPTC:IPTC:ObjectPreviewData", 0, unsupported("binary data, 3 bytes")),
            ("IPTC:IPTC:IPTCImageWidth", 0, scalar("258")),
            ("IPTC:IPTC:IPTC_Record4_5", 0, scalar("own")),
            ("IPTC:IPTC:Headline", 0, scalar("")),
            ("File:File:CurrentIPTCDigest", 0, scalar(&hex(&md5(&data)))),
            ("Photoshop:Photoshop:IPTCDigest", 0, scalar(&"11".repeat(16))),
        ];
        assert_eq!(
            found,
            expected.map(|(name, copy, value)| (name.to_string(), copy, value))
        );
        // A list is a list also with one item.
        assert_eq!(values(&block(&[(2, 25, b"one")]), "Keywords"), [list(&["one"])]);
        assert_eq!(read(&[]).unwrap(), []);
    }

    #[test]
    fn text_is_decoded_by_the_coding_of_its_block_and_never_guessed() {
        let keywords = |datasets: &[(u8, u8, &[u8])]| values(&block(datasets), "Keywords");
        assert_eq!(keywords(&[(2, 25, "blå".as_bytes())]), [list(&["blå"])]);
        // Undeclared 8-bit text: Windows Latin 1, all of the block's text.
        assert_eq!(
            keywords(&[(2, 25, b"bl\xe5 \x80\x81\x9f"), (2, 25, "å".as_bytes())]),
            [list(&["blå €\u{81}Ÿ", "Ã¥"])]
        );
        // Binary data and numbers say nothing about the text.
        let preview = [(2, 25, "blå".as_bytes()), (2, 202, &b"\xff\xd8"[..]), (2, 200, &[0xff])];
        assert_eq!(keywords(&preview), [list(&["blå"])]);
        // The envelope's text is not in that code page.
        assert_eq!(
            values(&block(&[(1, 30, b"\xe5"), (2, 25, b"\xe5")]), "ServiceIdentifier"),
            [unsupported("text that is not UTF-8, 1 bytes")]
        );
        // A declaration decides, wherever it stands.
        assert_eq!(
            keywords(&[(2, 25, b"bl\xe5"), DECLARED]),
            [unsupported("text that is not UTF-8, 3 bytes")]
        );
        assert_eq!(
            keywords(&[DECLARED, (2, 25, b"ok"), (2, 25, b"\xff"), (2, 25, b"ok")]),
            [unsupported("text that is not UTF-8, 1 bytes")]
        );
        for other in [&b"\x1b-B"[..], b"\x1b(B", b"\x1b(J", b"\x1b%/I", b"", b"\xff"] {
            assert_eq!(
                keywords(&[(1, 90, other), (2, 25, b"bl\xe5")]),
                [unsupported("text in a character set other than UTF-8, 3 bytes")]
            );
            assert_eq!(keywords(&[(1, 90, other), (2, 25, b"ascii")]), [list(&["ascii"])]);
        }
        assert_eq!(
            keywords(&[DECLARED, (1, 90, b"\x1b-A"), (2, 25, b"\xc3\xa5")]),
            [unsupported("text in a character set other than UTF-8, 2 bytes")]
        );
        // ISO 8859-1; where it has control characters, programs that declare it mean Windows Latin 1.
        for latin_1 in [b"\x1b-A", b"\x1b.A"] {
            let declared = [(1, 90, &latin_1[..]), (1, 30, b"\xe5"), (2, 25, b"bl\xe5\xff\x80\x81")];
            assert_eq!(keywords(&declared), [list(&["blåÿ€\u{81}"])]);
            assert_eq!(
                values(&block(&declared), "ServiceIdentifier"),
                [unsupported("text that is not UTF-8, 1 bytes")]
            );
        }
        // Exact: nothing is trimmed or converted.
        let exact = block(&[(2, 90, b" Oslo \0"), (2, 55, b"20240102"), (2, 120, b"a\rb\n")]);
        assert_eq!(values(&exact, "City"), [scalar(" Oslo \0")]);
        assert_eq!(values(&exact, "DateCreated"), [scalar("20240102")]);
        assert_eq!(values(&exact, "Caption-Abstract"), [scalar("a\rb\n")]);
        // Numbers of one to eight bytes.
        let number = |bytes: &[u8]| values(&block(&[(3, 20, bytes)]), "IPTCImageWidth");
        assert_eq!(number(&[0xff; 8]), [scalar("18446744073709551615")]);
        assert_eq!(number(&[]), [unsupported("a number of 0 bytes")]);
        assert_eq!(number(&[1; 9]), [unsupported("a number of 9 bytes")]);
    }

    #[test]
    fn the_table_of_names_holds_every_writable_tag_once() {
        for (index, (record, number, name, _)) in NAMES.iter().enumerate() {
            let mut rest = NAMES[index + 1..].iter();
            assert!(!rest.any(|(r, n, other, _)| (r, n) == (record, number) || other == name));
        }
        for tag in PHYSICAL_TAGS.iter().filter(|t| t.container == Container::Iptc) {
            let (record, number, _, _) = NAMES.iter().find(|(_, _, name, _)| *name == tag.name).unwrap();
            let kind = if tag.kind == TagKind::List { List } else { Text };
            assert_eq!(*record, 2, "{}", tag.name);
            assert_eq!(known(2, *number), Some((tag.name, kind)));
        }
    }

    #[test]
    fn what_is_not_read_to_its_last_byte_is_refused_with_its_reason() {
        let good = block(&[VERSION, (2, 25, b"river")]);
        let with_tail = |tail: &[u8]| resource(0x0404, &[iim(&[VERSION]).as_slice(), tail].concat());
        let mut other_kind = good.clone();
        other_kind[..4].copy_from_slice(b"AgHg");
        let mut too_large = good.clone();
        too_large[10] = 0xff;
        let resources = "not a complete list of image resources";
        let incomplete = "not a complete list of datasets";
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (b"no resource".to_vec(), resources),
            (other_kind, resources),
            (too_large, resources),
            (good[..good.len() - 3].to_vec(), resources),
            (good[..7].to_vec(), resources),
            (b"8BIM".to_vec(), resources),
            ([good.as_slice(), &[0, 0]].concat(), resources),
            (with_tail(b"\x1c\x02\x19\x00\x05rive"), incomplete),
            (with_tail(b"\x1c\x02\x19\x00"), incomplete),
            (with_tail(b"xyz"), incomplete),
            (with_tail(b"\0\0\x01"), incomplete),
            (with_tail(b"\x1c\x02\x19\x80\x04\0\0\0\x01a"), "an extended dataset"),
            (vec![good.clone(); BLOCKS + 1].concat(), "more than 16 IPTC blocks"),
            (
                resource(0x040a, &vec![0; native::PHOTOSHOP_JOINED]),
                "more than 2097152 bytes",
            ),
        ];
        for (content, words) in cases {
            let footprint = footprint(&[("City", &["Oslo"])], false);
            for refusal in [read(&content).err(), edit(Some(&content), &footprint).err()] {
                let refusal = refusal.expect(words);
                assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
                assert!(refusal.message.contains(words), "{words}: {}", refusal.message);
            }
        }
        // Zeros at the end of a block, an empty one, and a last resource without its padding.
        let mut unpadded = block(&[VERSION, (2, 90, b"four")]);
        assert_eq!(unpadded.len() % 2, 0);
        unpadded.extend(resource(0x040a, &[1]));
        assert_eq!(unpadded.pop(), Some(0));
        for content in [
            with_tail(&[0; 3]),
            resource(0x0404, &[]),
            resource(0x0404, &[0; 4]),
            unpadded,
        ] {
            assert!(read(&content).is_ok());
        }
    }

    // -----------------------------------------------------------------------------------------
    // Writing

    #[test]
    fn an_edit_replaces_adds_and_removes_the_datasets_of_its_tags_where_they_are() {
        let around = |middle: &[(u8, u8, &'static [u8])]| {
            let head = [ENVELOPE, DECLARED, VERSION];
            let tail = [(2, 231, &b"\x01\x02"[..]), (3, 10, &[1])];
            [&head[..], middle, &tail[..]].concat()
        };
        let source = block(&around(&[(2, 25, b"one"), (2, 90, b"Oslo"), (2, 25, b"two")]));
        type Middle = &'static [(u8, u8, &'static [u8])];
        let cases: [(&str, &[&str], Middle); 8] = [
            (
                "Keywords",
                &["one", "2"],
                &[(2, 25, b"one"), (2, 90, b"Oslo"), (2, 25, b"2")],
            ),
            (
                "Keywords",
                &["one", "two", "three", "four"],
                &[
                    (2, 25, b"one"),
                    (2, 90, b"Oslo"),
                    (2, 25, b"two"),
                    (2, 25, b"three"),
                    (2, 25, b"four"),
                ],
            ),
            ("Keywords", &["two"], &[(2, 25, b"two"), (2, 90, b"Oslo")]),
            ("Keywords", &[], &[(2, 90, b"Oslo")]),
            (
                "City",
                &["Bergen"],
                &[(2, 25, b"one"), (2, 90, b"Bergen"), (2, 25, b"two")],
            ),
            ("City", &[], &[(2, 25, b"one"), (2, 25, b"two")]),
            (
                "ObjectName",
                &["Title"],
                &[(2, 5, b"Title"), (2, 25, b"one"), (2, 90, b"Oslo"), (2, 25, b"two")],
            ),
            (
                "Caption-Abstract",
                &["A\rB"],
                // Behind the last dataset of the record with a smaller number.
                &[(2, 25, b"one"), (2, 90, b"Oslo"), (2, 25, b"two"), (2, 120, b"A\rB")],
            ),
        ];
        for (name, new, middle) in cases {
            let found = stored(&after(&source, &[(name, new)], false)).0;
            assert_eq!(found, raw(&around(middle)), "{name} {new:?}");
        }
        // Nothing to do: not a byte changes, and nothing is declared or completed.
        let undeclared = block(&[(2, 25, b"one")]);
        assert_eq!(
            edited(&source, &[("Keywords", &["one", "two"]), ("Headline", &[])], false),
            Edited::Unchanged
        );
        assert_eq!(edited(&undeclared, &[("Keywords", &["one"])], false), Edited::Unchanged);
        assert_eq!(edited(&undeclared, &[], false), Edited::Unchanged);
        assert_eq!(edited(&[], &[("City", &[])], true), Edited::Unchanged);
    }

    #[test]
    fn a_block_declares_utf8_and_a_new_record_gets_its_version_and_no_other_does() {
        // A new block, alone and behind the other resources.
        let new = raw(&[ENVELOPE, DECLARED, VERSION, (2, 25, b"a"), (2, 25, "ø".as_bytes())]);
        let set: Planned<'_> = &[("Keywords", &["a", "ø"])];
        let others = [resource(0x03ed, b"abcd"), resource(0x040a, &[1])].concat();
        // An empty block is a block.
        for content in [vec![], others, resource(0x0404, &[])] {
            let there = after(&content, set, false);
            assert_eq!(stored(&there).0, new);
            assert!(there.starts_with(&content) || data_of(&content, 0x0404).is_some());
        }
        // An undeclared block, ASCII and UTF-8; its record is not completed.
        for text in ["a", "blå"] {
            let content = after(&block(&[(2, 90, text.as_bytes())]), &[("Keywords", &["b"])], false);
            let expected = [ENVELOPE, DECLARED, (2, 25, b"b"), (2, 90, text.as_bytes())];
            assert_eq!(stored(&content).0, raw(&expected));
        }
        // An envelope record that exists takes the declaration at its place, and no version.
        let source = block(&[(1, 30, b"x"), (1, 100, b"y"), VERSION, (2, 90, b"Oslo"), (3, 10, &[1])]);
        let expected = [
            (1, 30, &b"x"[..]),
            DECLARED,
            (1, 100, b"y"),
            VERSION,
            (2, 90, b"Bergen"),
            (3, 10, &[1]),
        ];
        assert_eq!(
            stored(&after(&source, &[("City", &["Bergen"])], false)).0,
            raw(&expected)
        );
        // A block that declares UTF-8 is left as it is, also without the version of its envelope.
        let set: Planned<'_> = &[("Keywords", &["b"])];
        let source = block(&[DECLARED, VERSION, (2, 25, b"a")]);
        let expected = [DECLARED, VERSION, (2, 25, &b"b"[..])];
        assert_eq!(stored(&after(&source, set, false)).0, raw(&expected));
        // Record 2 is new where only other records are.
        let source = block(&[DECLARED, (3, 10, &[1])]);
        let expected = [DECLARED, VERSION, (2, 25, &b"b"[..]), (3, 10, &[1])];
        assert_eq!(stored(&after(&source, set, false)).0, raw(&expected));
        // A plan that does not expect the declaration does not get one.
        let mut unexpected = footprint(set, false);
        unexpected.declare_utf8 = false;
        let refusal = edit(None, &unexpected).unwrap_err();
        assert!(refusal.message.contains("the plan of this edit does not say so"));
    }

    #[test]
    fn the_block_goes_with_its_last_tag_and_stays_with_anything_else() {
        let digest = resource(0x0425, &[0x11; 16]);
        let other = resource(0x040a, &[1]);
        let clear: Planned<'_> = &[("Keywords", &[])];
        for datasets in [
            vec![(2, 25, &b"a"[..])],
            vec![VERSION, (2, 25, b"a"), (2, 25, b"b")],
            vec![ENVELOPE, DECLARED, VERSION, (2, 25, b"a")],
        ] {
            let source = block(&datasets);
            assert_eq!(edited(&source, clear, false), Edited::Removed);
            assert_eq!(after(&[other.clone(), source.clone()].concat(), clear, true), other);
            // The digest goes only where the footprint renews it; otherwise it is not touched.
            let with_digest = [source, digest.clone()].concat();
            assert_eq!(edited(&with_digest, clear, true), Edited::Removed);
            assert_eq!(after(&with_digest, clear, false), digest);
        }
        // Anything else keeps the block, with what is in it.
        for kept in [(1, 70, &b"20240102"[..]), (2, 231, b"x"), (3, 0, &[0, 4]), (4, 1, b"x")] {
            let left = [ENVELOPE, DECLARED, VERSION, kept];
            let source = block(&[&left[..], &[(2, 25, b"a")]].concat());
            assert_eq!(stored(&after(&source, clear, false)).0, raw(&left));
        }
        // A block that held nothing before is not touched; its digest follows the rule.
        let data = iim(&[VERSION]);
        let nothing = resource(0x0404, &data);
        assert_eq!(edited(&nothing, clear, false), Edited::Unchanged);
        assert_eq!(
            after(&nothing, clear, true),
            [nothing.clone(), resource(0x0425, &md5(&data))].concat()
        );
    }

    /// Several digests in one list: each is renewed where it is, whichever of them fits the block and
    /// wherever the block is, they go with their block, and nothing else changes.
    #[test]
    fn each_of_several_digests_is_renewed_where_it_is() {
        let data = iim(&[DECLARED, VERSION, (2, 25, b"a")]);
        let new = iim(&[DECLARED, VERSION, (2, 25, b"b")]);
        let other = resource(0x0bb7, b"odd");
        // Each list, with these digests one after the other.
        let build = |shape: &str, data: &[u8], digests: &[&[u8]]| -> Vec<u8> {
            let mut digests = digests.iter();
            let parts = shape.chars().map(|part| match part {
                'B' => resource(0x0404, data),
                'D' => resource(0x0425, digests.next().unwrap()),
                _ => other.clone(),
            });
            parts.collect::<Vec<_>>().concat()
        };
        let (right, stale, short): (&[u8], &[u8], &[u8]) = (&md5(&data), &[0x11; 16], &[0x22; 5]);
        let (is, long): (&[u8], &[u8]) = (&md5(&new), &[0x33; 40]);
        let set: Planned<'_> = &[("Keywords", &["b"])];
        for (shape, left) in [
            ("BDD", ""),
            ("DDB", ""),
            ("DBD", ""),
            ("BxDyD", "xy"),
            ("xDyBD", "xy"),
            ("DxByDxD", "xyx"),
        ] {
            let count = shape.matches('D').count();
            for first in [right, stale, short, &[]] {
                for last in [right, stale, long, &[]] {
                    let digests: Vec<&[u8]> = [vec![first; count - 1], vec![last]].concat();
                    let source = build(shape, &data, &digests);
                    let what = format!("{shape} {first:?} {last:?}");
                    assert_eq!(
                        after(&source, set, true),
                        build(shape, &new, &vec![is; count]),
                        "{what}"
                    );
                    assert_eq!(after(&source, set, false), build(shape, &new, &digests), "{what}");
                    // The last tag, with and without the digests.
                    let gone = build(left, &[], &[]);
                    assert_eq!(after(&source, &[("Keywords", &[])], true), gone, "{what}");
                    let kept = build(&shape.replace('B', ""), &[], &digests);
                    assert_eq!(after(&source, &[("Keywords", &[])], false), kept, "{what}");
                    // An edit that the block holds already leaves those that are right.
                    let same: Planned<'_> = &[("Keywords", &["a"])];
                    assert_eq!(
                        after(&source, same, true),
                        build(shape, &data, &vec![right; count]),
                        "{what}"
                    );
                }
            }
        }
        // A last one without its padding: as it is where it is right, and whole where it is renewed.
        let odd = |digests: &[&[u8]]| {
            let mut list = build("BDD", &data, digests);
            list.pop();
            list
        };
        let renewed = build("BDD", &new, &[is, is]);
        assert_eq!(after(&odd(&[right, short]), set, true), renewed);
        assert_eq!(after(&odd(&[right, short]), set, false).last(), Some(&0x22));
    }

    #[test]
    fn the_digest_is_renewed_where_it_is_created_last_and_kept_byte_for_byte() {
        let data = iim(&[DECLARED, VERSION, (2, 25, b"a")]);
        let new = iim(&[DECLARED, VERSION, (2, 25, b"b")]);
        let other = resource(0x040a, &[1]);
        let build = |data: &[u8], digest: &[u8]| {
            [
                resource(0x0425, digest),
                other.clone(),
                resource(0x0404, data),
                other.clone(),
            ]
            .concat()
        };
        let set: Planned<'_> = &[("Keywords", &["b"])];
        for digest in [md5(&data), vec![0x11; 16], vec![1; 5], vec![]] {
            let source = build(&data, &digest);
            assert_eq!(after(&source, set, true), build(&new, &md5(&new)));
            assert_eq!(after(&source, set, false), build(&new, &digest));
        }
        let without = |data: &[u8]| [other.clone(), resource(0x0404, data), other.clone()].concat();
        assert_eq!(after(&without(&data), set, false), without(&new));
        assert_eq!(
            after(&without(&data), set, true),
            [without(&new), resource(0x0425, &md5(&new))].concat()
        );
        // The zeros behind the datasets belong to the block.
        let zeros = |data: &[u8]| [data, &[0; 3]].concat();
        let source = build(&zeros(&data), &[0x11; 16]);
        assert_eq!(after(&source, set, true), build(&zeros(&new), &md5(&zeros(&new))));
        // A digest that is right stays.
        let right = build(&data, &md5(&data));
        assert_eq!(edited(&right, &[("Keywords", &["a"])], true), Edited::Unchanged);
        // A last resource without its padding stays the last, as it is.
        let mut last = other.clone();
        assert_eq!(last.pop(), Some(0));
        let cut = [resource(0x0404, &data), last.clone()].concat();
        assert_eq!(
            after(&cut, set, true),
            [resource(0x0404, &new), resource(0x0425, &md5(&new)), last].concat()
        );
    }

    #[test]
    fn an_edit_that_cannot_be_made_is_refused_with_its_reason() {
        let refusal = |datasets: &[(u8, u8, &[u8])], effects: Planned<'_>| {
            edit(Some(&block(datasets)), &footprint(effects, false)).unwrap_err()
        };
        let city: Planned<'_> = &[("City", &["Oslo"])];
        // The plan of these edits says that the block gets the declaration.
        let to_utf8 = "would declare that text in an older 8-bit code page is UTF-8";
        let unknown = "declares a character set in which a plain letter may be another character";
        for (datasets, words) in [
            (vec![VERSION, (2, 25, &b"bl\xe5"[..])], to_utf8),
            (vec![(2, 254, b"\xff")], to_utf8),
            (
                vec![(2, 25, b"bl\xe5"), (2, 90, b"a"), (2, 120, "é".as_bytes())],
                to_utf8,
            ),
            (vec![(1, 90, b"\x1b(J"), (2, 25, b"a")], unknown),
            (vec![(1, 90, b"\x1b$B"), (2, 25, b"a")], unknown),
            (vec![(1, 90, b""), (2, 25, b"a")], unknown),
            (vec![DECLARED, (1, 90, b"\x1b-A"), (2, 25, b"a")], unknown),
            (vec![(2, 90, b"a"), (2, 90, b"b")], "IPTC:City more than once"),
        ] {
            let refusal = refusal(&datasets, city);
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(refusal.message.contains(words), "{words}: {}", refusal.message);
        }
        let long = "x".repeat(33);
        for value in ["", "a\0b", long.as_str()] {
            for effects in [("City", &[value][..]), ("By-line", &["ok", value])] {
                assert_eq!(refusal(&[VERSION], &[effects]).code, RefusalCode::InvalidValue);
            }
        }
        assert_eq!(
            refusal(&[VERSION], &[("City", &["a", "b"])]).code,
            RefusalCode::InvalidValue
        );
        let mut unknown = footprint(city, false);
        unknown.effects[0].tag = TagId::new("IPTC", "Credit");
        assert_eq!(edit(None, &unknown).unwrap_err().code, RefusalCode::UnverifiedMapping);

        // Text that is not UTF-8 in a block that declares it can be replaced; the rest stays.
        let source = block(&[DECLARED, (2, 25, b"\xff"), (2, 90, b"\xfe")]);
        let expected = [DECLARED, (2, 25, &b"\xff"[..]), (2, 90, b"Oslo")];
        assert_eq!(stored(&after(&source, city, false)).0, raw(&expected));

        // More than is read: refused where the segments are made.
        let list = resource(0x0bb7, &vec![7; native::PHOTOSHOP_JOINED - 1000]);
        let part = |part| synth::segment(0xed, &[&b"Photoshop 3.0\0"[..], part].concat()).unwrap();
        let photo = synth::jpeg(&JpegSpec {
            segments: list.chunks(65_000).map(part).collect(),
            ..JpegSpec::default()
        })
        .unwrap();
        let container = native::Container::parse(&photo).unwrap();
        let content = container.content(native::MetadataSegment::Photoshop).unwrap().unwrap();
        let caption = "x".repeat(2000);
        let too_much = edited(&content, &[("Caption-Abstract", &[caption.as_str()])], false);
        let edits = native::Edits {
            photoshop: &[too_much.as_edit()],
            ..native::Edits::default()
        };
        let refusal = container.with(&edits).unwrap_err();
        assert_eq!(refusal.code, RefusalCode::InvalidValue);
        assert!(refusal.message.contains("its JPEG segments together hold at most"));
    }

    /// Several lists of image resources: each is read on its own, and an edit changes the one with the
    /// block and those with its digest. A block that is there twice, in one list or in two, is read
    /// twice, each by its own group.
    #[test]
    fn each_of_several_lists_is_read_on_its_own_and_the_one_with_the_block_is_edited() {
        let data = iim(&[VERSION, (2, 25, b"old")]);
        let (block, other) = (resource(0x0404, &data), resource(0x0bb7, b"odd"));
        let digest = resource(0x0425, &md5(&data));
        let unpadded = &other[..other.len() - 1];
        let names = |lists: &[&[u8]]| -> Vec<String> {
            let found = super::read(lists).unwrap();
            found
                .into_iter()
                .map(|o| format!("{} {}", o.tag.name, o.copy))
                .collect()
        };
        let set: Planned<'_> = &[("Keywords", &["new"])];
        let new = match edited(&block, set, false) {
            Edited::Content(list) => list,
            other => unreachable!("{other:?}"),
        };
        let new_data = new[12..12 + u32::from_be_bytes(new[8..12].try_into().unwrap()) as usize].to_vec();
        let renewed = resource(0x0425, &md5(&new_data));
        // The end of a list without its padding is none of the next list, as it would be in one list.
        let lists = [&[unpadded, &digest].concat()[..], unpadded, &block];
        assert!(
            super::read(&lists).is_err(),
            "nothing may follow such a resource in its list"
        );
        let lists: [&[u8]; 3] = [unpadded, &digest, &block];
        let expected = [
            "Resource_0x0bb7 0",
            "IPTCDigest 0",
            "ApplicationRecordVersion 0",
            "Keywords 0",
            "CurrentIPTCDigest 0",
        ];
        assert_eq!(names(&lists), expected);
        assert_eq!(super::coding(&lists).unwrap(), Some(Coding::UndeclaredUtf8));
        assert_eq!(super::coding(&lists[..2]).unwrap(), None);
        assert!(read(&lists.concat()).is_err());
        // The same resource in two lists is there twice, as in one.
        assert_eq!(names(&[&other, &other]), ["Resource_0x0bb7 0", "Resource_0x0bb7 1"]);

        let edit = |lists: &[&[u8]], renew: bool| super::edit(lists, &footprint(set, renew)).unwrap();
        let (content, unchanged) = (Edited::Content, || Edited::Unchanged);
        assert_eq!(
            edit(&lists, true),
            [unchanged(), content(renewed.clone()), content(new.clone())]
        );
        assert_eq!(edit(&lists, false), [unchanged(), unchanged(), content(new.clone())]);
        // A new digest goes behind the block, and a new block into the first list.
        let with_digest = [&new[..], &renewed].concat();
        assert_eq!(edit(&[&other, &block], true), [unchanged(), content(with_digest)]);
        let made = super::edit(&[&other, &digest], &footprint(set, true)).unwrap();
        let in_first = [&other[..], &new].concat();
        assert_eq!(made, [content(in_first), content(renewed.clone())]);
        // The last tag: what is left of each list, and a list in which nothing is left goes.
        let cleared = |lists: &[&[u8]]| super::edit(lists, &footprint(&[("Keywords", &[])], true)).unwrap();
        assert_eq!(cleared(&lists), [unchanged(), Edited::Removed, Edited::Removed]);
        let both = [&other[..], &block].concat();
        assert_eq!(
            cleared(&[&digest, &[], &both]),
            [Edited::Removed, unchanged(), content(other.clone())]
        );

        // There twice, in one list or in two: each is read, by its own group (SPEC.md §10.5; the edits are
        // in `several_blocks_are_read_by_their_groups_and_each_is_edited_by_its_own_effects`).
        for lists in [&[&[&block[..], &block].concat()[..], &other], &[&block[..], &block]] {
            assert_eq!(super::codings(lists).unwrap(), [Coding::UndeclaredUtf8; 2]);
            let keywords = super::read(lists)
                .unwrap()
                .into_iter()
                .filter(|o| o.tag.name == "Keywords");
            let groups: Vec<String> = keywords.map(|o| o.tag.group).collect();
            assert_eq!(groups, ["IPTC", "IPTC2"]);
        }
        // A digest that is there twice is renewed in each place.
        let stale = resource(0x0425, &[0x11; 16]);
        for (first, last) in [(&digest, &stale), (&stale, &digest)] {
            let twice: [&[u8]; 3] = [first, &block, last];
            assert_eq!(edit(&twice, false), [unchanged(), content(new.clone()), unchanged()]);
            let both = [content(renewed.clone()), content(new.clone()), content(renewed.clone())];
            assert_eq!(edit(&twice, true), both);
            assert_eq!(cleared(&twice), [Edited::Removed, Edited::Removed, Edited::Removed]);
            // Beside other resources, and one of them in the list with the block.
            let of = |other: &[u8], digest: &[u8]| [other, digest].concat();
            let twice: [&[u8]; 3] = [&of(&other, first), &other, &of(&block, last)];
            let both = [content(of(&other, &renewed)), unchanged(), content(of(&new, &renewed))];
            assert_eq!(edit(&twice, true), both);
            assert_eq!(cleared(&twice), [content(other.clone()), unchanged(), Edited::Removed]);
        }
        // One that is damaged is refused, whichever it is.
        for lists in [[&block[..], b"8BIM"], [b"8BIM", &block[..]]] {
            assert!(super::read(&lists).is_err());
            assert!(super::edit(&lists, &footprint(set, true)).is_err());
        }
    }

    /// A footprint with effects of tags in the groups of several blocks: the group, the name and the
    /// values of each.
    fn footprint_in(effects: &[(&str, &str, &[&str])], renew_digest: bool) -> Footprint {
        let mut footprint = footprint(&[], renew_digest);
        for (group, name, values) in effects {
            let tag = physical(&TagId::new(group, name)).unwrap();
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            footprint.effects.push(Effect {
                tag: TagId::new(group, name),
                container: tag.container,
                kind: tag.kind,
                value: Some(values).filter(|v| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            });
        }
        footprint
    }

    /// The bytes after an edit that the comparison lets through.
    fn after_as(content: &[u8], footprint: &Footprint) -> Vec<u8> {
        match edited_as(content, footprint).unwrap() {
            Edited::Unchanged => content.to_vec(),
            Edited::Content(new) => new,
            Edited::Removed => Vec::new(),
        }
    }

    /// The tags of each block of a content, by their groups, with what they hold.
    fn by_group(content: &[u8]) -> Vec<(String, MetadataValue)> {
        let tags = read(content).unwrap().into_iter().filter(|o| o.family0 == "IPTC");
        tags.map(|o| (o.tag.to_string(), o.value)).collect()
    }

    /// The data of each IPTC block of a content, in its order.
    fn blocks_of(content: &[u8]) -> Vec<Vec<u8>> {
        let blocks = walk(content).into_iter().filter(|(id, _)| *id == 0x0404);
        blocks
            .map(|(_, whole)| {
                let (at, size) = size_of(&whole);
                whole[at + 4..at + 4 + size].to_vec()
            })
            .collect()
    }

    #[test]
    fn several_blocks_are_read_by_their_groups_and_each_is_edited_by_its_own_effects() {
        // Several blocks are read and written as ExifTool does it (SPEC.md §10.5; what the pinned ExifTool
        // does is in `pipeline.rs`, and compared there).
        let one = iim(&[VERSION, (2, 25, b"one")]);
        let two = iim(&[VERSION, (2, 25, b"two"), (2, 90, b"Oslo")]);
        let (first, second, other) = (resource(0x0404, &one), resource(0x0404, &two), resource(0x040a, &[1]));
        let content = [first.clone(), other.clone(), second.clone()].concat();
        let found: Vec<(String, MetadataValue)> = read(&content)
            .unwrap()
            .into_iter()
            .map(|o| (o.tag.to_string(), o.value))
            .collect();
        let expected = [
            ("IPTC:ApplicationRecordVersion", scalar("4")),
            ("IPTC:Keywords", list(&["one"])),
            // What a digest is compared with: the first block.
            ("File:CurrentIPTCDigest", scalar(&hex(&md5(&one)))),
            (
                "Photoshop:Resource_0x040a",
                unsupported("image resource, not decoded, 1 bytes"),
            ),
            ("IPTC2:ApplicationRecordVersion", scalar("4")),
            ("IPTC2:Keywords", list(&["two"])),
            ("IPTC2:City", scalar("Oslo")),
        ];
        assert_eq!(found, expected.map(|(tag, value)| (tag.to_string(), value)));

        // Each block gets the values of its own group, where it is; everything else stays.
        let each = footprint_in(
            &[
                ("IPTC", "Keywords", &["one", "delta"]),
                ("IPTC2", "Keywords", &["two", "delta"]),
            ],
            false,
        );
        let new = after_as(&content, &each);
        let keywords = |content: &[u8]| -> Vec<(String, MetadataValue)> {
            let all = by_group(content).into_iter();
            all.filter(|(tag, _)| tag.ends_with(":Keywords")).collect()
        };
        assert_eq!(
            keywords(&new),
            [
                ("IPTC:Keywords".to_string(), list(&["one", "delta"])),
                ("IPTC2:Keywords".to_string(), list(&["two", "delta"])),
            ]
        );
        assert_eq!(walk(&new)[1], walk(&content)[1]);
        assert_eq!(values(&new, "City"), [scalar("Oslo")]);
        // A block without an effect keeps every byte.
        let new = after_as(&content, &footprint_in(&[("IPTC2", "City", &["Bergen"])], false));
        assert_eq!(
            (walk(&new)[0].clone(), walk(&new)[1].clone()),
            (walk(&content)[0].clone(), walk(&content)[1].clone())
        );
        assert_eq!(values(&new, "City"), [scalar("Bergen")]);

        // The digest is renewed as the digest of the last block: where it is, or behind the others where
        // there is none. Readers compare it with the first.
        let renew = footprint_in(&[("IPTC", "Keywords", &["x"]), ("IPTC2", "Keywords", &["x"])], true);
        let stale = resource(0x0425, &[0x11; 16]);
        for (source, digest_at) in [(content.clone(), 3), ([&stale[..], &content].concat(), 0)] {
            let new = after_as(&source, &renew);
            let last = blocks_of(&new).pop().unwrap();
            assert_eq!(walk(&new)[digest_at].0, 0x0425);
            assert_eq!(data_of(&new, 0x0425), Some(md5(&last)));
            let shown = |name: &str| values(&new, name).pop();
            assert_ne!(shown("IPTCDigest"), shown("CurrentIPTCDigest"));
        }
        // Blocks that are alike after the edit have the same digest.
        let alike = [first.clone(), first.clone()].concat();
        let new = after_as(&alike, &renew);
        assert_eq!(values(&new, "IPTCDigest"), values(&new, "CurrentIPTCDigest"));

        // A block that the edit empties goes; the next is the first then, and the digest is its digest.
        let new = after_as(&content, &footprint_in(&[("IPTC", "Keywords", &[])], true));
        let expected = [
            ("IPTC:ApplicationRecordVersion", scalar("4")),
            ("IPTC:Keywords", list(&["two"])),
            ("IPTC:City", scalar("Oslo")),
        ];
        assert_eq!(by_group(&new), expected.map(|(tag, value)| (tag.to_string(), value)));
        assert_eq!(values(&new, "IPTCDigest"), values(&new, "CurrentIPTCDigest"));
        // Of several, one with an envelope stays, as with the oracle: readers take the same block first.
        let enveloped = resource(0x0404, &iim(&[ENVELOPE, DECLARED, VERSION, (2, 25, b"one")]));
        let new = after_as(
            &[&enveloped[..], &second].concat(),
            &footprint_in(&[("IPTC", "Keywords", &[])], false),
        );
        assert_eq!(blocks_of(&new), [iim(&[ENVELOPE, DECLARED, VERSION]), two.clone()]);
        // All of them, and the digest with them.
        let all = footprint_in(
            &[
                ("IPTC", "Keywords", &[]),
                ("IPTC2", "Keywords", &[]),
                ("IPTC2", "City", &[]),
            ],
            true,
        );
        assert_eq!(after_as(&[&content[..], &stale].concat(), &all), other);

        // In two lists, each block in its own; a new digest is in the list of the last.
        let rest = [&other[..], &second].concat();
        let lists: [&[u8]; 2] = [&first, &rest];
        let edited = super::edit(&lists, &renew).unwrap();
        let [Edited::Content(front), Edited::Content(back)] = edited.as_slice() else {
            unreachable!("{edited:?}")
        };
        assert_eq!(walk(front).len(), 1);
        assert_eq!(data_of(back, 0x0425), Some(md5(&blocks_of(back)[0])));
        assert_eq!(walk(back)[0], walk(&other)[0]);

        // Refused: an effect of a block that the photo does not have, a block whose text is not UTF-8
        // among several, and more blocks than are read.
        let third = footprint_in(&[("IPTC3", "Keywords", &["x"])], false);
        let refusal = edit(Some(&content), &third).unwrap_err();
        assert!(
            refusal.message.contains("an IPTC block that it does not have"),
            "{}",
            refusal.message
        );
        let latin = [first.clone(), resource(0x0404, &iim(&[VERSION, (2, 25, b"bl\xe5")]))].concat();
        let refusal = edit(Some(&latin), &each).unwrap_err();
        assert!(
            refusal.message.contains("one of them is not UTF-8"),
            "{}",
            refusal.message
        );
        // (The same without an IPTC effect is not refused.)
        assert_eq!(edit(Some(&latin), &footprint(&[], false)).unwrap(), Edited::Unchanged);
        let most = vec![first.clone(); BLOCKS].concat();
        let groups: Vec<String> = read(&most).unwrap().into_iter().map(|o| o.tag.group).collect();
        assert_eq!(groups.last().map(String::as_str), Some("IPTC16"));
        let too_many = [most, first].concat();
        assert!(
            read(&too_many)
                .unwrap_err()
                .message
                .contains("more than 16 IPTC blocks")
        );
    }

    #[test]
    fn of_several_blocks_each_holds_its_planned_values_and_every_other_byte_stays() {
        let mut dice = Dice(5);
        let (mut written, mut emptied) = (0, 0);
        for round in 0..ROUNDS {
            let declared = [dice.below(2) == 0, dice.below(2) == 0];
            let (one, two) = (dice.datasets(declared[0], true), dice.datasets(declared[1], false));
            let (one, two) = (dice.content(&one), dice.content(&two));
            let source = [one, two].concat();
            if parse(&source).is_err() {
                continue;
            }
            let groups = ["IPTC", "IPTC2"];
            let mut planned: Vec<(&str, &str, Vec<&str>)> = Vec::new();
            for group in groups {
                if dice.below(3) > 0 {
                    planned.push((group, "Keywords", (0..dice.below(4)).map(|_| dice.text()).collect()));
                }
                if dice.below(2) == 0 {
                    planned.push((group, "City", (0..dice.below(2)).map(|_| dice.text()).collect()));
                }
            }
            let effects: Vec<(&str, &str, &[&str])> = planned.iter().map(|(g, n, v)| (*g, *n, v.as_slice())).collect();
            let renew = dice.below(2) == 0;
            let footprint = footprint_in(&effects, renew);
            // Through the comparison, which shares no code with the writer.
            let new = after_as(&source, &footprint);
            let blocks = blocks_of(&new);
            emptied += usize::from(blocks.len() < 2);
            // The planned values are there, in the block that each is of, where both stay. (Where one goes,
            // the comparison holds what is left.)
            if blocks.len() == 2 {
                let found = by_group(&new);
                for (group, name, values) in &planned {
                    let tag = format!("{group}:{name}");
                    let is: Vec<&MetadataValue> = found.iter().filter(|(t, _)| *t == tag).map(|(_, v)| v).collect();
                    let expected = match (*name, values.as_slice()) {
                        (_, []) => Vec::new(),
                        ("Keywords", items) => vec![list(items)],
                        (_, items) => items.iter().map(|item| scalar(item)).collect(),
                    };
                    assert_eq!(is, expected.iter().collect::<Vec<_>>(), "round {round}: {tag}");
                }
            }
            if renew && !blocks.is_empty() {
                let last = blocks.last().unwrap();
                let digests = walk(&new).into_iter().filter(|(id, _)| *id == 0x0425).count();
                assert!(digests > 0, "round {round}");
                assert_eq!(data_of(&new, 0x0425), Some(md5(last)), "round {round}");
            }
            // The same edit again has nothing left to do, where no block went.
            if blocks.len() == 2 {
                assert_eq!(edited_as(&new, &footprint).unwrap(), Edited::Unchanged, "round {round}");
            }
            written += usize::from(new != source);
        }
        assert!(written > 1000 && emptied > 10, "{written} {emptied}");
    }

    #[test]
    fn a_value_that_looks_like_structure_comes_back_as_a_value() {
        for value in [
            "\u{1c}\u{2}\u{19}x",
            "8BIM\u{4}\u{4}",
            "\u{1b}%G",
            "<rdf:li>",
            "a; b|c",
            "\u{1c}",
        ] {
            let source = block(&[DECLARED, VERSION, (2, 5, b"t"), (2, 120, b"c")]);
            let content = after(&source, &[("Keywords", &[value, value])], true);
            assert_eq!(values(&content, "Keywords"), [list(&[value, value])]);
            let expected = [
                DECLARED,
                VERSION,
                (2, 5, b"t"),
                (2, 25, value.as_bytes()),
                (2, 25, value.as_bytes()),
                (2, 120, b"c"),
            ];
            assert_eq!(stored(&content).0, raw(&expected));
        }
    }

    /// What an edit must not change, by the independent walk: the other resources with all their
    /// bytes, the other datasets, and the zeros behind them.
    fn check_outside(source: &[u8], content: &[u8], edited: &[(u8, u8)], renewed: bool) {
        let others = |content: &[u8]| -> Vec<(u16, Vec<u8>)> {
            let all = walk(content).into_iter();
            all.filter(|(id, _)| *id != 0x0404 && !(renewed && *id == 0x0425))
                .collect()
        };
        assert_eq!(others(content), others(source));
        let (before, zeros) = stored(source);
        let (now, zeros_now) = stored(content);
        let outside = |all: &[Raw], drop: &dyn Fn(&Raw) -> bool| -> Vec<Raw> {
            let kept = all.iter().filter(|d| !edited.contains(&(d.0, d.1)) && !drop(d));
            kept.cloned().collect()
        };
        if data_of(content, 0x0404).is_none() {
            // The block is gone: it held nothing else.
            let nothing = |d: &Raw| matches!((d.0, d.1), (1, 0) | (2, 0)) || (d.1 == 90 && d.2 == UTF8);
            assert_eq!(outside(&before, &nothing), []);
            return;
        }
        // Each resource is where it was; only a new one is behind the others.
        let ids = |content: &[u8]| -> Vec<u16> { walk(content).into_iter().map(|(id, _)| id).collect() };
        let (was, is) = (ids(source), ids(content));
        let is_new = |id: &u16| [0x0404, 0x0425].contains(id) && !was.contains(id);
        let stayed: Vec<u16> = is.into_iter().filter(|id| !is_new(id)).collect();
        assert_eq!(stayed, was);
        let has = |record: u8| before.iter().any(|d| d.0 == record);
        let declared = before.iter().any(|d| (d.0, d.1) == (1, 90));
        let expected_new = |d: &Raw| match (d.0, d.1) {
            (1, 90) => !declared && d.2 == UTF8,
            (record @ (1 | 2), 0) => !has(record) && d.2 == [0, 4],
            _ => false,
        };
        assert_eq!(outside(&now, &expected_new), outside(&before, &|_| false));
        assert_eq!(zeros_now, zeros);
    }

    #[test]
    fn a_declaration_says_what_it_says_and_nothing_else() {
        let of = |declared: &[&[u8]]| {
            let declared = declared.iter().map(|value| (1, 90, *value));
            let datasets: Vec<(u8, u8, &[u8])> = declared.chain([(2, 25, &b"bl\xe5"[..])]).collect();
            super::coding(&[&block(&datasets)]).unwrap().unwrap()
        };
        assert_eq!(of(&[]), Coding::Undeclared8Bit);
        assert_eq!(of(&[b"\x1b%G"]), Coding::DeclaredUtf8);
        assert_eq!(of(&[b"\x1b%G", b"\x1b%G"]), Coding::DeclaredUtf8);
        for latin_1 in [b"\x1b-A", b"\x1b.A"] {
            assert_eq!(of(&[latin_1]), Coding::DeclaredLatin1);
            assert_eq!(of(&[latin_1, latin_1]), Coding::DeclaredLatin1);
        }
        let beside_ascii: [&[u8]; 8] = [
            b"\x1b-B",
            b"\x1b.L",
            b"\x1b/A",
            b"\x1b)I",
            b"\x1b*@",
            b"\x1b+~",
            b"\x1b(B",
            b"\x1b(B\x1b-A\x1b.B",
        ];
        for declared in beside_ascii {
            assert_eq!(of(&[declared]), Coding::DeclaredOther, "{declared:?}");
        }
        let unknown: [&[u8]; 14] = [
            b"",
            b"A",
            b"\x1b",
            b"\x1b-",
            b"\x1b-A\0",
            b"\x1b-A\x1b-",
            b"\x1b(A",
            b"\x1b(J",
            b"\x1b$B",
            b"\x1b,A",
            b"\x1b-\x3f",
            b"\x1b-\x7f",
            b"\x1b%@",
            b"\x1b-A\x1b(J",
        ];
        for declared in unknown {
            assert_eq!(of(&[declared]), Coding::DeclaredUnknown, "{declared:?}");
        }
        // Several that do not say the same.
        for other in [&b"\x1b-A"[..], b"\x1b.A", b"\x1b-B"] {
            assert_eq!(of(&[b"\x1b%G", other]), Coding::DeclaredUnknown);
            assert_eq!(of(&[b"\x1b%G", b"\x1b%G", other]), Coding::DeclaredUnknown);
            assert_eq!(of(&[b"\x1b/A", other]), Coding::DeclaredUnknown);
        }
    }

    /// SPEC.md §10.5: text of another coding and its declaration stay byte for byte, and what is new is
    /// in characters whose code is known.
    #[test]
    fn a_block_that_is_not_utf8_keeps_its_text_and_takes_only_what_is_no_guess() {
        // The datasets after the edit that the plan makes without a declaration, or the refusal.
        let edit_of = |datasets: &[(u8, u8, &[u8])], effects: Planned<'_>, declare: bool| {
            let source = block(datasets);
            let footprint = footprint_for(&source, effects, false, declare);
            edited_as(&source, &footprint).map(|edited| match edited {
                Edited::Unchanged => None,
                Edited::Content(new) => Some(stored(&new).0),
                Edited::Removed => Some(Vec::new()),
            })
        };
        let becomes = |datasets: &[(u8, u8, &[u8])], effects: Planned<'_>, after: &[(u8, u8, &[u8])]| {
            assert_eq!(
                edit_of(datasets, effects, false).unwrap(),
                Some(raw(after)),
                "{effects:?}"
            );
        };
        let refused = |datasets: &[(u8, u8, &[u8])], effects: Planned<'_>, words: &str| {
            let refusal = edit_of(datasets, effects, false).unwrap_err();
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(refusal.message.contains(words), "{words}: {}", refusal.message);
        };
        let guess = "has a character whose code in the IPTC block is not known";

        // An older code page. The caption and the order of the datasets stay.
        let caption = (2, 120, &b"caf\xe9"[..]);
        let old = [
            VERSION,
            (2, 25, &b"bl\xe5b\xe6r"[..]),
            (2, 25, b"fjell"),
            caption,
            (2, 25, b"\x81\x8d"),
        ];
        let [version, berry, hill, _, odd] = old;
        let shown = ["blåbær", "fjell", "\u{81}\u{8d}"];
        let keywords = |items: &[&str], after: &[(u8, u8, &[u8])]| becomes(&old, &[("Keywords", items)], after);
        keywords(
            &[shown[0], shown[1], shown[2], "new"],
            &[version, berry, hill, caption, odd, (2, 25, b"new")],
        );
        keywords(&[shown[1], shown[2]], &[version, hill, odd, caption]);
        keywords(
            &[shown[0], "new", shown[2]],
            &[version, berry, (2, 25, b"new"), caption, odd],
        );
        keywords(&[shown[2], shown[0]], &[version, odd, berry, caption]);
        keywords(&["only ascii"], &[version, (2, 25, b"only ascii"), caption]);
        keywords(&[], &[version, caption]);
        assert_eq!(edit_of(&old, &[("Keywords", &shown)], false).unwrap(), None);
        becomes(
            &old,
            &[("City", &["Oslo"])],
            &[version, berry, hill, caption, odd, (2, 90, b"Oslo")],
        );
        for new in ["ørret", "☃", "blåbær ", "Ã", "\u{81}", "é"] {
            refused(&old, &[("Keywords", &[shown[0], new])], guess);
            refused(&old, &[("Caption-Abstract", &[new])], guess);
        }
        // What another tag holds is not what this one holds.
        refused(&old, &[("ObjectName", &["café"])], guess);

        // What stays would read as other characters: the only text that is not UTF-8 goes.
        let mixed = [(2, 25, &b"\xe5"[..]), (2, 120, "é".as_bytes())];
        refused(
            &mixed,
            &[("Keywords", &["new"])],
            "would be read in another character set",
        );
        refused(
            &mixed[..1],
            &[("Keywords", &["new"])],
            "would be read in another character set",
        );
        becomes(
            &mixed,
            &[("Keywords", &["å", "new"])],
            &[mixed[0], (2, 25, b"new"), mixed[1]],
        );
        becomes(&mixed, &[("Caption-Abstract", &[])], &mixed[..1]);

        // Where nothing of it stays, the plan makes it a block that declares UTF-8.
        let keyword_only = [VERSION, (2, 25, b"bl\xe5b\xe6r"), (2, 90, b"Oslo")];
        let retyped: Planned<'_> = &[("Keywords", &["ørret", "blåbær"])];
        let utf8 = [
            ENVELOPE,
            DECLARED,
            VERSION,
            (2, 25, "ørret".as_bytes()),
            (2, 25, "blåbær".as_bytes()),
            (2, 90, b"Oslo"),
        ];
        assert_eq!(edit_of(&keyword_only, retyped, true).unwrap(), Some(raw(&utf8)));
        let cleared = [ENVELOPE, DECLARED, VERSION, (2, 90, b"Oslo")];
        assert_eq!(
            edit_of(&keyword_only, &[("Keywords", &[])], true).unwrap(),
            Some(raw(&cleared))
        );
        // The last tag goes with its block, which then declares nothing.
        for declare in [false, true] {
            let gone = edit_of(&keyword_only[..2], &[("Keywords", &[])], declare);
            assert_eq!(gone.unwrap(), Some(vec![]));
        }
        let both: Planned<'_> = &[("Caption-Abstract", &["é"]), ("Keywords", &["ø"])];
        assert!(edit_of(&[berry, caption], both, true).is_ok());
        // The picture number is text of another record, and is read as the rest. Binary data, numbers
        // and the envelope are not; and nothing is asked of an edit that changes nothing.
        let number = [berry, (3, 10, &b"\xe5"[..])];
        let refusal = edit_of(&number, &both[1..], true).unwrap_err();
        assert!(
            refusal.message.contains("would declare that text"),
            "{}",
            refusal.message
        );
        becomes(
            &number,
            &[("Keywords", &["blåbær", "new"])],
            &[berry, (2, 25, b"new"), number[1]],
        );
        let no_text = [
            (1, 30, &b"\xe5"[..]),
            berry,
            (2, 202, b"\xff\xd8"),
            (3, 25, b"\xff"),
            (3, 70, b"\xff"),
        ];
        assert!(edit_of(&no_text, &both[1..], true).is_ok());
        assert_eq!(
            edit_of(&[hill, caption], &[("Keywords", &["fjell"])], true).unwrap(),
            None
        );
        assert!(edit_of(&[berry, caption], &both[..1], true).is_err());

        // A declared ISO 8859-1 takes what that set holds, of another one ASCII. The declaration stays.
        for declared in [b"\x1b-A", b"\x1b.A"] {
            let old = [(1, 90, &declared[..]), VERSION, berry, caption];
            becomes(
                &old,
                &[("Keywords", &["blåbær", "ørret\u{a0}ÿ", "new"])],
                &[
                    old[0],
                    VERSION,
                    berry,
                    (2, 25, b"\xf8rret\xa0\xff"),
                    (2, 25, b"new"),
                    caption,
                ],
            );
            becomes(&old, &[("Keywords", &[])], &[old[0], VERSION, caption]);
            becomes(&[old[0], VERSION, berry], &[("Keywords", &[])], &[old[0], VERSION]);
            for new in ["☃", "Ā", "€", "\u{80}", "\u{9f}", "“"] {
                refused(&old, &[("Keywords", &["blåbær", new])], guess);
            }
            // What a tag holds stays, also where the set has no such character.
            let quoted = [(1, 90, &declared[..]), (2, 25, b"\x93a\x94")];
            becomes(
                &quoted,
                &[("Keywords", &["“a”", "b"])],
                &[quoted[0], quoted[1], (2, 25, b"b")],
            );
            refused(&quoted, &[("Keywords", &["“a”", "“b”"])], guess);
        }
        let old = [(1, 90, &b"\x1b-B"[..]), VERSION, (2, 25, b"fjell"), caption];
        becomes(
            &old,
            &[("Keywords", &["fjell", "new"])],
            &[old[0], VERSION, hill, (2, 25, b"new"), caption],
        );
        refused(&old, &[("Keywords", &["fjell", "é"])], guess);
        refused(&old, &[("ObjectName", &["café"])], guess);
        // Text that is not decoded can go as a whole.
        becomes(
            &old,
            &[("Caption-Abstract", &["plain"])],
            &[old[0], VERSION, hill, (2, 120, b"plain")],
        );
        becomes(&old, &[("Caption-Abstract", &[])], &old[..3]);

        // The length of a value is that of its bytes.
        let long = "å".repeat(64);
        let bytes = [0xe5; 64];
        let old = [(1, 90, &b"\x1b-A"[..]), (2, 25, b"a")];
        becomes(&old, &[("Keywords", &[&long])], &[old[0], (2, 25, &bytes)]);
        let longer = "å".repeat(65);
        let refusal = edit_of(&old, &[("Keywords", &[&longer])], false).unwrap_err();
        assert!(
            refusal.message.contains("cannot be stored as it is"),
            "{}",
            refusal.message
        );
    }

    /// Random bytes as the text of blocks with each declaration: an edit is refused, or its result is
    /// what was planned, with every byte of the rest.
    #[test]
    fn text_of_another_coding_stays_byte_for_byte() {
        let mut dice = Dice(5);
        let mut written: HashMap<Coding, u64> = HashMap::new();
        let mut refused = 0;
        for round in 0..ROUNDS * 2 {
            let mut datasets = dice.datasets(false, true);
            for (record, number, value) in &mut datasets {
                if *record == 2 && *number != 0 && dice.below(3) > 0 {
                    *value = (0..=dice.below(3))
                        .map(|_| 1 + u8::try_from(dice.below(255)).unwrap())
                        .collect();
                }
            }
            let declarations: [Option<&[u8]>; 6] = [
                None,
                None,
                Some(b"\x1b-A"),
                Some(b"\x1b.A"),
                Some(b"\x1b-B"),
                Some(b"\x1b(J"),
            ];
            let declared = declarations[dice.below(6)].map(|value| (1, 90, value.to_vec()));
            datasets.splice(0..0, declared);
            let source = dice.content(&datasets);
            let coding = super::coding(&[&source]).unwrap().unwrap();
            // Some of what is shown, and new words.
            let mut planned: Vec<String> = match values(&source, "Keywords").first() {
                Some(MetadataValue::OrderedList(items)) => items.clone(),
                _ => Vec::new(),
            };
            planned.retain(|_| dice.below(4) > 0);
            for word in ["new", "ørret", "☃"] {
                if dice.below(4) == 0 {
                    planned.insert(dice.below(planned.len() + 1), word.to_string());
                }
            }
            let items: Vec<&str> = planned.iter().map(String::as_str).collect();
            let effects: Planned<'_> = &[("Keywords", &items)];
            // A block without a declaration may get it, also where that must be refused.
            let undeclared = datasets.iter().all(|d| (d.0, d.1) != (1, 90));
            let declare = undeclared && (coding == Coding::UndeclaredUtf8 || dice.below(2) == 0);
            let footprint = footprint_for(&source, effects, true, declare);
            let content = match edited_as(&source, &footprint) {
                Ok(Edited::Unchanged) => source.clone(),
                Ok(Edited::Content(new)) => new,
                Ok(Edited::Removed) => Vec::new(),
                Err(_) => {
                    refused += 1;
                    continue;
                }
            };
            check_outside(&source, &content, &[(2, 25)], true);
            let found: Vec<MetadataValue> = values(&content, "Keywords");
            let expected = (!items.is_empty()).then(|| list(&items));
            assert_eq!(
                found,
                expected.into_iter().collect::<Vec<_>>(),
                "round {round} {coding:?}"
            );
            let after = super::coding(&[&content]).unwrap();
            let again = footprint_for(&content, effects, true, after != Some(Coding::Undeclared8Bit));
            assert_eq!(edited_as(&content, &again), Ok(Edited::Unchanged), "round {round}");
            // Where the block stays what it was, each keyword is ASCII or ISO 8859-1 where that is
            // declared, or has bytes that a keyword had.
            if after == Some(coding) && !matches!(coding, Coding::DeclaredUtf8 | Coding::UndeclaredUtf8) {
                let keywords = |content: &[u8]| -> Vec<Vec<u8>> {
                    let all = stored(content).0.into_iter();
                    all.filter(|d| (d.0, d.1) == (2, 25)).map(|d| d.2).collect()
                };
                let before = keywords(&source);
                for keyword in keywords(&content) {
                    let latin_1 = coding == Coding::DeclaredLatin1 && keyword == b"\xf8rret";
                    assert!(
                        keyword.is_ascii() || before.contains(&keyword) || latin_1,
                        "round {round}"
                    );
                }
            }
            *written.entry(coding).or_default() += u64::from(content != source);
        }
        assert_eq!(written.get(&Coding::DeclaredUnknown), None, "{written:?}");
        for coding in [Coding::Undeclared8Bit, Coding::DeclaredLatin1, Coding::DeclaredOther] {
            assert!(written[&coding] > 100, "{written:?}");
        }
        assert!(refused > 500, "{refused}");
    }

    #[test]
    fn every_byte_outside_the_edit_stays_and_the_planned_values_are_there() {
        let mut dice = Dice(1);
        let mut written = 0;
        for round in 0..ROUNDS {
            let (declared, sorted) = (dice.below(2) == 0, dice.below(2) == 0);
            let datasets = dice.datasets(declared, sorted);
            let source = dice.content(&datasets);
            // What is read is written again without a difference.
            assert_eq!(encode(&parse(&source).unwrap()).unwrap(), source, "round {round}");
            assert_eq!(edited(&source, &[], false), Edited::Unchanged);

            let keywords: Vec<&str> = (0..dice.below(4)).map(|_| dice.text()).collect();
            let city: Vec<&str> = (0..dice.below(2)).map(|_| dice.text()).collect();
            let effects: Planned<'_> = &[("Keywords", &keywords), ("City", &city)];
            let renew = dice.below(2) == 0;
            let content = after(&source, effects, renew);
            check_outside(&source, &content, &[(2, 25), (2, 90)], renew);
            let found = |name: &str| values(&content, name);
            let items: Vec<MetadataValue> = (!keywords.is_empty()).then(|| list(&keywords)).into_iter().collect();
            assert_eq!(found("Keywords"), items, "round {round}");
            assert_eq!(found("City"), city.iter().map(|c| scalar(c)).collect::<Vec<_>>());
            if renew {
                let digests = walk(&source).into_iter().filter(|(id, _)| *id == 0x0425);
                let all = vec![found("CurrentIPTCDigest"); digests.count().max(1)];
                assert_eq!(found("IPTCDigest"), all.concat(), "round {round}");
            }
            // The same edit again has nothing left to do.
            assert_eq!(edited(&content, effects, renew), Edited::Unchanged, "round {round}");
            written += u64::from(content != source);
        }
        assert!(written > ROUNDS / 2, "{written}");
    }

    #[test]
    fn an_edit_and_its_inverse_give_the_first_bytes_back() {
        let mut dice = Dice(2);
        let writable = || PHYSICAL_TAGS.iter().filter(|t| t.container == Container::Iptc);
        let mut compared = 0;
        for round in 0..ROUNDS / 3 {
            let mut datasets = dice.datasets(true, true);
            // Something that keeps the block when the last tag is taken out of it.
            datasets.push((240, 1, vec![1]));
            let source = dice.content(&datasets);
            for tag in writable() {
                let first: Vec<String> = match values(&source, tag.name).first() {
                    Some(MetadataValue::OrderedList(items)) => items.clone(),
                    Some(MetadataValue::Scalar(text)) => vec![text.clone()],
                    _ => Vec::new(),
                };
                let first: Vec<&str> = first.iter().map(String::as_str).collect();
                // Another value, none, and one more in a list.
                let mut changes = vec![vec!["x"], vec![]];
                if tag.kind == TagKind::List {
                    changes.push([&first[..], &["more"]].concat());
                }
                for new in changes {
                    let there = after(&source, &[(tag.name, &new)], false);
                    let back = after(&there, &[(tag.name, &first)], false);
                    // The block's own padding, if the source lacked it, is there after an edit.
                    let padded = [source.as_slice(), &[0]].concat();
                    let same = back == source || (source.len() % 2 == 1 && back == padded);
                    assert!(same, "round {round}: {} {new:?}", tag.name);
                    compared += 1;
                }
            }
        }
        assert!(compared > 10_000);
        // A block that did not exist: made and gone again, with its declaration and its digest.
        for others in [vec![], resource(0x040a, &[1])] {
            for tag in writable() {
                for renew in [false, true] {
                    let there = after(&others, &[(tag.name, &["x"])], renew);
                    assert_ne!(there, others);
                    assert_eq!(after(&there, &[(tag.name, &[])], renew), others, "{}", tag.name);
                }
            }
        }
    }

    #[test]
    fn hostile_bytes_are_answered_never_crashed_on() {
        let mut dice = Dice(3);
        let (mut accepted, mut refused) = (0u32, 0u32);
        let wanted = footprint(&[("Keywords", &["a", "b"]), ("City", &[])], true);
        for _ in 0..ROUNDS * 2 {
            let datasets = dice.datasets(true, false);
            let mut content = dice.content(&datasets);
            for _ in 0..dice.below(4) {
                let at = dice.below(content.len());
                match dice.below(3) {
                    0 => content[at] = dice.byte(),
                    1 => content.truncate(at + 1),
                    _ => {
                        let bytes = dice.bytes(5);
                        content.splice(at..at, bytes);
                    }
                }
            }
            let read = read(&content);
            // What cannot be read is not written.
            let edited = edit(Some(&content), &wanted);
            if let Ok(edited) = &edited {
                passes_the_comparison(Some(&content), edited, &wanted);
            }
            match edited {
                Ok(Edited::Content(new)) if read.is_ok() => {
                    accepted += 1;
                    check_outside(&content, &new, &[(2, 25), (2, 90)], true);
                    assert_eq!(values(&new, "Keywords"), [list(&["a", "b"])]);
                }
                Ok(_) => {
                    assert!(read.is_ok());
                    accepted += 1;
                }
                Err(_) => refused += 1,
            }
        }
        assert!(accepted > 1000 && refused > 1000, "{accepted} {refused}");
    }

    #[test]
    fn the_name_of_a_dataset_tells_its_record_or_nothing() {
        for (record, _, name, _) in NAMES {
            assert_eq!(record_of(name), Some(*record), "{name}");
        }
        for record in 0..=u8::MAX {
            assert_eq!(record_of(&unnamed(record, 99)), Some(record));
        }
        for name in ["", "Something", "IPTC_Something_5", "IPTC_Record256_5", "IPTC_Record_5"] {
            assert_eq!(record_of(name), None, "{name}");
        }
    }

    /// The work of this thread so far: its CPU time, which load on the host does not stretch, where
    /// the system gives it without `unsafe` (`unsafe_code` is denied outside fsops.rs), and else the
    /// wall-clock time since the first call.
    fn work() -> std::time::Duration {
        #[cfg(unix)]
        {
            let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
            let seconds = u64::try_from(now.tv_sec).unwrap();
            std::time::Duration::new(seconds, u32::try_from(now.tv_nsec).unwrap())
        }
        #[cfg(not(unix))]
        {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            START.get_or_init(std::time::Instant::now).elapsed()
        }
    }

    #[test]
    fn the_largest_lists_are_read_and_edited_in_linear_time() {
        // The size of a list that is split over several segments is the bound of the number of
        // resources and datasets. The last resource may lack its padding: this one ends at the limit,
        // and one byte over it.
        let limit = native::PHOTOSHOP_JOINED;
        let of_size = |size: usize| {
            let mut content = resource(0x040a, &vec![0; size - 12]);
            content.truncate(size);
            content
        };
        assert_eq!(read(&of_size(limit)).unwrap().len(), 1);
        let over = read(&of_size(limit + 1)).unwrap_err();
        assert!(over.message.contains("more than 2097152 bytes"), "{}", over.message);
        // The longest dataset, and one that says that it is longer.
        let dataset = |length: usize| read(&block(&[(2, 120, &vec![b'a'; length])]));
        assert!(dataset(DATASET_LIMIT).is_ok());
        let over = dataset(DATASET_LIMIT + 1).unwrap_err();
        assert!(over.message.contains("an extended dataset"), "{}", over.message);
        // The most datasets and the most resources that fit: none of it is quadratic. Each case is
        // read and edited at three sizes, eight times larger each, and the work of this thread is
        // measured: a linear reading takes eight times the work of the size before (5 to 13 times
        // at a load average of 43), a quadratic one sixty-four times. A bound of time itself fails
        // under load. The small sizes come first, so that a quadratic loop fails before the largest
        // size would run for minutes.
        //
        // One run of each is not enough: beside the other tests, the same work of this thread
        // measured up to twice as much from one run to the next (a core shared with another
        // thread, a lower clock), and the first run at a new size adds the page faults of memory
        // that is new. Load adds work and never takes any away, so the least of several runs is
        // the closest to the work itself. A size that the next is held against is run three times,
        // so that a run made longer there does not hide a quadratic one; and each size is run
        // again while its least is over the bound, eight times at most.
        let cases = |size: usize| {
            let many = |record, number| block(&vec![(record, number, &b""[..]); (size - 40) / 5]);
            let digests = [resource(0x0425, &[]), resource(0x040a, &[])].concat();
            [
                many(2, 25),
                many(4, 1),
                many(2, 231),
                resource(0x040a, &[]).repeat(size / 12),
                [block(&[(2, 25, b"x")]), digests.repeat((size - 40) / digests.len())].concat(),
            ]
        };
        let once = |content: &[u8]| {
            let start = work();
            read(content).unwrap();
            edited(content, &[("Keywords", &["a"]), ("City", &["b"])], true);
            edited(content, &[("Keywords", &[])], true);
            work() - start
        };
        let mut before: Vec<std::time::Duration> = Vec::new();
        for size in [limit / 64, limit / 8, limit] {
            let least_runs = if size < limit { 3 } else { 1 };
            let mut works = Vec::new();
            for (case, content) in cases(size).iter().enumerate() {
                let bound = before.get(case).map(|then| *then * 24);
                let (mut now, mut runs) = (once(content), 1);
                while runs < 8 && (runs < least_runs || bound.is_some_and(|bound| now >= bound)) {
                    now = now.min(once(content));
                    runs += 1;
                }
                if let Some(then) = before.get(case) {
                    assert!(
                        now < *then * 24,
                        "case {case} at {size} bytes: {then:?}, then {now:?} (the least of {runs} runs)"
                    );
                }
                works.push(now);
            }
            before = works;
        }
    }
}
