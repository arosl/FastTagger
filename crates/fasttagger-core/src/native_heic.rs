//! The HEIC container of the native metadata backend ([`crate::native`], SPEC.md §10.8): its reader and its
//! writer. Pure functions, bytes in and bytes out; [`crate::xmp`] reads and edits the packet that is inside, as
//! it does for a JPEG. The HeicInspector ([`crate::heic`]) shares no code with this.
//!
//! - [`read`] gives every tag of the EXIF block and of the XMP packet of the picture, its rotation and its mirror
//!   (`QuickTime:Rotation`, `QuickTime:Mirroring`), and one entry with kind and size for each other item and box
//!   that is no part of the picture.
//! - [`edited`] makes the edited file. It is **the old file with a few stretches replaced**: the packet, the
//!   entries of a new one in the three tables, the angle of a rotation, a new rotation behind the last property
//!   and its association, the size of a tone-mapped picture or a new one and its association, the lengths of the
//!   boxes around them, and every number that is a position in the file. Nothing is put in another order and nothing is written anew from what was read. Each position goes
//!   through one function ([`Shifts::now`]) that says where an old byte is in the new file.
//! - [`without_picture`] reads what [`read`] needs of a file, for the search index.
//!
//! XMP is written, as ExifTool and FPT 4.3 do in a HEIC (measured), and a turn of the
//! picture in the rotations (`irot`) of the picture, its thumbnails and its auxiliary pictures
//! ([`Photo::turn`]), of its alternatives and the other of a stereo pair, and in the sizes (`ispe`) of its
//! tone-mapped pictures; the EXIF block never is.
//! A new packet goes where ExifTool puts it, first in the first box of media data, with the next free ID: also
//! one that names a group or a track is not free, which ExifTool does not look at. A packet that is compressed
//! (`deflate`) stays so. One in which nothing is left stays too, without a tag: ExifTool leaves an item without
//! bytes there, which the format reads as "all of the file".

use crate::commit::LARGEST_PHOTO;
use crate::jpeg::Container;
use crate::model::{MetadataValue, NOTES, Refusal, Snapshot, TagId, TagOccurrence};
use crate::native::{self, Edited, Findings, not_for_this_edit, unsupported};
use crate::plan::{Effect, Footprint};
use crate::xmp;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};

/// The brands of pictures that are coded with HEVC.
const BRANDS: [&[u8]; 4] = [b"heic", b"heix", b"heim", b"heis"];
/// The content type of a packet.
const RDF: &[u8] = b"application/rdf+xml";
/// The user type of a `uuid` box with a packet.
const XMP_UUID: &[u8] = b"\xbe\x7a\xcf\xcb\x97\xa9\x42\xe8\x9c\x71\x99\x94\x91\xe3\xaf\xac";
const C2PA_UUID: &[u8] = b"\xd8\xfe\xc3\xd6\x1b\x0e\x48\x3c\x92\x97\x58\x28\x87\x7e\xc4\x81";
const EXIF_HEADER: &[u8] = b"Exif\0\0";

/// The most boxes beside each other.
const BESIDE: usize = 4096;
/// The most bytes of the tables, and of a film whose positions are corrected.
const TABLE_BYTES: usize = 16 * 1024 * 1024;
/// The most items, and the most pieces of their data.
const ITEMS: usize = 16_384;
const PIECES: usize = 65_536;
/// The most items that are named by all references.
const NAMED: usize = 262_144;
/// How deep the boxes of a film lie in each other.
const DEPTH: usize = 8;
/// The most bytes of an EXIF block that is read.
const EXIF_BYTES: u64 = 16 * 1024 * 1024;
/// The most blocks and packets of the picture that are read. A sound photo has one of each.
const CONTAINERS: usize = 8;
/// The most values of a tag that is edited, as for a PNG: the packet has no limit as small as that of a JPEG.
const VALUES: usize = 5000;

/// Where the tags of the containers are, in the words of the paths of tags.
const XMP_PLACE: &str = "HEIC-XMP";
const EXIF_PLACE: &str = "HEIC-EXIF";

type Refused<T> = std::result::Result<T, Refusal>;
type Result<T> = std::result::Result<T, String>;

/// Whether these are the bytes of a HEIC file, as far as their start says so.
pub(crate) fn is_heic(source: &[u8]) -> bool {
    if source.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let end = number(source, Field { at: 0, width: 4 }).filter(|end| *end <= 4096);
    let brands = end.and_then(|end| source.get(8..usize::try_from(end).ok()?));
    let brands = brands.map_or(&[][..], |brands| brands.as_chunks::<4>().0);
    // Behind its own brand is the version of that.
    let named = brands.iter().take(1).chain(brands.iter().skip(2));
    let mut named = named.map(|brand| &brand[..]);
    named.any(|brand| BRANDS.contains(&brand))
}

// ---------------------------------------------------------------------------------------------
// Boxes and numbers

/// Where a number is in the file, and how many bytes it has: none, two, four or eight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Field {
    at: usize,
    width: usize,
}

impl Field {
    fn end(self) -> usize {
        self.at + self.width
    }

    /// The largest number that it holds.
    fn most(self) -> u64 {
        match self.width {
            0 => 0,
            width if width >= 8 => u64::MAX,
            width => (1 << (8 * width)) - 1,
        }
    }
}

/// The number in a field; 0 in one without bytes.
fn number(source: &[u8], field: Field) -> Option<u64> {
    let bytes = source.get(field.at..field.at.checked_add(field.width)?)?;
    let mut value = 0;
    for byte in bytes {
        value = value << 8 | u64::from(*byte);
    }
    Some(value)
}

/// A box of the file. Its content is from `inside` to `end`.
#[derive(Debug, Clone, Copy)]
struct Part {
    kind: [u8; 4],
    at: usize,
    inside: usize,
    end: usize,
    /// Where its length is; `None` in one that reaches to the end of the file.
    size: Option<Field>,
}

impl Part {
    /// The box that starts here and ends at `limit` or in front of it.
    fn at(source: &[u8], at: usize, limit: usize) -> Option<Part> {
        let kind = source.get(at.checked_add(4)?..at.checked_add(8)?)?.try_into().ok()?;
        let short = Field { at, width: 4 };
        let (length, inside, size) = match number(source, short)? {
            0 => (limit.checked_sub(at)?, at + 8, None),
            1 => {
                let long = Field { at: at + 8, width: 8 };
                (usize::try_from(number(source, long)?).ok()?, at + 16, Some(long))
            }
            length => (usize::try_from(length).ok()?, at + 8, Some(short)),
        };
        let end = at.checked_add(length).filter(|end| *end <= limit && inside <= *end)?;
        Some(Part {
            kind,
            at,
            inside,
            end,
            size,
        })
    }

    fn is(&self, kind: &[u8; 4]) -> bool {
        self.kind == *kind
    }

    fn inside<'a>(&self, source: &'a [u8]) -> &'a [u8] {
        source.get(self.inside..self.end).unwrap_or(&[])
    }

    fn starts_with(&self, source: &[u8], start: &[u8]) -> bool {
        self.inside(source).starts_with(start)
    }

    /// Its length without what is in front of its content.
    fn length(&self) -> usize {
        self.end - self.inside
    }
}

/// The boxes from here on, as far as they can be read, and where the next one would start.
fn parts(source: &[u8], from: usize, limit: usize) -> (Vec<Part>, usize) {
    let mut found = Vec::new();
    let mut at = from;
    while at < limit && found.len() < BESIDE {
        let Some(part) = Part::at(source, at, limit) else { break };
        // Zeros to the end of the file are no box.
        if part.size.is_none()
            && source
                .get(at..limit)
                .is_some_and(|rest| rest.iter().all(|byte| *byte == 0))
        {
            break;
        }
        at = part.end;
        found.push(part);
    }
    (found, at)
}

/// The boxes that fill this stretch. Each has a length of its own.
fn parts_inside(source: &[u8], from: usize, to: usize) -> Option<Vec<Part>> {
    let (found, end) = parts(source, from, to);
    let is_whole = end == to && found.iter().all(|part| part.size.is_some());
    is_whole.then_some(found)
}

/// Goes through the numbers of a table.
struct Walk<'a> {
    source: &'a [u8],
    at: usize,
    end: usize,
}

impl<'a> Walk<'a> {
    fn of(source: &'a [u8], part: &Part) -> Walk<'a> {
        Walk {
            source,
            at: part.inside,
            end: part.end,
        }
    }

    fn field(&mut self, width: usize) -> Option<(Field, u64)> {
        let field = Field { at: self.at, width };
        let value = number(self.source, field).filter(|_| field.end() <= self.end)?;
        self.at = field.end();
        Some((field, value))
    }

    fn value(&mut self, width: usize) -> Option<u64> {
        self.field(width).map(|(_, value)| value)
    }

    fn id(&mut self, width: usize) -> Option<u32> {
        u32::try_from(self.value(width)?).ok()
    }

    /// The version, and over the flags.
    fn version(&mut self) -> Option<u64> {
        let version = self.value(1)?;
        self.value(2)?;
        self.value(1)?;
        Some(version)
    }

    /// A text with a zero behind it, or up to the end.
    fn text(&mut self) -> &'a [u8] {
        let rest = self.source.get(self.at..self.end).unwrap_or(&[]);
        let length = rest.iter().position(|byte| *byte == 0).unwrap_or(rest.len());
        self.at = self.end.min(self.at + length + 1);
        rest.get(..length).unwrap_or(&[])
    }
}

// ---------------------------------------------------------------------------------------------
// The tables of the items

/// An item by its entry in `iinf`.
struct Entry<'a> {
    id: u32,
    kind: [u8; 4],
    protected: bool,
    mime: &'a [u8],
    coding: &'a [u8],
}

impl Entry<'_> {
    fn is_packet(&self) -> bool {
        self.kind == *b"mime" && self.mime == RDF
    }
}

/// What an item is to others (`iref`).
struct Link {
    kind: [u8; 4],
    from: u32,
    to: Vec<u32>,
}

/// A piece of an item's data: the numbers that say where it is and how long.
#[derive(Clone, Copy)]
struct Piece {
    offset: (Field, u64),
    length: (Field, u64),
}

/// Where an item's data is, by its entry in `iloc`.
struct Home {
    id: u32,
    /// 0: in the file. 1: in `idat`.
    method: u64,
    /// The data is in another file.
    elsewhere: bool,
    base: (Field, u64),
    pieces: Vec<Piece>,
}

impl Home {
    fn length(&self) -> u64 {
        let lengths = self.pieces.iter().map(|piece| piece.length.1);
        lengths.fold(0, u64::saturating_add)
    }

    /// Where each piece starts, counted as the method says, and its length.
    fn places(&self) -> impl Iterator<Item = (u64, u64)> {
        let place = |piece: &Piece| (self.base.1.saturating_add(piece.offset.1), piece.length.1);
        self.pieces.iter().map(place)
    }
}

