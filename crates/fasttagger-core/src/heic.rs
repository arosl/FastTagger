//! The HeicInspector (SPEC.md §6.5): a read-only reading of the boxes and the item tables of a HEIC file,
//! which answers for a HEIC what the JpegInspector ([`crate::jpeg`]) answers for a JPEG. It shares no code
//! with the reader and the writer ([`crate::native_heic`]), so it can judge what they produced. It uses the
//! JpegInspector's own readings of what the formats have in common: the EXIF block and the XMP packet.
//!
//! **What a HEIC is made of** (ISO/IEC 14496-12 and 23008-12). Boxes: a length, a kind and content, which may
//! be boxes again. The box `meta` holds tables of *items* (pictures, their tiles, thumbnails and gain maps,
//! the EXIF block, the XMP packet), and the box `mdat` their data. The tables say where an item's data is as
//! **positions counted from the start of the file**, and so does the table of a film (`moov`). So an edit
//! that changes the length of the packet changes every position behind it.
//!
//! **What stays.** Everything but the packet of the picture, byte for byte and in its order: every box, every
//! item, every entry of each table. Of a position stays *what it leads to*: the same place in the same media
//! data, counted without the packet. [`compare`] holds **every byte of the prepared file to account**: a
//! comparison of items and their data alone missed one planted change in forty.
//!
//! **A turn** changes the rotation (`irot`) of the picture and turns its thumbnails and auxiliary
//! pictures by the same quarter; readers of a HEIC go by that, not by its EXIF orientation. It may change the
//! angle of a rotation that only those pictures have, add rotations behind the last property, and give those
//! pictures another rotation or a new one in front of their mirror. Its alternatives and the other of a stereo pair
//! turn with it, and a tone-mapped picture made of it (`tmap`) gets the size that it is shown in: a
//! size that only such pictures have may change, and a new one may follow the properties. [`compare`] holds the
//! properties to that, and [`compare_inside`] each item's turns and those sizes to the turn of the footprint.
//!
//! **Where the metadata is.** The XMP packet is an item of the kind `mime` with the content type
//! `application/rdf+xml` and a reference (`cdsc`) to the primary picture. A packet with a reference to another
//! picture only (a gain map has one) is that picture's and stays. EXIF is an item of the kind `Exif`; it is
//! never written. IPTC has no place in a HEIC, and neither ExifTool nor FPT writes it there.
//!
//! **A new packet** goes where ExifTool puts it: first in the first `mdat`, as a hidden item with the next ID,
//! described as the packet of the picture and of the tone-mapped picture (`tmap`) that is made of it. Its
//! entries are the last of their tables. Boxes and entries are never put in another order: three faults of
//! other programs with HEICs (SPEC.md §10.8) were exactly that. Nothing is put at the end of the file,
//! because the film of a motion photo (`mpvd`) must be the last there.
//!
//! **What holds a position and is not followed** (fragments and indexes of films, items that are made of
//! other items, data in other files) makes the file read-only. What may hold one unseen (a maker note, boxes
//! and items of unknown kinds) is searched for numbers that the edit would make wrong, as SPEC.md §6.3 rule 3
//! has it, and a hit is announced ([`Risk`]), as are content credentials.

use crate::jpeg::{self, Container, ExifInfo, Positions, Risk};
use crate::model::{Refusal, RefusalCode};
use crate::plan::{Effect, Footprint};
use flate2::read::ZlibDecoder;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::Read;

/// The brands of still pictures that are coded with HEVC. A file says with at least one of them, as its own
/// brand or as one that it is compatible with, that it is a HEIC.
const BRANDS: [&[u8; 4]; 4] = [b"heic", b"heix", b"heim", b"heis"];

/// What a HEIC file may hold that has a position and is not followed: fragments of a film, their indexes, and
/// further metadata boxes.
const NOT_FOLLOWED: [&[u8; 4]; 6] = [b"moof", b"mfra", b"sidx", b"ssix", b"meco", b"mere"];
/// Boxes of the file that hold no position, or only such as count from themselves.
const WITHOUT_POSITIONS: [&[u8; 4]; 8] = [b"ftyp", b"meta", b"mdat", b"moov", b"free", b"skip", b"mpvd", b"sefd"];
/// Boxes of the metadata box that are read here, or that hold no position.
const OF_META: [&[u8; 4]; 12] = [
    b"hdlr", b"pitm", b"iinf", b"iloc", b"iref", b"iprp", b"idat", b"dinf", b"grpl", b"ipro", b"free", b"skip",
];
/// Kinds of items whose data is a picture, or says how one is made of others.
const PICTURES: [&[u8; 4]; 10] = [
    b"hvc1", b"hev1", b"lhv1", b"grid", b"iovl", b"iden", b"tmap", b"av01", b"avc1", b"jpeg",
];
/// The user types of `uuid` boxes with content credentials (C2PA) and with an XMP packet.
const CREDENTIALS: [u8; 16] = *b"\xd8\xfe\xc3\xd6\x1b\x0e\x48\x3c\x92\x97\x58\x28\x87\x7e\xc4\x81";
const XMP_BOX: [u8; 16] = *b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";

const XMP_TYPE: &[u8] = b"application/rdf+xml";

// The bounds of SPEC.md §10.8.
/// The boxes of one box, or of the file.
const BOXES: usize = 4096;
/// The bytes of the box with the tables, and of the one with a film.
const TABLES: usize = 16 * 1024 * 1024;
/// The items of a file. A picture of 48 megapixels has some 200 tiles.
const ITEMS: usize = 16_384;
/// The pieces that the data of all items has, and the positions in a film.
const PIECES: usize = 65_536;
/// The items that all references name together.
const REFERRED: usize = 262_144;
/// How deep the boxes of a film lie in each other.
const DEPTH: u8 = 8;
/// The bytes of a packet, and those of an EXIF block that are read.
const PACKET: usize = 16 * 1024 * 1024;
/// How many bytes of unknown boxes and items are searched; more count as found.
const SEARCHED: usize = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------------------------
// What the inspector finds

/// How the length of a box is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    Short,
    Long,
    /// The box reaches to the end of the file.
    ToEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeicBox {
    pub kind: [u8; 4],
    pub form: Form,
    /// Where its length is in the file, and all of its bytes.
    pub offset: u64,
    pub length: u64,
    /// SHA-256 of what must stay as it is: of the media data its content without the packet, of a film its
    /// content without the positions, of a table its head, of any other box its content.
    pub sha256: [u8; 32],
}

/// An entry of the table of items (`iinf`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: u32,
    pub kind: [u8; 4],
    pub protected: bool,
    pub content_type: Vec<u8>,
    /// How its data is coded (`deflate`); empty where it is not.
    pub coding: Vec<u8>,
    /// SHA-256 of the whole entry.
    pub sha256: [u8; 32],
}

impl Item {
    fn is_packet(&self) -> bool {
        self.kind == *b"mime" && self.content_type == XMP_TYPE
    }
}

/// What an item says of others (a box of `iref`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reference {
    pub kind: [u8; 4],
    pub from: u32,
    pub to: Vec<u32>,
    /// SHA-256 of the whole box.
    pub sha256: [u8; 32],
}

/// A place in the media data: which of the boxes, and how far from the start of its content, without the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Place {
    pub media: u32,
    pub at: u64,
}

/// Where a part of an item's data is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum At {
    Media(Place),
    /// In the data of the metadata box (`idat`).
    Tables(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Piece {
    pub index: u64,
    pub at: At,
    pub length: u64,
}

/// An entry of the table of places (`iloc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    pub id: u32,
    /// The field that says how the data is found, as it is.
    pub construction: u16,
    pub pieces: Vec<Piece>,
}

/// The XMP packet of the picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Packet {
    pub item: u32,
    /// Where its bytes are in the file. ExifTool leaves one without bytes where it removes a packet.
    pub start: u64,
    pub length: u64,
    pub place: Place,
    pub deflated: bool,
    pub sha256: [u8; 32],
}

/// A property of the items (a box of `ipco`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Property {
    pub kind: [u8; 4],
    /// SHA-256 of the whole box; of a rotation (`irot`) of one byte without the two bits of its angle, and of a size
    /// (`ispe`) without its width and height, which a turn changes.
    pub sha256: [u8; 32],
    /// The one byte of a rotation or a mirror (`irot`, `imir`) that has one byte.
    pub value: Option<u8>,
    /// The width and the height of a size (`ispe`).
    pub extent: Option<(u32, u32)>,
}

/// The properties of one item, in their order (an entry of `ipma`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Associated {
    /// Which of the tables of associations it is in.
    pub table: usize,
    pub item: u32,
    /// The number of each property (from 1; 0 is none), and whether it is essential.
    pub properties: Vec<(u16, bool)>,
}

/// The properties of the items and which item has which (`iprp`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ItemProperties {
    pub properties: Vec<Property>,
    pub associated: Vec<Associated>,
    /// How many tables of associations there are.
    pub tables: usize,
    /// The highest number of a property that the one table of associations can hold.
    pub most: u16,
}

impl ItemProperties {
    /// The entries of each item, by their place.
    fn entries(&self) -> HashMap<u32, Vec<usize>> {
        let mut entries: HashMap<u32, Vec<usize>> = HashMap::new();
        for (at, entry) in self.associated.iter().enumerate() {
            entries.entry(entry.item).or_default().push(at);
        }
        entries
    }

    /// The items that have each property, by its number.
    fn users(&self) -> HashMap<u16, Vec<u32>> {
        let mut users: HashMap<u16, Vec<u32>> = HashMap::new();
        for entry in &self.associated {
            for (number, _) in &entry.properties {
                users.entry(*number).or_default().push(entry.item);
            }
        }
        users
    }

    /// The properties of an item, with whether each is essential. `None` where its numbers lead to none, or the
    /// item is in more than one entry.
    fn of(&self, entries: &HashMap<u32, Vec<usize>>, item: u32) -> Option<Vec<(&Property, bool)>> {
        let entry = match entries.get(&item).map(Vec::as_slice) {
            None => return Some(Vec::new()),
            Some([one]) => self.associated.get(*one)?,
            Some(_) => return None,
        };
        let property = |(number, essential): &(u16, bool)| {
            let at = usize::from(number.checked_sub(1)?);
            Some((self.properties.get(at)?, *essential))
        };
        entry
            .properties
            .iter()
            .filter(|(number, _)| *number > 0)
            .map(property)
            .collect()
    }

    /// The size of an item (its `ispe`): `Some(None)` where it has none, `None` where it has two, or one that cannot be
    /// read.
    fn extent_of(&self, entries: &HashMap<u32, Vec<usize>>, item: u32) -> Option<Option<(u32, u32)>> {
        let own = self.of(entries, item)?;
        let mut sizes = own.into_iter().filter(|(property, _)| property.kind == *b"ispe");
        match (sizes.next(), sizes.next()) {
            (None, _) => Some(None),
            (Some((one, _)), None) => one.extent.map(Some),
            _ => None,
        }
    }

    /// The rotation and the mirror of an item (their one byte), in their order.
    fn turns_of(&self, entries: &HashMap<u32, Vec<usize>>, item: u32) -> Option<Vec<([u8; 4], u8)>> {
        let turns = self.of(entries, item)?.into_iter().map(|(property, _)| property);
        let turns = turns.filter(|property| property.kind == *b"irot" || property.kind == *b"imir");
        turns.map(|property| Some((property.kind, property.value?))).collect()
    }
}

/// The structure of one HEIC file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HeicStructure {
    pub file_length: u64,
    pub boxes: Vec<HeicBox>,
    /// So many bytes behind the last box, all of them zero.
    pub zeros_behind: u64,
    /// The boxes of the metadata box.
    pub meta: Vec<HeicBox>,
    pub primary: u32,
    pub items: Vec<Item>,
    pub references: Vec<Reference>,
    pub locations: Vec<Location>,
    /// What the positions in a film lead to, with the length of the data where that is said.
    pub film: Vec<(Place, Option<u64>)>,
    /// How many of the packets are the picture's.
    pub packets: usize,
    /// The one packet of the picture, where it can be edited.
    pub packet: Option<Packet>,
    /// Why the packet of the picture cannot be edited, or none can be made.
    pub xmp_problem: Option<&'static str>,
    /// The ID of a new item. `None` where the tables have no room for one.
    pub new_item: Option<u32>,
    /// The table of references has IDs of 32 bits.
    wide_references: bool,
    pub exif: Option<ExifInfo>,
    /// Where the header of the one EXIF block of the picture is in the file.
    pub exif_at: Option<u64>,
    /// What holds a number that may be a position which an edit of the packet makes wrong.
    pub may_hold_positions: Vec<String>,
    /// The same for a turn, which changes the tables.
    pub may_hold_positions_of_turn: Vec<String>,
    /// The properties of the items; `None` where they cannot be read.
    pub item_properties: Option<ItemProperties>,
    /// The items whose rotation a turn of the picture turns: the picture, its alternatives and the other of a stereo
    /// pair, their thumbnails and auxiliary pictures, and the gain maps of their tone-mapped pictures.
    pub turned: Vec<u32>,
    /// The tone-mapped pictures made of turned ones: their own rotation stays, and their width and
    /// height change places by a quarter.
    pub tone_maps: Vec<u32>,
    /// Why the picture cannot be turned.
    pub turn_problem: Option<&'static str>,
    pub has_credentials: bool,
    /// Why the layout is not fully understood. Not empty means: fail closed.
    pub problems: Vec<String>,
}

