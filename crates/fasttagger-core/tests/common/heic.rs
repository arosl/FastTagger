//! The synthetic HEIC files of the tests, made by code (SPEC.md §17.8): the metadata
//! of the JPEG profiles in the items of a HEIC, the layouts that only a HEIC has, and random layouts. A picture
//! in them is a few bytes that nothing here decodes. Written from the box layouts of ISO/IEC 14496-12 and
//! 23008-12.
//!
//! The reader here ([`taken_apart`]) is a third one, for what the tests say about the files themselves: it shares
//! no code with the two of the library.

use super::Random;
use super::png::only_the_subject;
use super::profiles::{self, Profile};
use super::shadow::{Kind, Rule, Step, What};
use fasttagger_core::jpeg::{self, SegmentClass};
use fasttagger_core::model::{MetadataValue, TagId};
use fasttagger_core::synth;
use flate2::write::ZlibEncoder;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

// ---------------------------------------------------------------------------------------------
// Boxes

pub fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let length = u32::try_from(content.len() + 8).unwrap();
    [&length.to_be_bytes(), &kind[..], content].concat()
}

/// A box with its length in eight bytes.
fn boxed_long(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let length = content.len() as u64 + 16;
    [&1u32.to_be_bytes(), &kind[..], &length.to_be_bytes(), content].concat()
}

/// A box that reaches to the end of the file.
fn boxed_to_the_end(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    [&[0; 4], &kind[..], content].concat()
}

pub fn versioned(kind: &[u8; 4], version: u8, flags: u8, content: &[u8]) -> Vec<u8> {
    boxed(kind, &[&[version, 0, 0, flags], content].concat())
}

/// A number in so many bytes.
fn number(value: u64, width: usize) -> Vec<u8> {
    value.to_be_bytes()[8 - width..].to_vec()
}

fn id_bytes(id: u32, wide: bool) -> Vec<u8> {
    number(u64::from(id), if wide { 4 } else { 2 })
}

// ---------------------------------------------------------------------------------------------
// Items and layouts

#[derive(Debug, Clone)]
pub struct Item {
    pub id: u32,
    pub kind: [u8; 4],
    /// `None`: no entry in `iloc`.
    pub data: Option<Vec<u8>>,
    pub properties: Vec<Vec<u8>>,
    pub name: &'static str,
    pub mime: &'static str,
    pub coding: Option<&'static str>,
    pub hidden: bool,
    pub protection: u16,
    /// 0: in the media data. 1: in `idat`.
    pub method: u16,
    pub pieces: usize,
    pub other_file: bool,
    /// Its positions count from a base.
    pub based: bool,
}

impl Item {
    pub fn new(id: u32, kind: &[u8; 4], data: &[u8]) -> Item {
        Item {
            id,
            kind: *kind,
            data: Some(data.to_vec()),
            properties: Vec::new(),
            name: "",
            mime: "",
            coding: None,
            hidden: false,
            protection: 0,
            method: 0,
            pieces: 1,
            other_file: false,
            based: false,
        }
    }

    pub fn hidden(mut self) -> Item {
        self.hidden = true;
        self
    }

    pub fn in_tables(mut self) -> Item {
        self.method = 1;
        self
    }

    pub fn in_pieces(mut self, pieces: usize) -> Item {
        self.pieces = pieces;
        self
    }

    pub fn based(mut self) -> Item {
        self.based = true;
        self
    }
}

/// A picture that is coded, for nobody who would decode it.
pub fn coded(id: u32, seed: u8) -> Item {
    let data: Vec<u8> = (0..60 + u32::from(seed))
        .map(|n| ((n * 37) as u8) ^ seed.wrapping_mul(29) | 1)
        .collect();
    Item {
        properties: vec![hvcc(), extent(64, 64), depth()],
        ..Item::new(id, b"hvc1", &data)
    }
}

/// A picture that a decoder of the system decodes, with its configuration and its size.
pub fn decodable(id: u32, coded: &synth::Hevc) -> Item {
    Item {
        properties: vec![boxed(b"hvcC", coded.configuration), extent(coded.width, coded.height)],
        ..Item::new(id, b"hvc1", coded.data)
    }
}

/// The configuration of a decoder: the head of one for 8 bits a channel, and no parameter sets.
fn hvcc() -> Vec<u8> {
    let mut content = vec![
        1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 30, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8,
    ];
    content.extend([0, 0, 0x0f, 0]);
    boxed(b"hvcC", &content)
}

pub fn extent(width: u32, height: u32) -> Vec<u8> {
    versioned(b"ispe", 0, 0, &[width.to_be_bytes(), height.to_be_bytes()].concat())
}

fn depth() -> Vec<u8> {
    versioned(b"pixi", 0, 0, &[3, 8, 8, 8])
}

pub fn gain_map(id: u32, seed: u8) -> Item {
    let mut item = coded(id, seed).hidden();
    let role = versioned(b"auxC", 0, 0, b"urn:com:apple:photo:2020:aux:hdrgainmap\0");
    item.properties.push(role);
    item
}

/// The picture that is put together of tiles.
pub fn grid(id: u32, rows: u8, columns: u8) -> Item {
    let (width, height) = (u16::from(columns) * 64, u16::from(rows) * 64);
    let data = [
        &[0, 0, rows - 1, columns - 1][..],
        &width.to_be_bytes(),
        &height.to_be_bytes(),
    ]
    .concat();
    Item {
        properties: vec![
            extent(u32::from(width), u32::from(height)),
            depth(),
            boxed(b"irot", &[0]),
        ],
        ..Item::new(id, b"grid", &data).in_tables()
    }
}

/// The item with these rotations (`irot`, quarter turns anticlockwise) and mirrors (`imir`) behind its properties,
/// in this order. Two items with a turn of the same value share its box, as the layout puts each property once.
pub fn with_turns(mut item: Item, turns: &[(&[u8; 4], u8)]) -> Item {
    item.properties
        .extend(turns.iter().map(|(kind, value)| boxed(kind, &[*value])));
    item
}

/// A rotation or a mirror of an item: its kind, its byte, and whether it is essential.
pub type Turned = ([u8; 4], u8, bool);

/// A property of an item: its kind, its content, and whether it is essential.
type Own = ([u8; 4], Vec<u8>, bool);

/// Every item's rotations and mirrors in their order, and how many properties there are: read by the tests' own
/// reader of the properties (`ipco`, `ipma`).
pub fn turns(bytes: &[u8]) -> (BTreeMap<u32, Vec<Turned>>, usize) {
    let (all, count) = properties_of_items(bytes);
    let turns = all.into_iter().map(|(item, properties)| {
        let turns = properties
            .into_iter()
            .filter(|(kind, ..)| kind == b"irot" || kind == b"imir");
        let turns = turns.map(|(kind, content, essential)| {
            assert_eq!(content.len(), 1, "a turn of one byte");
            (kind, content[0], essential)
        });
        (item, turns.collect())
    });
    (turns.collect(), count)
}

/// Every item's size (`ispe`: width and height) where it has one, by the same reader.
pub fn sizes(bytes: &[u8]) -> BTreeMap<u32, (u32, u32)> {
    let (all, _) = properties_of_items(bytes);
    let size = |properties: Vec<Own>| {
        let sizes: Vec<Vec<u8>> = properties
            .into_iter()
            .filter(|(kind, ..)| kind == b"ispe")
            .map(|(_, content, _)| content)
            .collect();
        assert!(sizes.len() <= 1, "an item with two sizes");
        let one = sizes.first()?;
        let number = |at: usize| u32::from_be_bytes(one[at..at + 4].try_into().unwrap());
        Some((number(4), number(8)))
    };
    let found = all
        .into_iter()
        .filter_map(|(item, properties)| Some((item, size(properties)?)));
    found.collect()
}

/// Every item's properties in their order (kind, content, essential), and how many properties there are.
fn properties_of_items(bytes: &[u8]) -> (BTreeMap<u32, Vec<Own>>, usize) {
    let top = boxes_of(bytes, 0, bytes.len());
    let meta = top.iter().find(|(kind, ..)| kind == b"meta").expect("a metadata box");
    let parts = boxes_of(bytes, meta.2 + 4, meta.3);
    let iprp = parts
        .iter()
        .find(|(kind, ..)| kind == b"iprp")
        .expect("item properties");
    let inside = boxes_of(bytes, iprp.2, iprp.3);
    let ipco = inside
        .iter()
        .find(|(kind, ..)| kind == b"ipco")
        .expect("a table of properties");
    let properties = boxes_of(bytes, ipco.2, ipco.3);
    let mut found: BTreeMap<u32, Vec<Own>> = BTreeMap::new();
    for (_, _, at, end) in inside.iter().filter(|(kind, ..)| kind == b"ipma") {
        let (version, flags) = (bytes[*at], bytes[at + 3]);
        let mut numbers = Numbers(&bytes[at + 4..*end]);
        for _ in 0..numbers.next(4) {
            let item = numbers.next(if version == 0 { 2 } else { 4 }) as u32;
            let own = found.entry(item).or_default();
            for _ in 0..numbers.next(1) {
                let (number, essential) = match flags & 1 {
                    1 => {
                        let number = numbers.next(2);
                        (number & 0x7fff, number & 0x8000 != 0)
                    }
                    _ => {
                        let number = numbers.next(1);
                        (number & 0x7f, number & 0x80 != 0)
                    }
                };
                let (kind, _, inside, end) = properties[number - 1];
                own.push((kind, bytes[inside..end].to_vec(), essential));
            }
        }
    }
    (found, properties.len())
}