/// How wide the numbers of `iloc` are.
#[derive(Clone, Copy)]
struct Widths {
    version: u64,
    id: usize,
    offset: usize,
    length: usize,
    base: usize,
    index: usize,
}

/// The tables of the metadata box.
struct Tables<'a> {
    meta: Part,
    iinf: Part,
    iloc: Part,
    iref: Option<Part>,
    idat: Option<Part>,
    picture: u32,
    entries: Vec<Entry<'a>>,
    entry_count: Field,
    links: Vec<Link>,
    wide_links: bool,
    homes: Vec<Home>,
    home_count: Field,
    widths: Widths,
    home_of: HashMap<u32, usize>,
    /// What each item describes (`cdsc`).
    about: HashMap<u32, HashSet<u32>>,
    /// The numbers of groups, and of what they hold.
    groups: HashSet<u32>,
    /// The groups themselves.
    grouped: Vec<Grouping>,
    /// The profiles among the properties: how many bytes each has.
    profiles: Vec<usize>,
    /// The box of the properties.
    iprp: Option<Part>,
}

impl<'a> Tables<'a> {
    fn of(source: &'a [u8], all: &[Part]) -> Result<Tables<'a>> {
        let mut metas = all.iter().filter(|part| part.is(b"meta"));
        let (Some(meta), None) = (metas.next(), metas.next()) else {
            return Err("it has no metadata box, or more than one".to_string());
        };
        if meta.end - meta.at > TABLE_BYTES {
            return Err(format!("its metadata box has more than {TABLE_BYTES} bytes"));
        }
        let is_plain = meta.starts_with(source, &[0; 4]);
        let inside = is_plain
            .then(|| parts_inside(source, meta.inside + 4, meta.end))
            .flatten();
        let inside = inside.ok_or("the boxes of its metadata box cannot be read")?;
        let one_of = |kind: &[u8; 4]| -> Result<Option<Part>> {
            let mut of_kind = inside.iter().filter(|part| part.is(kind));
            match (of_kind.next(), of_kind.next()) {
                (one, None) => Ok(one.copied()),
                _ => Err(format!(
                    "its metadata box holds two boxes of the kind {}",
                    kind.escape_ascii()
                )),
            }
        };
        let needed = |kind: &[u8; 4]| {
            one_of(kind)?.ok_or_else(|| format!("its metadata box holds no box of the kind {}", kind.escape_ascii()))
        };
        let unreadable = |kind: &str| format!("its table {kind} cannot be read");
        if needed(b"hdlr")?.inside(source).get(8..12) != Some(b"pict") {
            return Err("its metadata box is not that of a picture".to_string());
        }
        let (iinf, iloc, pitm) = (needed(b"iinf")?, needed(b"iloc")?, needed(b"pitm")?);
        let (iref, idat) = (one_of(b"iref")?, one_of(b"idat")?);
        let mut numbers = Walk::of(source, &pitm);
        let picture = numbers
            .version()
            .and_then(|version| numbers.id(if version == 0 { 2 } else { 4 }));
        let picture = picture.ok_or_else(|| unreadable("pitm"))?;
        let (entry_count, entries) = entries(source, &iinf).ok_or_else(|| unreadable("iinf"))?;
        let (wide_links, links) = match &iref {
            Some(iref) => links(source, iref).ok_or_else(|| unreadable("iref"))?,
            None => (false, Vec::new()),
        };
        let (widths, home_count, homes) = homes(source, &iloc).ok_or_else(|| unreadable("iloc"))?;
        let home_of: HashMap<u32, usize> = homes.iter().enumerate().map(|(n, home)| (home.id, n)).collect();
        if home_of.len() != homes.len() {
            return Err(unreadable("iloc"));
        }
        let ids: HashSet<u32> = entries.iter().map(|entry| entry.id).collect();
        if ids.len() != entries.len() || !ids.contains(&picture) {
            return Err(unreadable("iinf"));
        }
        let mut about: HashMap<u32, HashSet<u32>> = HashMap::new();
        for link in links.iter().filter(|link| link.kind == *b"cdsc") {
            about.entry(link.from).or_default().extend(&link.to);
        }
        let (mut groups, mut grouped) = (HashSet::new(), Vec::new());
        for part in inside.iter().filter(|part| part.is(b"grpl")) {
            for group in groupings(source, part).ok_or_else(|| unreadable("grpl"))? {
                groups.insert(group.number);
                groups.extend(&group.holds);
                grouped.push(group);
            }
        }
        let properties = one_of(b"iprp")?;
        Ok(Tables {
            meta: *meta,
            iinf,
            iloc,
            iref,
            idat,
            picture,
            entries,
            entry_count,
            links,
            wide_links,
            homes,
            home_count,
            widths,
            home_of,
            about,
            groups,
            grouped,
            profiles: properties.map_or_else(Vec::new, |part| colour_profiles(source, &part)),
            iprp: properties,
        })
    }

    fn home(&self, id: u32) -> Option<&Home> {
        self.homes.get(*self.home_of.get(&id)?)
    }

    /// Whether an item describes the picture, or nothing at all: other programs read such a one as the picture's.
    fn is_of_the_picture(&self, id: u32) -> bool {
        self.about
            .get(&id)
            .is_none_or(|about| about.is_empty() || about.contains(&self.picture))
    }

    fn says_it_is_of_the_picture(&self, id: u32) -> bool {
        self.about.get(&id).is_some_and(|about| about.contains(&self.picture))
    }

    /// Where a piece of an item is in the file: from where to where.
    fn stretch(&self, home: &Home, (at, length): (u64, u64)) -> Result<(usize, usize)> {
        let (start, end) = match (home.elsewhere, home.method) {
            (false, 0) => (0, usize::MAX),
            (false, 1) => self
                .idat
                .map(|idat| (idat.inside, idat.end))
                .ok_or("there is no box idat")?,
            _ => return Err("it is stored in a way that FastTagger does not follow".to_string()),
        };
        let stretch = || {
            let from = start.checked_add(usize::try_from(at).ok()?)?;
            let to = from.checked_add(usize::try_from(length).ok()?)?;
            (to <= end).then_some((from, to))
        };
        stretch().ok_or_else(|| "it is cut off".to_string())
    }

    /// The data of an item, of at most `most` bytes.
    fn data<'s>(&self, source: &'s [u8], id: u32, most: u64) -> Result<Cow<'s, [u8]>> {
        let home = self.home(id).ok_or("the tables do not say where it is")?;
        if home.length() > most {
            return Err(format!("it has more than {most} bytes"));
        }
        let mut pieces = Vec::with_capacity(home.pieces.len());
        for place in home.places() {
            let (from, to) = self.stretch(home, place)?;
            pieces.push(source.get(from..to).ok_or("it is cut off")?);
        }
        Ok(match pieces.as_slice() {
            [one] => Cow::Borrowed(one),
            pieces => Cow::Owned(pieces.concat()),
        })
    }

    /// What a turn of the picture turns.
    fn turning(&self) -> Refused<Turning> {
        let kinds: HashMap<u32, [u8; 4]> = self.entries.iter().map(|entry| (entry.id, entry.kind)).collect();
        let is_turnable = |id: &u32| matches!(kinds.get(id), Some(b"hvc1" | b"hev1" | b"grid"));
        if !is_turnable(&self.picture) {
            return Err(not_for_this_edit(
                "its picture is made in a way that FastTagger does not turn",
            ));
        }
        // The links to each item, and the groups that hold it.
        let mut links_to: HashMap<u32, Vec<&Link>> = HashMap::new();
        for link in &self.links {
            for id in &link.to {
                links_to.entry(*id).or_default().push(link);
            }
        }
        let mut groups_of: HashMap<u32, Vec<&Grouping>> = HashMap::new();
        for group in &self.grouped {
            for id in &group.holds {
                groups_of.entry(*id).or_default().push(group);
            }
        }
        let belongs_to_another: HashSet<u32> = self
            .links
            .iter()
            .filter(|link| link.kind == *b"thmb" || link.kind == *b"auxl")
            .map(|link| link.from)
            .collect();
        let made_of_it = || not_for_this_edit("another picture of the file is made of a picture of it");
        let (mut turned, mut toned): (Vec<u32>, Vec<(u32, u32)>) = (Vec::new(), Vec::new());
        let mut taken = HashSet::from([self.picture]);
        let mut pictures = vec![self.picture];
        let mut next = 0;
        while let Some(&picture) = pictures.get(next) {
            next += 1;
            if !is_turnable(&picture) {
                return Err(not_for_this_edit(
                    "a picture of its group is made in a way that FastTagger does not turn",
                ));
            }
            if belongs_to_another.contains(&picture) {
                return Err(not_for_this_edit(
                    "its picture is said to be a thumbnail or an auxiliary picture",
                ));
            }
            turned.push(picture);
            for link in links_to.get(&picture).into_iter().flatten() {
                match &link.kind {
                    b"thmb" | b"auxl" if taken.insert(link.from) => turned.push(link.from),
                    // A tone-mapped picture of it and its gain map, in this order.
                    b"dimg" => {
                        let is_tone_map = kinds.get(&link.from) == Some(b"tmap");
                        let [base, map] = link.to.as_slice() else {
                            return Err(made_of_it());
                        };
                        if !is_tone_map || *base != picture || *map == picture || !is_turnable(map) {
                            return Err(made_of_it());
                        }
                        if taken.insert(link.from) {
                            toned.push((link.from, picture));
                        }
                        if taken.insert(*map) {
                            turned.push(*map);
                        }
                        for of_it in links_to.get(&link.from).into_iter().flatten() {
                            let belongs = of_it.kind == *b"thmb" || of_it.kind == *b"auxl";
                            if belongs && taken.insert(of_it.from) {
                                turned.push(of_it.from);
                            }
                        }
                    }
                    _ => {}
                }
            }
            for group in groups_of.get(&picture).into_iter().flatten() {
                if group.kind != *b"altr" && group.kind != *b"ster" {
                    return Err(not_for_this_edit(
                        "a picture of it is in a group of pictures that are not turned together",
                    ));
                }
                for id in &group.holds {
                    if taken.insert(*id) {
                        pictures.push(*id);
                    }
                }
            }
        }
        // Nothing else is made of what turns, and a group with some of it holds nothing else.
        let is_toned: HashSet<u32> = toned.iter().map(|(id, _)| *id).collect();
        let dimg = self.links.iter().filter(|link| link.kind == *b"dimg");
        if dimg
            .into_iter()
            .any(|link| link.to.iter().any(|id| taken.contains(id)) != is_toned.contains(&link.from))
        {
            return Err(made_of_it());
        }
        for group in &self.grouped {
            let held = group.holds.iter().filter(|id| taken.contains(id)).count();
            let together = group.kind == *b"altr" || group.kind == *b"ster";
            if taken.contains(&group.number) || (held > 0 && (held < group.holds.len() || !together)) {
                return Err(not_for_this_edit(
                    "a picture of it is in a group of pictures that are not turned together",
                ));
            }
        }
        Ok(Turning { turned, toned })
    }

    /// The items that the picture is made of, and itself.
    fn parts_of_the_picture(&self) -> HashSet<u32> {
        let mut made_of: HashMap<u32, Vec<u32>> = HashMap::new();
        for link in self.links.iter().filter(|link| link.kind == *b"dimg") {
            made_of.entry(link.from).or_default().extend(&link.to);
        }
        let mut found = HashSet::from([self.picture]);
        let mut pending = vec![self.picture];
        while let Some(id) = pending.pop() {
            for part in made_of.get(&id).into_iter().flatten() {
                if found.insert(*part) {
                    pending.push(*part);
                }
            }
        }
        found
    }
}