/// The sizes of the fields of the table of places, in bytes.
#[derive(Clone, Copy, Default)]
struct Sizes {
    version: u8,
    id: usize,
    offset: usize,
    length: usize,
    base: usize,
    index: usize,
}

/// Whether these are the bytes of a HEIC file, as far as their start says so.
pub fn is_heic(bytes: &[u8]) -> bool {
    let Some(([l0, l1, l2, l3, b'f', b't', b'y', b'p'], rest)) = bytes.split_first_chunk::<8>() else {
        return false;
    };
    let length = u32::from_be_bytes([*l0, *l1, *l2, *l3]) as usize;
    let brands = length.checked_sub(8).filter(|_| length <= 4096);
    let Some(brands) = brands.and_then(|length| rest.get(..length)) else {
        return false;
    };
    // The second number is the version of the first.
    let mut words = brands.as_chunks::<4>().0.iter().enumerate();
    words.any(|(n, word)| n != 1 && BRANDS.contains(&word))
}

// ---------------------------------------------------------------------------------------------
// Reading boxes and numbers

/// A box as it lies in the file.
#[derive(Clone, Copy)]
struct Head {
    kind: [u8; 4],
    form: Form,
    start: usize,
    content: usize,
    end: usize,
}

impl Head {
    fn is(&self, kind: &[u8; 4]) -> bool {
        self.kind == *kind
    }

    fn content<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        bytes.get(self.content..self.end).unwrap_or(&[])
    }

    fn info(&self, stays: [u8; 32]) -> HeicBox {
        HeicBox {
            kind: self.kind,
            form: self.form,
            offset: self.start as u64,
            length: (self.end - self.start) as u64,
            sha256: stays,
        }
    }
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The box at `at` in front of `end`. `None` when none fits there.
fn head(bytes: &[u8], at: usize, end: usize) -> Option<Head> {
    let all = bytes.get(at..end)?;
    let ([l0, l1, l2, l3, kind @ ..], rest) = all.split_first_chunk::<8>()?;
    let (length, before, form) = match u32::from_be_bytes([*l0, *l1, *l2, *l3]) {
        0 => (all.len(), 8, Form::ToEnd),
        1 => {
            let length = u64::from_be_bytes(*rest.first_chunk::<8>()?);
            (usize::try_from(length).ok()?, 16, Form::Long)
        }
        length => (length as usize, 8, Form::Short),
    };
    (before <= length && length <= all.len()).then(|| Head {
        kind: *kind,
        form,
        start: at,
        content: at + before,
        end: at + length,
    })
}

/// The boxes that fill this stretch of the file. `None` when they do not, or one has no length of its own.
fn boxes(bytes: &[u8], from: usize, to: usize) -> Option<Vec<Head>> {
    let mut found = Vec::new();
    let mut at = from;
    while at < to {
        let head = head(bytes, at, to).filter(|head| head.form != Form::ToEnd && found.len() < BOXES)?;
        at = head.end;
        found.push(head);
    }
    (at == to).then_some(found)
}

/// Numbers one behind the other, the largest byte first.
struct Numbers<'a>(&'a [u8]);

impl<'a> Numbers<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    /// A number of so many bytes, at most eight; 0 of none.
    fn next(&mut self, size: usize) -> Option<u64> {
        let bytes = self.bytes(size)?;
        Some(bytes.iter().fold(0, |number, byte| number << 8 | u64::from(*byte)))
    }

    fn id(&mut self, size: usize) -> Option<u32> {
        u32::try_from(self.next(size)?).ok()
    }

    /// The bytes up to a zero, which goes too; all of them where there is none.
    fn text(&mut self) -> &'a [u8] {
        let end = self.0.iter().position(|byte| *byte == 0);
        let text = self.0.get(..end.unwrap_or(self.0.len())).unwrap_or(&[]);
        self.0 = end.and_then(|end| self.0.get(end + 1..)).unwrap_or(&[]);
        text
    }
}

/// The version of a box that has one, and what follows its flags.
fn versioned(content: &[u8]) -> Option<(u8, Numbers<'_>)> {
    let ([version, ..], rest) = content.split_first_chunk::<4>()?;
    Some((*version, Numbers(rest)))
}

// ---------------------------------------------------------------------------------------------
// The tables

/// What the tables of the metadata box say, with positions as they are stored.
#[derive(Default)]
struct Tables {
    primary: u32,
    items: Vec<Item>,
    references: Vec<Reference>,
    has_references: bool,
    wide_references: bool,
    /// The items that an item describes, for each that does.
    described: HashMap<u32, BTreeSet<u32>>,
    sizes: Sizes,
    locations: Vec<Stored>,
    /// Which of the locations is that of an item.
    located: HashMap<u32, usize>,
    /// The content of `idat`, as places of the file.
    data: Option<(usize, usize)>,
    /// IDs that name something else than an item.
    others: BTreeSet<u32>,
    /// The groups of entities (`grpl`).
    groups: Vec<Group>,
}

/// A group of entities (a box of `grpl`): items, or tracks of a film, that belong together.
struct Group {
    kind: [u8; 4],
    id: u32,
    members: Vec<u32>,
}

impl Tables {
    fn location(&self, item: u32) -> Option<&Stored> {
        self.locations.get(*self.located.get(&item)?)
    }

    fn describes(&self, item: &Item, other: u32) -> bool {
        self.described.get(&item.id).is_some_and(|items| items.contains(&other))
    }

    fn describes_nothing(&self, item: &Item) -> bool {
        self.described.get(&item.id).is_none_or(BTreeSet::is_empty)
    }

    /// Where the positions of an entry count from. `None` where they are of something that is not followed.
    fn start_of(&self, stored: &Stored) -> Option<u64> {
        match stored.construction {
            0 => Some(0),
            1 => Some(self.data?.0 as u64),
            _ => None,
        }
    }
}

/// An entry of the table of places as it is stored.
struct Stored {
    id: u32,
    construction: u16,
    /// Index, position (of the file, or of `idat`) and length of each part.
    parts: Vec<(u64, u64, u64)>,
}

impl Stored {
    fn length(&self) -> u64 {
        let lengths = self.parts.iter().map(|(_, _, length)| *length);
        lengths.fold(0, u64::saturating_add)
    }
}

const UNREADABLE: &str = "a table of its items cannot be read";
const MISSING: &str = "a table of its items is missing, or is there more than once";
const TOO_MANY: &str = "it has too many boxes, items or parts of them";

/// Reads the metadata box, and gives its boxes with it.
fn tables(bytes: &[u8], meta: &Head) -> Result<(Tables, Vec<Head>), &'static str> {
    const NOT_OF_PICTURES: &str = "its metadata box is not one of pictures";
    if meta.end - meta.start > TABLES {
        return Err(TOO_MANY);
    }
    if meta.content(bytes).get(..4) != Some(&[0; 4]) {
        return Err(NOT_OF_PICTURES);
    }
    let parts = boxes(bytes, meta.content + 4, meta.end).ok_or("a box does not fit into the one that it is in")?;
    let all = |kind: &[u8; 4]| -> Vec<&Head> { parts.iter().filter(|part| part.is(kind)).collect() };
    let one = |kind: &[u8; 4]| match all(kind).as_slice() {
        [one] => Ok(one.content(bytes)),
        _ => Err(MISSING),
    };
    let at_most_one = |kind: &[u8; 4]| match all(kind).as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(**one)),
        _ => Err(MISSING),
    };
    let mut tables = Tables::default();
    // What the box is for, behind a number that says nothing.
    if one(b"hdlr")?.get(8..12) != Some(b"pict") {
        return Err(NOT_OF_PICTURES);
    }
    tables.primary = primary(one(b"pitm")?).ok_or(UNREADABLE)?;
    tables.items = items(one(b"iinf")?)?;
    if let Some(references) = at_most_one(b"iref")? {
        let (version, read) = references_of(bytes, &references)?;
        tables.has_references = true;
        tables.wide_references = version == 1;
        for reference in read.iter().filter(|reference| reference.kind == *b"cdsc") {
            let items = tables.described.entry(reference.from).or_default();
            items.extend(&reference.to);
        }
        tables.references = read;
    }
    let (sizes, locations) = locations(one(b"iloc")?)?;
    let located = locations.iter().enumerate().map(|(n, stored)| (stored.id, n));
    tables.located = located.collect();
    (tables.sizes, tables.locations) = (sizes, locations);
    tables.data = at_most_one(b"idat")?.map(|data| (data.content, data.end));
    at_most_one(b"iprp")?;
    for groups in all(b"grpl") {
        let found = groups_of(bytes, groups).ok_or(UNREADABLE)?;
        for group in &found {
            tables.others.insert(group.id);
            tables.others.extend(&group.members);
        }
        tables.groups.extend(found);
    }
    if !tables.items.iter().any(|item| item.id == tables.primary) {
        return Err("the picture of the file is not among its items");
    }
    Ok((tables, parts))
}

fn primary(content: &[u8]) -> Option<u32> {
    let (version, mut numbers) = versioned(content)?;
    let id = numbers.id(if version == 0 { 2 } else { 4 })?;
    numbers.0.is_empty().then_some(id)
}

/// The entries of `iinf`.
fn items(content: &[u8]) -> Result<Vec<Item>, &'static str> {
    let read = || {
        let (version, mut numbers) = versioned(content)?;
        let count = numbers.next(if version == 0 { 2 } else { 4 })?;
        Some((count, content.len() - numbers.0.len()))
    };
    let (count, from) = read().ok_or(UNREADABLE)?;
    if count > ITEMS as u64 {
        return Err(TOO_MANY);
    }
    let mut items = Vec::new();
    let mut at = from;
    while at < content.len() {
        let entry = head(content, at, content.len()).filter(|entry| entry.form != Form::ToEnd);
        let entry = entry.filter(|entry| entry.is(b"infe")).ok_or(UNREADABLE)?;
        if items.len() as u64 == count {
            return Err(UNREADABLE);
        }
        let whole = content.get(entry.start..entry.end).unwrap_or(&[]);
        items.push(item(whole, entry.content(content)).ok_or(UNREADABLE)?);
        at = entry.end;
    }
    let mut ids: Vec<u32> = items.iter().map(|item| item.id).collect();
    ids.sort_unstable();
    let is_twice = ids.windows(2).any(|pair| pair.first() == pair.last());
    match items.len() as u64 == count && !is_twice && ids.first() != Some(&0) {
        true => Ok(items),
        false => Err("an item is listed twice, or has no number, or the count is wrong"),
    }
}

fn item(whole: &[u8], content: &[u8]) -> Option<Item> {
    let (version, mut numbers) = versioned(content)?;
    let id = match version {
        2 => numbers.id(2)?,
        3 => numbers.id(4)?,
        _ => return None,
    };
    let protected = numbers.next(2)? != 0;
    let kind: [u8; 4] = numbers.bytes(4)?.try_into().ok()?;
    numbers.text();
    let (content_type, coding) = match &kind {
        b"mime" => (numbers.text().to_vec(), numbers.text().to_vec()),
        _ => (Vec::new(), Vec::new()),
    };
    Some(Item {
        id,
        kind,
        protected,
        content_type,
        coding,
        sha256: sha(whole),
    })
}

/// The version of `iref`, and its boxes.
fn references_of(bytes: &[u8], iref: &Head) -> Result<(u8, Vec<Reference>), &'static str> {
    let (version, _) = versioned(iref.content(bytes)).ok_or(UNREADABLE)?;
    let size = match version {
        0 => 2,
        1 => 4,
        _ => return Err(UNREADABLE),
    };
    let mut found = Vec::new();
    let mut referred = 0;
    let mut at = iref.content + 4;
    while at < iref.end {
        let part = head(bytes, at, iref.end).filter(|part| part.form != Form::ToEnd);
        let part = part.ok_or(UNREADABLE)?;
        if found.len() == ITEMS {
            return Err(TOO_MANY);
        }
        let mut numbers = Numbers(part.content(bytes));
        let read = |numbers: &mut Numbers<'_>| {
            let from = numbers.id(size)?;
            let count = numbers.next(2)?;
            let to: Option<Vec<u32>> = (0..count).map(|_| numbers.id(size)).collect();
            numbers.0.is_empty().then_some((from, to?))
        };
        let (from, to) = read(&mut numbers).ok_or(UNREADABLE)?;
        referred += to.len();
        if referred > REFERRED {
            return Err(TOO_MANY);
        }
        found.push(Reference {
            kind: part.kind,
            from,
            to,
            sha256: sha(bytes.get(part.start..part.end).unwrap_or(&[])),
        });
        at = part.end;
    }
    Ok((version, found))
}