/// A picture of 2 × 3 labelled pixels, to see what turns and mirrors show: the tests' own model of what EXIF
/// orientations and the turns of a HEIC show.
type Pixels = Vec<Vec<u8>>;

fn pixels() -> Pixels {
    vec![vec![1, 2, 3], vec![4, 5, 6]]
}

fn anticlockwise(p: &Pixels) -> Pixels {
    let (height, width) = (p.len(), p[0].len());
    (0..width)
        .map(|i| (0..height).map(|j| p[j][width - 1 - i]).collect())
        .collect()
}

fn left_right(p: &Pixels) -> Pixels {
    p.iter().map(|row| row.iter().rev().copied().collect()).collect()
}

fn top_bottom(p: &Pixels) -> Pixels {
    p.iter().rev().cloned().collect()
}

/// What an EXIF orientation shows of the stored picture (TIFF 6.0).
fn as_exif_shows(orientation: u8, p: &Pixels) -> Pixels {
    let clockwise = |p: &Pixels| anticlockwise(&anticlockwise(&anticlockwise(p)));
    match orientation {
        1 => p.clone(),
        2 => left_right(p),
        3 => anticlockwise(&anticlockwise(p)),
        4 => top_bottom(p),
        5 => anticlockwise(&left_right(p)),
        6 => clockwise(p),
        7 => clockwise(&left_right(p)),
        8 => anticlockwise(p),
        _ => unreachable!("{orientation}"),
    }
}

/// What the turns of a HEIC's item show, in their order (ISO/IEC 23008-12: `irot` turns anticlockwise, `imir` 0
/// changes top and bottom, 1 left and right).
fn as_heic_shows(turns: &[([u8; 4], u8, bool)], p: &Pixels) -> Pixels {
    turns.iter().fold(p.clone(), |p, (kind, value, _)| match (kind, value) {
        (b"irot", quarters) => (0..*quarters).fold(p, |p, _| anticlockwise(&p)),
        (b"imir", 0) => top_bottom(&p),
        (b"imir", 1) => left_right(&p),
        other => unreachable!("{other:?}"),
    })
}

/// The EXIF orientation that shows the picture as these turns of a HEIC's item do.
pub fn shown(turns: &[([u8; 4], u8, bool)]) -> u8 {
    let found = (1..=8).find(|n| as_exif_shows(*n, &pixels()) == as_heic_shows(turns, &pixels()));
    found.expect("each turn and mirror is one of the eight")
}

/// What an orientation is after a turn: TIFF 6.0, clockwise 1 6 3 8 and the mirrored 2 7 4 5.
pub fn after(orientation: u8, turn: fasttagger_core::plan::Turn) -> u8 {
    use fasttagger_core::plan::Turn;
    let right = [(1, 6), (2, 7), (3, 8), (4, 5), (5, 2), (6, 3), (7, 4), (8, 1)];
    let found = match turn {
        Turn::Right => right.iter().find(|(from, _)| *from == orientation).map(|(_, to)| *to),
        Turn::Left => right.iter().find(|(_, to)| *to == orientation).map(|(from, _)| *from),
    };
    found.expect("one of the eight")
}

pub fn packet(id: u32, text: &[u8]) -> Item {
    Item {
        mime: "application/rdf+xml",
        ..Item::new(id, b"mime", text)
    }
}

pub fn xmp(id: u32, keywords: &[&str]) -> Item {
    packet(id, synth::xmp_packet(keywords).as_bytes())
}

pub fn compressed(text: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(text).unwrap();
    encoder.finish().unwrap()
}

pub fn deflated(id: u32, keywords: &[&str]) -> Item {
    Item {
        coding: Some("deflate"),
        ..packet(id, &compressed(synth::xmp_packet(keywords).as_bytes()))
    }
}

/// An EXIF item with the TIFF block of a segment of a JPEG.
pub fn exif_of(id: u32, segment: &[u8]) -> Item {
    Item::new(id, b"Exif", &[&6u32.to_be_bytes(), &segment[4..]].concat())
}

pub fn exif(id: u32) -> Item {
    exif_of(id, &synth::exif_segment(6, None).unwrap())
}

pub fn exif_with_note(id: u32, note: &[u8]) -> Item {
    exif_of(id, &synth::exif_maker_note_segment(note).unwrap())
}

/// How the media data's box says its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Short,
    Long,
    ToTheEnd,
}

/// What is at the top of the file: where the items' places are known, a box may hold them.
pub enum Top {
    Tables,
    Media,
    /// Another box of media data, with these bytes.
    MoreMedia(Vec<u8>),
    Bytes(Vec<u8>),
    /// A film whose one chunk is the first piece of this item: with 64-bit positions, and with an item of its own.
    Film(u32, bool, bool),
}