/// The entries of `iinf`, and where their number is.
fn entries<'a>(source: &'a [u8], iinf: &Part) -> Option<(Field, Vec<Entry<'a>>)> {
    let mut numbers = Walk::of(source, iinf);
    let version = numbers.version()?;
    let (count_at, count) = numbers.field(if version == 0 { 2 } else { 4 })?;
    let mut entries = Vec::new();
    let mut at = numbers.at;
    while at < iinf.end {
        let part = Part::at(source, at, iinf.end).filter(|part| part.is(b"infe") && part.size.is_some())?;
        if entries.len() == ITEMS {
            return None;
        }
        let mut numbers = Walk::of(source, &part);
        let id = match numbers.version()? {
            2 => numbers.id(2)?,
            3 => numbers.id(4)?,
            _ => return None,
        };
        let protected = numbers.value(2)? != 0;
        let (kind, _) = numbers.field(4)?;
        let kind: [u8; 4] = source.get(kind.at..kind.end())?.try_into().ok()?;
        numbers.text();
        let is_mime = kind == *b"mime";
        entries.push(Entry {
            id: Some(id).filter(|id| *id != 0)?,
            kind,
            protected,
            mime: if is_mime { numbers.text() } else { &[] },
            coding: if is_mime { numbers.text() } else { &[] },
        });
        at = part.end;
    }
    (entries.len() as u64 == count).then_some((count_at, entries))
}

/// The references, and whether their numbers are wide.
fn links(source: &[u8], iref: &Part) -> Option<(bool, Vec<Link>)> {
    let mut numbers = Walk::of(source, iref);
    let wide = match numbers.version()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let width = if wide { 4 } else { 2 };
    let mut found = Vec::new();
    let mut named = 0;
    let mut at = numbers.at;
    while at < iref.end {
        let part = Part::at(source, at, iref.end).filter(|part| part.size.is_some() && found.len() < ITEMS)?;
        let mut numbers = Walk::of(source, &part);
        let from = numbers.id(width)?;
        let count = numbers.value(2)?;
        named += count;
        if named > NAMED as u64 {
            return None;
        }
        let mut to = Vec::new();
        for _ in 0..count {
            to.push(numbers.id(width)?);
        }
        if numbers.at != part.end {
            return None;
        }
        found.push(Link {
            kind: part.kind,
            from,
            to,
        });
        at = part.end;
    }
    Some((wide, found))
}

/// The entries of an `iloc`, how wide its numbers are, and where the number of its entries is.
fn homes(source: &[u8], iloc: &Part) -> Option<(Widths, Field, Vec<Home>)> {
    let mut numbers = Walk::of(source, iloc);
    let version = numbers.version().filter(|version| *version <= 2)?;
    let (first, second) = (numbers.value(1)? as usize, numbers.value(1)? as usize);
    let widths = Widths {
        version,
        id: if version < 2 { 2 } else { 4 },
        offset: first / 16,
        length: first % 16,
        base: second / 16,
        index: if version == 0 { 0 } else { second % 16 },
    };
    let each = [widths.offset, widths.length, widths.base, widths.index];
    if !each.iter().all(|width| matches!(width, 0 | 4 | 8)) {
        return None;
    }
    let (count_at, count) = numbers.field(widths.id)?;
    if count > ITEMS as u64 {
        return None;
    }
    let mut found: Vec<Home> = Vec::new();
    let mut pieces_left = PIECES;
    for _ in 0..count {
        let id = numbers.id(widths.id)?;
        let method = if version == 0 { 0 } else { numbers.value(2)? };
        let elsewhere = numbers.value(2)? != 0;
        let base = numbers.field(widths.base)?;
        let many = numbers.value(2)? as usize;
        pieces_left = pieces_left.checked_sub(many)?;
        let mut pieces = Vec::new();
        for _ in 0..many {
            numbers.value(widths.index)?;
            let offset = numbers.field(widths.offset)?;
            let length = numbers.field(widths.length)?;
            base.1.checked_add(offset.1)?.checked_add(length.1)?;
            pieces.push(Piece { offset, length });
        }
        found.push(Home {
            id,
            method,
            elsewhere,
            base,
            pieces,
        });
    }
    (numbers.at == iloc.end).then_some((widths, count_at, found))
}

/// What a turn of the picture turns.
struct Turning {
    /// The items whose rotation turns: the pictures that a reader may show as the picture (the picture, first, its
    /// alternatives in a group `altr` and the other of a stereo pair in a group `ster`), their thumbnails and
    /// auxiliary pictures, and the gain maps of their tone-mapped pictures.
    turned: Vec<u32>,
    /// Those tone-mapped pictures (`tmap`), each with the picture that it is made of. Their rotation stays: readers make
    /// them of the turned pictures.
    toned: Vec<(u32, u32)>,
}

/// A group of `grpl`: items or tracks that belong together, of a kind that says how.
struct Grouping {
    kind: [u8; 4],
    number: u32,
    holds: Vec<u32>,
}

/// The groups in `grpl`.
fn groupings(source: &[u8], grpl: &Part) -> Option<Vec<Grouping>> {
    let mut found = Vec::new();
    let mut named = 0;
    for group in parts_inside(source, grpl.inside, grpl.end)? {
        let mut numbers = Walk::of(source, &group);
        numbers.version()?;
        let number = numbers.id(4)?;
        named += 1;
        let mut holds = Vec::new();
        for _ in 0..numbers.value(4)? {
            named += 1;
            holds.push(numbers.id(4).filter(|_| named <= NAMED)?);
        }
        found.push(Grouping {
            kind: group.kind,
            number,
            holds,
        });
    }
    Some(found)
}

/// The properties of the items: the boxes of `ipco`, and the entries of the one `ipma`.
struct Properties {
    ipco: Part,
    ipma: Part,
    boxes: Vec<Part>,
    /// The numbers of the properties have 15 bits, not 7.
    wide: bool,
    entries: Vec<Associations>,
    /// The entries of each item, by their place.
    of_item: HashMap<u32, Vec<usize>>,
    /// The items that have each property, by its number.
    users: HashMap<u16, Vec<u32>>,
}

/// What one item has of the properties.
struct Associations {
    item: u32,
    /// Where the number of its associations is.
    count: Field,
    /// Each association: where it is, the number of its property (from 1), and whether it is essential.
    each: Vec<(Field, u16, bool)>,
    /// Behind its last association.
    end: usize,
}

impl Properties {
    fn of(source: &[u8], iprp: &Part) -> Result<Properties> {
        let unreadable = || "its item properties cannot be read".to_string();
        let inside = parts_inside(source, iprp.inside, iprp.end).ok_or_else(unreadable)?;
        let of_kind = |kind: &[u8; 4]| -> Vec<Part> { inside.iter().filter(|part| part.is(kind)).copied().collect() };
        let (ipco, ipma) = match (of_kind(b"ipco").as_slice(), of_kind(b"ipma").as_slice()) {
            ([ipco], [ipma]) => (*ipco, *ipma),
            _ => return Err("its item properties are not in one table with one list of associations".to_string()),
        };
        let boxes = parts_inside(source, ipco.inside, ipco.end).ok_or_else(unreadable)?;
        let mut numbers = Walk::of(source, &ipma);
        let version = numbers.value(1).ok_or_else(unreadable)?;
        numbers.value(2).ok_or_else(unreadable)?;
        let wide = numbers.value(1).ok_or_else(unreadable)? & 1 == 1;
        let count = numbers
            .value(4)
            .filter(|count| *count <= ITEMS as u64)
            .ok_or_else(unreadable)?;
        let mut entries = Vec::new();
        let mut named = 0;
        for _ in 0..count {
            let item = numbers.id(if version < 1 { 2 } else { 4 }).ok_or_else(unreadable)?;
            let (count, many) = numbers.field(1).ok_or_else(unreadable)?;
            named += many;
            if named > NAMED as u64 {
                return Err(unreadable());
            }
            let mut each = Vec::new();
            for _ in 0..many {
                let (field, number) = numbers.field(if wide { 2 } else { 1 }).ok_or_else(unreadable)?;
                let essential = if wide { 0x8000 } else { 0x80 };
                let index = u16::try_from(number & (essential - 1)).map_err(|_| unreadable())?;
                each.push((field, index, number & essential != 0));
            }
            entries.push(Associations {
                item,
                count,
                each,
                end: numbers.at,
            });
        }
        if numbers.at != ipma.end {
            return Err(unreadable());
        }
        let mut of_item: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut users: HashMap<u16, Vec<u32>> = HashMap::new();
        for (at, entry) in entries.iter().enumerate() {
            of_item.entry(entry.item).or_default().push(at);
            for (_, number, _) in &entry.each {
                users.entry(*number).or_default().push(entry.item);
            }
        }
        Ok(Properties {
            ipco,
            ipma,
            boxes,
            wide,
            entries,
            of_item,
            users,
        })
    }

    /// The entry of an item. An item in two is refused.
    fn entry(&self, item: u32) -> Result<Option<&Associations>> {
        match self.of_item.get(&item).map(Vec::as_slice) {
            None => Ok(None),
            Some([one]) => Ok(self.entries.get(*one)),
            Some(_) => Err("an item has two lists of properties".to_string()),
        }
    }

    fn property(&self, number: u16) -> Option<&Part> {
        self.boxes.get(usize::from(number).checked_sub(1)?)
    }

    /// The width and the height of a size (`ispe`), behind its version and flags.
    fn extent(source: &[u8], property: &Part) -> Option<(u32, u32)> {
        match property.inside(source) {
            [_, _, _, _, w0, w1, w2, w3, h0, h1, h2, h3] => Some((
                u32::from_be_bytes([*w0, *w1, *w2, *w3]),
                u32::from_be_bytes([*h0, *h1, *h2, *h3]),
            )),
            _ => None,
        }
    }

    /// The one byte of a rotation or a mirror.
    fn value(source: &[u8], property: &Part) -> Option<u8> {
        match property.inside(source) {
            [value] => Some(*value),
            _ => None,
        }
    }