/// The table of places, with the sizes of its fields.
fn locations(content: &[u8]) -> Result<(Sizes, Vec<Stored>), &'static str> {
    let (version, mut numbers) = versioned(content).filter(|(v, _)| *v <= 2).ok_or(UNREADABLE)?;
    let packed = numbers.next(2).ok_or(UNREADABLE)? as usize;
    let sizes = Sizes {
        version,
        id: if version == 2 { 4 } else { 2 },
        offset: packed >> 12,
        length: packed >> 8 & 15,
        base: packed >> 4 & 15,
        index: if version == 0 { 0 } else { packed & 15 },
    };
    let is_size = |size: usize| [0, 4, 8].contains(&size);
    let all = [sizes.offset, sizes.length, sizes.base, sizes.index];
    if !all.into_iter().all(is_size) {
        return Err(UNREADABLE);
    }
    let count = numbers.next(sizes.id).ok_or(UNREADABLE)?;
    if count > ITEMS as u64 {
        return Err(TOO_MANY);
    }
    let mut found: Vec<Stored> = Vec::new();
    let mut pieces = 0;
    for _ in 0..count {
        let stored = stored(&mut numbers, sizes).ok_or(UNREADABLE)?;
        pieces += stored.parts.len();
        if pieces > PIECES {
            return Err(TOO_MANY);
        }
        found.push(stored);
    }
    let mut ids: Vec<u32> = found.iter().map(|stored| stored.id).collect();
    ids.sort_unstable();
    let is_twice = ids.windows(2).any(|pair| pair.first() == pair.last());
    match numbers.0.is_empty() && !is_twice {
        true => Ok((sizes, found)),
        false => Err(UNREADABLE),
    }
}

fn stored(numbers: &mut Numbers<'_>, sizes: Sizes) -> Option<Stored> {
    let id = numbers.id(sizes.id)?;
    let construction = match sizes.version {
        0 => 0,
        _ => u16::try_from(numbers.next(2)?).ok()?,
    };
    let reference = numbers.next(2)?;
    let base = numbers.next(sizes.base)?;
    let count = numbers.next(2)?;
    let mut parts = Vec::new();
    for _ in 0..count {
        let index = numbers.next(sizes.index)?;
        let at = base.checked_add(numbers.next(sizes.offset)?)?;
        parts.push((index, at, numbers.next(sizes.length)?));
    }
    Some(Stored {
        id,
        // Data in another file is said with the bits that no way to find it has.
        construction: if reference == 0 { construction } else { u16::MAX },
        parts,
    })
}

/// The groups of `grpl`.
fn groups_of(bytes: &[u8], groups: &Head) -> Option<Vec<Group>> {
    let mut found = Vec::new();
    let mut named = 0;
    for group in boxes(bytes, groups.content, groups.end)? {
        let (_, mut numbers) = versioned(group.content(bytes))?;
        let id = numbers.id(4)?;
        let count = numbers.next(4)?;
        let mut members = Vec::new();
        for _ in 0..count {
            members.push(numbers.id(4)?);
        }
        named += 1 + members.len();
        if named > REFERRED {
            return None;
        }
        found.push(Group {
            kind: group.kind,
            id,
            members,
        });
    }
    Some(found)
}

/// The properties of the items and their associations (`ipco`, `ipma`), every byte of them. `None` where they
/// cannot be read so.
fn item_properties(bytes: &[u8], iprp: &Head) -> Option<ItemProperties> {
    let parts = boxes(bytes, iprp.content, iprp.end)?;
    let containers: Vec<&Head> = parts.iter().filter(|part| part.is(b"ipco")).collect();
    let [container] = containers.as_slice() else {
        return None;
    };
    let mut found = ItemProperties::default();
    for property in boxes(bytes, container.content, container.end)? {
        let content = property.content(bytes);
        let mut whole = bytes.get(property.start..property.end)?.to_vec();
        let value = match (&property.kind, content) {
            (b"irot" | b"imir", [value]) => Some(*value),
            _ => None,
        };
        // What a turn changes of a rotation: the two bits of its angle.
        if property.is(b"irot")
            && let (Some(_), Some(last)) = (value, whole.last_mut())
        {
            *last &= 0xfc;
        }
        // And of a size: its width and its height, which are the last eight bytes.
        let extent = match (&property.kind, content) {
            (b"ispe", [_, _, _, _, w0, w1, w2, w3, h0, h1, h2, h3]) => Some((
                u32::from_be_bytes([*w0, *w1, *w2, *w3]),
                u32::from_be_bytes([*h0, *h1, *h2, *h3]),
            )),
            _ => None,
        };
        if extent.is_some() {
            let from = whole.len().saturating_sub(8);
            whole.get_mut(from..).into_iter().flatten().for_each(|byte| *byte = 0);
        }
        found.properties.push(Property {
            kind: property.kind,
            sha256: sha(&whole),
            value,
            extent,
        });
    }
    let (mut entries, mut associated) = (0u64, 0u64);
    for (table, ipma) in parts.iter().filter(|part| part.is(b"ipma")).enumerate() {
        let content = ipma.content(bytes);
        let flags = *content.get(3)?;
        let (version, mut numbers) = versioned(content)?;
        let wide = flags & 1 == 1;
        found.most = if wide { 0x7fff } else { 0x7f };
        let count = numbers.next(4)?;
        entries += count;
        if entries > ITEMS as u64 {
            return None;
        }
        for _ in 0..count {
            let item = numbers.id(if version < 1 { 2 } else { 4 })?;
            let many = numbers.next(1)?;
            associated += many;
            if associated > REFERRED as u64 {
                return None;
            }
            let mut properties = Vec::new();
            for _ in 0..many {
                let (number, essential) = match wide {
                    true => (numbers.next(2)?, 0x8000),
                    false => (numbers.next(1)?, 0x80),
                };
                let index = u16::try_from(number & (essential - 1)).ok()?;
                properties.push((index, number & essential != 0));
            }
            found.associated.push(Associated {
                table,
                item,
                properties,
            });
        }
        if !numbers.0.is_empty() {
            return None;
        }
        found.tables += 1;
    }
    Some(found)
}

/// What must stay of the box of properties where its properties and their associations are compared by
/// themselves: the kinds and the heads of its boxes, the version and the flags of the associations, and every
/// other box whole.
fn skeleton_of_properties(bytes: &[u8], iprp: &Head) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    for part in boxes(bytes, iprp.content, iprp.end)? {
        hasher.update(bytes.get(part.start..part.content)?.get(4..)?);
        match &part.kind {
            b"ipco" => {}
            b"ipma" => hasher.update(part.content(bytes).get(..4)?),
            _ => hasher.update(part.content(bytes)),
        }
        hasher.update([0xff]);
    }
    Some(hasher.finalize().into())
}

/// The kinds of pictures that a turn turns, as the picture of the file: coded ones, and a grid of them.
const TURNED_KINDS: [&[u8; 4]; 3] = [b"hvc1", b"hev1", b"grid"];

/// The kinds of groups whose pictures a turn turns together: alternatives of one another (`altr`), of
/// which a reader shows one, and the two of a stereo pair (`ster`), which libheif shows each by its own turns.
const TURNED_GROUPS: [&[u8; 4]; 2] = [b"altr", b"ster"];

/// The items that a turn of the picture turns, each by the same quarter, so that each stays
/// as it was to the picture: the pictures that a reader may show as the picture (the picture, its alternatives and
/// the other of a stereo pair), their thumbnails (`thmb`) and auxiliary pictures (`auxl`: depth, alpha, a gain map),
/// and the gain maps of their tone-mapped pictures (`tmap`). And those tone-mapped pictures, which a reader makes of
/// the turned ones: libheif and WIC take the input of a derived picture as its turns show it (measured with `iden`),
/// and phones store a turned photo so, the tone-mapped picture at the size that its picture is shown in. A turn keeps
/// their own rotation, and changes the places of their width and height by a quarter. Or why the picture cannot be
/// turned so that every reader shows it turned.
fn turned_items(tables: &Tables, properties: Option<&ItemProperties>) -> Result<(Vec<u32>, Vec<u32>), &'static str> {
    const ORDER: &str = "a picture of it has a second crop, rotation or mirror, or has them in the wrong order. Readers follow the order that the format sets";
    const MADE_OF_IT: &str = "another picture of the file is made of a picture of it, and readers may show that one. It is an overlay, a grid of its tiles, or a tone-mapped picture that is not made of it and a gain map";
    const TONE_MAP: &str = "readers could show a tone-mapped picture of it otherwise after a turn. That picture has its own crop, mirror or scale, or another size than its picture is shown in";
    const IN_A_GROUP: &str = "a picture of it is in a group of pictures that a turn would not all turn. FastTagger turns alternatives and the two pictures of a stereo pair together";
    const UNREADABLE: &str = "a picture of it has properties that cannot be read";
    let properties = properties.ok_or("its item properties cannot be read")?;
    if properties.tables != 1 {
        return Err("its item properties are in more than one table of associations, or in none");
    }
    let primary = tables.primary;
    let kinds: HashMap<u32, [u8; 4]> = tables.items.iter().map(|item| (item.id, item.kind)).collect();
    let is_turned_kind = |id: &u32| kinds.get(id).is_some_and(|kind| TURNED_KINDS.contains(&kind));
    if !is_turned_kind(&primary) {
        return Err("its picture is made in a way that FastTagger does not turn");
    }
    // What is made of each item, what belongs to each, and the groups that each is in.
    let mut made_of: HashMap<u32, Vec<&Reference>> = HashMap::new();
    let mut belonging: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut belongs_elsewhere = BTreeSet::new();
    for reference in &tables.references {
        match &reference.kind {
            b"dimg" => {
                for id in &reference.to {
                    made_of.entry(*id).or_default().push(reference);
                }
            }
            b"thmb" | b"auxl" => {
                belongs_elsewhere.insert(reference.from);
                for id in &reference.to {
                    belonging.entry(*id).or_default().push(reference.from);
                }
            }
            _ => {}
        }
    }
    let mut groups_with: HashMap<u32, Vec<&Group>> = HashMap::new();
    for group in &tables.groups {
        for member in &group.members {
            groups_with.entry(*member).or_default().push(group);
        }
    }
    // The pictures that are shown as the picture, each with what belongs to it.
    let (mut turned, mut tone_maps) = (Vec::new(), Vec::new());
    let mut seen = BTreeSet::from([primary]);
    let mut shown = vec![primary];
    let mut next = 0;
    while let Some(picture) = shown.get(next).copied() {
        next += 1;
        if !is_turned_kind(&picture) {
            return Err("a picture of its group is made in a way that FastTagger does not turn, or is no picture");
        }
        // libheif shows the other one (measured on a conformance file of Nokia's and one of pillow-heif's tests).
        if belongs_elsewhere.contains(&picture) {
            return Err(
                "its picture is said to be a thumbnail or an auxiliary picture of another one. Readers may show that one instead",
            );
        }
        turned.push(picture);
        let mut belongs: Vec<u32> = belonging.get(&picture).cloned().unwrap_or_default();
        for reference in made_of.get(&picture).into_iter().flatten() {
            let toned = reference.from;
            let map = match reference.to.as_slice() {
                [base, map] if *base == picture && *map != picture && kinds.get(&toned) == Some(b"tmap") => *map,
                _ => return Err(MADE_OF_IT),
            };
            if !is_turned_kind(&map) {
                return Err(MADE_OF_IT);
            }
            if seen.insert(toned) {
                tone_maps.push((toned, picture));
            }
            belongs.push(map);
            belongs.extend(belonging.get(&toned).into_iter().flatten());
        }
        for item in belongs {
            if seen.insert(item) {
                turned.push(item);
            }
        }
        for group in groups_with.get(&picture).into_iter().flatten() {
            if !TURNED_GROUPS.contains(&&group.kind) {
                return Err(IN_A_GROUP);
            }
            for member in &group.members {
                if seen.insert(*member) {
                    shown.push(*member);
                }
            }
        }
    }
    // Nothing else is made of what turns, and each group that holds some of it holds nothing else.
    let toned: BTreeSet<u32> = tone_maps.iter().map(|(toned, _)| *toned).collect();
    for reference in tables.references.iter().filter(|reference| reference.kind == *b"dimg") {
        if reference.to.iter().any(|id| seen.contains(id)) != toned.contains(&reference.from) {
            return Err(MADE_OF_IT);
        }
    }
    for group in &tables.groups {
        let holds = group.members.iter().filter(|member| seen.contains(member)).count();
        let is_whole = holds == group.members.len() && TURNED_GROUPS.contains(&&group.kind);
        if seen.contains(&group.id) || (holds > 0 && !is_whole) {
            return Err(IN_A_GROUP);
        }
    }
    // A new property would be that of an item that names one that is not there.
    let count = properties.properties.len();
    let names = properties.associated.iter().flat_map(|entry| &entry.properties);
    if names.into_iter().any(|(number, _)| usize::from(*number) > count) {
        return Err("an item of it has a property that is not there");
    }
    let entries = properties.entries();
    // Each tone-mapped picture: as large as its picture is shown, turned by nothing but a rotation of its own.
    for (toned, base) in &tone_maps {
        if entries.get(toned).map(Vec::len) != Some(1) {
            return Err("a picture of it has no properties, or two lists of them");
        }
        let own = properties.of(&entries, *toned).ok_or(UNREADABLE)?;
        let mut rotations = 0;
        for (property, _) in &own {
            match &property.kind {
                b"clap" | b"imir" | b"iscl" => return Err(TONE_MAP),
                b"irot" if property.value.is_some_and(|value| value <= 3) => rotations += 1,
                b"irot" => return Err("the rotation or the mirror of a picture of it cannot be read"),
                _ => {}
            }
        }
        if rotations > 1 {
            return Err(ORDER);
        }
        let of_base = properties.of(&entries, *base).ok_or(UNREADABLE)?;
        let is_cropped = of_base.iter().any(|(property, _)| property.kind == *b"clap");
        let rotation = of_base.iter().find(|(property, _)| property.kind == *b"irot");
        let angle = rotation.map_or(Some(0), |(property, _)| property.value);
        let shown = properties.extent_of(&entries, *base).flatten().zip(angle);
        let shown = shown.map(|((width, height), angle)| match angle % 2 {
            1 => (height, width),
            _ => (width, height),
        });
        let size = properties.extent_of(&entries, *toned).flatten();
        if is_cropped || size.is_none() || size != shown {
            return Err(TONE_MAP);
        }
    }
    let new_ones = u16::try_from(turned.len() + tone_maps.len()).unwrap_or(u16::MAX);
    let room = u16::try_from(properties.properties.len())
        .ok()
        .and_then(|count| count.checked_add(new_ones))
        .is_some_and(|count| count <= properties.most && usize::from(count) <= BOXES);
    for item in &turned {
        let entry = match entries.get(item).map(Vec::as_slice) {
            Some([one]) => properties.associated.get(*one),
            _ => None,
        };
        let entry = entry.ok_or("a picture of it has no properties, or two lists of them")?;
        let own = properties.of(&entries, *item);
        let own = own.ok_or("a picture of it has properties that cannot be read")?;
        let mut last = None;
        for (property, _) in &own {
            let place = match &property.kind {
                b"clap" => 0,
                b"irot" => 1,
                b"imir" => 2,
                b"iscl" => return Err("a picture of it is scaled, and a turn would change what is scaled"),
                _ => continue,
            };
            if last.is_some_and(|last| last >= place) {
                return Err(ORDER);
            }
            last = Some(place);
            let most = if property.kind == *b"irot" { 3 } else { 1 };
            if property.kind != *b"clap" && !property.value.is_some_and(|value| value <= most) {
                return Err("the rotation or the mirror of a picture of it cannot be read");
            }
        }
        if !room || entry.properties.len() >= 255 {
            return Err("its table of properties has no room for a new rotation");
        }
    }
    Ok((turned, toned.into_iter().collect()))
}