/// A HEIC to be laid out.
pub struct Layout {
    pub primary: u32,
    pub items: Vec<Item>,
    pub references: Vec<(&'static [u8; 4], u32, Vec<u32>)>,
    pub brands: Vec<&'static [u8; 4]>,
    pub top: Vec<Top>,
    pub iloc: u8,
    pub offset: usize,
    pub length: usize,
    pub base: usize,
    pub index: usize,
    pub wide_items: bool,
    pub wide_references: bool,
    pub wide_primary: bool,
    pub media: Length,
    /// The order of the items in the media data, where it is not that of the table.
    pub order: Vec<u32>,
    /// Bytes between the pieces of the items.
    pub gap: Vec<u8>,
    /// More boxes of the metadata box.
    pub extra: Vec<Vec<u8>>,
    /// The table of places is in front of that of the items.
    pub places_first: bool,
    pub zeros: usize,
    pub handler: &'static [u8; 4],
    /// The associations of the properties that a reader must understand are said to be essential, as phones write
    /// them (`hvcC`, `irot`, `imir`, `clap`).
    pub essential: bool,
}

impl Layout {
    pub fn new(primary: u32, items: Vec<Item>, references: Vec<(&'static [u8; 4], u32, Vec<u32>)>) -> Layout {
        Layout {
            primary,
            items,
            references,
            brands: vec![b"heic", b"mif1", b"heic"],
            top: vec![Top::Tables, Top::Media],
            iloc: 1,
            offset: 4,
            length: 4,
            base: 0,
            index: 0,
            wide_items: false,
            wide_references: false,
            wide_primary: false,
            media: Length::Short,
            order: Vec::new(),
            gap: Vec::new(),
            extra: Vec::new(),
            places_first: false,
            zeros: 0,
            handler: b"pict",
            essential: false,
        }
    }

    /// One picture (item 1) with more items beside it.
    pub fn simple(more: Vec<Item>, references: Vec<(&'static [u8; 4], u32, Vec<u32>)>) -> Layout {
        let items = [vec![coded(1, 1)], more].concat();
        Layout::new(1, items, references)
    }

    fn properties(&self) -> Vec<u8> {
        let mut all: Vec<&Vec<u8>> = Vec::new();
        let mut entries = Vec::new();
        for item in self.items.iter().filter(|item| !item.properties.is_empty()) {
            let mut entry = id_bytes(item.id, self.wide_items);
            entry.push(item.properties.len() as u8);
            for property in &item.properties {
                let place = all.iter().position(|known| *known == property).unwrap_or_else(|| {
                    all.push(property);
                    all.len() - 1
                });
                let is_essential = [b"hvcC", b"irot", b"imir", b"clap"].contains(&&property[4..8].try_into().unwrap());
                let mark = if self.essential && is_essential { 0x80 } else { 0 };
                entry.push((place as u8 + 1) | mark);
            }
            entries.push(entry);
        }
        let all: Vec<u8> = all.into_iter().flatten().copied().collect();
        let count = (entries.len() as u32).to_be_bytes();
        let ipma = [&count[..], &entries.concat()].concat();
        let ipma = versioned(b"ipma", u8::from(self.wide_items), 0, &ipma);
        boxed(b"iprp", &[boxed(b"ipco", &all), ipma].concat())
    }

    /// The metadata box, with the places of the items' pieces.
    fn tables(&self, places: &BTreeMap<u32, Vec<(usize, usize)>>) -> Vec<u8> {
        let mut entries = Vec::new();
        for item in &self.items {
            let wide = self.wide_items;
            let mut content = id_bytes(item.id, wide);
            content.extend(item.protection.to_be_bytes());
            content.extend(item.kind);
            content.extend(item.name.as_bytes());
            content.push(0);
            if &item.kind == b"mime" {
                content.extend(item.mime.as_bytes());
                content.push(0);
                if let Some(coding) = item.coding {
                    content.extend(coding.as_bytes());
                    content.push(0);
                }
            }
            if &item.kind == b"uri " {
                content.extend(b"urn:example\0");
            }
            let version = if wide { 3 } else { 2 };
            entries.extend(versioned(b"infe", version, u8::from(item.hidden), &content));
        }
        let count = number(self.items.len() as u64, if self.wide_items { 4 } else { 2 });
        let iinf = versioned(b"iinf", u8::from(self.wide_items), 0, &[count, entries].concat());

        let located: Vec<&Item> = self.items.iter().filter(|item| item.data.is_some()).collect();
        let wide = self.iloc == 2;
        let index = if self.iloc == 0 { 0 } else { self.index };
        let mut iloc = vec![(self.offset << 4 | self.length) as u8, (self.base << 4 | index) as u8];
        iloc.extend(id_bytes(located.len() as u32, wide));
        for item in located {
            iloc.extend(id_bytes(item.id, wide));
            if self.iloc > 0 {
                iloc.extend(item.method.to_be_bytes());
            }
            iloc.extend(u16::from(item.other_file).to_be_bytes());
            let nothing = vec![(0, 0); item.pieces];
            let pieces = places.get(&item.id).unwrap_or(&nothing);
            let lowest = pieces.iter().map(|(at, _)| *at).min().unwrap_or(0);
            let base = if self.base > 0 && item.based { lowest } else { 0 };
            iloc.extend(number(base as u64, self.base));
            iloc.extend((pieces.len() as u16).to_be_bytes());
            for (at, length) in pieces {
                iloc.extend(number(1, index));
                let offset = if self.offset == 0 { 0 } else { at - base };
                iloc.extend(number(offset as u64, self.offset));
                iloc.extend(number(*length as u64, self.length));
            }
        }
        let iloc = versioned(b"iloc", self.iloc, 0, &iloc);

        let mut links = Vec::new();
        for (kind, from, to) in &self.references {
            let mut content = id_bytes(*from, self.wide_references);
            content.extend((to.len() as u16).to_be_bytes());
            content.extend(to.iter().flat_map(|id| id_bytes(*id, self.wide_references)));
            links.extend(boxed(kind, &content));
        }
        let iref = match self.references.is_empty() {
            true => Vec::new(),
            false => versioned(b"iref", u8::from(self.wide_references), 0, &links),
        };
        let data: Vec<u8> = self.in_tables().flat_map(|item| item.data.clone().unwrap()).collect();
        let idat = if data.is_empty() {
            Vec::new()
        } else {
            boxed(b"idat", &data)
        };
        let hdlr = [&[0; 4], &self.handler[..], &[0; 13]].concat();
        let url = versioned(b"url ", 0, 1, &[]);
        let dinf = boxed(
            b"dinf",
            &versioned(b"dref", 0, 0, &[&1u32.to_be_bytes(), &url[..]].concat()),
        );
        let pitm = id_bytes(self.primary, self.wide_primary);
        let mut parts = vec![
            versioned(b"hdlr", 0, 0, &hdlr),
            dinf,
            versioned(b"pitm", u8::from(self.wide_primary), 0, &pitm),
        ];
        match self.places_first {
            true => parts.extend([iloc, iinf, iref, self.properties(), idat]),
            false => parts.extend([iinf, iref, self.properties(), idat, iloc]),
        }
        parts.extend(self.extra.iter().cloned());
        versioned(b"meta", 0, 0, &parts.concat())
    }

    fn in_tables(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|item| item.method == 1 && item.data.is_some())
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut places: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
        let mut at = 0;
        for item in self.in_tables() {
            let length = item.data.as_ref().map_or(0, Vec::len);
            places.insert(item.id, vec![(at, length)]);
            at += length;
        }
        // The media data: the first pieces of all items, then the second ones.
        let in_media = |item: &&Item| item.method == 0 && item.data.is_some() && !item.other_file;
        let mut items: Vec<&Item> = self.items.iter().filter(in_media).collect();
        let place = |item: &&Item| self.order.iter().position(|id| *id == item.id);
        items.sort_by_key(|item| place(item).unwrap_or(usize::MAX));
        let mut media: Vec<u8> = Vec::new();
        let mut pieces: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
        let most = items.iter().map(|item| item.pieces).max().unwrap_or(0);
        for n in 0..most {
            for item in items.iter().filter(|item| n < item.pieces) {
                let data = item.data.as_ref().unwrap();
                let (from, to) = (data.len() * n / item.pieces, data.len() * (n + 1) / item.pieces);
                pieces.entry(item.id).or_default().push((media.len(), to - from));
                media.extend_from_slice(&data[from..to]);
            }
            media.extend_from_slice(&self.gap);
        }
        let (media_box, head) = match self.media {
            Length::Short => (boxed(b"mdat", &media), 8),
            Length::Long => (boxed_long(b"mdat", &media), 16),
            Length::ToTheEnd => (boxed_to_the_end(b"mdat", &media), 8),
        };
        let mut ftyp = [&self.brands[0][..], &[0; 4]].concat();
        ftyp.extend(self.brands[1..].iter().flat_map(|brand| brand.iter().copied()));
        let ftyp = boxed(b"ftyp", &ftyp);
        // The lengths are known before the places.
        let of_top = |places: &BTreeMap<u32, Vec<(usize, usize)>>| -> Vec<Vec<u8>> {
            let each = self.top.iter().map(|top| match top {
                Top::Tables => self.tables(places),
                Top::Media => media_box.clone(),
                Top::MoreMedia(data) => boxed(b"mdat", data),
                Top::Bytes(bytes) => bytes.clone(),
                Top::Film(item, wide, with_items) => {
                    let place = places.get(item).map_or((0, 0), |places| places[0]);
                    film(place, *wide, *with_items)
                }
            });
            each.collect()
        };
        let mut start = ftyp.len();
        for (top, bytes) in self.top.iter().zip(of_top(&places)) {
            if matches!(top, Top::Media) {
                for (id, pieces) in &pieces {
                    let placed = pieces.iter().map(|(at, length)| (start + head + at, *length));
                    places.insert(*id, placed.collect());
                }
            }
            start += bytes.len();
        }
        [vec![ftyp], of_top(&places), vec![vec![0; self.zeros]]]
            .concat()
            .concat()
    }
}

/// A film with one track, whose one chunk is at this place.
fn film((at, length): (usize, usize), wide: bool, with_items: bool) -> Vec<u8> {
    let count = 1u32.to_be_bytes();
    let chunks = match wide {
        true => versioned(b"co64", 0, 0, &[&count[..], &number(at as u64, 8)].concat()),
        false => versioned(b"stco", 0, 0, &[&count[..], &number(at as u64, 4)].concat()),
    };
    let stsz = [&(length as u32).to_be_bytes()[..], &count].concat();
    // A picture of 64 x 64 whose data is in this file.
    let entry = [
        &[0, 0, 0, 0, 0, 0, 0, 1][..],
        &[0; 16],
        &[0, 64, 0, 64],
        &[0; 50],
        &hvcc(),
    ]
    .concat();
    let stbl = [
        versioned(b"stsd", 0, 0, &[&count[..], &boxed(b"hvc1", &entry)].concat()),
        versioned(b"stts", 0, 0, &[count, count, count].concat()),
        versioned(b"stsc", 0, 0, &[count, count, count, count].concat()),
        versioned(b"stsz", 0, 0, &stsz),
        chunks,
    ]
    .concat();
    let url = versioned(b"url ", 0, 1, &[]);
    let dinf = boxed(b"dinf", &versioned(b"dref", 0, 0, &[&count[..], &url].concat()));
    let minf = boxed(b"minf", &[dinf, boxed(b"stbl", &stbl)].concat());
    let mdia = boxed(b"mdia", &[versioned(b"mdhd", 0, 0, &[0; 20]), minf].concat());
    let track = [&[0; 8][..], &7u32.to_be_bytes(), &[0; 68]].concat();
    let mut content = versioned(b"mvhd", 0, 0, &[0; 96]);
    content.extend(boxed(b"trak", &[versioned(b"tkhd", 0, 7, &track), mdia].concat()));
    if with_items {
        let mut iloc = vec![0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1];
        iloc.extend(number(at as u64, 4));
        iloc.extend(number(length as u64, 4));
        let hdlr = versioned(b"hdlr", 0, 0, &[&[0; 4][..], b"null", &[0; 13]].concat());
        let meta = versioned(b"meta", 0, 0, &[hdlr, versioned(b"iloc", 0, 0, &iloc)].concat());
        content.extend(boxed(b"udta", &meta));
    }
    boxed(b"moov", &content)
}

/// What a motion photo has behind its picture.
pub fn motion_part() -> Vec<u8> {
    let film = [boxed(b"ftyp", b"mp42\0\0\0\0mp42"), boxed(b"mdat", b"the film's data")].concat();
    boxed(b"mpvd", &film)
}

pub fn credentials() -> Vec<u8> {
    let user_type = b"\xd8\xfe\xc3\xd6\x1b\x0e\x48\x3c\x92\x97\x58\x28\x87\x7e\xc4\x81";
    let described = [
        &b"c2pa"[..],
        &[0, 0x11, 0, 0x10, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71],
        b"\x03c2pa\0",
    ];
    let manifest = boxed(b"jumb", &boxed(b"jumd", &described.concat()));
    let purpose = b"\0\0\0\0manifest\0\0\0\0\0\0\0\0\0";
    boxed(b"uuid", &[&user_type[..], purpose, &manifest].concat())
}

fn xmp_uuid(text: &[u8]) -> Vec<u8> {
    let user_type = b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";
    boxed(b"uuid", &[&user_type[..], text].concat())
}

/// A picture as a phone stores it: tiles, the grid that they make, a thumbnail and EXIF.
pub fn phone(rows: u8, columns: u8, packet_text: Option<&[u8]>) -> Layout {
    let tiles = u32::from(rows) * u32::from(columns);
    let mut items: Vec<Item> = (1..=tiles).map(|n| coded(n, n as u8).hidden()).collect();
    items.push(grid(tiles + 1, rows, columns));
    items.push(coded(tiles + 2, 90));
    items.push(exif(tiles + 3).hidden());
    let mut references: Vec<(&'static [u8; 4], u32, Vec<u32>)> = vec![
        (b"dimg", tiles + 1, (1..=tiles).collect()),
        (b"thmb", tiles + 2, vec![tiles + 1]),
        (b"cdsc", tiles + 3, vec![tiles + 1]),
    ];
    if let Some(text) = packet_text {
        items.push(packet(tiles + 4, text).hidden());
        references.push((b"cdsc", tiles + 4, vec![tiles + 1]));
    }
    Layout::new(tiles + 1, items, references)
}

/// A picture with a gain map and the tone-mapped one that is made of the two, as newer phones store it.
pub fn tone_mapped(packets: Vec<(Item, Vec<u32>)>) -> Layout {
    let mut items = vec![
        coded(1, 1).hidden(),
        coded(2, 2).hidden(),
        grid(3, 1, 2),
        gain_map(4, 4),
        Item {
            properties: vec![extent(64, 64)],
            ..Item::new(5, b"tmap", &[0; 62]).in_tables()
        },
        exif(6).hidden(),
    ];
    let mut references: Vec<(&'static [u8; 4], u32, Vec<u32>)> = vec![
        (b"dimg", 3, vec![1, 2]),
        (b"dimg", 5, vec![3, 4]),
        (b"cdsc", 6, vec![3, 5]),
        (b"auxl", 4, vec![3]),
    ];
    for (packet, about) in packets {
        references.push((b"cdsc", packet.id, about));
        items.push(packet);
    }
    Layout::new(3, items, references)
}

/// A group of items, which a reader may choose one of.
pub fn group(id: u32, items: &[u32]) -> Vec<u8> {
    groups(&[(b"altr", id, items)])
}

/// The box of these groups, each of its kind (`altr`: alternatives; `ster`: the two of a stereo pair; `brst`: a burst),
/// with its ID and what it holds.
pub fn groups(all: &[(&[u8; 4], u32, &[u32])]) -> Vec<u8> {
    let each = all.iter().map(|(kind, id, items)| {
        let mut content = id.to_be_bytes().to_vec();
        content.extend((items.len() as u32).to_be_bytes());
        content.extend(items.iter().flat_map(|id| id.to_be_bytes()));
        versioned(kind, 0, 0, &content)
    });
    boxed(b"grpl", &each.collect::<Vec<_>>().concat())
}

/// The gain map metadata of ISO 21496-1 that a tone-mapped picture (`tmap`) holds, as published for its item: version
/// 0, one channel, in the colours of the base picture, a headroom of 1 (twice as bright at most).
pub fn tone_map_metadata() -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0, 0, 0x40];
    for number in [0u32, 1, 1, 1] {
        data.extend(number.to_be_bytes());
    }
    for number in [0u32, 1, 1, 1, 1, 1, 1, 64, 1, 64] {
        data.extend(number.to_be_bytes());
    }
    data
}