    /// The rotation and the mirror of an item, in their order.
    fn turns(&self, source: &[u8], item: u32) -> Result<Vec<ItemTurn>> {
        let mut found = Vec::new();
        for (at, (_, number, _)) in self
            .entry(item)?
            .map_or(&[][..], |entry| &entry.each)
            .iter()
            .enumerate()
        {
            let Some(property) = self.property(*number) else {
                if *number == 0 {
                    continue;
                }
                return Err("an item has a property that is not there".to_string());
            };
            if !(property.is(b"irot") || property.is(b"imir")) {
                continue;
            }
            let value = Self::value(source, property).ok_or("a turn of a picture cannot be read")?;
            found.push(ItemTurn {
                at,
                kind: property.kind,
                number: *number,
                value,
            });
        }
        Ok(found)
    }
}

/// The size (`ispe`) of a tone-mapped picture: its association, its property, and its width and height.
struct Size {
    field: Field,
    number: u16,
    essential: bool,
    width: u32,
    height: u32,
}

/// A rotation or a mirror of an item.
struct ItemTurn {
    /// Which of the item's associations it is.
    at: usize,
    kind: [u8; 4],
    /// The number of its property.
    number: u16,
    /// Its one byte.
    value: u8,
}

/// How long the colour profiles among the properties are.
fn colour_profiles(source: &[u8], iprp: &Part) -> Vec<usize> {
    let (parts_of_it, _) = parts(source, iprp.inside, iprp.end);
    let containers = parts_of_it.iter().filter(|part| part.is(b"ipco"));
    let properties = containers.flat_map(|part| parts(source, part.inside, part.end).0);
    let colours = properties.filter(|part| part.is(b"colr"));
    let is_profile = |part: &Part| part.starts_with(source, b"prof") || part.starts_with(source, b"rICC");
    colours
        .filter(is_profile)
        .map(|part| part.length().saturating_sub(4))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Reading

/// Reads a HEIC: every tag of the EXIF block and the XMP packet of its picture, and one entry with kind and
/// size for each other item and box that is no part of the picture (SPEC.md §3.3). A container that cannot be
/// read to its last byte is one entry that says so; it is never read as an empty one. Reads no file.
pub(crate) fn read(source: &[u8]) -> Refused<Snapshot> {
    let mut found = Findings::new(("HEIF", "parts"), Vec::new());
    let (all, end) = parts(source, 0, source.len());
    match Tables::of(source, &all) {
        Ok(tables) => {
            read_exif(source, &tables, &mut found);
            read_packets(source, &tables, &mut found);
            read_turns(source, &tables, &mut found);
            for (name, size) in other_items(&tables) {
                found.structure(&name, "HEIC-Item".to_string(), size);
            }
            for size in &tables.profiles {
                found.structure("ICC_Profile", "HEIC-Property".to_string(), *size);
            }
        }
        // What the tables would say is unknown, which is not none.
        Err(why) => {
            let size = all.iter().filter(|part| part.is(b"meta")).map(Part::length).sum();
            found.not_decoded("EXIF", EXIF_PLACE, size, &why);
            found.not_decoded("XMP", XMP_PLACE, size, &why);
        }
    }
    for part in &all {
        let name = match &part.kind {
            b"ftyp" | b"meta" | b"mdat" | b"free" | b"skip" => continue,
            b"uuid" if part.starts_with(source, XMP_UUID) => {
                let packet = part.inside(source).get(XMP_UUID.len()..).unwrap_or(&[]);
                take_packet(Ok(Cow::Borrowed(packet)), part.length(), &mut found);
                continue;
            }
            b"uuid" if part.starts_with(source, C2PA_UUID) => "JUMBF".to_string(),
            b"moov" => {
                let is_small = part.end - part.at <= TABLE_BYTES;
                if is_small && film(source, part.inside, part.end, 0).is_ok_and(|film| film.has_packet) {
                    found.not_decoded("XMP", XMP_PLACE, part.length(), "it is in the film of the file");
                }
                "moov".to_string()
            }
            kind => kind.escape_ascii().to_string(),
        };
        found.structure(&name, "HEIC-Box".to_string(), part.length());
    }
    let behind = source.len() - end;
    if behind > 0 {
        found.structure("DataAfterTheImage", "Trailer".to_string(), behind);
    }
    found.finish()
}

/// What the items are called that are no part of the picture and that are not read, with their sizes.
fn other_items(tables: &Tables<'_>) -> Vec<(String, usize)> {
    let parts = tables.parts_of_the_picture();
    let mut roles: HashMap<u32, &'static str> = HashMap::new();
    for link in &tables.links {
        match &link.kind {
            b"thmb" => roles.insert(link.from, "Thumbnail"),
            b"auxl" => roles.insert(link.from, "AuxiliaryImage"),
            _ => None,
        };
    }
    let mut found = Vec::new();
    for entry in tables.entries.iter().filter(|entry| !parts.contains(&entry.id)) {
        let is_read = entry.kind == *b"Exif" || entry.is_packet();
        if is_read && tables.is_of_the_picture(entry.id) {
            continue;
        }
        let name = match roles.get(&entry.id) {
            Some(role) => (*role).to_string(),
            None if entry.is_packet() => "XMP".to_string(),
            None => entry.kind.escape_ascii().to_string().trim_end().to_string(),
        };
        let size = tables.home(entry.id).map_or(0, Home::length);
        found.push((name, usize::try_from(size).unwrap_or(usize::MAX)));
    }
    found
}

/// Where the TIFF header of an EXIF item is: the item starts with a number that says so. Some programs write
/// none, with or without the header that a JPEG has.
fn tiff_at(data: &[u8]) -> Option<usize> {
    let is_tiff = |at: &usize| {
        let start = data.get(*at..).unwrap_or(&[]);
        start.starts_with(b"II*\0") || start.starts_with(b"MM\0*")
    };
    let said = number(data, Field { at: 0, width: 4 });
    let said = said.and_then(|offset| usize::try_from(offset).ok()?.checked_add(4));
    [said, Some(0), Some(EXIF_HEADER.len())]
        .into_iter()
        .flatten()
        .find(is_tiff)
}

fn read_exif(source: &[u8], tables: &Tables<'_>, found: &mut Findings) {
    let blocks = tables.entries.iter().filter(|entry| entry.kind == *b"Exif");
    let blocks: Vec<&Entry<'_>> = blocks.filter(|entry| tables.is_of_the_picture(entry.id)).collect();
    let mut read: Vec<(Cow<'_, [u8]>, usize)> = Vec::new();
    for (n, entry) in blocks.iter().enumerate() {
        let size = tables.home(entry.id).map_or(0, Home::length);
        if size == 0 {
            // ExifTool leaves such an item where it removes a block.
            continue;
        }
        let block = match entry.protected {
            true => Err("it is protected".to_string()),
            false if n >= CONTAINERS => Err(format!("it has more than {CONTAINERS} EXIF blocks")),
            false => tables.data(source, entry.id, EXIF_BYTES),
        };
        let block = block.and_then(|data| {
            let at = tiff_at(&data).ok_or("it has no TIFF header")?;
            Ok((data, at))
        });
        match block {
            Ok((data, at)) => {
                // The places that the block gives are shown as positions in the file, as the oracle shows them.
                // Of several blocks they are shown as they are stored: an edit may move them differently.
                let first = tables
                    .home(entry.id)
                    .and_then(|home| Some((home, home.places().next()?)));
                let start = first.and_then(|(home, place)| tables.stretch(home, place).ok());
                let start = start.filter(|(from, to)| blocks.len() == 1 && at <= to - from);
                let base = start.map_or(0, |(from, _)| from + at);
                let block = match data {
                    Cow::Borrowed(data) => Cow::Borrowed(data.get(at..).unwrap_or(&[])),
                    Cow::Owned(data) => Cow::Owned(data.get(at..).unwrap_or(&[]).to_vec()),
                };
                read.push((block, base));
            }
            Err(why) => {
                let size = usize::try_from(size).unwrap_or(usize::MAX);
                found.not_decoded("EXIF", EXIF_PLACE, size, &why);
            }
        }
    }
    let blocks: Vec<(&[u8], usize)> = read.iter().map(|(block, base)| (&**block, *base)).collect();
    let tags = native::read_exif_blocks(&blocks, EXIF_PLACE);
    let noted = tags.iter().find_map(|o| match &o.value {
        MetadataValue::Scalar(text) if o.family0 == NOTES => Some(text.trim_end_matches('.').to_string()),
        _ => None,
    });
    found.occurrences.extend(tags);
    if let Some(note) = noted {
        let size = blocks.iter().map(|(block, _)| block.len()).sum();
        found.not_decoded("EXIF", EXIF_PLACE, size, &note);
    }
}

fn read_packets(source: &[u8], tables: &Tables<'_>, found: &mut Findings) {
    let packets = tables.entries.iter().filter(|entry| entry.is_packet());
    let packets = packets.filter(|entry| tables.is_of_the_picture(entry.id));
    for (n, entry) in packets.enumerate() {
        let size = tables.home(entry.id).map_or(0, Home::length);
        if size == 0 && tables.home(entry.id).is_some() {
            continue;
        }
        let packet = match n >= CONTAINERS {
            true => Err(format!("it has more than {CONTAINERS} XMP packets")),
            false => packet_of(source, tables, entry),
        };
        take_packet(packet, usize::try_from(size).unwrap_or(usize::MAX), found);
    }
}

/// Where the oracle says that the properties of the items are (its family 5).
const PROPERTY_PLACE: &str = "MOV-Meta-ItemPropertyContainer";

/// The rotation and the mirror of the picture (`irot`, `imir`), as the oracle names and numbers them with `-n`:
/// `QuickTime:Rotation` and `QuickTime:Mirroring`, in their order. Those of its other items it shows
/// as theirs, which is not read.
fn read_turns(source: &[u8], tables: &Tables<'_>, found: &mut Findings) {
    let Some(iprp) = &tables.iprp else { return };
    let turns = Properties::of(source, iprp).and_then(|properties| properties.turns(source, tables.picture));
    match turns {
        Ok(turns) => {
            for ItemTurn { kind, value, .. } in turns {
                let name = if kind == *b"irot" { "Rotation" } else { "Mirroring" };
                found.occurrences.push(TagOccurrence {
                    family0: "QuickTime".to_string(),
                    tag: TagId::new("QuickTime", name),
                    copy: 0,
                    path: PROPERTY_PLACE.to_string(),
                    value: MetadataValue::Scalar(value.to_string()),
                    note_of: None,
                });
            }
        }
        Err(why) => found.not_decoded("QuickTime", PROPERTY_PLACE, iprp.length(), &why),
    }
}

fn take_packet(packet: Result<Cow<'_, [u8]>>, size: usize, found: &mut Findings) {
    let parsed = packet.and_then(|packet| xmp::Packet::parse(&packet).map_err(|why| why.to_string()));
    match parsed {
        Ok(packet) => found.occurrences.extend(packet.snapshot(XMP_PLACE).occurrences),
        Err(why) => found.not_decoded("XMP", XMP_PLACE, size, &why),
    }
}

/// The text of a packet.
fn packet_of<'s>(source: &'s [u8], tables: &Tables<'_>, entry: &Entry<'_>) -> Result<Cow<'s, [u8]>> {
    if entry.protected {
        return Err("it is protected".to_string());
    }
    let stored = tables.data(source, entry.id, xmp::MAX_BYTES as u64)?;
    match entry.coding {
        b"" => Ok(stored),
        b"deflate" => inflated(&stored).map(Cow::Owned),
        _ => Err("it is coded in a way that FastTagger does not know".to_string()),
    }
}