// ---------------------------------------------------------------------------------------------
// A film

/// The positions in a film.
#[derive(Default)]
struct Film {
    /// Where a number is, of how many bytes, and the length of the data that it leads to where that is said.
    numbers: Vec<(usize, usize, Option<u64>)>,
    /// The numbers of the tracks.
    tracks: Vec<u32>,
    /// It holds an XMP packet of its own.
    has_packet: bool,
}

const NOT_A_FILM: &str = "a part of its film cannot be followed";

impl Film {
    fn walk(&mut self, bytes: &[u8], from: usize, to: usize, depth: u8) -> Result<(), &'static str> {
        let parts = boxes(bytes, from, to).filter(|_| depth < DEPTH).ok_or(NOT_A_FILM)?;
        for part in parts {
            let content = part.content(bytes);
            match &part.kind {
                b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf" | b"udta" => {
                    self.walk(bytes, part.content, part.end, depth + 1)?;
                }
                b"stco" | b"co64" => self.chunks(&part, content).ok_or(NOT_A_FILM)?,
                b"tkhd" => self.tracks.push(track(content).ok_or(NOT_A_FILM)?),
                // Where the data of the film is: in this file.
                b"dref" => {
                    let is_here = |part: &Head| part.content(bytes).get(3).is_some_and(|flags| flags & 1 == 1);
                    let parts = boxes(bytes, part.content + 8, part.end).filter(|_| content.len() >= 8);
                    if !parts.ok_or(NOT_A_FILM)?.iter().all(is_here) {
                        return Err(NOT_A_FILM);
                    }
                }
                b"meta" => self.items(bytes, &part).ok_or(NOT_A_FILM)?,
                b"XMP_" => self.has_packet = true,
                b"uuid" if content.starts_with(&XMP_BOX) => self.has_packet = true,
                b"saio" | b"mvex" | b"cmov" | b"sidx" | b"moof" => return Err(NOT_A_FILM),
                _ => {}
            }
            if self.numbers.len() > PIECES {
                return Err(TOO_MANY);
            }
        }
        Ok(())
    }

    /// The positions of chunks.
    fn chunks(&mut self, part: &Head, content: &[u8]) -> Option<()> {
        let size = if part.is(b"stco") { 4 } else { 8 };
        let (_, mut numbers) = versioned(content)?;
        let count = usize::try_from(numbers.next(4)?).ok()?;
        if numbers.0.len() != count.checked_mul(size)? || count > PIECES {
            return None;
        }
        let first = part.content + 8;
        self.numbers.extend((0..count).map(|n| (first + n * size, size, None)));
        Some(())
    }

    /// The positions in a table of places of a metadata box in a film.
    fn items(&mut self, bytes: &[u8], meta: &Head) -> Option<()> {
        // QuickTime has one without a version.
        let with_version = meta.content(bytes).get(..4) == Some(&[0; 4]);
        let from = meta.content + if with_version { 4 } else { 0 };
        for part in boxes(bytes, from, meta.end)?.iter().filter(|part| part.is(b"iloc")) {
            let content = part.content(bytes);
            let (sizes, stored) = locations(content).ok()?;
            if sizes.base != 0 || sizes.offset == 0 || sizes.length == 0 {
                return None;
            }
            // Behind the version, the sizes and the count, and then each entry.
            let mut at = part.content + 6 + sizes.id;
            for entry in &stored {
                if entry.construction != 0 {
                    return None;
                }
                at += sizes.id + if sizes.version == 0 { 4 } else { 6 };
                for (_, _, length) in &entry.parts {
                    self.numbers.push((at + sizes.index, sizes.offset, Some(*length)));
                    at += sizes.index + sizes.offset + sizes.length;
                }
            }
        }
        Some(())
    }
}

/// The number of a track.
fn track(content: &[u8]) -> Option<u32> {
    let (version, mut numbers) = versioned(content)?;
    numbers.bytes(if version == 1 { 16 } else { 8 })?;
    numbers.id(4)
}

// ---------------------------------------------------------------------------------------------
// The file

/// The boxes of the file, and how many zeros are behind the last one.
fn file_boxes(bytes: &[u8]) -> Result<(Vec<Head>, usize), &'static str> {
    let mut found: Vec<Head> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = bytes.get(at..).unwrap_or(&[]);
        if !found.is_empty() && rest.iter().all(|byte| *byte == 0) {
            return Ok((found, rest.len()));
        }
        if found.len() == BOXES {
            return Err(TOO_MANY);
        }
        let head =
            head(bytes, at, bytes.len()).ok_or("it ends inside a box, or other bytes are behind its last box")?;
        at = head.end;
        found.push(head);
    }
    Ok((found, 0))
}

/// The media data, and where the packet is in it.
struct Media<'a> {
    heads: Vec<&'a Head>,
    /// The packet's bytes: from where to where.
    packet: Option<(usize, usize)>,
}

impl Media<'_> {
    /// The place of so many bytes at a position. `None` where they are not in one of the boxes, or where
    /// some of them are the packet's. Of data whose length is not said the first byte counts.
    fn place(&self, position: u64, length: Option<u64>) -> Option<Place> {
        let from = usize::try_from(position).ok()?;
        let to = from.checked_add(usize::try_from(length.unwrap_or(1)).ok()?)?;
        let media = self.heads.partition_point(|head| head.content <= from).checked_sub(1)?;
        let head = self.heads.get(media).filter(|head| to <= head.end)?;
        let mut at = from - head.content;
        if let Some((start, end)) = self
            .packet
            .filter(|(start, _)| (head.content..head.end).contains(start))
        {
            if from < end && start < to {
                return None;
            }
            if from >= end {
                at -= end - start;
            }
        }
        Some(Place {
            media: u32::try_from(media).ok()?,
            at: at as u64,
        })
    }

    /// The content of a box without the packet.
    fn rest(&self, bytes: &[u8], head: &Head) -> [u8; 32] {
        let mut hasher = Sha256::new();
        match self
            .packet
            .filter(|(start, _)| (head.content..head.end).contains(start))
        {
            Some((start, end)) => {
                hasher.update(bytes.get(head.content..start).unwrap_or(&[]));
                hasher.update(bytes.get(end..head.end).unwrap_or(&[]));
            }
            None => hasher.update(head.content(bytes)),
        }
        hasher.finalize().into()
    }
}

/// Reads the structure of `bytes`. It never fails: what it does not understand is in `problems`.
pub fn inspect(bytes: &[u8]) -> HeicStructure {
    let mut structure = HeicStructure {
        file_length: bytes.len() as u64,
        ..HeicStructure::default()
    };
    if let Err(problem) = fill(bytes, &mut structure) {
        structure.problems.push(problem.to_string());
    }
    structure
}