/// A tone-mapped picture of this size, kept in the tables as phones keep it.
pub fn tone_map(id: u32, (width, height): (u32, u32)) -> Item {
    Item {
        properties: vec![extent(width, height)],
        ..Item::new(id, b"tmap", &tone_map_metadata()).in_tables()
    }
}

/// A photo as newer phones store one: tiles and the grid that they make (item 3), its thumbnail (4), a
/// gain map (5), and the tone-mapped picture made of the grid and the gain map (6), with a rotation of 0 of its own,
/// in a group of alternatives with the grid; EXIF (7). The grid, its thumbnail and the gain map share `rotation`, and
/// the tone-mapped picture is as large as the grid is shown: landscape, the grid's own size (the box of the two, as
/// the Samsung S25 Ultra has it). `auxiliary`: the gain map is said to be the grid's, as Samsung says it; else it is
/// only made into the tone-mapped picture.
pub fn toned_phone(rotation: Option<u8>, auxiliary: bool) -> Layout {
    let turns: Vec<(&[u8; 4], u8)> = rotation.map(|angle| (b"irot", angle)).into_iter().collect();
    let mut picture = grid(3, 1, 2);
    picture.properties.retain(|property| &property[4..8] != b"irot");
    let shown = match rotation.unwrap_or(0) % 2 {
        1 => (64, 128),
        _ => (128, 64),
    };
    let toned = with_turns(tone_map(6, shown), &[(b"irot", 0)]);
    let items = vec![
        coded(1, 1).hidden(),
        coded(2, 2).hidden(),
        with_turns(picture, &turns),
        with_turns(coded(4, 9), &turns).hidden(),
        with_turns(gain_map(5, 5), &turns),
        toned,
        exif(7).hidden(),
    ];
    let mut references: Vec<(&'static [u8; 4], u32, Vec<u32>)> = vec![
        (b"dimg", 3, vec![1, 2]),
        (b"thmb", 4, vec![3]),
        (b"dimg", 6, vec![3, 5]),
        (b"cdsc", 7, vec![3]),
    ];
    if auxiliary {
        references.push((b"auxl", 5, vec![3]));
    }
    let mut layout = Layout::new(3, items, references);
    layout.essential = true;
    layout.extra.push(group(8, &[6, 3]));
    layout
}

/// A stereo pair as a camera with two lenses stores it: the left picture (1, the file's) and the right
/// one (2), each with its thumbnail (3, 4), the two in a group `ster`, and their thumbnails in another.
pub fn stereo_pair(left: &[(&[u8; 4], u8)], right: &[(&[u8; 4], u8)]) -> Layout {
    let items = vec![
        with_turns(coded(1, 1), left),
        with_turns(coded(2, 2), right),
        with_turns(coded(3, 9), left).hidden(),
        with_turns(coded(4, 8), right).hidden(),
    ];
    let references = vec![(b"thmb", 3, vec![1]), (b"thmb", 4, vec![2])];
    let mut layout = Layout::new(1, items, references);
    layout.essential = true;
    layout
        .extra
        .push(groups(&[(b"ster", 5, &[1, 2]), (b"ster", 6, &[3, 4])]));
    layout
}

/// The size that an item's own properties give it: of its `ispe`.
pub fn size_of(item: &Item) -> Option<(u32, u32)> {
    let size = item.properties.iter().find(|property| &property[4..8] == b"ispe")?;
    let number = |at: usize| u32::from_be_bytes(size[at..at + 4].try_into().unwrap());
    Some((number(12), number(16)))
}

/// The item with this size in the place of the one it had.
pub fn sized(mut item: Item, (width, height): (u32, u32)) -> Item {
    for property in item.properties.iter_mut().filter(|property| &property[4..8] == b"ispe") {
        *property = extent(width, height);
    }
    item
}

/// A plain picture with these items besides, described.
pub fn photo(packet_item: Option<Item>) -> Vec<u8> {
    let references = packet_item.iter().map(|item| (b"cdsc", item.id, vec![1])).collect();
    Layout::simple(packet_item.into_iter().collect(), references).bytes()
}

// ---------------------------------------------------------------------------------------------
// Profiles

/// The metadata of a JPEG in a HEIC: its EXIF block and its packet. `None` for one with neither, or with some that
/// a HEIC has no place for.
pub fn from_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let structure = jpeg::inspect(bytes);
    let of_class = |class: SegmentClass| -> Vec<&[u8]> {
        let segments = structure.segments.iter().filter(|segment| segment.class == class);
        let whole = segments.map(|s| &bytes[s.offset as usize..(s.offset + s.length) as usize]);
        whole.collect()
    };
    let (blocks, packets) = (of_class(SegmentClass::Exif), of_class(SegmentClass::Xmp));
    let is_extended = structure.segments.iter().any(|s| s.class == SegmentClass::ExtendedXmp);
    if blocks.len() > 1 || packets.len() > 1 || is_extended || blocks.len() + packets.len() == 0 {
        return None;
    }
    let mut items = Vec::new();
    items.extend(blocks.iter().map(|segment| exif_of(2, segment).hidden()));
    let start = 4 + b"http://ns.adobe.com/xap/1.0/\0".len();
    items.extend(packets.iter().map(|segment| packet(3, &segment[start..]).hidden()));
    let references = items.iter().map(|item| (b"cdsc", item.id, vec![1])).collect();
    Some(Layout::simple(items, references).bytes())
}

/// The HEIC with the metadata of a JPEG, for the suites that run on every format. Keywords that the JPEG has in its
/// IPTC block alone are those of the packet here.
pub fn instead_of(jpeg: &[u8]) -> Vec<u8> {
    let read = fasttagger_core::native::read(jpeg).expect("a JPEG of the tests is read");
    let is_xmp = read.has_family("XMP");
    let keywords = read.first(&TagId::new("IPTC", "Keywords")).map(|o| match &o.value {
        MetadataValue::OrderedList(items) => items.clone(),
        MetadataValue::Scalar(one) => vec![one.clone()],
        _ => Vec::new(),
    });
    match (from_jpeg(jpeg), keywords) {
        (_, Some(keywords)) if !is_xmp => {
            let keywords: Vec<&str> = keywords.iter().map(String::as_str).collect();
            photo(Some(xmp(2, &keywords)))
        }
        (Some(bytes), _) => bytes,
        (None, _) => photo(None),
    }
}

/// Every profile: those of the JPEGs under their own names, which the rules of the comparison go by (a HEIC with
/// the same metadata as another one is left out), and those of this format alone.
pub fn all() -> Vec<Profile> {
    let mut found = own();
    for jpeg in profiles::all() {
        let Some(bytes) = from_jpeg(&jpeg.bytes) else { continue };
        if found.iter().any(|profile| profile.bytes == bytes) {
            continue;
        }
        let name = jpeg.name;
        found.push(Profile { name, bytes });
    }
    found
}

fn cdsc(from: u32, to: &[u32]) -> (&'static [u8; 4], u32, Vec<u32>) {
    (b"cdsc", from, to.to_vec())
}

/// A layout with EXIF and no packet, in one of the forms that the tables may have.
fn with_exif(form: impl FnOnce(&mut Layout)) -> Vec<u8> {
    let mut layout = Layout::simple(vec![exif(2)], vec![cdsc(2, &[1])]);
    form(&mut layout);
    layout.bytes()
}