fn inflated(stored: &[u8]) -> Result<Vec<u8>> {
    let mut text = Vec::new();
    let mut decoder = ZlibDecoder::new(stored).take(xmp::MAX_BYTES as u64 + 1);
    if decoder.read_to_end(&mut text).is_err() {
        return Err("its compressed data cannot be read".to_string());
    }
    if text.len() > xmp::MAX_BYTES {
        return Err(format!("it has more than {} bytes", xmp::MAX_BYTES));
    }
    // What is behind the data would be gone with an edit.
    match decoder.into_inner().total_in() == stored.len() as u64 {
        true => Ok(text),
        false => Err("bytes are behind its compressed data".to_string()),
    }
}

fn deflated(text: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    // Writing to memory does not fail.
    let _ = encoder.write_all(text);
    encoder.finish().unwrap_or_default()
}

/// What [`read`] needs of a HEIC to find its tags: the file with zeros in the place of everything else, which is
/// most of it and is not read. For the search index, which reads many photos (SPEC.md §15); a view or an
/// edit reads the whole file. `None` when the file is no HEIC: it is at its start again.
pub fn without_picture(file: impl Read + Seek) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = BufReader::new(file);
    let mut start = Vec::new();
    file.by_ref().take(4096).read_to_end(&mut start)?;
    if !is_heic(&start) {
        file.rewind()?;
        return Ok(None);
    }
    let length = file.seek(SeekFrom::End(0))?;
    if length > LARGEST_PHOTO {
        return Err(std::io::Error::other("it is larger than FastTagger reads"));
    }
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    let mut kept = vec![0; length];
    let mut keep = |kept: &mut Vec<u8>, from: usize, to: usize| -> std::io::Result<()> {
        let to = to.min(length);
        file.seek(SeekFrom::Start(from as u64))?;
        match kept.get_mut(from..to) {
            Some(place) => file.read_exact(place),
            None => Ok(()),
        }
    };
    // The heads of the boxes, and the content of those that are looked into.
    let mut at = 0;
    let mut all = Vec::new();
    while at < length && all.len() < BESIDE {
        keep(&mut kept, at, at.saturating_add(16))?;
        let Some(part) = Part::at(&kept, at, length) else { break };
        match &part.kind {
            b"ftyp" => keep(&mut kept, part.at, part.end)?,
            b"meta" | b"moov" if part.end - part.at <= TABLE_BYTES => keep(&mut kept, part.at, part.end)?,
            b"uuid" => {
                keep(&mut kept, part.inside, part.inside + XMP_UUID.len())?;
                if part.starts_with(&kept, XMP_UUID) && part.length() <= xmp::MAX_BYTES + XMP_UUID.len() {
                    keep(&mut kept, part.inside, part.end)?;
                }
            }
            _ => {}
        }
        at = part.end;
        all.push(part);
    }
    let mut wanted: Vec<(usize, usize)> = Vec::new();
    if let Ok(tables) = Tables::of(&kept, &all) {
        let of_metadata = |entry: &&Entry<'_>| entry.kind == *b"Exif" || entry.is_packet();
        let entries = tables.entries.iter().filter(of_metadata);
        let entries = entries.filter(|entry| tables.is_of_the_picture(entry.id));
        for home in entries.take(2 * CONTAINERS).filter_map(|entry| tables.home(entry.id)) {
            if home.length() <= EXIF_BYTES.max(xmp::MAX_BYTES as u64) {
                wanted.extend(home.places().filter_map(|place| tables.stretch(home, place).ok()));
            }
        }
    }
    for (from, to) in wanted {
        keep(&mut kept, from, to)?;
    }
    Ok(Some(kept))
}

// ---------------------------------------------------------------------------------------------
// The positions in a film

#[derive(Default)]
struct Film {
    /// Each number that is a position in the file.
    positions: Vec<(Field, u64)>,
    /// The lengths of what some of them lead to, where they are said.
    stretches: Vec<(u64, u64)>,
    tracks: Vec<u32>,
    has_packet: bool,
}

/// The positions in the boxes of a film. An error names what holds some that are not followed.
fn film(source: &[u8], from: usize, to: usize, depth: usize) -> Result<Film> {
    let unfollowed = |kind: &[u8; 4]| format!("the box {} in its film cannot be followed", kind.escape_ascii());
    let mut film_of = Film::default();
    let inside = (depth < DEPTH).then(|| parts_inside(source, from, to)).flatten();
    for part in inside.ok_or("the boxes of its film cannot be read")? {
        let here = match &part.kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf" | b"udta" => {
                Some(film(source, part.inside, part.end, depth + 1)?)
            }
            b"stco" => chunks(source, &part, 4),
            b"co64" => chunks(source, &part, 8),
            b"meta" => film_items(source, &part),
            b"tkhd" => track_number(source, &part).map(|track| Film {
                tracks: vec![track],
                ..Film::default()
            }),
            b"dref" => data_is_here(source, &part).then(Film::default),
            b"saio" | b"mvex" | b"cmov" | b"sidx" | b"moof" => None,
            b"XMP_" => Some(Film {
                has_packet: true,
                ..Film::default()
            }),
            b"uuid" => Some(Film {
                has_packet: part.starts_with(source, XMP_UUID),
                ..Film::default()
            }),
            _ => Some(Film::default()),
        };
        let here = here.ok_or_else(|| unfollowed(&part.kind))?;
        film_of.positions.extend(here.positions);
        film_of.stretches.extend(here.stretches);
        film_of.tracks.extend(here.tracks);
        film_of.has_packet |= here.has_packet;
        if film_of.positions.len() > PIECES {
            return Err("its film has too many positions".to_string());
        }
    }
    Ok(film_of)
}

fn chunks(source: &[u8], part: &Part, width: usize) -> Option<Film> {
    let mut numbers = Walk::of(source, part);
    numbers.version()?;
    let count = numbers.value(4).filter(|count| *count <= PIECES as u64)?;
    let mut positions = Vec::new();
    for _ in 0..count {
        positions.push(numbers.field(width)?);
    }
    (numbers.at == part.end).then(|| Film {
        positions,
        ..Film::default()
    })
}

/// The positions of the items of a metadata box in a film.
fn film_items(source: &[u8], meta: &Part) -> Option<Film> {
    let with_version = meta.starts_with(source, &[0; 4]);
    let inside = parts_inside(source, meta.inside + if with_version { 4 } else { 0 }, meta.end)?;
    let mut film = Film::default();
    for iloc in inside.iter().filter(|part| part.is(b"iloc")) {
        let (widths, _, homes) = homes(source, iloc)?;
        if widths.base > 0 || widths.offset == 0 || widths.length == 0 {
            return None;
        }
        for home in &homes {
            if home.method != 0 || home.elsewhere {
                return None;
            }
            film.positions.extend(home.pieces.iter().map(|piece| piece.offset));
            film.stretches.extend(home.places());
        }
    }
    Some(film)
}

fn track_number(source: &[u8], tkhd: &Part) -> Option<u32> {
    let mut numbers = Walk::of(source, tkhd);
    let width = if numbers.version()? == 1 { 8 } else { 4 };
    numbers.value(width)?;
    numbers.value(width)?;
    numbers.id(4)
}

/// Whether all data of a film is in this file.
fn data_is_here(source: &[u8], dref: &Part) -> bool {
    let entries = parts_inside(source, dref.inside + 8, dref.end).filter(|_| dref.length() >= 8);
    let is_here = |part: &Part| part.inside(source).get(3).is_some_and(|flags| flags % 2 == 1);
    entries.is_some_and(|entries| entries.iter().all(is_here))
}

// ---------------------------------------------------------------------------------------------
// Writing

/// Stretches of the source with what takes their place. They do not overlap.
#[derive(Default)]
struct Changes(Vec<(usize, usize, Vec<u8>)>);

impl Changes {
    fn replace(&mut self, from: usize, to: usize, with: Vec<u8>) {
        self.0.push((from, to, with));
    }

    fn insert(&mut self, at: usize, new: Vec<u8>) {
        self.0.push((at, at, new));
    }

    /// Puts another number into a field of the source.
    fn number(&mut self, field: Field, value: u64) -> Refused<()> {
        if value > field.most() {
            return Err(not_for_this_edit("a number in its tables would be too large"));
        }
        let bytes = value.to_be_bytes();
        let bytes = bytes.get(8 - field.width.min(8)..).unwrap_or(&[]);
        self.replace(field.at, field.end(), bytes.to_vec());
        Ok(())
    }

    fn shifts(&self) -> Shifts {
        self.shifts_without((usize::MAX, usize::MAX))
    }

    /// The same without the change of this stretch.
    fn shifts_without(&self, stretch: (usize, usize)) -> Shifts {
        let lengths = self.0.iter().filter(|(from, to, _)| (*from, *to) != stretch);
        let lengths = lengths.map(|(from, to, with)| (*to as u64, (to - from) as u64, with.len() as u64));
        Shifts(lengths.filter(|(_, old, new)| old != new).collect())
    }

    fn applied(mut self, source: &[u8]) -> Option<Vec<u8>> {
        // Several that are put in at one place stay in their order, in front of what is replaced there.
        self.0.sort_by_key(|(from, to, _)| (*from, *to));
        let added: usize = self.0.iter().map(|(_, _, with)| with.len()).sum();
        let mut new = Vec::with_capacity(source.len() + added);
        let mut at = 0;
        for (from, to, with) in &self.0 {
            new.extend_from_slice(source.get(at..*from)?);
            new.extend_from_slice(with);
            at = *to;
        }
        new.extend_from_slice(source.get(at..)?);
        Some(new)
    }
}

/// The stretches that change their length: where each ends in the source, its old length and its new one.
struct Shifts(Vec<(u64, u64, u64)>);

impl Shifts {
    /// Where a byte of the source is in the new file: what is in front of it changed its length. What is put
    /// in at its place goes in front of it.
    fn now(&self, place: u64) -> Option<u64> {
        let mut now = place;
        for (_, old, new) in self.0.iter().filter(|(end, ..)| *end <= place) {
            now = now.checked_sub(*old)?.checked_add(*new)?;
        }
        Some(now)
    }
}