fn fill(bytes: &[u8], structure: &mut HeicStructure) -> Result<(), &'static str> {
    if !is_heic(bytes) {
        return Err("it does not start as a HEIC file does");
    }
    let (heads, zeros) = file_boxes(bytes)?;
    structure.zeros_behind = zeros as u64;
    structure.has_credentials = heads
        .iter()
        .any(|head| head.is(b"uuid") && head.content(bytes).starts_with(&CREDENTIALS));
    if heads.iter().any(|head| NOT_FOLLOWED.contains(&&head.kind)) {
        return Err("it holds a part of a film, an index or a further metadata box");
    }
    let of_kind = |kind: &[u8; 4]| -> Vec<&Head> { heads.iter().filter(|head| head.is(kind)).collect() };
    let metas = of_kind(b"meta");
    let [meta] = metas.as_slice() else {
        return Err("it has no metadata box, or more than one");
    };
    let (tables, parts) = tables(bytes, meta)?;
    let mut film = Film::default();
    for moov in of_kind(b"moov") {
        if moov.end - moov.start > TABLES {
            return Err(TOO_MANY);
        }
        film.walk(bytes, moov.content, moov.end, 0)?;
    }

    structure.primary = tables.primary;
    structure.wide_references = tables.wide_references;
    let packets = || tables.items.iter().filter(|item| item.is_packet());
    let is_of_none = packets().any(|item| tables.describes_nothing(item));
    let packets: Vec<&Item> = packets()
        .filter(|item| tables.describes(item, tables.primary))
        .collect();
    structure.packets = packets.len();
    let mut media = Media {
        heads: of_kind(b"mdat"),
        packet: None,
    };
    if let [item] = packets.as_slice() {
        match packet(bytes, item, &tables, &media) {
            // A packet that shares its bytes, or the place that it is put into, is none that can be taken out
            // of the media data.
            Ok(packet) if shares(bytes, &packet, &tables, &film) => {
                structure.xmp_problem = Some("its XMP packet shares its bytes with something else");
            }
            Ok(packet) => {
                let (start, length) = (packet.start as usize, packet.length as usize);
                media.packet = (length > 0).then_some((start, start + length));
                structure.packet = Some(packet);
            }
            Err(why) => structure.xmp_problem = Some(why),
        }
    }
    structure.locations = places(&tables, &media, structure.packet.as_ref())?;
    for (at, size, length) in &film.numbers {
        let position = Numbers(bytes.get(*at..).unwrap_or(&[])).next(*size).unwrap_or(0);
        let place = media.place(position, *length).ok_or(NOT_A_FILM)?;
        structure.film.push((place, *length));
    }
    structure.boxes = heads
        .iter()
        .map(|head| {
            head.info(match &head.kind {
                b"mdat" => media.rest(bytes, head),
                b"meta" => sha(head.content(bytes).get(..4).unwrap_or(&[])),
                b"moov" => without_numbers(bytes, head, &film),
                _ => sha(head.content(bytes)),
            })
        })
        .collect();
    let iprp = parts.iter().find(|part| part.is(b"iprp"));
    structure.item_properties = iprp.and_then(|iprp| item_properties(bytes, iprp));
    structure.meta = parts
        .iter()
        .map(|part| {
            let content = part.content(bytes);
            let stays = match &part.kind {
                // The version and the flags; of the places also the sizes of the fields.
                b"iinf" | b"iref" => content.get(..4),
                b"iloc" => content.get(..6),
                // The properties and their associations are compared by themselves, where they can be read.
                b"iprp" if structure.item_properties.is_some() => {
                    return part.info(skeleton_of_properties(bytes, part).unwrap_or_default());
                }
                _ => Some(content),
            };
            part.info(sha(stays.unwrap_or(&[])))
        })
        .collect();
    match turned_items(&tables, structure.item_properties.as_ref()) {
        Ok((turned, tone_maps)) => (structure.turned, structure.tone_maps) = (turned, tone_maps),
        Err(problem) => structure.turn_problem = Some(problem),
    }
    let in_a_box = |head: &Head| head.is(b"uuid") && head.content(bytes).starts_with(&XMP_BOX);
    if film.has_packet || is_of_none || heads.iter().any(in_a_box) {
        structure.xmp_problem = Some("it has an XMP packet that is not said to be its picture's");
    }
    if media.heads.is_empty() {
        structure.xmp_problem = Some("it has no media data that a packet could be in");
    }
    structure.new_item = new_item(&tables, &film);
    if structure.packet.is_none() && structure.packets == 0 && structure.new_item.is_none() {
        structure.xmp_problem = Some("its tables have no room for a new item");
    }
    read_exif(bytes, &tables, structure);
    let packet_edit = edit_of_packet(&heads, structure);
    structure.may_hold_positions = held_positions(bytes, &heads, &parts, &tables, &film, structure, packet_edit);
    // A turn changes the tables: everything behind their start may move. Searched again only where that is
    // another place, and the picture can be turned.
    let tables_start = heads
        .iter()
        .find(|head| head.is(b"meta"))
        .map_or(0, |meta| meta.content as u64);
    structure.may_hold_positions_of_turn = match (tables_start == packet_edit, structure.turn_problem) {
        (true, _) => structure.may_hold_positions.clone(),
        (false, None) => held_positions(bytes, &heads, &parts, &tables, &film, structure, tables_start),
        (false, Some(_)) => Vec::new(),
    };
    structure.items = tables.items;
    structure.references = tables.references;
    Ok(())
}

/// The picture's packet, or why it cannot be edited.
fn packet(bytes: &[u8], item: &Item, tables: &Tables, media: &Media<'_>) -> Result<Packet, &'static str> {
    const IN_PIECES: &str = "its XMP packet is not one piece of the media data";
    let deflated = item.coding == b"deflate";
    if item.protected || !(deflated || item.coding.is_empty()) {
        return Err("its XMP packet is protected, or is coded in an unknown way");
    }
    let stored = tables.location(item.id).filter(|stored| stored.construction == 0);
    let Some([(_, at, length)]) = stored.map(|stored| &stored.parts[..]) else {
        return Err(IN_PIECES);
    };
    let place = media.place(*at, Some(*length)).ok_or(IN_PIECES)?;
    let (from, size) = (*at as usize, *length as usize);
    Ok(Packet {
        item: item.id,
        start: *at,
        length: *length,
        place,
        deflated,
        sha256: sha(bytes.get(from..from + size).unwrap_or(&[])),
    })
}

/// Whether something else uses bytes of the packet, or lies on both sides of one without bytes.
fn shares(bytes: &[u8], packet: &Packet, tables: &Tables, film: &Film) -> bool {
    let (start, end) = (packet.start, packet.start + packet.length);
    let shares = |at: u64, length: u64| at < end && at.saturating_add(length) > start;
    let others = tables.locations.iter().filter(|stored| stored.id != packet.item);
    let mut parts = others.filter(|stored| stored.construction == 0).flat_map(|s| &s.parts);
    let mut in_film = film.numbers.iter().map(|(at, size, length)| {
        let position = Numbers(bytes.get(*at..).unwrap_or(&[])).next(*size);
        (position.unwrap_or(0), length.unwrap_or(1))
    });
    in_film.any(|(at, length)| shares(at, length)) || parts.any(|(_, at, length)| shares(*at, *length))
}

/// Where the data of every item is. The packet's own entry has the place that the packet leaves.
fn places(tables: &Tables, media: &Media<'_>, packet: Option<&Packet>) -> Result<Vec<Location>, &'static str> {
    const NOT_IN_MEDIA: &str = "the data of an item is not in the media data of the file";
    let mut found = Vec::with_capacity(tables.locations.len());
    for stored in &tables.locations {
        let mut pieces = Vec::with_capacity(stored.parts.len());
        for (index, at, length) in &stored.parts {
            let at = match (stored.construction, packet) {
                (0, Some(packet)) if packet.item == stored.id => At::Media(packet.place),
                (0, _) => At::Media(media.place(*at, Some(*length)).ok_or(NOT_IN_MEDIA)?),
                (1, _) => {
                    let room = tables.data.map_or(0, |(from, to)| (to - from) as u64);
                    let fits = at.checked_add(*length).is_some_and(|end| end <= room);
                    At::Tables(fits.then_some(*at).ok_or(NOT_IN_MEDIA)?)
                }
                _ => return Err("an item is stored in a way that is not followed"),
            };
            pieces.push(Piece {
                index: *index,
                at,
                length: *length,
            });
        }
        found.push(Location {
            id: stored.id,
            construction: stored.construction,
            pieces,
        });
    }
    Ok(found)
}

/// The content of a film with zeros in the place of its positions.
fn without_numbers(bytes: &[u8], moov: &Head, film: &Film) -> [u8; 32] {
    let mut content = moov.content(bytes).to_vec();
    for (at, size, _) in &film.numbers {
        let place = at
            .checked_sub(moov.content)
            .and_then(|at| content.get_mut(at..at + size));
        if let Some(place) = place {
            place.fill(0);
        }
    }
    sha(&content)
}

/// The ID of a new item: the next one that names nothing. The inspector's own copy of the rule.
fn new_item(tables: &Tables, film: &Film) -> Option<u32> {
    let mut taken: BTreeSet<u32> = tables.others.iter().chain(&film.tracks).copied().collect();
    taken.extend(tables.references.iter().flat_map(|r| r.to.iter().chain([&r.from])));
    let items = tables.items.iter().map(|item| item.id);
    let highest = items.chain(tables.locations.iter().map(|stored| stored.id)).max()?;
    let id = (highest.checked_add(1)?..=u32::MAX).find(|id| !taken.contains(id))?;
    let sizes = tables.sizes;
    // Every item that a new packet describes has a lower ID.
    let is_small = u16::try_from(id).is_ok();
    let fits = (sizes.id == 4 || is_small)
        && (is_small || tables.wide_references || !tables.has_references)
        && sizes.length > 0
        && sizes.offset + sizes.base > 0;
    fits.then_some(id)
}

/// The EXIF block of the picture. Other programs read one that describes nothing as the picture's too.
fn read_exif(bytes: &[u8], tables: &Tables, structure: &mut HeicStructure) {
    let of_the_picture = |item: &&Item| {
        let is_its = tables.describes_nothing(item) || tables.describes(item, tables.primary);
        item.kind == *b"Exif" && !item.protected && is_its
    };
    let blocks: Vec<&Item> = tables.items.iter().filter(of_the_picture).collect();
    let Some(first) = blocks.first() else { return };
    let Some(data) = data_of(bytes, tables, first.id) else {
        return;
    };
    let Some(at) = tiff_start(&data) else { return };
    structure.exif = Some(jpeg::exif_facts(data.get(at..).unwrap_or(&[])));
    let stored = tables.location(first.id);
    let start = stored.and_then(|stored| tables.start_of(stored));
    let part = stored.and_then(|stored| stored.parts.first());
    if let (1, Some(start), Some((_, position, length))) = (blocks.len(), start, part)
        && at as u64 <= *length
    {
        // All of it is in the file, so the sum is a place there.
        structure.exif_at = Some(start + position + at as u64);
    }
}

/// Where the TIFF header of an EXIF item is: behind a number that says so, or where else programs put it.
fn tiff_start(data: &[u8]) -> Option<usize> {
    let is_header = |at: usize| {
        let header = data.get(at..).and_then(<[u8]>::first_chunk::<4>);
        header.is_some_and(|header| header == b"II*\0" || header == b"MM\0*")
    };
    let offset = data
        .first_chunk::<4>()
        .map(|offset| u32::from_be_bytes(*offset) as usize);
    let said = offset.and_then(|offset| offset.checked_add(4));
    let places = said.into_iter().chain([0, 6]);
    places.into_iter().find(|at| is_header(*at))
}

/// The data of an item, where all of it is there and is no more than is read.
fn data_of<'a>(bytes: &'a [u8], tables: &Tables, item: u32) -> Option<Cow<'a, [u8]>> {
    let stored = tables.location(item)?;
    let start = tables.start_of(stored)?;
    if stored.length() > PACKET as u64 {
        return None;
    }
    let part = |(_, at, length): &(u64, u64, u64)| {
        let from = usize::try_from(start.checked_add(*at)?).ok()?;
        bytes.get(from..from.checked_add(usize::try_from(*length).ok()?)?)
    };
    if let [one] = stored.parts.as_slice() {
        return part(one).map(Cow::Borrowed);
    }
    let parts: Option<Vec<&[u8]>> = stored.parts.iter().map(part).collect();
    Some(Cow::Owned(parts?.concat()))
}

// ---------------------------------------------------------------------------------------------
// What the display of the picture needs (SPEC.md §10.8, §11.2)

/// What the display of a HEIC needs to know of its picture before anything decodes it: its size, so that
/// FastTagger's own bounds come first (SPEC.md §14.1), how it is turned, and what is there of it besides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picture {
    /// Width and height of the primary picture as it is coded (`ispe`), before it is turned.
    pub size: (u32, u32),
    /// How it is turned and mirrored for display, in the order in which it is done.
    pub turns: Vec<Turn>,
    /// Its thumbnails (items with a `thmb` reference to it) that say their size.
    pub thumbnails: Vec<Thumbnail>,
    /// Its EXIF block, from the TIFF header on. Its orientation does not count for a HEIC: `turns` does.
    pub exif: Option<Vec<u8>>,
    /// Its colour profile (`colr` of the kind `prof` or `rICC`).
    pub icc: Option<Vec<u8>>,
}

/// A thumbnail of the picture: an item with a `thmb` reference to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thumbnail {
    pub item: u32,
    /// Width and height as it is coded (`ispe`), before it is turned.
    pub size: (u32, u32),
}

/// A transformation of a picture for display (ISO/IEC 23008-12, 6.5.10 and 6.5.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// So many quarter turns anticlockwise (`irot`).
    Anticlockwise(u8),
    /// Top and bottom change places (`imir` 0), or left and right do (`imir` 1). That is how libheif reads
    /// the field, and how WIC shows it (measured in a Windows VM).
    Mirror { left_right: bool },
}

impl Turn {
    /// The EXIF orientation (1 to 8) that does the same.
    pub fn orientation(self) -> u16 {
        match self {
            Turn::Anticlockwise(1) => 8,
            Turn::Anticlockwise(2) => 3,
            Turn::Anticlockwise(3) => 6,
            Turn::Anticlockwise(_) => 1,
            Turn::Mirror { left_right: true } => 2,
            Turn::Mirror { left_right: false } => 4,
        }
    }
}

impl Picture {
    /// Width and height as the picture is shown.
    pub fn shown_size(&self) -> (u32, u32) {
        let quarters = self
            .turns
            .iter()
            .filter(|turn| matches!(turn, Turn::Anticlockwise(1 | 3)));
        match quarters.count() % 2 {
            0 => self.size,
            _ => (self.size.1, self.size.0),
        }
    }
}