/// The same with a packet.
fn with_xmp(form: impl FnOnce(&mut Layout)) -> Vec<u8> {
    let items = vec![exif(2), xmp(3, &["old", "river"])];
    let mut layout = Layout::simple(items, vec![cdsc(2, &[1]), cdsc(3, &[1])]);
    form(&mut layout);
    layout.bytes()
}

fn own() -> Vec<Profile> {
    let old = synth::xmp_packet(&["old", "river"]);
    let wide = |layout: &mut Layout| {
        layout.iloc = 2;
        (layout.wide_items, layout.wide_references, layout.wide_primary) = (true, true, true);
    };
    let sequence = |wide: bool, with_items: bool, film_first: bool| {
        let mut layout = Layout::simple(vec![], vec![]);
        layout.brands = vec![b"heic", b"msf1", b"mif1", b"heic"];
        let film = Top::Film(1, wide, with_items);
        layout.top = match film_first {
            true => vec![film, Top::Tables, Top::Media],
            false => vec![Top::Tables, Top::Media, film],
        };
        layout.bytes()
    };
    let bodies: Vec<(&'static str, Vec<u8>)> = vec![
        ("heic-plain", Layout::simple(vec![], vec![]).bytes()),
        ("heic-exif", with_exif(|_| {})),
        ("heic-xmp", photo(Some(xmp(2, &["old", "river"])))),
        ("heic-both", with_xmp(|_| {})),
        ("heic-packet-first", with_xmp(|layout| layout.order = vec![3, 1, 2])),
        ("heic-packet-between", with_xmp(|layout| layout.order = vec![1, 3, 2])),
        ("heic-packet-deflated", photo(Some(deflated(2, &["old", "river"])))),
        (
            "heic-packet-uncoded",
            photo(Some(Item {
                coding: Some(""),
                name: "XMP",
                ..xmp(2, &["old"])
            })),
        ),
        ("heic-packet-empty", photo(Some(packet(2, b"")))),
        (
            "heic-packet-of-a-thumbnail",
            Layout::simple(
                vec![coded(2, 9), xmp(3, &["other"])],
                vec![(b"thmb", 2, vec![1]), cdsc(3, &[2])],
            )
            .bytes(),
        ),
        (
            "heic-packet-of-two",
            Layout::simple(
                vec![coded(2, 9), xmp(3, &["old"])],
                vec![(b"thmb", 2, vec![1]), cdsc(3, &[2, 1])],
            )
            .bytes(),
        ),
        (
            "heic-gain-map",
            Layout::simple(
                vec![gain_map(2, 9), xmp(3, &["map"])],
                vec![(b"auxl", 2, vec![1]), cdsc(3, &[2])],
            )
            .bytes(),
        ),
        ("heic-phone", phone(2, 2, None).bytes()),
        ("heic-phone-packet", phone(2, 2, Some(old.as_bytes())).bytes()),
        ("heic-phone-many-tiles", phone(6, 8, None).bytes()),
        ("heic-tone-mapped", tone_mapped(vec![]).bytes()),
        (
            "heic-tone-mapped-packets",
            tone_mapped(vec![
                (xmp(7, &["old"]).hidden(), vec![3, 5]),
                (xmp(8, &["map"]).hidden(), vec![4]),
            ])
            .bytes(),
        ),
        (
            "heic-tone-mapped-of-it",
            tone_mapped(vec![(xmp(7, &["old"]).hidden(), vec![5])]).bytes(),
        ),
        ("heic-iloc-0", with_exif(|layout| layout.iloc = 0)),
        ("heic-iloc-2", with_exif(wide)),
        ("heic-iloc-2-packet", with_xmp(wide)),
        (
            "heic-wide-references",
            with_exif(|layout| layout.wide_references = true),
        ),
        (
            "heic-64-bit",
            with_xmp(|layout| (layout.offset, layout.length, layout.base) = (8, 8, 8)),
        ),
        (
            "heic-based",
            with_xmp(|layout| {
                layout.base = 4;
                layout.items.iter_mut().for_each(|item| item.based = true);
            }),
        ),
        (
            "heic-base-alone",
            with_exif(|layout| {
                (layout.base, layout.offset) = (8, 0);
                layout.items.iter_mut().for_each(|item| item.based = true);
            }),
        ),
        ("heic-index", with_xmp(|layout| layout.index = 4)),
        (
            "heic-pieces",
            with_exif(|layout| {
                layout.gap = b"gap".to_vec();
                layout.items[0].pieces = 3;
                layout.items[1].pieces = 2;
            }),
        ),
        (
            "heic-media-first",
            with_xmp(|layout| layout.top = vec![Top::Media, Top::Tables]),
        ),
        ("heic-media-64", with_xmp(|layout| layout.media = Length::Long)),
        (
            "heic-media-to-the-end",
            with_exif(|layout| layout.media = Length::ToTheEnd),
        ),
        (
            "heic-two-media",
            with_exif(|layout| {
                layout.top = vec![Top::Tables, Top::MoreMedia(b"other data".to_vec()), Top::Media];
            }),
        ),
        (
            "heic-free-boxes",
            with_xmp(|layout| {
                layout.top = vec![
                    Top::Tables,
                    Top::Bytes(boxed(b"free", &[0; 100])),
                    Top::Media,
                    Top::Bytes(boxed(b"skip", b"ignored")),
                ];
                layout.extra.push(boxed(b"free", &[0; 30]));
            }),
        ),
        ("heic-places-first", with_exif(|layout| layout.places_first = true)),
        ("heic-zeros-behind", with_exif(|layout| layout.zeros = 16)),
        (
            "heic-groups",
            with_exif(|layout| {
                layout.items.push(coded(3, 5));
                layout.extra.push(group(99, &[1, 3]));
            }),
        ),
        (
            "heic-group-with-the-next-number",
            with_exif(|layout| layout.extra.push(group(3, &[1, 2]))),
        ),
        (
            "heic-gaps-in-the-numbers",
            Layout::new(5, vec![coded(5, 1), exif(100)], vec![cdsc(100, &[5])]).bytes(),
        ),
        (
            "heic-exif-without-a-number",
            Layout::simple(
                vec![Item::new(2, b"Exif", &synth::exif_segment(6, None).unwrap()[4..])],
                vec![cdsc(2, &[1])],
            )
            .bytes(),
        ),
        (
            "heic-exif-at-once",
            Layout::simple(
                vec![Item::new(
                    2,
                    b"Exif",
                    &[&[0; 4][..], &synth::exif_segment(6, None).unwrap()[10..]].concat(),
                )],
                vec![cdsc(2, &[1])],
            )
            .bytes(),
        ),
        (
            "heic-exif-thumbnail",
            Layout::simple(
                vec![exif_of(
                    2,
                    &synth::exif_segment(1, Some(&profiles::preview(3))).unwrap(),
                )],
                vec![cdsc(2, &[1])],
            )
            .bytes(),
        ),
        (
            "heic-exif-in-the-tables",
            Layout::simple(vec![exif(2).in_tables()], vec![cdsc(2, &[1])]).bytes(),
        ),
        ("heic-exif-of-nothing", Layout::simple(vec![exif(2)], vec![]).bytes()),
        (
            "heic-exif-of-a-thumbnail",
            Layout::simple(vec![coded(2, 9), exif(3)], vec![(b"thmb", 2, vec![1]), cdsc(3, &[2])]).bytes(),
        ),
        (
            "heic-maker-note",
            Layout::simple(vec![exif_with_note(2, b"a maker's note")], vec![cdsc(2, &[1])]).bytes(),
        ),
        (
            "heic-other-items",
            with_exif(|layout| {
                layout.items.push(Item {
                    mime: "application/json",
                    ..Item::new(3, b"mime", b"{}")
                });
                layout.items.push(Item::new(4, b"uri ", b"zz"));
                layout.references.push(cdsc(3, &[1]));
            }),
        ),
        (
            "heic-brand-mif1",
            with_exif(|layout| layout.brands = vec![b"mif1", b"mif1", b"heic"]),
        ),
        (
            "heic-brand-heix",
            with_exif(|layout| layout.brands = vec![b"heix", b"mif1", b"heix"]),
        ),
        ("heic-film", sequence(false, false, false)),
        ("heic-film-64", sequence(true, false, false)),
        ("heic-film-items", sequence(false, true, false)),
        ("heic-film-first", sequence(false, true, true)),
        (
            "heic-motion",
            with_xmp(|layout| layout.top.push(Top::Bytes(motion_part()))),
        ),
        (
            "heic-samsung",
            with_exif(|layout| {
                let trailer = boxed(b"sefd", &[&[0, 0, 1, 10][..], &[7; 40], b"SEFHSEFT"].concat());
                layout.top.push(Top::Bytes(trailer));
            }),
        ),
        (
            "heic-motion-samsung",
            with_exif(|layout| {
                layout.top.push(Top::Bytes(motion_part()));
                layout.top.push(Top::Bytes(boxed(b"sefd", &[7; 30])));
            }),
        ),
        (
            "heic-credentials",
            with_exif(|layout| layout.top.insert(0, Top::Bytes(credentials()))),
        ),
        (
            "heic-unknown-box",
            with_exif(|layout| {
                let user_type: Vec<u8> = (0..16).collect();
                let content = [&user_type[..], b"private data"].concat();
                layout.top.push(Top::Bytes(boxed(b"uuid", &content)));
                layout.top.insert(1, Top::Bytes(boxed(b"Wxyz", b"nobody knows")));
                layout.extra.push(boxed(b"Vwxy", b"nor this"));
            }),
        ),
    ];
    bodies
        .into_iter()
        .map(|(name, bytes)| Profile { name, bytes })
        .collect()
}