fn boxed(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    // What FastTagger makes is far below the 4 GiB of a box.
    let length = u32::try_from(content.len() + 8).unwrap_or(u32::MAX);
    [&length.to_be_bytes(), &kind[..], content].concat()
}

/// A packet with so much white space in front of its end mark, in lines as the XMP specification has them.
fn with_white_space(packet: &[u8], length: usize) -> Vec<u8> {
    const END: &[u8] = b"<?xpacket end=";
    let end = packet.windows(END.len()).rposition(|window| window == END);
    let (text, mark) = packet.split_at(end.unwrap_or(packet.len()));
    let white = (0..length).map(|n| if n % 100 == 99 { b'\n' } else { b' ' });
    [text, &white.collect::<Vec<u8>>(), mark].concat()
}

fn id_bytes(id: u32, wide: bool) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    if wide { bytes.to_vec() } else { bytes[2..].to_vec() }
}

/// A HEIC that can be edited.
struct Photo<'a> {
    source: &'a [u8],
    tables: Tables<'a>,
    media: Vec<Part>,
    film: Film,
}

/// The HEIC with the effects of a footprint. Only the packet, the entries of a new one, and the numbers that say
/// where something is and how long differ from the source.
pub(crate) fn edited(source: &[u8], footprint: &Footprint) -> Refused<Vec<u8>> {
    if source.len() as u64 > LARGEST_PHOTO {
        return Err(native::too_large());
    }
    native::no_exif(footprint)?;
    if footprint.renew_digest || footprint.effects.iter().any(|e| e.container == Container::Iptc) {
        return Err(not_for_this_edit("a HEIC file has no place for IPTC tags"));
    }
    let too_many = footprint.effects.iter().find(|effect| {
        let mut lists = [&effect.before, &effect.value].into_iter().flatten();
        lists.any(|items| items.len() > VALUES)
    });
    if let Some(effect) = too_many {
        return Err(not_for_this_edit(&format!(
            "the tag {} holds more than {VALUES} values, or would hold them",
            effect.tag
        )));
    }
    Photo::of(source)?.edited(footprint)
}