/// Reads what [`Picture`] holds. Reads nothing of the coded picture itself; a file whose tables cannot be read,
/// or whose picture has no size, is an error.
pub fn picture(bytes: &[u8]) -> Result<Picture, &'static str> {
    if !is_heic(bytes) {
        return Err("it does not start as a HEIC file does");
    }
    let (heads, _) = file_boxes(bytes)?;
    let metas: Vec<&Head> = heads.iter().filter(|head| head.is(b"meta")).collect();
    let [meta] = metas.as_slice() else {
        return Err("it has no metadata box, or more than one");
    };
    let (tables, parts) = tables(bytes, meta)?;
    let properties = match parts.iter().find(|part| part.is(b"iprp")) {
        Some(iprp) => properties(bytes, iprp)?,
        None => HashMap::new(),
    };
    let of = |item: u32| properties.get(&item).map(Vec::as_slice).unwrap_or_default();
    let extent = |item: u32| {
        let ispe = of(item).iter().find(|property| property.is(b"ispe"))?;
        let (_, mut numbers) = versioned(ispe.content(bytes))?;
        let size = (numbers.id(4)?, numbers.id(4)?);
        (size.0 > 0 && size.1 > 0).then_some(size)
    };
    let size = extent(tables.primary).ok_or("the size of its picture is not said")?;
    let mut turns = Vec::new();
    let mut icc = None;
    for property in of(tables.primary) {
        let first = property.content(bytes).first().copied();
        match (&property.kind, first) {
            (b"irot", Some(angle)) => turns.push(Turn::Anticlockwise(angle & 3)),
            (b"imir", Some(axis)) => turns.push(Turn::Mirror {
                left_right: axis & 1 == 1,
            }),
            (b"irot" | b"imir", None) => return Err("a turn of its picture cannot be read"),
            (b"colr", _) if icc.is_none() => {
                let content = property.content(bytes);
                if content.starts_with(b"prof") || content.starts_with(b"rICC") {
                    icc = content.get(4..).map(<[u8]>::to_vec);
                }
            }
            _ => {}
        }
    }
    let is_thumbnail = |reference: &&Reference| reference.kind == *b"thmb" && reference.to.contains(&tables.primary);
    let thumbnails = tables.references.iter().filter(is_thumbnail);
    let thumbnails = thumbnails.filter_map(|reference| {
        let size = extent(reference.from)?;
        Some(Thumbnail {
            item: reference.from,
            size,
        })
    });
    let thumbnails = thumbnails.collect();
    let of_the_picture = |item: &&Item| {
        let is_its = tables.describes_nothing(item) || tables.describes(item, tables.primary);
        item.kind == *b"Exif" && !item.protected && is_its
    };
    let exif = tables.items.iter().find(of_the_picture).and_then(|item| {
        let data = data_of(bytes, &tables, item.id)?;
        Some(data.get(tiff_start(&data)?..)?.to_vec())
    });
    Ok(Picture {
        size,
        turns,
        thumbnails,
        exif,
        icc,
    })
}

/// The properties that a reader must understand to show a picture (ISO/IEC 23008-12, 6.5 and 9.3.1): how it is
/// coded, and how it is turned and cut.
const ESSENTIAL: [&[u8; 4]; 4] = [b"hvcC", b"irot", b"imir", b"clap"];

/// A thumbnail of the file as a HEIC of its own whose picture it is: the file's `ftyp`, an entry for
/// the item, its properties in their order and its data, and nothing else. ImageIO decides itself whether it takes
/// the file's thumbnail or reduces the picture, and does not say which (on macOS it reduced the picture of a file
/// whose 64 × 48 thumbnail it was asked for): of this file it can show the thumbnail only. `None` where the item is
/// not one coded picture (`hvc1`) whose data is all there.
pub fn thumbnail_alone(bytes: &[u8], item: u32) -> Option<Vec<u8>> {
    let (heads, _) = file_boxes(bytes).ok()?;
    let ftyp = heads.first().filter(|head| head.is(b"ftyp"))?;
    let metas: Vec<&Head> = heads.iter().filter(|head| head.is(b"meta")).collect();
    let [meta] = metas.as_slice() else { return None };
    let (tables, parts) = tables(bytes, meta).ok()?;
    let entry = tables.items.iter().find(|entry| entry.id == item)?;
    if entry.kind != *b"hvc1" || entry.protected {
        return None;
    }
    let iprp = parts.iter().find(|part| part.is(b"iprp"))?;
    let all = properties(bytes, iprp).ok()?;
    let own = all.get(&item)?;
    let data = data_of(bytes, &tables, item)?;
    let property_boxes: Vec<&[u8]> = own
        .iter()
        .map(|property| bytes.get(property.start..property.end))
        .collect::<Option<_>>()?;
    // An association of `ipma` in one byte: the highest bit says that it is essential, the others which one it is.
    let associations: Vec<u8> = own
        .iter()
        .enumerate()
        .map(|(n, property)| {
            let index = u8::try_from(n + 1).ok().filter(|index| *index < 0x80)?;
            Some(index | if ESSENTIAL.contains(&&property.kind) { 0x80 } else { 0 })
        })
        .collect::<Option<_>>()?;
    let count = u8::try_from(associations.len()).ok()?;
    let length = u32::try_from(data.len()).ok()?;
    let full = |kind: &[u8; 4], content: &[u8]| made_box(kind, &[&[0; 4], content]);
    let hdlr = full(b"hdlr", &[&[0; 4][..], b"pict", &[0; 12], &[0]].concat());
    let pitm = full(b"pitm", &[0, 1]);
    let infe = made_box(b"infe", &[&[2, 0, 0, 0], &[0, 1, 0, 0], b"hvc1", &[0]]);
    let iinf = full(b"iinf", &[&[0, 1][..], &infe].concat());
    let ipco = made_box(b"ipco", &property_boxes);
    let ipma = full(
        b"ipma",
        &[&1u32.to_be_bytes()[..], &[0, 1, count], &associations].concat(),
    );
    let iprp = made_box(b"iprp", &[&ipco, &ipma]);
    // Version 0, positions and lengths in four bytes, no base: item 1 in this file, in one part, in `mdat`.
    let iloc = |offset: u32| {
        let fields = [
            &[0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1][..],
            &offset.to_be_bytes(),
            &length.to_be_bytes(),
        ];
        full(b"iloc", &fields.concat())
    };
    let meta = |offset: u32| made_box(b"meta", &[&[0; 4], &hdlr, &pitm, &iinf, &iloc(offset), &iprp]);
    let ftyp = bytes.get(ftyp.start..ftyp.end)?;
    // The tables have the same length whatever the position says; the data comes behind the head of `mdat`.
    let offset = u32::try_from(ftyp.len() + meta(0).len() + 8).ok()?;
    Some([ftyp, &meta(offset), &made_box(b"mdat", &[&data[..]])].concat())
}

/// The properties of each item (`ipco`, `ipma`), in the order in which they are given.
fn properties(bytes: &[u8], iprp: &Head) -> Result<HashMap<u32, Vec<Head>>, &'static str> {
    let parts = boxes(bytes, iprp.content, iprp.end).ok_or(UNREADABLE)?;
    let containers: Vec<&Head> = parts.iter().filter(|part| part.is(b"ipco")).collect();
    let [container] = containers.as_slice() else {
        return Err(MISSING);
    };
    let all = boxes(bytes, container.content, container.end).ok_or(UNREADABLE)?;
    let mut properties: HashMap<u32, Vec<Head>> = HashMap::new();
    let (mut entries, mut associated) = (0, 0);
    for ipma in parts.iter().filter(|part| part.is(b"ipma")) {
        let content = ipma.content(bytes);
        let flags = content.get(3).copied().ok_or(UNREADABLE)?;
        let (version, mut numbers) = versioned(content).ok_or(UNREADABLE)?;
        let count = numbers.next(4).ok_or(UNREADABLE)?;
        entries += count;
        if entries > ITEMS as u64 {
            return Err(TOO_MANY);
        }
        for _ in 0..count {
            let item = numbers.id(if version < 1 { 2 } else { 4 }).ok_or(UNREADABLE)?;
            let associations = numbers.next(1).ok_or(UNREADABLE)?;
            associated += associations;
            if associated > REFERRED as u64 {
                return Err(TOO_MANY);
            }
            let found = properties.entry(item).or_default();
            for _ in 0..associations {
                // The highest bit says whether the property is essential, the others which one it is (from 1).
                let index = match flags & 1 {
                    1 => numbers.next(2).ok_or(UNREADABLE)? & 0x7fff,
                    _ => numbers.next(1).ok_or(UNREADABLE)? & 0x7f,
                };
                let Some(at) = index.checked_sub(1) else { continue };
                let property = all.get(usize::try_from(at).unwrap_or(usize::MAX)).ok_or(UNREADABLE)?;
                found.push(*property);
            }
        }
        if !numbers.0.is_empty() {
            return Err(UNREADABLE);
        }
    }
    Ok(properties)
}

// ---------------------------------------------------------------------------------------------
// What may hold a position that is not followed (SPEC.md §6.5, and the search of §6.3 rule 3)

/// Behind the last byte that an edit of the packet leaves where it is: what is in front of the packet, or of the new
/// one and of the new entries in the tables. One without bytes is put in front of what is at its place.
fn edit_of_packet(heads: &[Head], structure: &HeicStructure) -> u64 {
    match &structure.packet {
        Some(packet) if packet.length == 0 => packet.start.saturating_sub(1),
        Some(packet) => packet.start,
        None => {
            let media = heads
                .iter()
                .find(|head| head.is(b"mdat"))
                .map(|media| media.content - 1);
            let tables = heads.iter().find(|head| head.is(b"meta")).map(|meta| meta.content);
            media.into_iter().chain(tables).min().unwrap_or(0) as u64
        }
    }
}

/// What holds a number that is the position of something that an edit moves, which changes nothing in front of
/// `edit`: a maker note, boxes and items of unknown kinds. 32-bit numbers in either byte order, at every byte; a
/// 64-bit one holds such a number.
fn held_positions(
    bytes: &[u8],
    heads: &[Head],
    parts: &[Head],
    tables: &Tables,
    film: &Film,
    structure: &HeicStructure,
    edit: u64,
) -> Vec<String> {
    const BOX: &str = "a box of an unknown kind";
    const ITEM: &str = "an item of an unknown kind";
    const NOTE: &str = "the maker note of its EXIF block";
    let is_known = |head: &&Head| {
        let content = head.content(bytes);
        WITHOUT_POSITIONS.contains(&&head.kind) || (head.is(b"uuid") && content.starts_with(&CREDENTIALS))
    };
    let unknown_boxes = heads.iter().filter(|head| !is_known(head));
    let unknown_parts = parts.iter().filter(|part| !OF_META.contains(&&part.kind));
    let unknown_boxes: Vec<&Head> = unknown_boxes.chain(unknown_parts).collect();
    let is_unknown = |item: &&Item| !PICTURES.contains(&&item.kind) && item.kind != *b"Exif" && !item.is_packet();
    let unknown_items: Vec<&Item> = tables.items.iter().filter(is_unknown).collect();
    let may_have_a_note = structure.exif.as_ref().is_some_and(ExifInfo::may_have_a_maker_note);
    let blocks = tables
        .items
        .iter()
        .filter(|item| item.kind == *b"Exif" && may_have_a_note);
    let blocks: Vec<&Item> = blocks.collect();
    if unknown_boxes.is_empty() && unknown_items.is_empty() && blocks.is_empty() {
        return Vec::new();
    }
    // The places that a number may lead to: the boxes of the file, the data of the items and of a film, and the
    // end. What is inside of the tables is found by them alone.
    let mut positions: Vec<u64> = vec![bytes.len() as u64];
    for head in heads {
        positions.extend([head.start as u64, head.content as u64, head.end as u64]);
    }
    let in_media = tables.locations.iter().filter(|stored| stored.construction == 0);
    positions.extend(in_media.flat_map(|stored| stored.parts.iter().map(|(_, at, _)| *at)));
    for (at, size, _) in &film.numbers {
        positions.extend(Numbers(bytes.get(*at..).unwrap_or(&[])).next(*size));
    }
    let moved = Positions::new(positions.into_iter().filter(|position| *position > edit));
    let mut left = SEARCHED as u64;
    // What is too much to look at may hold one.
    let mut may_look_at = |length: u64| {
        let rest = left.checked_sub(length);
        left = rest.unwrap_or(left);
        rest.is_some()
    };
    let in_boxes = unknown_boxes.into_iter().any(|head| {
        let content = head.content(bytes);
        !may_look_at(content.len() as u64) || moved.are_in(content, &[0])
    });
    let mut in_item = |item: &Item, is_in: &dyn Fn(&[u8]) -> bool| {
        // An item without data holds nothing, and one whose data is not found may hold anything.
        let Some(stored) = tables.location(item.id) else {
            return false;
        };
        let data = may_look_at(stored.length())
            .then(|| data_of(bytes, tables, item.id))
            .flatten();
        data.is_none_or(|data| is_in(&data))
    };
    let in_items = unknown_items
        .into_iter()
        .any(|item| in_item(item, &|data| moved.are_in(data, &[0])));
    let in_notes = blocks
        .into_iter()
        .any(|item| in_item(item, &|data| is_in_note(data, &moved)));
    let found = [(BOX, in_boxes), (ITEM, in_items), (NOTE, in_notes)];
    let found = found.into_iter().filter(|(_, is_hit)| *is_hit);
    found.map(|(name, _)| name.to_string()).collect()
}