/// A HEIC that no edit may change: the name, the file, and words of the reason.
pub fn unverifiable() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    const NOT_FOLLOWED: &str = "it holds a part of a film, an index or a further metadata box";
    let whole = with_xmp(|_| {});
    let behind = |bytes: &[u8]| [&whole[..], bytes].concat();
    let fragment = boxed(b"moof", &versioned(b"mfhd", 0, 0, &[0; 4]));
    let in_film = |extra: Vec<u8>| with_exif(|layout| layout.top.push(Top::Bytes(boxed(b"moov", &extra))));
    vec![
        (
            "heic-cut",
            whole[..whole.len() - 5].to_vec(),
            "it ends inside a box, or other bytes are behind its last box",
        ),
        (
            "heic-bytes-behind",
            behind(b"\xff\xd8other bytes\xff\xd9"),
            "it ends inside a box, or other bytes are behind its last box",
        ),
        ("heic-fragment", behind(&fragment), NOT_FOLLOWED),
        (
            "heic-index-of-a-film",
            behind(&versioned(b"sidx", 0, 0, &[0; 24])),
            NOT_FOLLOWED,
        ),
        (
            "heic-two-metadata-boxes",
            behind(&versioned(b"meta", 0, 0, &[])),
            "it has no metadata box, or more than one",
        ),
        (
            "heic-without-tables",
            with_exif(|layout| layout.top.remove(0).drop_it()),
            "it has no metadata box, or more than one",
        ),
        (
            "heic-not-of-a-picture",
            with_exif(|layout| layout.handler = b"mdta"),
            "its metadata box is not one of pictures",
        ),
        (
            "heic-table-twice",
            with_exif(|layout| layout.extra.push(versioned(b"pitm", 0, 0, &[0, 1]))),
            "a table of its items is missing, or is there more than once",
        ),
        (
            "heic-picture-that-is-not-there",
            with_exif(|layout| layout.primary = 9),
            "the picture of the file is not among its items",
        ),
        (
            "heic-item-twice",
            with_exif(|layout| {
                layout.items.push(Item { data: None, ..exif(2) });
            }),
            "an item is listed twice, or has no number, or the count is wrong",
        ),
        (
            "heic-made-of-an-item",
            with_exif(|layout| layout.items[1].method = 2),
            "an item is stored in a way that is not followed",
        ),
        (
            "heic-in-another-file",
            with_exif(|layout| layout.items[1].other_file = true),
            "an item is stored in a way that is not followed",
        ),
        (
            "heic-item-behind-the-end",
            {
                // The position of the picture is the first in the table of places.
                let mut bytes = whole.clone();
                let iloc = bytes.windows(4).position(|window| window == b"iloc").unwrap();
                bytes[iloc + 4 + 4 + 2 + 2 + 8] = 1;
                bytes
            },
            "the data of an item is not in the media data of the file",
        ),
        (
            "heic-film-encrypted",
            in_film(boxed(b"trak", &versioned(b"saio", 0, 0, &[0; 8]))),
            "a part of its film cannot be followed",
        ),
        (
            "heic-film-of-another-file",
            in_film(boxed(
                b"trak",
                &boxed(
                    b"dinf",
                    &versioned(
                        b"dref",
                        0,
                        0,
                        &[&[0, 0, 0, 1][..], &versioned(b"url ", 0, 0, b"x\0")].concat(),
                    ),
                ),
            )),
            "a part of its film cannot be followed",
        ),
        (
            "heic-two-packets",
            Layout::simple(
                vec![xmp(2, &["old"]), xmp(3, &["other"])],
                vec![cdsc(2, &[1]), cdsc(3, &[1])],
            )
            .bytes(),
            "the file has more than one XMP packet",
        ),
    ]
}

impl Top {
    /// For a closure that takes one out of a layout.
    fn drop_it(self) {}
}

/// A HEIC whose packet cannot be edited, or that none can be made in: the name, the file, and words of the reason.
pub fn unverifiable_xmp() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    const IN_PIECES: &str = "its XMP packet is not one piece of the media data";
    const CODED: &str = "its XMP packet is protected, or is coded in an unknown way";
    const OF_NONE: &str = "it has an XMP packet that is not said to be its picture's";
    let old = synth::xmp_packet(&["old"]);
    let shared = {
        // A thumbnail with the bytes of the packet.
        let mut bytes = Layout::simple(
            vec![packet(2, old.as_bytes()), Item::new(3, b"hvc1", &vec![7; old.len()])],
            vec![cdsc(2, &[1]), (b"thmb", 3, vec![1])],
        )
        .bytes();
        let iloc = bytes.windows(4).position(|window| window == b"iloc").unwrap();
        // Behind the head, and the entries of 18 bytes each: the position in the second, put into the third.
        let place = |n: usize| iloc + 4 + 4 + 2 + 2 + 16 * n + 8;
        let position = bytes[place(1)..place(1) + 4].to_vec();
        bytes[place(2)..place(2) + 4].copy_from_slice(&position);
        bytes
    };
    vec![
        (
            "heic-packet-in-the-tables",
            photo(Some(xmp(2, &["old"]).in_tables())),
            IN_PIECES,
        ),
        (
            "heic-packet-in-two-pieces",
            photo(Some(xmp(2, &["old"]).in_pieces(2))),
            IN_PIECES,
        ),
        (
            "heic-packet-protected",
            photo(Some(Item {
                protection: 1,
                ..xmp(2, &["old"])
            })),
            CODED,
        ),
        (
            "heic-packet-in-another-coding",
            photo(Some(Item {
                coding: Some("gzip"),
                ..xmp(2, &["old"])
            })),
            CODED,
        ),
        (
            "heic-packet-of-nothing",
            Layout::simple(vec![xmp(2, &["old"])], vec![]).bytes(),
            OF_NONE,
        ),
        (
            "heic-packet-in-a-box",
            with_exif(|layout| layout.top.push(Top::Bytes(xmp_uuid(old.as_bytes())))),
            OF_NONE,
        ),
        (
            "heic-packet-in-a-film",
            with_exif(|layout| {
                let film = boxed(b"moov", &boxed(b"udta", &boxed(b"XMP_", old.as_bytes())));
                layout.top.push(Top::Bytes(film));
            }),
            OF_NONE,
        ),
        (
            "heic-packet-shared",
            shared,
            "its XMP packet shares its bytes with something else",
        ),
        (
            "heic-without-media",
            Layout::new(1, vec![grid(1, 1, 1)], vec![]).without_media(),
            "it has no media data that a packet could be in",
        ),
        (
            "heic-no-more-numbers",
            Layout::new(1, vec![coded(1, 1), exif(65_535)], vec![cdsc(65_535, &[1])]).bytes(),
            "its tables have no room for a new item",
        ),
    ]
}

impl Layout {
    fn without_media(mut self) -> Vec<u8> {
        self.top = vec![Top::Tables];
        self.bytes()
    }
}

// ---------------------------------------------------------------------------------------------
// Random layouts