impl<'a> Photo<'a> {
    fn of(source: &'a [u8]) -> Refused<Photo<'a>> {
        let (all, end) = parts(source, 0, source.len());
        let behind = source.get(end..).unwrap_or(&[]);
        if all.is_empty() || behind.iter().any(|byte| *byte != 0) {
            return Err(unsupported("its boxes cannot be read to the end of the file"));
        }
        const UNFOLLOWED: [&[u8; 4]; 6] = [b"moof", b"mfra", b"sidx", b"ssix", b"meco", b"mere"];
        if let Some(part) = all.iter().find(|part| UNFOLLOWED.contains(&&part.kind)) {
            return Err(unsupported(&format!(
                "its box {} may hold positions that FastTagger does not follow",
                part.kind.escape_ascii()
            )));
        }
        let tables = Tables::of(source, &all).map_err(|why| unsupported(&why))?;
        let mut photo = Photo {
            source,
            tables,
            media: all.iter().filter(|part| part.is(b"mdat")).copied().collect(),
            film: Film::default(),
        };
        for moov in all.iter().filter(|part| part.is(b"moov")) {
            if moov.end - moov.at > TABLE_BYTES {
                return Err(unsupported("its film is too large"));
            }
            let film = film(source, moov.inside, moov.end, 0).map_err(|why| unsupported(&why))?;
            photo.film.positions.extend(film.positions);
            photo.film.stretches.extend(film.stretches);
            photo.film.tracks.extend(film.tracks);
            photo.film.has_packet |= film.has_packet;
        }
        for home in &photo.tables.homes {
            if home.elsewhere || home.method > 1 {
                return Err(unsupported(
                    "an item is stored in a way that FastTagger does not follow",
                ));
            }
            for place in home.places() {
                let (from, to) = photo.tables.stretch(home, place).map_err(|why| unsupported(&why))?;
                if home.method == 0 && photo.media_at(from, to).is_none() {
                    return Err(unsupported("the data of an item is not in its media data"));
                }
            }
        }
        let is_in_media = |(_, at): &(Field, u64)| {
            let at = usize::try_from(*at).ok();
            at.is_some_and(|at| photo.media_at(at, at + 1).is_some())
        };
        if !photo.film.positions.iter().all(is_in_media) {
            return Err(unsupported("a position in its film does not lead to its media data"));
        }
        let in_a_box = |part: &Part| part.is(b"uuid") && part.starts_with(source, XMP_UUID);
        if photo.film.has_packet || all.iter().any(in_a_box) {
            return Err(not_for_this_edit("it has an XMP packet that is not that of an item"));
        }
        Ok(photo)
    }

    /// The box of media data that holds this stretch.
    fn media_at(&self, from: usize, to: usize) -> Option<&Part> {
        let after = self.media.partition_point(|part| part.inside <= from);
        let part = self.media.get(after.checked_sub(1)?)?;
        (to <= part.end).then_some(part)
    }

    fn edited(&self, footprint: &Footprint) -> Refused<Vec<u8>> {
        let mut changes = Changes::default();
        // How many bytes the tables grow by.
        let mut grown = 0;
        let turns: Vec<&Effect> = footprint
            .effects
            .iter()
            .filter(|effect| effect.container == Container::ItemProperties)
            .collect();
        match turns.as_slice() {
            [] => {}
            [turn] => grown += self.turn(&mut changes, turn)?,
            _ => return Err(not_for_this_edit("a HEIC is turned by one rotation of its picture")),
        }
        let packet = self.edit_packet(&mut changes, footprint, &mut grown)?;
        if changes.0.is_empty() {
            return Ok(self.source.to_vec());
        }
        self.resize(&mut changes, &self.tables.meta, 0, grown)?;
        self.finish(changes, packet)
    }

    /// The changes of a turn of the picture: the rotation of the picture becomes the
    /// effect's, which turns it by so many quarters; what turns with it ([`Tables::turning`]) is turned by as many, so
    /// that each stays as it was to the picture. A rotation that only they have changes where it is; one that another
    /// item has too stays that one's, and they get a new one behind the last property. A picture without a rotation
    /// gets one in front of its mirror, or last, as the format orders them (crop, rotation, mirror). A tone-mapped
    /// picture keeps its rotation, and gets the size that its turned picture is shown in. Gives how many bytes the
    /// tables grow by.
    fn turn(&self, changes: &mut Changes, effect: &Effect) -> Refused<usize> {
        let (source, tables) = (self.source, &self.tables);
        let iprp = tables
            .iprp
            .ok_or_else(|| not_for_this_edit("it has no item properties"))?;
        let properties = Properties::of(source, &iprp).map_err(|why| not_for_this_edit(&why))?;
        let angle = |values: Option<&Vec<String>>| -> Refused<Option<u8>> {
            match values.map(Vec::as_slice) {
                None => Ok(None),
                Some([one]) => match one.parse::<u8>() {
                    Ok(angle) if angle <= 3 => Ok(Some(angle)),
                    _ => Err(not_for_this_edit("a rotation is a number of quarters, 0 to 3")),
                },
                Some(_) => Err(not_for_this_edit("a picture has one rotation")),
            }
        };
        let (planned, Some(to)) = (angle(effect.before.as_ref())?, angle(effect.value.as_ref())?) else {
            return Err(not_for_this_edit("the rotation of a picture is not removed"));
        };
        // The pictures that turn with it, and the tone-mapped ones made of them.
        let Turning { turned, toned } = tables.turning()?;
        let is_turned: HashSet<u32> = turned.iter().copied().collect();
        let sizes = self.sizes_of(&properties, &toned)?;
        // Each one's rotation (its association, its property and its angle) and mirror, which must be in this order.
        let mut each = Vec::new();
        for item in &turned {
            let entry = properties.entry(*item).map_err(|why| not_for_this_edit(&why))?;
            let entry = entry.ok_or_else(|| not_for_this_edit("a picture of it has no properties"))?;
            let kinds = entry
                .each
                .iter()
                .map(|(_, number, _)| properties.property(*number).map(|part| part.kind));
            let kinds: Vec<[u8; 4]> = kinds.flatten().collect();
            let place = |kind: &[u8; 4]| kinds.iter().position(|had| had == kind);
            let count = |kind: &[u8; 4]| kinds.iter().filter(|had| *had == kind).count();
            let ordered = match (place(b"clap"), place(b"irot"), place(b"imir")) {
                (Some(crop), Some(rotation), _) if crop > rotation => false,
                (_, Some(rotation), Some(mirror)) => rotation < mirror,
                (Some(crop), None, Some(mirror)) => crop < mirror,
                _ => true,
            };
            let once = [b"clap", b"irot", b"imir"].iter().all(|kind| count(kind) <= 1);
            if !ordered || !once || count(b"iscl") > 0 {
                return Err(not_for_this_edit(
                    "a picture of it has a second crop, rotation or mirror, or has them in the wrong order. Readers follow the order that the format sets",
                ));
            }
            let turns = properties.turns(source, *item).map_err(|why| not_for_this_edit(&why))?;
            let rotation = turns.iter().find(|turn| turn.kind == *b"irot");
            let mirror = turns.iter().find(|turn| turn.kind == *b"imir");
            if rotation.is_some_and(|turn| turn.value > 3) || mirror.is_some_and(|turn| turn.value > 1) {
                return Err(not_for_this_edit("a turn of a picture cannot be read"));
            }
            each.push((
                *item,
                entry,
                rotation.map(|turn| (turn.at, turn.number, turn.value)),
                mirror.map(|turn| turn.at),
            ));
        }
        let Some((_, _, rotation, mirror)) = each.first() else {
            return Err(not_for_this_edit("it has no picture"));
        };
        let now = rotation.map(|(_, _, angle)| angle);
        if now != planned {
            return Err(not_for_this_edit(
                "the turn was planned on another rotation than its picture has",
            ));
        }
        // So many quarters clockwise: a mirror behind the rotation turns it the other way.
        let now = now.unwrap_or(0);
        let quarters = match mirror {
            Some(_) => (to + 4 - now) % 4,
            None => (now + 4 - to) % 4,
        };
        let target = |angle: u8, mirrored: bool| match mirrored {
            true => (angle + quarters) % 4,
            false => (angle + 4 - quarters) % 4,
        };
        // The new rotations, by their angle, and their numbers.
        let first_new = properties.boxes.len() + 1;
        let most = if properties.wide { 0x7fff } else { 0x7f };
        let mut new_angles: Vec<u8> = Vec::new();
        let mut number_of = |angle: u8| -> Refused<u16> {
            let at = new_angles.iter().position(|had| *had == angle).unwrap_or_else(|| {
                new_angles.push(angle);
                new_angles.len() - 1
            });
            let number = u16::try_from(first_new + at).ok().filter(|number| *number <= most);
            number.ok_or_else(|| not_for_this_edit("its table of properties has no room for a new rotation"))
        };
        let association = |number: u16| -> Vec<u8> {
            match properties.wide {
                true => (0x8000 | number).to_be_bytes().to_vec(),
                false => vec![0x80 | u8::try_from(number).unwrap_or(0)],
            }
        };
        // Whether only turned pictures have a rotation.
        let alone = |number: u16| {
            let users = properties.users.get(&number).map_or(&[][..], Vec::as_slice);
            users.iter().all(|user| is_turned.contains(user))
        };
        let mut in_place: HashMap<u16, u8> = HashMap::new();
        let mut added = 0;
        for (_, entry, rotation, mirror) in &each {
            let to = target(rotation.map_or(0, |(_, _, angle)| angle), mirror.is_some());
            match rotation {
                Some((at, number, _)) => {
                    let place = in_place.get(number).copied();
                    let field = entry.each.get(*at).map(|(field, _, _)| *field);
                    let field = field.ok_or_else(|| not_for_this_edit("its item properties cannot be read"))?;
                    match place {
                        None if alone(*number) => {
                            in_place.insert(*number, to);
                        }
                        Some(angle) if angle == to => {}
                        // Another rotation, as essential as the one that it had.
                        _ => {
                            let essential = entry.each.get(*at).is_some_and(|(_, _, essential)| *essential);
                            let bit: u64 = match (essential, properties.wide) {
                                (false, _) => 0,
                                (true, true) => 0x8000,
                                (true, false) => 0x80,
                            };
                            changes.number(field, bit | u64::from(number_of(to)?))?;
                        }
                    }
                }
                None if to == 0 => {}
                None => {
                    let at = match mirror {
                        Some(at) => entry.each.get(*at).map_or(entry.end, |(field, _, _)| field.at),
                        None => entry.end,
                    };
                    let bytes = association(number_of(to)?);
                    added += bytes.len();
                    changes.number(entry.count, entry.each.len() as u64 + 1)?;
                    changes.insert(at, bytes);
                }
            }
        }
        for (number, angle) in in_place {
            let part = properties.property(number);
            let part = part.ok_or_else(|| not_for_this_edit("its item properties cannot be read"))?;
            changes.replace(part.inside, part.inside + 1, vec![angle]);
        }
        // The tone-mapped pictures: turned by a quarter, their width and height change places. A size
        // that only they have changes where it is; for one that another item has too, they get a new one behind the
        // new rotations.
        let mut new_sizes: Vec<(u32, u32)> = Vec::new();
        if quarters % 2 == 1 {
            let is_toned: HashSet<u32> = toned.iter().map(|(id, _)| *id).collect();
            let first_size = first_new + new_angles.len();
            let mut swapped: HashMap<u16, (u32, u32)> = HashMap::new();
            for size in &sizes {
                let users = properties.users.get(&size.number).map_or(&[][..], Vec::as_slice);
                let now = (size.height, size.width);
                if users.iter().all(|user| is_toned.contains(user)) {
                    swapped.insert(size.number, now);
                    continue;
                }
                let at = new_sizes.iter().position(|had| *had == now).unwrap_or_else(|| {
                    new_sizes.push(now);
                    new_sizes.len() - 1
                });
                let number = u16::try_from(first_size + at).ok().filter(|number| *number <= most);
                let number =
                    number.ok_or_else(|| not_for_this_edit("its table of properties has no room for a new size"))?;
                let bit: u64 = match (size.essential, properties.wide) {
                    (false, _) => 0,
                    (true, true) => 0x8000,
                    (true, false) => 0x80,
                };
                changes.number(size.field, bit | u64::from(number))?;
            }
            for (number, (width, height)) in swapped {
                let part = properties.property(number);
                let part = part.ok_or_else(|| not_for_this_edit("its item properties cannot be read"))?;
                let numbers = [width.to_be_bytes(), height.to_be_bytes()].concat();
                changes.replace(part.inside + 4, part.inside + 12, numbers);
            }
        }
        let mut new: Vec<u8> = new_angles.iter().flat_map(|angle| boxed(b"irot", &[*angle])).collect();
        for (width, height) in &new_sizes {
            let content = [&[0u8; 4][..], &width.to_be_bytes(), &height.to_be_bytes()].concat();
            new.extend(boxed(b"ispe", &content));
        }
        let grown = new.len() + added;
        self.resize(changes, &properties.ipco, 0, new.len())?;
        self.resize(changes, &properties.ipma, 0, added)?;
        self.resize(changes, &iprp, 0, grown)?;
        if !new.is_empty() {
            changes.insert(properties.ipco.end, new);
        }
        Ok(grown)
    }

    /// The size of each tone-mapped picture, which must be that of the picture it is made of as that is
    /// shown: a reader makes it of the turned picture. It has no turn of its own but a rotation, which stays.
    fn sizes_of(&self, properties: &Properties, toned: &[(u32, u32)]) -> Refused<Vec<Size>> {
        const OTHERWISE: &str = "readers could show a tone-mapped picture of it otherwise after a turn. That picture has its own crop, mirror or scale, or another size than its picture is shown in";
        let source = self.source;
        let mut sizes = Vec::new();
        for (id, picture) in toned {
            let each = |id: u32| -> Refused<Vec<(usize, &Part)>> {
                let entry = properties.entry(id).map_err(|why| not_for_this_edit(&why))?;
                let entry = entry.ok_or_else(|| not_for_this_edit(OTHERWISE))?;
                // The number 0 is no property.
                let named = entry.each.iter().enumerate().filter(|(_, (_, number, _))| *number > 0);
                let parts = named.map(|(at, (_, number, _))| properties.property(*number).map(|part| (at, part)));
                let parts: Option<Vec<(usize, &Part)>> = parts.collect();
                parts.ok_or_else(|| not_for_this_edit("an item has a property that is not there"))
            };
            let of_kind = |all: &[(usize, &Part)], kind: &[u8; 4]| -> Vec<usize> {
                all.iter()
                    .filter(|(_, part)| part.is(kind))
                    .map(|(at, _)| *at)
                    .collect()
            };
            let own = each(*id)?;
            let rotations = of_kind(&own, b"irot");
            let turned_otherwise = [b"clap", b"imir", b"iscl"]
                .iter()
                .any(|kind| !of_kind(&own, kind).is_empty());
            let angle = |all: &[(usize, &Part)], at: &[usize]| -> Option<u8> {
                match at {
                    [] => Some(0),
                    [one] => all
                        .get(*one)
                        .and_then(|(_, part)| Properties::value(source, part))
                        .filter(|a| *a <= 3),
                    _ => None,
                }
            };
            if turned_otherwise || angle(&own, &rotations).is_none() {
                return Err(not_for_this_edit(OTHERWISE));
            }
            let base = each(*picture)?;
            let extent = |all: &[(usize, &Part)]| -> Option<(usize, (u32, u32))> {
                match of_kind(all, b"ispe").as_slice() {
                    [one] => Some((*one, Properties::extent(source, all.get(*one)?.1)?)),
                    _ => None,
                }
            };
            let shown = extent(&base).zip(angle(&base, &of_kind(&base, b"irot")));
            let shown = shown.map(|((_, (width, height)), angle)| match angle % 2 {
                1 => (height, width),
                _ => (width, height),
            });
            let cropped = !of_kind(&base, b"clap").is_empty();
            let (Some((at, (width, height))), false) = (extent(&own), cropped) else {
                return Err(not_for_this_edit(OTHERWISE));
            };
            if shown != Some((width, height)) {
                return Err(not_for_this_edit(OTHERWISE));
            }
            let entry = properties.entry(*id).map_err(|why| not_for_this_edit(&why))?;
            let association = entry.and_then(|entry| entry.each.get(at));
            let (field, number, essential) = *association.ok_or_else(|| not_for_this_edit(OTHERWISE))?;
            sizes.push(Size {
                field,
                number,
                essential,
                width,
                height,
            });
        }
        Ok(sizes)
    }

    /// The edit of the picture's packet, or a new one. The packet that was there, where it is edited: its entry and
    /// the stretch of its bytes.
    fn edit_packet(
        &self,
        changes: &mut Changes,
        footprint: &Footprint,
        grown: &mut usize,
    ) -> Refused<Option<(u32, (usize, usize))>> {
        let packets = self.tables.entries.iter().filter(|entry| entry.is_packet());
        let packets: Vec<&Entry<'_>> = packets.filter(|e| self.tables.is_of_the_picture(e.id)).collect();
        let packet = match packets.as_slice() {
            [] => None,
            [one] if self.tables.says_it_is_of_the_picture(one.id) => Some(*one),
            // What is not edited may be as it is.
            _ if !footprint.containers.contains(&Container::Xmp) => return Ok(None),
            [_] => {
                return Err(not_for_this_edit(
                    "its XMP packet is not said to be that of the picture",
                ));
            }
            _ => return Err(unsupported("it has more than one XMP packet")),
        };
        let Some(packet) = packet else {
            if let Edited::Content(new) = xmp::edit(None, footprint)? {
                *grown += self.with_new(changes, &new)?;
            }
            return Ok(None);
        };
        let home = self.tables.home(packet.id);
        let Some((home, place)) = home.and_then(|home| Some((home, home.places().next()?))) else {
            return Err(not_for_this_edit("the tables do not say where its XMP packet is"));
        };
        if home.method != 0 || home.pieces.len() != 1 {
            return Err(not_for_this_edit("its XMP packet is not one piece of its media data"));
        }
        let unreadable = |why: String| not_for_this_edit(&format!("its XMP packet cannot be read: {why}"));
        let (from, to) = self.tables.stretch(home, place).map_err(unreadable)?;
        self.is_alone(home, from, to)?;
        // One without bytes is none.
        let text = (from < to).then(|| packet_of(self.source, &self.tables, packet));
        let text = text.transpose().map_err(unreadable)?;
        let edited = match xmp::edit_in_place(text.as_deref(), footprint)? {
            Edited::Content(edited) => edited,
            Edited::Unchanged | Edited::Removed => return Ok(None),
        };
        let edited = match packet.coding {
            b"deflate" => deflated(&edited),
            _ => edited,
        };
        let media = self.media_at(from, to);
        let media = *media.ok_or_else(|| not_for_this_edit("its XMP packet is not in its media data"))?;
        self.resize(changes, &media, to - from, edited.len())?;
        if let [piece] = home.pieces.as_slice() {
            changes.number(piece.length.0, edited.len() as u64)?;
        }
        changes.replace(from, to, edited);
        Ok(Some((home.id, (from, to))))
    }

    fn first_media(&self) -> Refused<Part> {
        let first = self.media.first().copied();
        first.ok_or_else(|| not_for_this_edit("it has no media data that a packet could be in"))
    }

    /// That nothing else uses the bytes of the packet.
    fn is_alone(&self, home: &Home, from: usize, to: usize) -> Refused<()> {
        let (from, to) = (from as u64, to as u64);
        let shares = |(at, length): (u64, u64)| at < to && at.saturating_add(length) > from;
        let others = self
            .tables
            .homes
            .iter()
            .filter(|other| other.id != home.id && other.method == 0);
        let mut others = others.flat_map(Home::places);
        let mut in_film = self.film.positions.iter().map(|(_, at)| (*at, 1));
        let mut stretches = self.film.stretches.iter().copied();
        match others.any(shares) || in_film.any(shares) || stretches.any(shares) {
            true => Err(not_for_this_edit("its XMP packet shares its bytes with something else")),
            false => Ok(()),
        }
    }

    /// The length of a box around a stretch that had `old` bytes and has `new` ones.
    fn resize(&self, changes: &mut Changes, part: &Part, old: usize, new: usize) -> Refused<()> {
        let Some(field) = part.size else { return Ok(()) };
        let length = part.end - part.at - old + new;
        changes.number(field, length as u64)
    }

    /// Writes where the pieces of an item are now.
    fn move_home(&self, changes: &mut Changes, shifts: &Shifts, home: &Home) -> Refused<()> {
        let unfit = || not_for_this_edit("the new place of an item's data does not fit into its tables");
        let before: Vec<u64> = home.places().map(|(at, _)| at).collect();
        let now: Option<Vec<u64>> = before.iter().map(|at| shifts.now(*at)).collect();
        let now = now.ok_or_else(unfit)?;
        let Some(lowest) = now.iter().min().copied().filter(|_| now != before) else {
            return Ok(());
        };
        // The base stays where it can. One that is used moves with all of its pieces.
        let base = home.base.1;
        let moved = before
            .first()
            .and_then(|first| (base + now.first()?).checked_sub(*first));
        let candidates = match base {
            0 => [Some(0), moved, Some(lowest)],
            base => [moved, Some(base), Some(lowest)],
        };
        let fits = |candidate: &u64| {
            let offsets = home.pieces.iter().map(|piece| piece.offset.0.most());
            let is_in = |(now, most): (&u64, u64)| now.checked_sub(*candidate).is_some_and(|offset| offset <= most);
            *candidate <= home.base.0.most() && now.iter().zip(offsets).all(is_in)
        };
        let new_base = candidates.into_iter().flatten().find(fits).ok_or_else(unfit)?;
        if new_base != base {
            changes.number(home.base.0, new_base)?;
        }
        for (piece, now) in home.pieces.iter().zip(&now) {
            let offset = now - new_base;
            if offset != piece.offset.1 {
                changes.number(piece.offset.0, offset)?;
            }
        }
        Ok(())
    }

    /// The new file: every other position follows what it leads to. The packet that was there and is edited (its
    /// entry and its stretch) moves with what is in front of it, and not with itself: one without bytes starts
    /// where what follows it starts.
    fn finish(&self, mut changes: Changes, packet: Option<(u32, (usize, usize))>) -> Refused<Vec<u8>> {
        // Numbers do not change the length of what they are in, so it does not matter which are there already.
        let shifts = changes.shifts();
        let of_packet = packet.map(|(_, stretch)| changes.shifts_without(stretch));
        let others = self.tables.homes.iter().filter(|home| home.method == 0);
        for home in others {
            match (packet, &of_packet) {
                (Some((id, _)), Some(own)) if id == home.id => self.move_home(&mut changes, own, home)?,
                _ => self.move_home(&mut changes, &shifts, home)?,
            }
        }
        for (field, at) in &self.film.positions {
            let now = shifts.now(*at);
            let now = now.ok_or_else(|| not_for_this_edit("a position in its film cannot be corrected"))?;
            if now != *at {
                changes.number(*field, now)?;
            }
        }
        let new = changes.applied(self.source);
        new.ok_or_else(|| not_for_this_edit("its tables cannot be changed safely"))
    }

    /// A new packet, with its entries: the changes, after those that are there. Gives how many bytes the tables
    /// grow by.
    fn with_new(&self, changes: &mut Changes, packet: &[u8]) -> Refused<usize> {
        let tables = &self.tables;
        let no_room = || not_for_this_edit("its tables have no room for a new item");
        let media = self.first_media()?;
        let id = self.free_id().ok_or_else(no_room)?;
        let widths = tables.widths;
        let is_wide = u16::try_from(id).is_err();
        let holds_links = !is_wide || tables.wide_links || tables.iref.is_none();
        let holds_home = (!is_wide || widths.id == 4) && widths.length > 0 && widths.offset + widths.base > 0;
        if !holds_links || !holds_home || tables.entries.len() >= ITEMS || tables.homes.len() >= ITEMS {
            return Err(no_room());
        }
        // The entry that says what it is: a hidden item without a name.
        let version = if is_wide { 3 } else { 2 };
        let infe = [
            &[version, 0, 0, 1],
            &id_bytes(id, is_wide)[..],
            &[0, 0],
            b"mime",
            &[0],
            RDF,
            &[0],
        ]
        .concat();
        let infe = boxed(b"infe", &infe);
        changes.number(tables.entry_count, tables.entries.len() as u64 + 1)?;
        self.resize(changes, &tables.iinf, 0, infe.len())?;
        let mut added = infe.len();
        changes.insert(tables.iinf.end, infe);
        // What it describes: the picture, and the tone-mapped one that is made of it.
        let wide = if tables.iref.is_some() {
            tables.wide_links
        } else {
            is_wide
        };
        let about = self.described();
        let mut cdsc = id_bytes(id, wide);
        cdsc.extend(u16::try_from(about.len()).unwrap_or(u16::MAX).to_be_bytes());
        about.iter().for_each(|other| cdsc.extend(id_bytes(*other, wide)));
        let cdsc = boxed(b"cdsc", &cdsc);
        let (at, links) = match &tables.iref {
            Some(iref) => {
                self.resize(changes, iref, 0, cdsc.len())?;
                (iref.end, cdsc)
            }
            None => {
                let content = [&[u8::from(wide), 0, 0, 0][..], &cdsc].concat();
                (tables.iinf.end, boxed(b"iref", &content))
            }
        };
        added += links.len();
        changes.insert(at, links);
        // Where it is. Its place is known when every length is.
        let mut home = id_bytes(id, widths.id == 4);
        home.extend(vec![0; if widths.version == 0 { 2 } else { 4 }]);
        let home_length = home.len() + widths.base + 2 + widths.index + widths.offset + widths.length;
        changes.number(tables.home_count, tables.homes.len() as u64 + 1)?;
        self.resize(changes, &tables.iloc, 0, home_length)?;
        added += home_length;
        let mut shifts = changes.shifts();
        shifts.0.push((tables.iloc.end as u64, 0, home_length as u64));
        let place = shifts.now(media.inside as u64).ok_or_else(no_room)?;
        let packet = with_white_space(packet, self.white_space(place, packet.len() as u64, &shifts));
        let (base, offset) = if widths.offset > 0 { (0, place) } else { (place, 0) };
        let mut field = |value: u64, width: usize| -> Refused<()> {
            if value > (Field { at: 0, width }).most() {
                return Err(no_room());
            }
            let bytes = value.to_be_bytes();
            home.extend_from_slice(bytes.get(8 - width..).unwrap_or(&[]));
            Ok(())
        };
        field(base, widths.base)?;
        field(1, 2)?;
        field(0, widths.index)?;
        field(offset, widths.offset)?;
        field(packet.len() as u64, widths.length)?;
        changes.insert(tables.iloc.end, home);
        // The packet itself.
        self.resize(changes, &media, 0, packet.len())?;
        changes.insert(media.inside, packet);
        Ok(added)
    }

    /// How much white space a new packet at `place` gets. ExifTool (and FPT, which reads with it) shows no
    /// directory twice, and knows a directory of a HEIC by a number: three times the place of a packet, and twice
    /// the place of an EXIF item with the place of the directory in it (measured). Where the two are
    /// the same, it shows only one of them, with a warning. Photos of phones have their EXIF item first in the media
    /// data, so behind a new packet. The white space, which the XMP specification suggests and ExifTool leaves too,
    /// keeps the numbers apart, also when an edit then makes the packet somewhat shorter or longer.
    fn white_space(&self, place: u64, length: u64, shifts: &Shifts) -> usize {
        const SHORTER: i64 = 2 * 1024;
        const LONGER: i64 = 2 * 4096;
        const MOST: i64 = 16 * 1024;
        let number = |value: u64| i64::try_from(value).unwrap_or(i64::MAX / 8);
        let blocks = self.tables.entries.iter().filter(|entry| entry.kind == *b"Exif");
        let blocks = blocks.filter_map(|entry| {
            let home = self.tables.home(entry.id).filter(|home| home.method == 0)?;
            let data = self.tables.data(self.source, entry.id, EXIF_BYTES).ok()?;
            let (at, _) = home.places().next()?;
            Some((number(shifts.now(at)?), tiff_at(&data)? as i64, number(home.length())))
        });
        let blocks: Vec<(i64, i64, i64)> = blocks.take(CONTAINERS).collect();
        let mut white = 0;
        // What keeps it apart from one block may bring it near another one.
        for _ in 0..CONTAINERS {
            let near = blocks.iter().filter_map(|(at, tiff, size)| {
                let apart = 3 * number(place) - 2 * (at + number(length) + white) - tiff;
                (-SHORTER < apart && apart < size + LONGER).then_some((apart + SHORTER) / 2 + 1)
            });
            match near.max() {
                Some(more) => white += more,
                None => break,
            }
        }
        usize::try_from(white).ok().filter(|_| white <= MOST).unwrap_or(0)
    }

    /// The items that a new packet describes.
    fn described(&self) -> Vec<u32> {
        let picture = self.tables.picture;
        let made_of_it = self
            .tables
            .links
            .iter()
            .filter(|link| link.kind == *b"dimg" && link.to.contains(&picture));
        let made_of_it: HashSet<u32> = made_of_it.map(|link| link.from).collect();
        let tone_mapped = self.tables.entries.iter().filter(|entry| entry.kind == *b"tmap");
        let tone_mapped = tone_mapped.map(|entry| entry.id).filter(|id| made_of_it.contains(id));
        let mut tone_mapped: Vec<u32> = tone_mapped.collect();
        tone_mapped.sort_unstable();
        [vec![picture], tone_mapped].concat()
    }

    /// The ID behind the last item's that nothing else has: an item, a group, a track or a reference.
    fn free_id(&self) -> Option<u32> {
        let tables = &self.tables;
        let items = tables.entries.iter().map(|entry| entry.id);
        let last = items.chain(tables.homes.iter().map(|home| home.id)).max()?;
        let mut taken: HashSet<u32> = tables.groups.iter().chain(&self.film.tracks).copied().collect();
        for link in &tables.links {
            taken.insert(link.from);
            taken.extend(&link.to);
        }
        (last.checked_add(1)?..=u32::MAX).find(|id| !taken.contains(id))
    }
}