/// Whether the maker note of an EXIF item holds one of these positions. The type and the count of the entries of a
/// directory are none. Where the block does not say for certain where the note is, all of it is looked at.
fn is_in_note(data: &[u8], moved: &Positions) -> bool {
    let tiff = data.get(tiff_start(data).unwrap_or(0)..).unwrap_or(&[]);
    let facts = jpeg::exif_facts(tiff);
    let note = facts
        .maker_note
        .filter(|_| facts.understood)
        .and_then(|(from, length, _)| {
            let from = usize::try_from(from).ok()?;
            Some(from..from.checked_add(usize::try_from(length).ok()?)?)
        });
    let skipped = jpeg::entry_numbers(tiff, 0);
    let mut places = note.unwrap_or(0..tiff.len());
    places.any(|at| {
        let number = tiff.get(at..at + 4).filter(|_| skipped.binary_search(&at).is_err());
        number.is_some_and(|number| moved.are_in(number, &[0]))
    })
}

// ---------------------------------------------------------------------------------------------
// The answers

impl HeicStructure {
    /// Whether the picture has a packet with something in it.
    pub fn has_xmp(&self) -> bool {
        self.packet.as_ref().is_some_and(|packet| packet.length > 0)
    }

    /// Why no edit of this file can be verified, whatever the edit is. `None` when the structure itself
    /// allows an edit.
    pub fn refusal(&self) -> Option<Refusal> {
        let reason = if let Some(problem) = self.problems.first() {
            format!("the file's structure is not fully understood ({problem})")
        } else if self.packets > 1 {
            "the file has more than one XMP packet".to_string()
        } else {
            // Nothing else can be edited in a HEIC.
            self.xmp_problem?.to_string()
        };
        Some(Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only: {reason}."),
        ))
    }

    /// Why a write that changes `containers` cannot be verified for this file: [`HeicStructure::refusal`],
    /// and the rules of the operation.
    pub fn refusal_for(&self, containers: &[Container]) -> Option<Refusal> {
        if let Some(refusal) = self.refusal() {
            return Some(refusal);
        }
        // A field's IPTC:Keywords and IPTC:Caption-Abstract are XMP here (plan::in_xmp_instead); what is left is
        // another IPTC tag. Staging refuses such a field already (plan::FieldDefinition::refusal_in); this is
        // the defence of the write.
        if containers.contains(&Container::Iptc) {
            return Some(no_place_for_iptc());
        }
        let reason = if containers.contains(&Container::Exif) {
            // A HEIC's orientation is the turn of its picture (`irot`, `imir`), never its EXIF orientation.
            "FastTagger does not write the EXIF block of a HEIC"
        } else {
            self.turn_problem
                .filter(|_| containers.contains(&Container::ItemProperties))?
        };
        Some(Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only for this edit: {reason}."),
        ))
    }

    /// What an edit of `containers` may make wrong although it changes no byte of it (SPEC.md §6.5): said
    /// in the review, before the write.
    pub fn risks_for(&self, containers: &[Container]) -> Vec<Risk> {
        let (packet, turn) = (
            containers.contains(&Container::Xmp),
            containers.contains(&Container::ItemProperties),
        );
        let mut held: Vec<String> = Vec::new();
        let searched = [
            (packet, &self.may_hold_positions),
            (turn, &self.may_hold_positions_of_turn),
        ];
        for (_, found) in searched.into_iter().filter(|(is_edited, _)| *is_edited) {
            held.extend(
                found
                    .iter()
                    .filter(|what| !held.contains(what))
                    .cloned()
                    .collect::<Vec<_>>(),
            );
        }
        let credentials = self.has_credentials.then_some(Risk::ContentCredentials);
        let credentials = credentials.filter(|_| packet || turn);
        credentials
            .into_iter()
            .chain(held.into_iter().map(Risk::MayHoldPosition))
            .collect()
    }

    /// The tone-mapped pictures that are made of the primary one.
    fn tone_mapped(&self) -> BTreeSet<u32> {
        let made_of_it = self
            .references
            .iter()
            .filter(|r| r.kind == *b"dimg" && r.to.contains(&self.primary));
        let made_of_it: BTreeSet<u32> = made_of_it.map(|reference| reference.from).collect();
        let items = self.items.iter().filter(|item| item.kind == *b"tmap");
        items.map(|item| item.id).filter(|id| made_of_it.contains(id)).collect()
    }
}

/// Why an IPTC tag cannot be written in a HEIC, at staging and at the write (SPEC.md §6.5): the format has no place
/// for an IPTC block. The IPTC tags with an XMP tag in their place ([`crate::plan::in_xmp_instead`]) are not refused.
pub fn no_place_for_iptc() -> Refusal {
    let reason = "a HEIC file has no place for IPTC tags. A field with an XMP tag can be edited";
    Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only for this edit: {reason}."),
    )
}

/// How far the EXIF block moved, where each file has exactly one.
pub fn moved_exif(source: &HeicStructure, prepared: &HeicStructure) -> i64 {
    let place = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
    let both = source.exif_at.zip(prepared.exif_at);
    both.map_or(0, |(before, after)| place(after).saturating_sub(place(before)))
}

// ---------------------------------------------------------------------------------------------
// The comparison

/// A box with a version of 0, these flags and this content.
fn made_box(kind: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    let length = u32::try_from(content.len() + 8).unwrap_or(u32::MAX);
    [&length.to_be_bytes(), &kind[..], &content].concat()
}

fn number(value: u32, size: usize) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    match size {
        2 => bytes.get(2..).unwrap_or(&[]).to_vec(),
        _ => bytes.to_vec(),
    }
}

/// Compares a prepared file with its source (SPEC.md §9.3), as [`jpeg::compare`] does for a JPEG.
/// Every byte of the prepared file is one of these: a byte of the source in its order; a byte of the packet; a
/// field of a position, which leads where it led; a length or a count that says what there is (else the file
/// could not be read at all); or a byte of the three entries of a new packet, which are exactly those that
/// belong there. Returns what was violated.
pub fn compare(source: &HeicStructure, prepared: &HeicStructure, changed: &[Container]) -> Vec<String> {
    let mut violations = Vec::new();
    for problem in &prepared.problems {
        violations.push(format!("the prepared file's structure is not understood: {problem}"));
    }
    if let Some(refusal) = prepared.refusal() {
        violations.push(format!(
            "the prepared file has a structure that is itself read-only: {}",
            refusal.message
        ));
    }
    if !violations.is_empty() {
        return violations;
    }
    let may_edit = changed.contains(&Container::Xmp);
    let mut violation = |text: &str| violations.push(text.to_string());
    // The boxes of the file.
    let kept = |boxes: &[HeicBox]| -> Vec<([u8; 4], Form, [u8; 32])> {
        boxes.iter().map(|one| (one.kind, one.form, one.sha256)).collect()
    };
    if kept(&source.boxes) != kept(&prepared.boxes) {
        violation("a box outside the edit changed, moved, or was added or removed, or the media data did");
    }
    if source.zeros_behind != prepared.zeros_behind {
        violation("the zeros behind the last box changed");
    }
    // The packet.
    let is_new = source.packet.is_none() && prepared.packet.is_some();
    let first = Place { media: 0, at: 0 };
    match (&source.packet, &prepared.packet) {
        (None, None) => {}
        (Some(_), None) => violation("the item of the XMP packet was removed"),
        (None, Some(new)) => {
            if !may_edit || Some(new.item) != source.new_item || new.place != first || new.deflated {
                violation("the new XMP packet is not where it must be");
            }
        }
        (Some(old), Some(new)) => {
            let is_same = old.sha256 == new.sha256 && old.length == new.length;
            let is_the_one = (old.item, old.deflated) == (new.item, new.deflated);
            let is_emptied = new.length == 0 && !is_same;
            if !is_the_one || new.place != old.place || is_emptied || !(may_edit || is_same) {
                violation("the XMP packet is not where it must be");
            }
        }
    }
    // The tables: the box of the references may be new.
    let mut expected = kept(&source.meta);
    let is_iref = |one: &([u8; 4], Form, [u8; 32])| one.0 == *b"iref";
    if is_new && !expected.iter().any(is_iref) {
        let wide = prepared.wide_references;
        let place = expected.iter().position(|one| one.0 == *b"iinf").map_or(0, |at| at + 1);
        expected.insert(place, (*b"iref", Form::Short, sha(&[u8::from(wide), 0, 0, 0])));
        let id = prepared.packet.as_ref().map_or(0, |packet| packet.item);
        if wide != (u16::try_from(id.max(source.primary)).is_err()) {
            violation("the new table of references is not made as it must be");
        }
    }
    if kept(&prepared.meta) != expected {
        violation("a box of the tables changed, moved, or was added or removed");
    }
    if source.primary != prepared.primary {
        violation("another item is the picture of the file");
    }
    // The properties of the items, which a turn may change. What it changes in them is held to the turn by
    // compare_inside.
    let (turned, tone_maps): (&[u32], &[u32]) = match changed.contains(&Container::ItemProperties) {
        true => (&source.turned, &source.tone_maps),
        false => (&[], &[]),
    };
    match (&source.item_properties, &prepared.item_properties) {
        (None, None) => {}
        (Some(before), Some(after)) => {
            for found in compare_properties(before, after, turned, tone_maps) {
                violation(found);
            }
        }
        _ => violation("the item properties could be read before and not now, or the other way"),
    }
    // The entries of the tables: all that were there, in their order, and behind them those of a new packet.
    let (items, new_items) = split(&prepared.items, source.items.len());
    let (references, new_references) = split(&prepared.references, source.references.len());
    let (locations, new_locations) = split(&prepared.locations, source.locations.len());
    if items != source.items || references != source.references {
        violation("an entry of the tables outside the edit changed, moved, or was removed");
    }
    let packet = source.packet.as_ref().map(|packet| packet.item);
    let same_places = source.locations.len() == locations.len()
        && source.locations.iter().zip(locations).all(|(old, new)| match packet {
            // Its place and its length are those of the packet, which are looked at above.
            Some(packet) if old.id == packet => {
                let rest = |l: &Location| -> Vec<u64> { l.pieces.iter().map(|piece| piece.index).collect() };
                (new.id, new.construction) == (old.id, old.construction) && rest(new) == rest(old)
            }
            _ => old == new,
        });
    if !same_places {
        violation("the data of an item is no longer where its entry leads to");
    }
    if source.film != prepared.film {
        violation("a position in the film no longer leads to its data");
    }
    if is_new {
        let new = prepared.packet.as_ref().map(|packet| (packet.item, packet.length));
        let (id, length) = new.unwrap_or_default();
        let infe = infe(id);
        let mut about = vec![source.primary];
        about.extend(source.tone_mapped());
        let cdsc = cdsc(id, &about, prepared.wide_references);
        let is_item = matches!(new_items, [one] if one.sha256 == sha(&infe));
        let is_reference = matches!(new_references, [one] if one.sha256 == sha(&cdsc));
        let is_location = matches!(new_locations, [one] if one.id == id && one.construction == 0
            && matches!(&one.pieces[..], [piece] if piece.index == 0 && piece.length == length));
        if !(is_item && is_reference && is_location) {
            violation("the entries of the new XMP packet are not made as they must be");
        }
    } else if !(new_items.is_empty() && new_references.is_empty() && new_locations.is_empty()) {
        violation("an entry was added to the tables");
    }
    violations
}

/// The first `at` of a list, and the rest.
fn split<T>(list: &[T], at: usize) -> (&[T], &[T]) {
    list.split_at_checked(at).unwrap_or((list, &[]))
}

/// A rotation as FastTagger makes one, with the two bits of its angle cleared: a box of nine bytes.
fn new_rotation() -> [u8; 32] {
    sha(&made_box(b"irot", &[&[0]]))
}

/// A size as FastTagger makes one, without its width and height: a box of twenty bytes, of version 0.
fn new_size() -> [u8; 32] {
    sha(&made_box(b"ispe", &[&[0; 12]]))
}