/// A layout as no program writes it, and each could.
pub fn random(random: &mut Random) -> Layout {
    let mut layout = Layout::new(0, Vec::new(), Vec::new());
    let mut next = *random.pick(&[1u32, 1, 1, 10, 256]);
    let step = *random.pick(&[1u32, 1, 3]);
    let mut id = || {
        next += step;
        next - step
    };
    layout.base = *random.pick(&[0, 0, 0, 4, 8]);
    layout.offset = match layout.base > 0 && random.chance(30) {
        true => 0,
        false => *random.pick(&[4, 4, 8]),
    };
    layout.length = *random.pick(&[4, 4, 8]);
    let in_pieces = layout.offset > 0 && random.chance(30);
    let (based, must_be_based) = (layout.base > 0, layout.offset == 0);
    let dressed = |random: &mut Random, mut item: Item| {
        item.based = based && (must_be_based || random.chance(70));
        item.pieces = if in_pieces { 1 + random.below(3) } else { 1 };
        item.hidden = random.chance(50);
        item
    };
    let film = random.chance(20);
    if random.chance(50) {
        let (rows, columns) = *random.pick(&[(1u8, 1u8), (1, 2), (2, 2), (2, 3)]);
        let tiles: Vec<u32> = (0..rows * columns)
            .map(|n| {
                let tile = coded(id(), n);
                let tile = dressed(random, tile);
                layout.items.push(tile);
                layout.items.last().unwrap().id
            })
            .collect();
        let picture = grid(id(), rows, columns);
        layout.primary = picture.id;
        layout.references.push((b"dimg", picture.id, tiles));
        layout.items.push(picture);
    } else {
        let picture = coded(id(), 1);
        layout.primary = picture.id;
        let picture = dressed(random, picture);
        layout.items.push(picture);
    }
    let picture = layout.primary;
    let first_coded = layout.items[0].id;
    let mut thumbnail = None;
    if random.chance(50) {
        let item = coded(id(), 9);
        thumbnail = Some(item.id);
        layout.references.push((b"thmb", item.id, vec![picture]));
        let item = dressed(random, item);
        layout.items.push(item);
    }
    let mut about = vec![picture];
    let mut toned_id = None;
    if random.chance(35) {
        let map = gain_map(id(), 7);
        let map_id = map.id;
        layout.references.push((b"auxl", map_id, vec![picture]));
        let map = dressed(random, map);
        layout.items.push(map);
        if random.chance(50) {
            // As large as the picture, mostly (a test that gives the picture a turn makes it as large as it is shown).
            let size = size_of(layout.items.iter().find(|item| item.id == picture).unwrap()).unwrap();
            let size = if random.chance(80) { size } else { (1, 1) };
            let mut toned = tone_map(id(), size);
            if random.chance(30) {
                toned = with_turns(toned, &[(b"irot", random.below(4) as u8)]);
            }
            toned_id = Some(toned.id);
            layout.references.push((b"dimg", toned.id, vec![picture, map_id]));
            about.push(toned.id);
            layout.items.push(toned);
        }
        if random.chance(50) {
            let text = xmp(id(), &["map"]);
            layout.references.push((b"cdsc", text.id, vec![map_id]));
            let text = dressed(random, text);
            layout.items.push(text);
        }
    }
    if random.chance(70) {
        let block = exif(id());
        layout.references.push((b"cdsc", block.id, vec![picture]));
        let block = dressed(random, block);
        layout.items.push(block);
    }
    if random.chance(40) {
        let keywords: &[&str] = random.pick(&[&["old", "river"][..], &["a"], &[]]);
        let text = match random.chance(20) {
            true => deflated(id(), keywords),
            false => xmp(id(), keywords),
        };
        let mut text = dressed(random, text);
        text.pieces = 1;
        let count = if random.chance(50) { about.len() } else { 1 };
        layout.references.push((b"cdsc", text.id, about[..count].to_vec()));
        layout.items.push(text);
    }
    if random.chance(10) {
        let other = Item {
            mime: "application/json",
            ..Item::new(id(), b"mime", b"{}")
        };
        let other = dressed(random, other);
        layout.items.push(other);
    }
    if random.chance(15) {
        let number = if random.chance(30) { id() } else { 5000 };
        // Alternatives or a stereo pair, which turn together, a burst, which does not; with what turns with the
        // picture, or with what does not.
        let kind = *random.pick(&[b"altr", b"altr", b"ster", b"brst"]);
        let mut members = vec![picture];
        let with = *random.pick(&[None, thumbnail, toned_id, Some(7777)]);
        members.extend(with.filter(|_| random.chance(50)));
        layout.extra.push(groups(&[(kind, number, &members)]));
    }
    let in_tables = layout.items.iter().any(|item| item.method == 1);
    layout.iloc = *random.pick(if in_tables { &[1, 1, 1, 2] } else { &[0, 1, 1, 1, 2] });
    if layout.iloc > 0 && random.chance(10) {
        layout.index = 4;
    }
    layout.wide_items = layout.iloc == 2 && random.chance(50);
    layout.wide_references = random.chance(30);
    layout.wide_primary = random.chance(30);
    layout.places_first = random.chance(20);
    if random.chance(20) {
        layout.extra.push(boxed(b"free", &vec![0; random.below(50)]));
    }
    layout.gap = random.pick(&[&b""[..], b"", b"gap"]).to_vec();
    if random.chance(50) {
        let ids: Vec<u32> = layout.items.iter().map(|item| item.id).collect();
        layout.order = random.shuffled(&ids);
    }

    let mut top: Vec<Top> = Vec::new();
    if random.chance(25) {
        top.push(Top::Bytes(boxed(b"free", &vec![0; random.below(200)])));
    }
    if random.chance(20) {
        let content: Vec<u8> = (0..16 + random.below(40)).map(|n| n as u8 | 0x80).collect();
        top.push(Top::Bytes(boxed(b"uuid", &content)));
    }
    if random.chance(10) {
        top.push(Top::MoreMedia(b"data that no item has".to_vec()));
    }
    if film {
        layout.brands.push(b"msf1");
        top.push(Top::Film(first_coded, random.chance(50), random.chance(40)));
    }
    top.push(Top::Tables);
    top.push(Top::Media);
    let mut order: Vec<usize> = (0..top.len()).collect();
    if random.chance(50) {
        order = random.shuffled(&order);
    }
    let mut slots: Vec<Option<Top>> = top.into_iter().map(Some).collect();
    layout.top = order.into_iter().filter_map(|n| slots[n].take()).collect();
    if random.chance(25) {
        layout.top.push(Top::Bytes(motion_part()));
    }
    layout.media = match layout.top.last() {
        Some(Top::Media) => *random.pick(&[Length::Short, Length::Short, Length::Long, Length::ToTheEnd]),
        _ => *random.pick(&[Length::Short, Length::Short, Length::Long]),
    };
    if layout.media != Length::ToTheEnd && random.chance(15) {
        layout.zeros = *random.pick(&[1, 2, 8, 100]);
    }
    layout
}

// ---------------------------------------------------------------------------------------------
// The tests' own reading of a HEIC

/// The boxes of a stretch, as far as they can be read: kind, start, start of the content, end.
pub type Box4 = ([u8; 4], usize, usize, usize);

pub fn boxes_of(bytes: &[u8], from: usize, to: usize) -> Vec<Box4> {
    let mut found = Vec::new();
    let mut at = from;
    while at + 8 <= to {
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
        let (length, head) = match length {
            0 => (to - at, 8),
            1 if at + 16 <= to => {
                let long = u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap());
                (usize::try_from(long).unwrap_or(usize::MAX), 16)
            }
            length => (length, 8),
        };
        let Some(end) = at.checked_add(length).filter(|end| length >= head && *end <= to) else {
            break;
        };
        if bytes[at..to].iter().all(|byte| *byte == 0) {
            break;
        }
        found.push((kind, at, at + head, end));
        at = end;
    }
    found
}

/// One item as a program finds it: its kind with the rest of its entry, and its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub kind: [u8; 4],
    pub entry: Vec<u8>,
    pub data: Vec<u8>,
    /// Where the pieces of its data are in the file, with their lengths.
    pub pieces: Vec<(usize, usize)>,
}

impl Found {
    pub fn is_packet(&self) -> bool {
        // Behind the version, the number, the protection and the kind: the name, and the type of the content.
        let start = if self.entry.first() == Some(&3) { 14 } else { 12 };
        let mut texts = self.entry.get(start..).unwrap_or(&[]).split(|byte| *byte == 0);
        &self.kind == b"mime" && texts.nth(1) == Some(b"application/rdf+xml")
    }
}

/// What a HEIC holds, read without a thought of an edit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Apart {
    pub primary: u32,
    pub items: BTreeMap<u32, Found>,
    pub references: Vec<([u8; 4], u32, Vec<u32>)>,
    /// The boxes of the file that are neither tables nor media data, with their content; of the others the
    /// kind alone.
    pub top: Vec<([u8; 4], Vec<u8>)>,
    /// The boxes of the metadata box that are none of its three tables.
    pub meta: Vec<([u8; 4], Vec<u8>)>,
    /// What the chunks of films lead to.
    pub chunks: Vec<Vec<u8>>,
}

impl Apart {
    /// The packet that describes the picture.
    pub fn packet(&self) -> Option<(u32, &Found)> {
        let own = |id: &u32| {
            let mut links = self
                .references
                .iter()
                .filter(|(kind, from, _)| kind == b"cdsc" && from == id);
            links.any(|(_, _, to)| to.contains(&self.primary))
        };
        let found = self.items.iter().find(|(id, item)| item.is_packet() && own(id));
        found.map(|(id, item)| (*id, item))
    }
}

struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    fn next(&mut self, width: usize) -> usize {
        let (bytes, rest) = self.0.split_at(width);
        self.0 = rest;
        bytes.iter().fold(0, |value, byte| value << 8 | usize::from(*byte))
    }
}

/// Reads a sound HEIC.
pub fn taken_apart(bytes: &[u8]) -> Apart {
    let mut apart = Apart::default();
    let top = boxes_of(bytes, 0, bytes.len());
    let mut idat = 0;
    for (kind, _, inside, end) in &top {
        let content = match kind {
            b"meta" | b"mdat" | b"moov" => Vec::new(),
            _ => bytes[*inside..*end].to_vec(),
        };
        apart.top.push((*kind, content));
    }
    let meta = top.iter().find(|(kind, ..)| kind == b"meta").expect("a metadata box");
    let parts = boxes_of(bytes, meta.2 + 4, meta.3);
    for (kind, _, inside, end) in &parts {
        let content = &bytes[*inside..*end];
        let version = content.first().copied().unwrap_or(0);
        match kind {
            b"pitm" => apart.primary = Numbers(&content[4..]).next(if version == 0 { 2 } else { 4 }) as u32,
            b"iinf" => {
                let from = inside + 4 + if version == 0 { 2 } else { 4 };
                for (_, _, inside, end) in boxes_of(bytes, from, *end) {
                    let entry = &bytes[inside..end];
                    let width = if entry[0] == 3 { 4 } else { 2 };
                    let id = Numbers(&entry[4..]).next(width) as u32;
                    let found = Found {
                        kind: entry[4 + width + 2..4 + width + 6].try_into().unwrap(),
                        entry: entry.to_vec(),
                        data: Vec::new(),
                        pieces: Vec::new(),
                    };
                    apart.items.insert(id, found);
                }
            }
            b"iref" => {
                let width = if version == 0 { 2 } else { 4 };
                for (kind, _, inside, end) in boxes_of(bytes, inside + 4, *end) {
                    let mut numbers = Numbers(&bytes[inside..end]);
                    let from = numbers.next(width) as u32;
                    let count = numbers.next(2);
                    let to = (0..count).map(|_| numbers.next(width) as u32).collect();
                    apart.references.push((kind, from, to));
                }
            }
            b"iloc" => {}
            b"idat" => {
                idat = *inside;
                apart.meta.push((*kind, content.to_vec()));
            }
            _ => apart.meta.push((*kind, content.to_vec())),
        }
    }
    let iloc = parts
        .iter()
        .find(|(kind, ..)| kind == b"iloc")
        .expect("a table of places");
    for (id, pieces) in located(&bytes[iloc.2..iloc.3], idat) {
        if let Some(item) = apart.items.get_mut(&id) {
            item.data = pieces
                .iter()
                .map(|(at, n)| &bytes[*at..at + n])
                .collect::<Vec<_>>()
                .concat();
            item.pieces = pieces;
        }
    }
    for (_, _, inside, end) in top.iter().filter(|(kind, ..)| kind == b"moov") {
        chunks_of(bytes, *inside, *end, &mut apart.chunks);
    }
    apart
}