/// Compares the properties of the items and their associations (SPEC.md §9.3). Each stays as it was, but
/// where a turn turns these items: the angle of a rotation that only turned ones have may
/// change; new rotations may follow the others, each had by some of them alone; and each of them may have another
/// rotation, or a new one in front of its mirror (or last) where it had none. The width and the height of a size that
/// only the tone-mapped pictures of turned ones have may change, new sizes that only they have may follow, and each of
/// them may have another size in the place of its one. Which angle and size each has is held to the turn by
/// [`compare_inside`].
fn compare_properties(
    before: &ItemProperties,
    after: &ItemProperties,
    turned: &[u32],
    tone_maps: &[u32],
) -> Vec<&'static str> {
    let mut violations = Vec::new();
    if (before.tables, before.most) != (after.tables, after.most) {
        violations.push("the tables of the item properties changed");
    }
    // Who has which property, by its number.
    let (users_before, users_after) = (before.users(), after.users());
    let users = |of: &HashMap<u16, Vec<u32>>, number: usize| -> Vec<u32> {
        let number = u16::try_from(number).ok();
        number.and_then(|number| of.get(&number)).cloned().unwrap_or_default()
    };
    let turned: BTreeSet<u32> = turned.iter().copied().collect();
    let is_turned_alone = |users: &[u32]| !users.is_empty() && users.iter().all(|user| turned.contains(user));
    let tone_maps: BTreeSet<u32> = tone_maps.iter().copied().collect();
    let is_toned_alone = |users: &[u32]| !users.is_empty() && users.iter().all(|user| tone_maps.contains(user));
    let (kept, new) = split(&after.properties, before.properties.len());
    let same_kinds = kept.len() == before.properties.len()
        && before
            .properties
            .iter()
            .zip(kept)
            .all(|(old, now)| (old.kind, old.sha256) == (now.kind, now.sha256));
    if !same_kinds {
        violations.push("a property of the items changed, or was removed");
    }
    for (number, (old, now)) in before.properties.iter().zip(kept).enumerate() {
        if old.value != now.value && !is_turned_alone(&users(&users_before, number + 1)) {
            violations.push("a property of the items changed that is not one of the turned pictures alone");
        }
        if old.extent != now.extent && !is_toned_alone(&users(&users_before, number + 1)) {
            violations
                .push("a size of the items changed that is not one of the tone-mapped pictures of turned ones alone");
        }
    }
    let (new_rotation, new_size) = (new_rotation(), new_size());
    for (number, now) in new.iter().enumerate() {
        let users = users(&users_after, before.properties.len() + number + 1);
        let is_rotation = now.kind == *b"irot" && now.sha256 == new_rotation && now.value.is_some_and(|v| v <= 3);
        let is_size = now.kind == *b"ispe" && now.sha256 == new_size && now.extent.is_some();
        let fits = (is_rotation && is_turned_alone(&users)) || (is_size && is_toned_alone(&users));
        if turned.is_empty() || !fits {
            violations.push(
                "a new property of the items is neither a rotation of turned pictures alone nor a size of their tone-mapped pictures alone",
            );
        }
    }
    let kind_after = |number: u16| {
        let at = usize::from(number).checked_sub(1);
        at.and_then(|at| after.properties.get(at)).map(|property| property.kind)
    };
    let is_rotation = |number: u16| kind_after(number) == Some(*b"irot");
    let kind_before = |number: u16| {
        let at = usize::from(number).checked_sub(1);
        at.and_then(|at| before.properties.get(at))
            .map(|property| property.kind)
    };
    let entries = before.associated.len() == after.associated.len();
    let mut same_entries = entries;
    for (old, now) in before.associated.iter().zip(&after.associated) {
        if (old.table, old.item) != (now.table, now.item) {
            same_entries = false;
            continue;
        }
        if old.properties == now.properties {
            continue;
        }
        // Another size in the place of the one that it had, as essential as that.
        if tone_maps.contains(&old.item) {
            let is_size = |kind: Option<[u8; 4]>| kind == Some(*b"ispe");
            let mut pairs = old.properties.iter().zip(&now.properties);
            let changed = pairs.clone().filter(|(o, n)| o != n).count();
            let fits = old.properties.len() == now.properties.len()
                && changed == 1
                && pairs.all(|(o, n)| o == n || (is_size(kind_before(o.0)) && is_size(kind_after(n.0)) && o.1 == n.1));
            same_entries &= fits;
            continue;
        }
        if !turned.contains(&old.item) {
            same_entries = false;
            continue;
        }
        let rotations = |list: &[(u16, bool)]| -> Vec<usize> {
            let found = list
                .iter()
                .enumerate()
                .filter(|(_, (n, _))| kind_before(*n) == Some(*b"irot"));
            found.map(|(at, _)| at).collect()
        };
        let had = rotations(&old.properties);
        let fits = match had.as_slice() {
            // Another rotation in the place of the one that it had, as essential as that.
            [at] => {
                let mut pairs = old.properties.iter().zip(&now.properties).enumerate();
                old.properties.len() == now.properties.len()
                    && pairs.all(|(k, (o, n))| match k == *at {
                        true => o.1 == n.1 && is_rotation(n.0),
                        false => o == n,
                    })
            }
            // A new rotation, essential, in front of its mirror or last.
            [] => {
                let mirror = old
                    .properties
                    .iter()
                    .position(|(n, _)| kind_before(*n) == Some(*b"imir"));
                let place = mirror.unwrap_or(old.properties.len());
                let mut expected = old.properties.clone();
                let inserted = now.properties.get(place).copied();
                match inserted {
                    Some((number, true)) if is_rotation(number) => {
                        expected.insert(place, (number, true));
                        expected == now.properties
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !fits {
            same_entries = false;
        }
    }
    if !same_entries {
        violations
            .push("an entry of the associations of the item properties changed otherwise than a turn may change it");
    }
    violations.dedup();
    violations
}

/// The angle of a rotation after a turn of the picture by `quarters` clockwise: a mirror behind it turns it the
/// other way.
fn turned_angle(angle: u8, mirrored: bool, quarters: u8) -> u8 {
    match mirrored {
        true => (angle + quarters) % 4,
        false => (angle + 4 - quarters % 4) % 4,
    }
}

/// Holds the turns of the items of a prepared file to the turn of the footprint: the picture
/// has the rotation that the effect says, which turns it by so many quarters; each other item that turns with it is
/// turned by as many; every other item is turned as it was; and a tone-mapped picture of turned ones has the size
/// that they are shown in now, its width and height in each other's place after a turn by a quarter.
fn compare_turn(source: &HeicStructure, prepared: &HeicStructure, effect: &Effect) -> Vec<String> {
    let mut violations = Vec::new();
    let (Some(before), Some(after)) = (&source.item_properties, &prepared.item_properties) else {
        return vec!["the turn cannot be compared: the item properties cannot be read".to_string()];
    };
    let number = |values: Option<&Vec<String>>| -> Option<Option<u8>> {
        match values.map(Vec::as_slice) {
            None => Some(None),
            Some([one]) => one.parse::<u8>().ok().filter(|angle| *angle <= 3).map(Some),
            Some(_) => None,
        }
    };
    let is_rotation = effect.tag.group == "QuickTime" && effect.tag.name == "Rotation";
    let (Some(planned_before), Some(Some(angle)), true) = (
        number(effect.before.as_ref()),
        number(effect.value.as_ref()),
        is_rotation,
    ) else {
        return vec![format!("the turn {} cannot be compared", effect.tag)];
    };
    let (entries_before, entries_after) = (before.entries(), after.entries());
    let turned: BTreeSet<u32> = source.turned.iter().copied().collect();
    let Some(picture) = before.turns_of(&entries_before, source.primary) else {
        return vec!["the turn cannot be compared: the picture's turns cannot be read".to_string()];
    };
    let rotation = |turns: &[([u8; 4], u8)]| turns.iter().find(|(kind, _)| kind == b"irot").map(|(_, angle)| *angle);
    let is_mirrored = |turns: &[([u8; 4], u8)]| turns.iter().any(|(kind, _)| kind == b"imir");
    if rotation(&picture) != planned_before {
        violations.push("the turn was planned on another rotation than the picture has".to_string());
    }
    let now = rotation(&picture).unwrap_or(0);
    let quarters = match is_mirrored(&picture) {
        true => (angle + 4 - now) % 4,
        false => (now + 4 - angle) % 4,
    };
    for entry in &before.associated {
        let Some(old) = before.turns_of(&entries_before, entry.item) else {
            continue;
        };
        let mut expected = old.clone();
        if turned.contains(&entry.item) {
            let angle = turned_angle(rotation(&old).unwrap_or(0), is_mirrored(&old), quarters);
            match expected.iter_mut().find(|(kind, _)| kind == b"irot") {
                Some((_, had)) => *had = angle,
                None if angle == 0 => {}
                None => {
                    let place = expected.iter().position(|(kind, _)| kind == b"imir");
                    expected.insert(place.unwrap_or(expected.len()), (*b"irot", angle));
                }
            }
        }
        if after.turns_of(&entries_after, entry.item) != Some(expected) {
            violations.push(match turned.contains(&entry.item) {
                true => "a picture of the file is not turned as the turn says".to_string(),
                false => "a picture that the turn does not turn is turned otherwise".to_string(),
            });
        }
    }
    for toned in &source.tone_maps {
        let size = before.extent_of(&entries_before, *toned).flatten();
        let expected = size.map(|(width, height)| match quarters % 2 {
            1 => (height, width),
            _ => (width, height),
        });
        if expected.is_none() || after.extent_of(&entries_after, *toned) != Some(expected) {
            violations
                .push("a tone-mapped picture does not have the size that the turn gives its pictures".to_string());
        }
    }
    violations.sort();
    violations.dedup();
    violations
}

/// The entry of a new packet in the table of items: hidden, without a name.
fn infe(id: u32) -> Vec<u8> {
    let (version, size) = match u16::try_from(id) {
        Ok(_) => (2, 2),
        Err(_) => (3, 4),
    };
    let fields = [&number(id, size)[..], &[0, 0], b"mime", &[0], XMP_TYPE, &[0]].concat();
    made_box(b"infe", &[&[version, 0, 0, 1], &fields])
}

/// What a new packet describes.
fn cdsc(id: u32, about: &[u32], wide: bool) -> Vec<u8> {
    let size = if wide { 4 } else { 2 };
    let to: Vec<u8> = about.iter().flat_map(|id| number(*id, size)).collect();
    let count = u16::try_from(about.len()).unwrap_or(u16::MAX).to_be_bytes();
    made_box(b"cdsc", &[&number(id, size), &count, &to])
}

/// The text of the packet. `None` where there is none, or one without bytes.
fn text_of<'a>((structure, bytes): (&HeicStructure, &'a [u8])) -> Result<Option<Cow<'a, [u8]>>, &'static str> {
    let Some(packet) = structure.packet.as_ref().filter(|packet| packet.length > 0) else {
        return Ok(None);
    };
    let stored = usize::try_from(packet.start).ok().and_then(|from| {
        let to = from.checked_add(usize::try_from(packet.length).ok()?)?;
        bytes.get(from..to)
    });
    let stored = stored.unwrap_or(&[]);
    let text = match packet.deflated {
        false => Cow::Borrowed(stored),
        true => {
            let mut text = Vec::new();
            let mut decoder = ZlibDecoder::new(stored).take(PACKET as u64 + 1);
            if decoder.read_to_end(&mut text).is_err() {
                return Err("its compressed data cannot be read");
            }
            // Nothing is behind the compressed data.
            if decoder.into_inner().total_in() != packet.length && text.len() <= PACKET {
                return Err("its compressed data does not end where it must");
            }
            Cow::Owned(text)
        }
    };
    match text.len() <= PACKET {
        true => Ok(Some(text)),
        false => Err("it is too large"),
    }
}

/// Compares the inside of the packet of a prepared file with the source (SPEC.md §9.3), with the
/// JpegInspector's reading of packets. It adds to [`compare`], which leaves the packet's own bytes out.
pub fn compare_inside(
    source: (&HeicStructure, &[u8]),
    prepared: (&HeicStructure, &[u8]),
    footprint: &Footprint,
) -> Vec<String> {
    let of = |container: Container| move |effect: &&Effect| effect.container == container;
    let others = footprint.effects.iter().filter(|effect| {
        let checked = [Container::Xmp, Container::ItemProperties];
        !checked.iter().any(|container| of(*container)(effect))
    });
    let mut violations: Vec<String> = others.map(jpeg::not_checkable).collect();
    let turns: Vec<&Effect> = footprint.effects.iter().filter(of(Container::ItemProperties)).collect();
    match turns.as_slice() {
        [] => {}
        [turn] => violations.extend(compare_turn(source.0, prepared.0, turn)),
        _ => violations.push("a HEIC is turned by one rotation of its picture, not by several".to_string()),
    }
    if footprint.renew_digest || footprint.declare_utf8 {
        violations.push("a HEIC file has no IPTC block".to_string());
    }
    let effects: Vec<&Effect> = footprint.effects.iter().filter(of(Container::Xmp)).collect();
    match (text_of(source), text_of(prepared)) {
        (Ok(before), Ok(after)) => {
            // An item without bytes stays one where the edit leaves nothing to write.
            if !(effects.is_empty() && before == after) {
                violations.extend(jpeg::compare_xmp(before.as_deref(), after.as_deref(), &effects));
            }
        }
        (Err(why), _) | (_, Err(why)) => violations.push(format!("the XMP packet cannot be compared: {why}")),
    }
    violations
}