/// What a table of places says: the pieces of each item, where `idat` is there.
fn located(content: &[u8], idat: usize) -> Vec<(u32, Vec<(usize, usize)>)> {
    let version = content[0];
    let mut numbers = Numbers(&content[4..]);
    let sizes = numbers.next(2);
    let (offset, length, base, index) = (sizes >> 12, sizes >> 8 & 15, sizes >> 4 & 15, sizes & 15);
    let index = if version == 0 { 0 } else { index };
    let width = if version == 2 { 4 } else { 2 };
    let count = numbers.next(width);
    let entry = |_| {
        let id = numbers.next(width) as u32;
        let method = if version == 0 { 0 } else { numbers.next(2) };
        numbers.next(2);
        let from = numbers.next(base) + if method == 1 { idat } else { 0 };
        let count = numbers.next(2);
        let mut piece = |_| {
            numbers.next(index);
            (from + numbers.next(offset), numbers.next(length))
        };
        (id, (0..count).map(&mut piece).collect())
    };
    (0..count).map(entry).collect()
}

/// The first byte of what each position in a film leads to, and all of it where its length is said.
fn chunks_of(bytes: &[u8], from: usize, to: usize, found: &mut Vec<Vec<u8>>) {
    for (kind, _, inside, end) in boxes_of(bytes, from, to) {
        let mut take = |at: usize, length: usize| found.push(bytes[at..at + length].to_vec());
        match &kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" => chunks_of(bytes, inside, end, found),
            b"meta" => {
                let version = if bytes[inside..end].starts_with(&[0; 4]) { 4 } else { 0 };
                chunks_of(bytes, inside + version, end, found);
            }
            b"stco" | b"co64" => {
                let width = if &kind == b"stco" { 4 } else { 8 };
                let mut numbers = Numbers(&bytes[inside + 4..end]);
                (0..numbers.next(4)).for_each(|_| take(numbers.next(width), 1));
            }
            b"iloc" => {
                let pieces = located(&bytes[inside..end], 0)
                    .into_iter()
                    .flat_map(|(_, pieces)| pieces);
                pieces.for_each(|(at, length)| take(at, length));
            }
            _ => {}
        }
    }
}

/// Everything that a file holds without the picture's packet and the entries that belong to it: what an edit must
/// not change, as bytes to compare.
pub fn without_packet(bytes: &[u8]) -> Vec<u8> {
    let mut apart = taken_apart(bytes);
    let packet = apart.packet().map(|(id, _)| id);
    let mut pieces = Vec::new();
    if let Some(id) = packet {
        pieces = apart.items.remove(&id).map(|item| item.pieces).unwrap_or_default();
        apart.references.retain(|(_, from, _)| *from != id);
    }
    // Places move; what they lead to stays.
    apart.items.values_mut().for_each(|item| item.pieces.clear());
    // The data of items and the contents of boxes follow the rest, each behind its length, as they are: a format of
    // thousands of them, number by number, took seconds of a test.
    let mut contents: Vec<Vec<u8>> = apart
        .items
        .values_mut()
        .map(|item| std::mem::take(&mut item.data))
        .collect();
    let boxes = apart.top.iter_mut().chain(apart.meta.iter_mut());
    contents.extend(boxes.map(|(_, content)| std::mem::take(content)));
    contents.extend(apart.chunks.iter_mut().map(std::mem::take));
    let mut all = format!("{apart:?}").into_bytes();
    for content in &contents {
        all.extend_from_slice(&content.len().to_be_bytes());
        all.extend_from_slice(content);
    }
    // The media data without the packet's bytes.
    let mut last = 0;
    for (kind, _, inside, end) in boxes_of(bytes, 0, bytes.len()) {
        last = end;
        if &kind == b"mdat" {
            let mut at = inside;
            for (from, length) in pieces.iter().filter(|(from, n)| *n > 0 && (inside..end).contains(from)) {
                all.extend_from_slice(&bytes[at..*from]);
                at = from + length;
            }
            all.extend_from_slice(&bytes[at..end]);
            all.extend_from_slice(b"|");
        }
    }
    all.extend_from_slice(&bytes[last..]);
    all
}

// ---------------------------------------------------------------------------------------------
// The allowed differences

/// The allowed differences of a HEIC, besides those of the packet itself ([`super::shadow::RULES`]).
pub const HEIC_RULES: &[Rule] = &[
    Rule {
        name: "heic-exif-position",
        why: "the oracle adds where the EXIF item is in the file to a position of the block twice; here it is where \
              the thing really is",
        fixture: "heic-exif-thumbnail",
        allows: |f| {
            let numbers = |values: &[&MetadataValue]| -> Option<Vec<i64>> {
                let numbers = values.iter().map(|value| match value {
                    MetadataValue::Scalar(text) => text.split(' ').map(|n| n.parse().ok()).collect(),
                    _ => None,
                });
                Some(numbers.collect::<Option<Vec<Vec<i64>>>>()?.concat())
            };
            match &f.what {
                What::Tag(m) if f.step == Step::Read && m.family == "EXIF" && m.kind == Kind::Value => {
                    let apart = numbers(&m.oracle).zip(numbers(&m.subject)).map(|(oracle, subject)| {
                        let apart: BTreeSet<i64> = oracle.iter().zip(&subject).map(|(o, s)| o - s).collect();
                        apart
                    });
                    // All of them by the same, which is a place behind the tables.
                    let is_one = apart.is_some_and(|apart| apart.len() == 1 && apart.iter().all(|by| *by > 200));
                    ["ThumbnailOffset", "StripOffsets", "OtherImageStart"].contains(&m.name) && is_one
                }
                _ => false,
            }
        },
    },
    Rule {
        name: "heic-exif-image-names",
        why: "the oracle has another name for an image that the first directory gives the place of, in a HEIC than \
              in a JPEG",
        fixture: "exif-behind-both",
        allows: |f| {
            let names = [
                "OtherImage",
                "OtherImageStart",
                "OtherImageLength",
                "ThumbnailImage",
                "ThumbnailOffset",
                "ThumbnailLength",
            ];
            let of_two = ["exif-behind-a-comment-strips", "exif-behind-both"].contains(&f.profile);
            match &f.what {
                What::Tag(m) => {
                    let one_sided = m.oracle.is_empty() != m.subject.is_empty();
                    of_two && m.group == "IFD0" && names.contains(&m.name) && one_sided
                }
                _ => false,
            }
        },
    },
    Rule {
        name: "heic-emptied-packet",
        why: "where nothing is left in a packet, the oracle leaves an item without bytes (a compressed one with the \
              compressed form of nothing), which the format reads as all of the file; here the packet stays",
        fixture: "heic-xmp",
        allows: |f| match &f.what {
            What::Tag(m) => {
                let stays = m.oracle.is_empty() && m.subject.len() == 1;
                f.step == Step::Prepared && (m.group, m.name) == ("XMP-x", "XMPToolkit") && stays
            }
            _ => only_the_subject(f).is_some_and(|violations| {
                let warned = "the prepared file has a warning that the original does not have";
                violations
                    .iter()
                    .all(|text| is_emptied(text) || (f.profile == "heic-packet-deflated" && text == warned))
            }),
        },
    },
    Rule {
        name: "heic-box-order",
        why: "the oracle puts the media data behind the boxes that followed it; here no box changes its place",
        fixture: "heic-media-first",
        allows: |f| {
            let moved = |text: &String| text.starts_with("a box outside the edit changed, moved, or was added");
            only_the_subject(f).is_some_and(|violations| {
                violations.iter().any(moved) && violations.iter().all(|text| moved(text) || is_emptied(text))
            })
        },
    },
    Rule {
        name: "heic-number-of-a-group",
        why: "the oracle gives a new item the number that a group has; here it gets the next one that nothing has",
        fixture: "heic-group-with-the-next-number",
        allows: |f| {
            let number = |text: &String| text == "the new XMP packet is not where it must be";
            let is_it = f.profile == "heic-group-with-the-next-number";
            is_it && only_the_subject(f).is_some_and(|violations| violations.iter().all(number))
        },
    },
    Rule {
        name: "heic-note-of-extended-xmp",
        why: "the oracle takes out the property that names an extended part, which a HEIC cannot have; here \
              every other property stays",
        fixture: "extended-not-there.jpg",
        allows: |f| match &f.what {
            What::Tag(m) => m.name == "HasExtendedXMP" && m.oracle.is_empty() && f.step == Step::Prepared,
            _ => {
                let note = |text: &String| text.contains("XMP-xmpNote:HasExtendedXMP changed outside the edit");
                only_the_subject(f).is_some_and(|violations| {
                    violations.iter().any(note) && violations.iter().all(|text| note(text) || is_emptied(text))
                })
            }
        },
    },
];

/// What the inspector says of a packet without bytes in the place of one.
fn is_emptied(text: &str) -> bool {
    text == "the XMP packet is not where it must be"
}
