//! The native metadata backend (SPEC.md §10): the JPEG container, the EXIF reader, and all of the
//! native code put together.
//!
//! [`NativeBackend`] is the product's implementation of [`MetadataBackend`]. It works in the thread
//! that calls it, starts no program and no thread, and has no state. It reads a photo out of the
//! bytes that it is given ([`read`]), and it writes one new file, which it makes in memory first:
//!
//! - [`Container::parse`] reads the segments of a photo with `img-parts`, keeps the bytes between
//!   them (which the crate drops), and makes the **identity check**: encoded again without a change,
//!   they must be the source byte for byte;
//! - [`crate::xmp::edit`] and [`crate::iptc::edit`] edit the contents of the two segments that the
//!   effects of a footprint are about;
//! - [`Container::with`] builds the bytes of the edited photo: the XMP and the Photoshop segment
//!   are replaced where they are, removed, or created behind the last EXIF block, as ExifTool does,
//!   and every other byte stays as it is. A list of image resources that is split over several
//!   Photoshop segments is put together where the first of them is, in one segment, or cut again
//!   where a segment is full. Of several lists, which other segments lie between, only those are
//!   written that the edit changes.
//!
//! Whether a photo may be edited at all is the JpegInspector's answer ([`crate::jpeg`]), which
//! shares no code with this module. The EXIF and ICC setters of `img-parts` are never used: they
//! rewrite the index of further images (MPF).

use crate::commit::{self, BackendDiagnostics, MetadataBackend, PrepareRequest, Reading};
use crate::exif_tags::{BINARY_TAGS, GPS_TAGS, MAIN_TAGS};
use crate::jpeg;
use crate::model::{
    Error, ErrorKind, MetadataValue, NOT_DECODED, NOTES, Refusal, RefusalCode, Result, Snapshot, TagId, TagOccurrence,
    hex,
};
use crate::plan::Footprint;
use crate::{iptc, native_heic, native_png, xmp};
use img_parts::Bytes;
use img_parts::jpeg::{Jpeg, JpegSegment, markers};
use md5::{Digest, Md5};
use std::borrow::Cow;

const JFIF: &[u8] = b"JFIF\0";
const JFXX: &[u8] = b"JFXX\0";
const EXIF: &[u8] = b"Exif\0\0";

/// The most bytes that a segment holds besides its marker and its length.
const SEGMENT_LIMIT: usize = 65_533;
/// The most segments of a photo. Real ones have some dozens, and some hundreds with a large part of
/// extended XMP.
const SEGMENTS: usize = 20_000;
/// The most tag occurrences of a photo, over all its containers. Each reader has its own limits; a
/// photo that is near several of them has more than anybody looks at.
const OCCURRENCES: usize = 150_000;

type Refused<T> = std::result::Result<T, Refusal>;

// ---------------------------------------------------------------------------------------------
// The segments of a photo, as they lie in the file

/// A segment, or the stretch of a file that says it is one and is cut off.
struct Part<'a> {
    marker: u8,
    contents: &'a [u8],
    /// Where the contents start, counted from the start of the walk.
    at: usize,
    /// The file ends before the segment does.
    cut: bool,
    /// Where the segment ends by its length, counted from the start of the walk, also when the file
    /// ends before; where its length would end, when the file ends before that too.
    ends: usize,
}

/// Reads the segment whose marker is at `at`, and gives where it ends.
fn part(bytes: &[u8], at: usize) -> Option<(Part<'_>, usize)> {
    let marker = *bytes.get(at + 1)?;
    let start = bytes.len().min(at + 4);
    let length = bytes.get(at + 2..).and_then(<[u8]>::first_chunk);
    // The length counts itself.
    let end = length.map(|l| at + 2 + usize::from(u16::from_be_bytes(*l)));
    let whole = end.and_then(|end| bytes.get(start..end));
    let part = Part {
        marker,
        contents: whole.or(bytes.get(start..)).unwrap_or(&[]),
        at: start,
        cut: whole.is_none(),
        ends: end.unwrap_or(at + 4),
    };
    let end = end.filter(|_| whole.is_some()).unwrap_or(bytes.len());
    Some((part, end))
}

/// The segments in front of the first scan.
struct Header<'a> {
    parts: Vec<Part<'a>>,
    /// Where the first scan header is.
    scan: Option<usize>,
    /// There are more than [`SEGMENTS`]; the others are not listed.
    too_many: bool,
    /// A marker that no file has. It may have contents or not: nobody says so.
    reserved: bool,
    /// There is a second start of the image, or stray bytes directly behind the start of the file.
    unwritable: bool,
    /// How many markers without contents there are.
    bare: usize,
    /// How many stray bytes there are: neither of a segment nor fill bytes.
    stray: usize,
}

/// Whether this marker has no length and no contents: FF 00, TEM and RST.
fn is_bare(marker: u8) -> bool {
    matches!(marker, 0x00 | 0x01 | markers::RST0..=markers::RST7)
}

/// Walks the segments in front of the first scan. Fill bytes, stray bytes and markers without
/// content are skipped: whether they may be there is the question of who wants to write. A file
/// that is no JPEG has no segments, and one that ends early has those before its end.
fn header(source: &[u8]) -> Header<'_> {
    let mut header = Header {
        parts: Vec::new(),
        scan: None,
        too_many: false,
        reserved: false,
        unwritable: false,
        bare: 0,
        stray: 0,
    };
    if !source.starts_with(&[0xff, 0xd8]) {
        return header;
    }
    let mut at = 2;
    while let Some(&byte) = source.get(at) {
        match (byte, source.get(at + 1)) {
            (0xff, Some(&marker)) if is_bare(marker) => {
                header.bare += 1;
                at += 2;
            }
            (0xff, Some(&markers::SOI)) => {
                header.unwritable = true;
                at += 2;
            }
            (0xff, Some(&markers::SOS)) => {
                header.scan = Some(at);
                break;
            }
            (0xff, Some(&markers::EOI)) => break,
            (0xff, Some(marker)) if *marker != 0xff => {
                let Some((part, end)) = part(source, at) else { break };
                if header.parts.len() == SEGMENTS {
                    header.too_many = true;
                    break;
                }
                header.reserved |= matches!(part.marker, 0x02..=0xbf);
                header.parts.push(part);
                at = end;
            }
            (0xff, _) => at += 1,
            _ => {
                header.unwritable |= at == 2;
                header.stray += 1;
                at += 1;
            }
        }
    }
    header
}

/// How long the first bytes of a file must be at least for the walk to its first scan to go on, when
/// they do not hold all of its segments in front of that scan: the end of the segment that they end
/// in, or their own length when that is not known. `None` when they hold them all, or more of the
/// file would not be read as a photo either.
pub fn head_wants(head: &[u8]) -> Option<usize> {
    let found = header(head);
    if !head.starts_with(&[0xff, 0xd8]) || found.scan.is_some() || found.too_many {
        return None;
    }
    let cut = found.parts.last().filter(|part| part.cut);
    Some(cut.map_or(head.len(), |part| part.ends))
}

/// Walks a photo from its first scan header on, gives each segment in front of the end of the
/// image, and returns where that end is; `None` when the image has none.
fn behind_the_scan<'a>(tail: &'a [u8], mut found: impl FnMut(Part<'a>)) -> Option<usize> {
    let mut at = 0;
    loop {
        at += tail.get(at..)?.iter().position(|b| *b == 0xff)?;
        match *tail.get(at + 1)? {
            // Coded data, restart markers, and others without contents.
            marker if is_bare(marker) => at += 2,
            // A fill byte: the marker is still to come.
            0xff => at += 1,
            markers::EOI => return Some(at + 2),
            _ => {
                let (part, end) = part(tail, at)?;
                found(part);
                at = end;
            }
        }
    }
}

/// Where the first scan header is, when `bytes` (the start of a JPEG file, or all of it) holds
/// every segment in front of it completely. `None` when there is none, or the bytes end before it.
/// [`read`] of the bytes up to there finds the tags of a photo's containers; what a file hides
/// behind its scans is not in them (the search index, SPEC.md §15).
pub fn header_end(bytes: &[u8]) -> Option<usize> {
    header(bytes).scan
}

/// A segment that FastTagger may replace, create or remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataSegment {
    /// APP1 with the standard XMP packet. Extended XMP is another segment and is never touched.
    Xmp,
    /// APP13 with the Photoshop image resources, the IPTC block among them.
    Photoshop,
    /// APP1 with the EXIF block, of which only the orientation is written ([`edit_exif`]).
    Exif,
}

impl MetadataSegment {
    fn marker(self) -> u8 {
        match self {
            MetadataSegment::Xmp | MetadataSegment::Exif => markers::APP1,
            MetadataSegment::Photoshop => markers::APP13,
        }
    }

    /// The bytes that say what the segment is; the content follows them.
    fn identifier(self) -> &'static [u8] {
        match self {
            MetadataSegment::Xmp => b"http://ns.adobe.com/xap/1.0/\0",
            MetadataSegment::Photoshop => b"Photoshop 3.0\0",
            MetadataSegment::Exif => EXIF,
        }
    }

    fn name(self) -> &'static str {
        match self {
            MetadataSegment::Xmp => "XMP",
            MetadataSegment::Photoshop => "Photoshop",
            MetadataSegment::Exif => "EXIF",
        }
    }

    /// The most bytes of the content that one segment holds.
    pub fn of_one_segment(self) -> usize {
        SEGMENT_LIMIT - self.identifier().len()
    }

    /// The most bytes that [`Edit::Set`] can store: of an XMP packet, which is never split, what one
    /// segment holds, and of a list of image resources as much as is read.
    pub fn limit(self) -> usize {
        match self {
            MetadataSegment::Xmp | MetadataSegment::Exif => self.of_one_segment(),
            MetadataSegment::Photoshop => PHOTOSHOP_JOINED,
        }
    }

    /// Refuses a content that is too long to be stored.
    pub fn check_length(self, length: usize) -> Refused<()> {
        if length <= self.limit() {
            return Ok(());
        }
        let holds = match self {
            MetadataSegment::Xmp | MetadataSegment::Exif => "its JPEG segment holds",
            MetadataSegment::Photoshop => "its JPEG segments together hold",
        };
        Err(Refusal::new(
            RefusalCode::InvalidValue,
            format!(
                "The {} data would have {length} bytes, and {holds} at most {}.",
                self.name(),
                self.limit()
            ),
        ))
    }

    fn is(self, marker: u8, contents: &[u8]) -> bool {
        marker == self.marker() && contents.starts_with(self.identifier())
    }
}

/// What happens to one segment, or to the Photoshop segments of one list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Edit<'a> {
    #[default]
    Keep,
    /// Replaces the content (the bytes behind the identifier), or creates the segment; as many of them
    /// as hold a list of image resources.
    Set(&'a [u8]),
    /// Removes the segment, if it is there.
    Remove,
}

/// What a writer makes of the content of its segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edited {
    /// The segment stays as it is, or stays absent.
    Unchanged,
    /// The new content of the segment.
    Content(Vec<u8>),
    /// Nothing is left: the segment goes.
    Removed,
}

impl Edited {
    pub fn as_edit(&self) -> Edit<'_> {
        match self {
            Edited::Unchanged => Edit::Keep,
            Edited::Content(content) => Edit::Set(content),
            Edited::Removed => Edit::Remove,
        }
    }
}

/// The edits of one photo: one new file comes out of all of them together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Edits<'a> {
    pub xmp: Edit<'a>,
    /// One for each list of image resources, in their order; a list without one is kept. A photo that
    /// has no list gets one by the first.
    pub photoshop: &'a [Edit<'a>],
    /// The EXIF block. It is never removed.
    pub exif: Edit<'a>,
}

/// What a photo is made of in front of its first scan.
#[derive(Debug, Clone)]
enum Item<'a> {
    Segment(JpegSegment),
    /// Bytes that are no segment, which may be what the length of the segment in front of them left
    /// out: they stay behind it.
    Stray(&'a [u8]),
    /// Fill bytes, which are part of the marker behind them.
    Fill(&'a [u8]),
    /// A marker without contents: a segment of its own, which stays where it is.
    Bare(&'a [u8]),
}

impl Item<'_> {
    fn segment(&self) -> Option<&JpegSegment> {
        match self {
            Item::Segment(segment) => Some(segment),
            Item::Stray(_) | Item::Fill(_) | Item::Bare(_) => None,
        }
    }

    fn is(&self, kind: MetadataSegment) -> bool {
        self.segment().is_some_and(|s| kind.is(s.marker(), s.contents()))
    }
}

/// The bytes between two segments as items: stray bytes up to a 0xFF, fill bytes, and markers without
/// contents. At the end, all 0xFF are fill bytes of the marker that follows; elsewhere the last of them
/// is of a marker without contents.
fn between(mut bytes: &[u8]) -> impl Iterator<Item = Item<'_>> {
    std::iter::from_fn(move || {
        let run = bytes.iter().take_while(|b| **b == 0xff).count();
        let (item, length): (fn(_) -> _, usize) = match run {
            0 => (
                Item::Stray,
                bytes.iter().position(|b| *b == 0xff).unwrap_or(bytes.len()),
            ),
            1 if bytes.len() > 1 => (Item::Bare, 2),
            _ if run == bytes.len() => (Item::Fill, run),
            _ => (Item::Fill, run - 1),
        };
        let (taken, rest) = bytes.split_at_checked(length).filter(|_| length > 0)?;
        bytes = rest;
        Some(item(taken))
    })
}

/// A photo that passed the identity check.
pub struct Container<'a> {
    /// From behind the start marker to the first scan header, without a gap.
    items: Vec<Item<'a>>,
    /// From the first scan header to the end of the file.
    tail: &'a [u8],
}

pub(crate) fn unsupported(reason: &str) -> Refusal {
    Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only: {reason}."),
    )
}

pub(crate) fn not_for_this_edit(reason: &str) -> Refusal {
    Refusal::new(
        RefusalCode::UnsupportedProfile,
        format!("This photo is read-only for this edit: {reason}."),
    )
}

pub(crate) fn too_large() -> Refusal {
    unsupported(&format!(
        "it is larger than {} MiB, or has more than {SEGMENTS} segments or {OCCURRENCES} tags",
        commit::LARGEST_PHOTO / (1024 * 1024)
    ))
}

impl<'a> Container<'a> {
    /// Reads the segments of `source`. A photo that does not come out byte for byte when it is
    /// encoded again is refused: an edit would lose the difference too.
    pub fn parse(source: &'a [u8]) -> Refused<Container<'a>> {
        // What the crate is given is within the bounds of SPEC.md §10.2.
        if source.len() as u64 > commit::LARGEST_PHOTO {
            return Err(too_large());
        }
        let found = header(source);
        // A marker without contents is a segment too.
        if found.too_many || found.parts.len() + found.bare > SEGMENTS {
            return Err(too_large());
        }
        // The crate takes a reserved marker for one without contents, so behind one it may find
        // more segments than were counted.
        if found.reserved {
            return Err(unsupported("it has a reserved marker in front of the picture data"));
        }
        // Nor is it given what is refused whatever it makes of it.
        if found.unwritable {
            return Err(unsupported(
                "it has a second start-of-image marker before the picture data, or bytes that are no marker after its start",
            ));
        }
        let unreadable = || unsupported("its JPEG segments cannot be read to the start of the picture data");
        let jpeg = Jpeg::from_bytes(Bytes::copy_from_slice(source)).map_err(|_| unreadable())?;
        let Some(tail) = found.scan.and_then(|scan| source.get(scan..)) else {
            return Err(unsupported("it has no picture data"));
        };
        // The crate reads the segments, and the walk above knows where each of them is.
        let segments = || jpeg.segments().iter().take_while(|s| s.marker() != markers::SOS);
        let walked = found.parts.iter().map(|part| (part.marker, part.contents));
        if !segments().map(|s| (s.marker(), s.contents().as_ref())).eq(walked) {
            return Err(unreadable());
        }
        let mut items = Vec::new();
        let mut at = 2;
        for (part, segment) in found.parts.iter().zip(segments()) {
            items.extend(between(source.get(at..part.at.saturating_sub(4)).unwrap_or(&[])));
            items.push(Item::Segment(segment.clone()));
            at = part.at + part.contents.len();
        }
        items.extend(between(source.get(at..source.len() - tail.len()).unwrap_or(&[])));
        let container = Container { items, tail };
        match container.encoded(&container.items) == source {
            true => Ok(container),
            false => Err(unsupported(
                "its JPEG segments, joined again, are not the same as the file",
            )),
        }
    }

    /// The bytes of the photo with `items` in front of its scan.
    fn encoded(&self, items: &[Item<'_>]) -> Vec<u8> {
        let mut bytes = vec![markers::P, markers::SOI];
        for item in items {
            match item {
                Item::Segment(segment) => bytes.extend_from_slice(&segment.clone().encoder().bytes()),
                Item::Stray(kept) | Item::Fill(kept) | Item::Bare(kept) => bytes.extend_from_slice(kept),
            }
        }
        bytes.extend_from_slice(self.tail);
        bytes
    }

    /// Where the segments of this kind are, which can be edited in place: one, or Photoshop segments,
    /// of which those directly behind each other hold one list of image resources together. A second
    /// XMP segment, and one behind the first scan (which cannot be edited in place) are a refusal.
    /// Empty when the photo has none.
    fn positions(&self, kind: MetadataSegment) -> Refused<Vec<Vec<usize>>> {
        let found = places_of(&self.items, kind);
        if kind != MetadataSegment::Photoshop && found.iter().flatten().count() > 1 {
            return Err(unsupported(&format!("it has more than one {} segment", kind.name())));
        }
        // No item is there, so without this an edit would create a second one.
        let mut behind = false;
        behind_the_scan(self.tail, |part| behind |= kind.is(part.marker, part.contents));
        if behind {
            return Err(unsupported(&format!(
                "it has a {} segment behind the start of the picture data",
                kind.name()
            )));
        }
        Ok(found)
    }

    /// The content of the one segment of this kind, or of the one list of image resources; `None` when
    /// the photo has none.
    pub fn content(&self, kind: MetadataSegment) -> Refused<Option<Cow<'_, [u8]>>> {
        let mut contents = self.contents(kind)?;
        match contents.len() {
            0 | 1 => Ok(contents.pop()),
            _ => Err(unsupported(&format!(
                "it has {} segments that do not lie directly behind each other",
                kind.name()
            ))),
        }
    }

    /// The content of the segment, or of each list of image resources in their order: of one that is
    /// split over several Photoshop segments, what they hold together. Empty when the photo has none.
    pub fn contents(&self, kind: MetadataSegment) -> Refused<Vec<Cow<'_, [u8]>>> {
        let runs = self.positions(kind)?;
        let runs: Vec<Vec<&[u8]>> = runs.iter().map(|run| contents_of(&self.items, run, kind)).collect();
        joined(&runs).map_err(|why| unsupported(&why))
    }

    /// The extended part of the photo's XMP, read completely; `None` for a photo without one. A part
    /// that cannot be read completely makes the photo read-only (SPEC.md §10.6).
    fn extended_xmp(&self) -> Refused<Option<xmp::Packet>> {
        let segments = self.items.iter().filter_map(Item::segment);
        let parts: Vec<&[u8]> = segments
            .filter(|s| s.marker() == markers::APP1)
            .filter_map(|s| s.contents().strip_prefix(EXTENDED_XMP))
            .collect();
        let mut behind = false;
        behind_the_scan(self.tail, |part| {
            behind |= part.marker == markers::APP1 && part.contents.starts_with(EXTENDED_XMP);
        });
        if behind {
            return Err(unsupported(
                "it has a segment of extended XMP behind the start of the picture data",
            ));
        }
        // A packet that cannot be read names nothing, and is refused where it is to be edited.
        let content = self.content(MetadataSegment::Xmp).unwrap_or_default();
        let standard = content.and_then(|content| xmp::Packet::parse(&content).ok());
        extended_xmp(&parts, standard.as_ref()).map_err(|why| unsupported(&why))
    }

    /// The bytes of the photo with `edits`. Only the edited segments differ from the source. A new
    /// segment goes where ExifTool puts it ([`new_place`]); when both are created, the
    /// Photoshop segment comes first, as with ExifTool. The Photoshop segments of a split list are
    /// put together where the first of them is, as with ExifTool ([`segments`]). A list without an edit
    /// stays as it is.
    pub fn with(&self, edits: &Edits<'_>) -> Refused<Vec<u8>> {
        Ok(self.encoded(&self.items_with(edits)?))
    }

    /// What the photo with `edits` is made of in front of its scan.
    fn items_with(&self, edits: &Edits<'_>) -> Refused<Vec<Item<'a>>> {
        let mut items = self.items.clone();
        let xmp = (MetadataSegment::Xmp, std::slice::from_ref(&edits.xmp));
        let photoshop = (MetadataSegment::Photoshop, edits.photoshop);
        // XMP is first, so that its place is that of the source's list, also where the other edit
        // removes the Photoshop segment. The other kind's edit can move a position, so each is
        // looked up in the list as it is then. But a packet that goes is last: it may lie between two
        // lists of image resources, and where a new one goes is told by the source's list too, as with
        // ExifTool (observed).
        let lists = places_of(&items, MetadataSegment::Photoshop).len();
        // The EXIF block comes before both: the place of a new one is told by nothing else, and new ones of
        // the others go behind it, as with ExifTool (observed).
        if edits.exif == Edit::Remove {
            return Err(Refusal::new(
                RefusalCode::UnverifiedMapping,
                "FastTagger does not remove an EXIF block.",
            ));
        }
        let exif = (MetadataSegment::Exif, std::slice::from_ref(&edits.exif));
        let order = match edits.xmp {
            Edit::Remove => [exif, photoshop, xmp],
            Edit::Keep | Edit::Set(_) => [exif, xmp, photoshop],
        };
        for (kind, edits) in order {
            if edits.iter().all(|edit| *edit == Edit::Keep) {
                continue;
            }
            // Refuses what cannot be edited in place.
            self.positions(kind)?;
            // From the last one on, so that those in front stay where they are.
            let places = places_of(&items, kind);
            for (n, edit) in edits.iter().enumerate().rev() {
                if *edit == Edit::Keep {
                    continue;
                }
                let mut places = places.get(n).cloned().unwrap_or_default();
                let mut set = None;
                if let Edit::Set(content) = edit {
                    let new = segments(kind, content)?.into_iter().map(Item::Segment);
                    // They take the place of the first that is there. The other parts of a list that was
                    // split go.
                    let place = match places.is_empty() {
                        false => {
                            let first = places.remove(0);
                            first..first + 1
                        }
                        true => {
                            let place = new_place(&items, kind);
                            place..place
                        }
                    };
                    set = Some((place, new));
                }
                for index in places.into_iter().rev() {
                    remove(&mut items, index);
                }
                if let Some((place, new)) = set {
                    items.splice(place, new);
                }
            }
        }
        // A new segment goes behind the stray bytes that follow there, also those that lay behind the packet.
        let is_new = |item: &&Item<'_>| lists == 0 && item.is(MetadataSegment::Photoshop);
        let in_front = items.iter().take_while(|item| !is_new(item)).count();
        let new = items.iter().skip(in_front).take_while(is_new).count();
        let behind = items.iter().skip(in_front + new);
        let strays = behind.take_while(|item| matches!(item, Item::Stray(_))).count();
        if let Some(moved) = items.get_mut(in_front..in_front + new + strays) {
            moved.rotate_left(new);
        }
        // Such a file is no JPEG for other programs. (ExifTool makes one, and refuses to read it.)
        if matches!(items.first(), Some(Item::Stray(_))) {
            return Err(Refusal::new(
                RefusalCode::UnsupportedProfile,
                "This photo is read-only for this edit: it would remove the segment at the start of the file. The bytes after that segment are no segment.",
            ));
        }
        // Lists that a packet lay between come to lie together when it goes, and are one list then, which
        // ends where the first of them does not have its padding. (ExifTool makes such a file too, and
        // reads nothing of it any more.)
        let runs = places_of(&items, MetadataSegment::Photoshop);
        let may_come_together = edits.xmp == Edit::Remove && runs.len() < lists;
        let is_list = |run: &Vec<usize>| iptc::is_list(&contents_of(&items, run, MetadataSegment::Photoshop).concat());
        if may_come_together && !runs.iter().all(is_list) {
            return Err(not_for_this_edit(
                "it would remove the XMP packet between two lists of image resources, which could not be read together",
            ));
        }
        // What is written is within the bounds of what is read: all lists together.
        if edits.photoshop.iter().any(|edit| matches!(edit, Edit::Set(_))) {
            let contents = |run: &Vec<usize>| contents_of(&items, run, MetadataSegment::Photoshop);
            let parts: Vec<&[u8]> = runs.iter().flat_map(contents).collect();
            MetadataSegment::Photoshop.check_length(parts.iter().map(|part| part.len()).sum())?;
            if parts.len() > PHOTOSHOP_SEGMENTS {
                return Err(not_for_this_edit(&format!(
                    "it would have more than {PHOTOSHOP_SEGMENTS} Photoshop segments"
                )));
            }
        }
        Ok(items)
    }
}

/// The segments of this kind as places in the list, those together that lie directly behind each other,
/// with nothing but fill bytes and stray bytes between them.
fn places_of(items: &[Item<'_>], kind: MetadataSegment) -> Vec<Vec<usize>> {
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut is_behind = false;
    for (index, item) in items.iter().enumerate() {
        match item {
            _ if item.is(kind) => {
                match runs.last_mut().filter(|_| is_behind) {
                    Some(run) => run.push(index),
                    None => runs.push(vec![index]),
                }
                is_behind = true;
            }
            Item::Stray(_) | Item::Fill(_) => {}
            Item::Segment(_) | Item::Bare(_) => is_behind = false,
        }
    }
    runs
}

/// What the segments at these places hold.
fn contents_of<'i>(items: &'i [Item<'_>], places: &[usize], kind: MetadataSegment) -> Vec<&'i [u8]> {
    let segments = places.iter().filter_map(|index| items.get(*index)?.segment());
    segments
        .filter_map(|s| s.contents().get(kind.identifier().len()..))
        .collect()
}

/// Takes a segment out of the list. What was in front of it and what was behind it come together. Fill
/// bytes and stray bytes would be a marker, so those of the segment go with it. (There are several
/// where another segment went before.)
fn remove(items: &mut Vec<Item<'_>>, index: usize) {
    items.remove(index);
    let mut behind = index;
    while let Some(fill) = behind.checked_sub(1)
        && let (Some(Item::Fill(_)), Some(Item::Stray(_))) = (items.get(fill), items.get(behind))
    {
        items.remove(fill);
        behind = fill;
    }
}

/// What segments with these contents hold, those of one run together: a list of image resources is cut
/// where it does not fit one segment, anywhere. Says why, where all of them are over the bounds.
fn joined<'a>(runs: &[Vec<&'a [u8]>]) -> std::result::Result<Vec<Cow<'a, [u8]>>, String> {
    let all = || runs.iter().flatten();
    if all().count() > PHOTOSHOP_SEGMENTS {
        return Err(format!("it has more than {PHOTOSHOP_SEGMENTS} Photoshop segments"));
    }
    if all().map(|part| part.len()).sum::<usize>() > PHOTOSHOP_JOINED {
        return Err(format!(
            "its Photoshop segments hold more than {PHOTOSHOP_JOINED} bytes"
        ));
    }
    let content = |run: &Vec<&'a [u8]>| match run.as_slice() {
        [one] => Cow::Borrowed(*one),
        several => Cow::Owned(several.concat()),
    };
    Ok(runs.iter().map(content).collect())
}

/// The new segments with this content: one, or a list of image resources that is longer than one
/// segment in several, cut where a segment is full, as ExifTool cuts it (observed). `img-parts` panics
/// when it encodes a segment over the limit.
fn segments(kind: MetadataSegment, content: &[u8]) -> Refused<Vec<JpegSegment>> {
    kind.check_length(content.len())?;
    let segment = |part: &[u8]| {
        let contents = [kind.identifier(), part].concat();
        JpegSegment::new_with_contents(kind.marker(), Bytes::from(contents))
    };
    let mut parts: Vec<&[u8]> = content.chunks(kind.of_one_segment()).collect();
    // One that holds nothing is a segment too.
    if parts.is_empty() {
        parts.push(content);
    }
    Ok(parts.into_iter().map(segment).collect())
}

/// Where a new segment of this kind goes, as the place in the list: behind the last EXIF block, for
/// XMP also behind the last Photoshop segment, and behind the APP0 segments that follow there.
/// Where there is neither, behind the APP0 segments at the front. That is where ExifTool puts it
/// (observed), so an edit moves nothing that ExifTool would leave in its place. It goes behind the
/// stray bytes that follow there (observed too), and in front of the fill bytes of the next marker.
/// A marker without contents is none of these, so it goes in front of one (observed).
fn new_place(items: &[Item<'_>], kind: MetadataSegment) -> usize {
    let is_anchor = |item: &Item<'_>| {
        let is_exif = |s: &JpegSegment| s.marker() == markers::APP1 && s.contents().starts_with(EXIF);
        let is_photoshop = item.is(MetadataSegment::Photoshop);
        item.segment().is_some_and(is_exif) || (kind == MetadataSegment::Xmp && is_photoshop)
    };
    let anchored = items.iter().rposition(is_anchor).map_or(0, |last| last + 1);
    let mut place = anchored;
    for (index, item) in items.iter().enumerate().skip(anchored) {
        match item {
            Item::Segment(segment) if segment.marker() != markers::APP0 => break,
            Item::Bare(_) => break,
            Item::Segment(_) | Item::Stray(_) => place = index + 1,
            Item::Fill(_) => {}
        }
    }
    place
}

// ---------------------------------------------------------------------------------------------
// EXIF (SPEC.md §10.9)

/// The most EXIF segments of one photo that are read. Each holds at most 64 KiB.
const EXIF_SEGMENTS: usize = 8;
/// The most directory entries of one EXIF segment, over all its directories. A segment cannot hold
/// more than 5460 in one directory; real ones hold a few hundred.
const EXIF_ENTRIES: usize = 8192;
/// The most bytes that the entries of one EXIF segment may announce together for their values.
/// The values of a segment are at most its own size, so more means that they overlap, which no
/// camera does; the parser would copy each of them.
const EXIF_VALUE_BYTES: usize = 256 * 1024;

/// Tags that hold another structure (an XMP packet, IPTC, Photoshop resources, a colour profile,
/// printer settings, a further directory). ExifTool decodes them into the family of that
/// structure; here they are listed as present and not decoded.
const EMBEDDED_TAGS: [u16; 6] = [0x014a, 0x02bc, 0x83bb, 0x8649, 0x8773, 0xc4a5];

/// Tags whose numbers are places in the TIFF data (of a thumbnail, of the strips of a picture).
/// ExifTool shows them as positions in the file, in every directory but GPS, whatever type of
/// integer they have; of any other type it shows nothing. Observed, like the numbers.
/// `plan::verify_snapshot` knows their names.
const POSITION_TAGS: [u16; 11] = [
    0x0111, 0x0120, 0x0144, 0x0201, 0x0207, 0x0208, 0x0209, 0x8781, 0xa010, 0xbcc0, 0xbcc2,
];

/// Text tags from which ExifTool removes trailing spaces: Make, Model, Software, Artist,
/// Copyright and the three sub-second times. Observed; other tags keep them.
const TRIMMED_TAGS: [u16; 8] = [0x010f, 0x0110, 0x0131, 0x013b, 0x8298, 0x9290, 0x9291, 0x9292];

/// Which directory a tag is in, for the names and for the value rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Directory {
    /// IFD0, IFD1 and further directories of the chain, the Exif directory and the
    /// Interoperability directory: ExifTool names their tags from one table.
    Main,
    Gps,
}

/// The name of a tag: ExifTool's where it is documented, otherwise the number as ExifTool shows
/// an unknown tag (`Exif_0x9999`, `GPS_0x00ff`).
pub fn exif_tag_name(gps: bool, number: u16) -> String {
    let (table, prefix) = if gps { (GPS_TAGS, "GPS") } else { (MAIN_TAGS, "Exif") };
    match table.binary_search_by_key(&number, |(n, _)| *n) {
        Ok(index) => table[index].1.to_string(),
        Err(_) => format!("{prefix}_0x{number:04x}"),
    }
}

/// An EXIF segment of the photo: the TIFF data behind `Exif\0\0`, and where it starts in the file.
struct ExifSegment<'a> {
    tiff: &'a [u8],
    base: usize,
}

/// The EXIF segments in front of the first scan, in file order, and whether there were more than
/// [`EXIF_SEGMENTS`]. A photo that is not a JPEG, or whose segments end in a cut, gives the ones
/// before the problem: the JpegInspector says what is wrong with the file.
fn exif_segments(source: &[u8]) -> (Vec<ExifSegment<'_>>, bool) {
    let parts = header(source).parts;
    let mut segments: Vec<ExifSegment<'_>> = parts
        .iter()
        .filter(|part| part.marker == markers::APP1 && !part.cut)
        .filter_map(|part| {
            Some(ExifSegment {
                tiff: part.contents.strip_prefix(EXIF)?,
                base: part.at + EXIF.len(),
            })
        })
        .take(EXIF_SEGMENTS + 1)
        .collect();
    let too_many = segments.len() > EXIF_SEGMENTS;
    segments.truncate(EXIF_SEGMENTS);
    (segments, too_many)
}

/// How many entries the directories of this TIFF data have, and how many bytes they announce for
/// their values: counted by a walk of FastTagger's own that visits at least every directory the
/// parser would, each once, and that ends when one of the two is over its limit. A header that is no
/// header has none: the parser says what is wrong with it.
fn exif_announced(tiff: &[u8]) -> (usize, usize) {
    let little = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return (0, 0),
    };
    let number = |at: usize, size: usize| -> Option<u32> {
        let bytes = tiff.get(at..at.checked_add(size)?)?;
        let mut value = 0u32;
        for byte in if little {
            bytes.iter().rev().collect::<Vec<_>>()
        } else {
            bytes.iter().collect()
        } {
            value = value << 8 | u32::from(*byte);
        }
        Some(value)
    };
    // Nothing is at 0 in the chain of directories; a pointer to 0 is followed as any other.
    let chain = |at: usize| number(at, 4).filter(|offset| *offset != 0);
    let mut pending: Vec<u32> = chain(4).into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    let (mut entries, mut bytes) = (0usize, 0usize);
    while let Some(offset) = pending.pop() {
        let at = offset as usize;
        if !seen.insert(offset) {
            continue;
        }
        let Some(count) = number(at, 2) else { continue };
        for index in 0..count as usize {
            let entry = at + 2 + 12 * index;
            let (Some(tag), Some(kind), Some(items)) = (number(entry, 2), number(entry + 2, 2), number(entry + 4, 4))
            else {
                break;
            };
            let unit = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => 0,
            };
            let size = unit * u64::from(items);
            entries += 1;
            if size > 4 {
                bytes = bytes.saturating_add(usize::try_from(size).unwrap_or(usize::MAX));
            }
            if entries > EXIF_ENTRIES || bytes > EXIF_VALUE_BYTES {
                return (entries, bytes);
            }
            if matches!(tag, 0x8769 | 0x8825 | 0xa005) && items > 0 {
                // The parser takes the first number of any unsigned type, where it is stored.
                let place = match size > 4 {
                    true => number(entry + 8, 4).map(|place| place as usize),
                    false => Some(entry + 8),
                };
                let width = match kind {
                    1 => 1,
                    3 => 2,
                    4 => 4,
                    _ => continue,
                };
                pending.extend(place.and_then(|place| number(place, width)));
            }
        }
        pending.extend(chain(at + 2 + 12 * count as usize));
    }
    (entries, bytes)
}

/// The bytes as text. What is not UTF-8 shows as `?`, one for each byte, as ExifTool's output does.
fn exif_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|_| '?'));
    }
    text
}

/// UTF-16 as text, `?` for what is not valid.
fn utf16_text(bytes: &[u8], little: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|pair| {
        let pair = *pair;
        if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    char::decode_utf16(units).map(|unit| unit.unwrap_or('?')).collect()
}

/// C's `%.{precision}g`, with the spelling of Perl's not-a-number and infinity.
fn c_g(value: f64, precision: usize) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Inf" } else { "-Inf" }.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let trimmed = |text: &str| {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text.to_string()
        }
    };
    let scientific = format!("{:.*e}", precision - 1, value);
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if exponent < -4 || exponent >= i32::try_from(precision).unwrap_or(i32::MAX) {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trimmed(mantissa), exponent.abs())
    } else {
        let decimals = usize::try_from(i32::try_from(precision).unwrap_or(0) - 1 - exponent).unwrap_or(0);
        trimmed(&format!("{value:.decimals$}"))
    }
}

/// A rational as ExifTool shows it: ten significant digits, `inf` for a zero denominator and
/// `undef` for 0/0.
fn exif_ratio(numerator: f64, denominator: f64) -> String {
    match (numerator == 0.0, denominator == 0.0) {
        (true, true) => "undef".to_string(),
        (_, true) => "inf".to_string(),
        _ => c_g(numerator / denominator, 10),
    }
}

/// The text of a comment that starts with an eight-byte character set (UserComment, the GPS text
/// tags). A set that is not decoded is listed as such.
fn exif_comment(bytes: &[u8], little: bool) -> MetadataValue {
    let text = |bytes: &[u8]| {
        let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |last| last + 1);
        exif_text(&bytes[..end]).trim_end_matches(' ').to_string()
    };
    match bytes.split_at_checked(8) {
        Some((b"ASCII\0\0\0" | [0, 0, 0, 0, 0, 0, 0, 0], rest)) => MetadataValue::Scalar(text(rest)),
        Some((b"UNICODE\0", rest)) => {
            let decoded = utf16_text(rest, little);
            MetadataValue::Scalar(decoded.trim_end_matches(['\0', ' ']).to_string())
        }
        Some((b"JIS\0\0\0\0\0", _)) => MetadataValue::Unsupported(format!(
            "text in the JIS character set, not decoded, {} bytes",
            bytes.len() - 8
        )),
        _ => MetadataValue::Scalar(text(bytes)),
    }
}

/// The number of bytes that a value holds.
fn exif_value_size(value: &exif::Value) -> usize {
    use exif::Value::{Ascii, Byte, Double, Float, Long, Rational, SByte, SLong, SRational, SShort, Short, Undefined};
    match value {
        Byte(v) | Undefined(v, _) => v.len(),
        SByte(v) => v.len(),
        Ascii(v) => v.iter().map(|s| s.len() + 1).sum(),
        Short(v) => 2 * v.len(),
        SShort(v) => 2 * v.len(),
        Long(v) => 4 * v.len(),
        SLong(v) => 4 * v.len(),
        Float(v) => 4 * v.len(),
        Rational(v) => 8 * v.len(),
        SRational(v) => 8 * v.len(),
        Double(v) => 8 * v.len(),
        exif::Value::Unknown(..) => 0,
    }
}

/// The integers of a value, whatever type of integer it has. One byte of no type of its own is a
/// number too.
fn exif_integers(value: &exif::Value) -> Option<Vec<i64>> {
    use exif::Value::{Byte, Long, SByte, SLong, SShort, Short, Undefined};
    match value {
        Byte(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        Undefined(v, _) if v.len() <= 1 => Some(v.iter().map(|x| i64::from(*x)).collect()),
        SByte(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        Short(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        SShort(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        Long(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        SLong(v) => Some(v.iter().map(|x| i64::from(*x)).collect()),
        _ => None,
    }
}

/// A value as the physical read gives it: exact, in its stored order, a list of numbers as one
/// text of numbers separated by spaces (as ExifTool shows them). `base` is where the TIFF data
/// starts in the file ([`POSITION_TAGS`]).
fn exif_render(directory: Directory, number: u16, value: &exif::Value, little: bool, base: usize) -> MetadataValue {
    use exif::Value::{Ascii, Byte, Double, Float, Long, Rational, SByte, SLong, SRational, SShort, Short, Undefined};
    let scalar = |parts: Vec<String>| MetadataValue::Scalar(parts.join(" "));
    if directory == Directory::Main {
        if number == 0x927c {
            return MetadataValue::Unsupported(format!("maker note, not decoded, {} bytes", exif_value_size(value)));
        }
        if EMBEDDED_TAGS.contains(&number) {
            return MetadataValue::Unsupported(format!("not decoded, {} bytes", exif_value_size(value)));
        }
        if BINARY_TAGS.contains(&number) {
            return MetadataValue::Unsupported(format!("binary data, {} bytes", exif_value_size(value)));
        }
        if POSITION_TAGS.contains(&number) && !matches!(value, exif::Value::Unknown(..)) {
            let in_the_file = |place: &i64| (place + base as i64).to_string();
            return match exif_integers(value) {
                Some(places) => scalar(places.iter().map(in_the_file).collect()),
                None => {
                    MetadataValue::Unsupported(format!("no position, {} bytes, not decoded", exif_value_size(value)))
                }
            };
        }
    }
    let comment = matches!(
        (directory, number),
        (Directory::Main, 0x9286) | (Directory::Gps, 0x1b | 0x1c)
    );
    match (directory, number, value) {
        (_, _, exif::Value::Unknown(kind, items, _)) => {
            MetadataValue::Unsupported(format!("unknown format {kind}, {items} values, not decoded"))
        }
        (_, _, Undefined(bytes, _)) if comment => exif_comment(bytes, little),
        (Directory::Main, 0x9c9b..=0x9c9f, Byte(bytes)) => {
            let text = utf16_text(bytes, true);
            MetadataValue::Scalar(text.trim_end_matches('\0').to_string())
        }
        // Numbers, and one byte of any other tag is a number too; more are a text (observed).
        (Directory::Main, 0x9101, Undefined(bytes, _)) => scalar(bytes.iter().map(u8::to_string).collect()),
        (Directory::Main, _, Undefined(bytes, _)) if bytes.len() == 1 => {
            scalar(bytes.iter().map(u8::to_string).collect())
        }
        (Directory::Main, 0xa302, Undefined(bytes, _)) => match bytes.as_slice() {
            [w1, w0, h1, h0, cells @ ..]
                if usize::from(u16::from_be_bytes([*w1, *w0])) * usize::from(u16::from_be_bytes([*h1, *h0]))
                    == cells.len() =>
            {
                let size = [u16::from_be_bytes([*w1, *w0]), u16::from_be_bytes([*h1, *h0])];
                scalar(
                    size.iter()
                        .map(u16::to_string)
                        .chain(cells.iter().map(u8::to_string))
                        .collect(),
                )
            }
            other => MetadataValue::Scalar(exif_text(
                &other.iter().copied().filter(|b| *b != 0).collect::<Vec<_>>(),
            )),
        },
        (_, _, Undefined(bytes, _)) => MetadataValue::Scalar(exif_text(
            &bytes.iter().copied().filter(|b| *b != 0).collect::<Vec<_>>(),
        )),
        (_, _, Ascii(strings)) => {
            let first = |s: Option<&Vec<u8>>| s.map(|s| exif_text(s)).unwrap_or_default();
            let mut text = if (directory, number) == (Directory::Main, 0x8298) {
                strings.iter().map(|s| exif_text(s)).collect::<Vec<_>>().join("\n")
            } else {
                first(strings.first())
            };
            if directory == Directory::Main && TRIMMED_TAGS.contains(&number) {
                text.truncate(text.trim_end_matches(' ').len());
            }
            MetadataValue::Scalar(text)
        }
        (_, _, Byte(v)) => scalar(v.iter().map(u8::to_string).collect()),
        (_, _, SByte(v)) => scalar(v.iter().map(i8::to_string).collect()),
        (_, _, Short(v)) => scalar(v.iter().map(u16::to_string).collect()),
        (_, _, SShort(v)) => scalar(v.iter().map(i16::to_string).collect()),
        (_, _, Long(v)) => scalar(v.iter().map(u32::to_string).collect()),
        (_, _, SLong(v)) => scalar(v.iter().map(i32::to_string).collect()),
        (_, _, Float(v)) => scalar(v.iter().map(|x| c_g(f64::from(*x), 15)).collect()),
        (_, _, Double(v)) => scalar(v.iter().map(|x| c_g(*x, 15)).collect()),
        (_, _, Rational(v)) => {
            let ratios: Vec<(f64, f64)> = v.iter().map(|r| (f64::from(r.num), f64::from(r.denom))).collect();
            exif_ratios(directory, number, &ratios)
        }
        (_, _, SRational(v)) => {
            let ratios: Vec<(f64, f64)> = v.iter().map(|r| (f64::from(r.num), f64::from(r.denom))).collect();
            exif_ratios(directory, number, &ratios)
        }
    }
}

/// Rationals, with the conversions that ExifTool makes in its numbers: coordinates in degrees,
/// the time of the GPS fix, and the exposure values that are stored as logarithms. It converts the
/// ten digits that it shows of a rational (observed).
fn exif_ratios(directory: Directory, number: u16, ratios: &[(f64, f64)]) -> MetadataValue {
    let shown: Vec<String> = ratios.iter().map(|(n, d)| exif_ratio(*n, *d)).collect();
    let values: Vec<f64> = match ratios.iter().all(|(_, d)| *d != 0.0) {
        true => shown.iter().filter_map(|text| text.parse().ok()).collect(),
        false => Vec::new(),
    };
    let text = match (directory, number, values.as_slice()) {
        (Directory::Gps, 0x02 | 0x04 | 0x14 | 0x16, [_, ..]) => {
            let units = [1.0, 60.0, 3600.0];
            let degrees: f64 = values.iter().zip(units).map(|(value, unit)| value / unit).sum();
            c_g(degrees.abs(), 15)
        }
        (Directory::Gps, 0x07, [hours, minutes, seconds]) => {
            let whole = seconds.trunc();
            let fraction = c_g(seconds - whole, 15);
            let fraction = fraction.strip_prefix('0').unwrap_or("");
            format!("{:02}:{:02}:{:02}{fraction}", hours.trunc(), minutes.trunc(), whole)
        }
        (Directory::Main, 0x9201, [value]) => c_g(if value.abs() < 100.0 { 2f64.powf(-value) } else { 0.0 }, 15),
        (Directory::Main, 0x9202 | 0x9205, [value]) => c_g(2f64.powf(value / 2.0), 15),
        _ => shown.join(" "),
    };
    MetadataValue::Scalar(text)
}

/// What the EXIF reader found in one photo, in the order of the file.
#[derive(Default)]
struct ExifReading {
    /// Where the EXIF blocks are, in the words of the paths of tags.
    place: &'static str,
    occurrences: Vec<TagOccurrence>,
    copies: std::collections::HashMap<(String, String, String), u32>,
    /// How many of the occurrences are notes.
    notes: u32,
}

impl ExifReading {
    fn push(&mut self, group: &str, name: &str, path: &str, value: MetadataValue) {
        let copy = self
            .copies
            .entry((group.to_string(), name.to_string(), path.to_string()))
            .or_default();
        self.occurrences.push(TagOccurrence {
            family0: "EXIF".to_string(),
            tag: TagId::new(group, name),
            copy: *copy,
            path: path.to_string(),
            value,
            note_of: None,
        });
        *copy += 1;
    }

    /// A note about something that could not be read. It is a tag of the snapshot, so a check
    /// after a write sees a note that is new (SPEC.md §9.3).
    fn note(&mut self, text: String) {
        self.occurrences.push(TagOccurrence {
            family0: NOTES.to_string(),
            tag: TagId::new(NOTES, "Warning"),
            copy: self.notes,
            path: format!("{}-IFD0", self.place),
            value: MetadataValue::Scalar(text),
            note_of: None,
        });
        self.notes += 1;
    }

    fn read(&mut self, segment: &ExifSegment<'_>) {
        use exif::Context;
        let (entries, bytes) = exif_announced(segment.tiff);
        if entries > EXIF_ENTRIES || bytes > EXIF_VALUE_BYTES {
            self.note(format!(
                "The EXIF data has more than {EXIF_ENTRIES} entries, or announces more than {} KiB of values, so it is not read.",
                EXIF_VALUE_BYTES / 1024
            ));
            return;
        }
        let reader = exif::Reader::new()
            .continue_on_error(true)
            .read_raw(segment.tiff.to_vec());
        let (parsed, errors) = match reader {
            Ok(parsed) => (Some(parsed), Vec::new()),
            Err(exif::Error::PartialResult(partial)) => {
                let (parsed, errors) = partial.into_inner();
                (Some(parsed), errors)
            }
            Err(error) => (None, vec![error]),
        };
        if let Some(parsed) = &parsed {
            let place = self.place;
            let little = parsed.little_endian();
            // The directories that give the place of a picture, and the lengths that they give:
            // the directory, its group, what the picture is called, and the length.
            let mut placed = std::collections::HashSet::new();
            let mut pictures: Vec<(String, String, &str, u32)> = Vec::new();
            for field in parsed.fields() {
                let ifd = field.ifd_num.index();
                let parent = format!("IFD{ifd}");
                let (directory, group, path) = match field.tag.context() {
                    Context::Gps => (Directory::Gps, "GPS".to_string(), format!("{place}-{parent}-GPS")),
                    Context::Exif => (
                        Directory::Main,
                        "ExifIFD".to_string(),
                        format!("{place}-{parent}-ExifIFD"),
                    ),
                    Context::Interop => (
                        Directory::Main,
                        "InteropIFD".to_string(),
                        format!("{place}-{parent}-ExifIFD-InteropIFD"),
                    ),
                    _ => (Directory::Main, parent.clone(), format!("{place}-{parent}")),
                };
                let number = field.tag.number();
                let mut name = exif_tag_name(directory == Directory::Gps, number);
                // The thumbnail is the one in the directory that follows the first. Elsewhere the
                // two tags are another picture's place.
                let elsewhere = directory == Directory::Main && (field.tag.context() != Context::Tiff || ifd == 0);
                if matches!(number, 0x0201 | 0x0202) && elsewhere {
                    name = if number == 0x0201 {
                        "OtherImageStart"
                    } else {
                        "OtherImageLength"
                    }
                    .to_string();
                }
                let value = exif_render(directory, number, &field.value, little, segment.base);
                let announced = field.value.get_uint(0).filter(|length| *length > 0);
                match (directory, number, announced) {
                    (Directory::Main, 0x0201, _) if matches!(value, MetadataValue::Scalar(_)) => {
                        placed.insert(path.clone());
                    }
                    (Directory::Main, 0x0202, Some(length)) => {
                        let picture = if elsewhere { "OtherImage" } else { "ThumbnailImage" };
                        pictures.push((path.clone(), group.clone(), picture, length));
                    }
                    _ => {}
                }
                self.push(&group, &name, &path, value);
            }
            // A picture with a place and a length: ExifTool lists it as a tag of its own.
            for (path, group, picture, length) in pictures {
                if placed.contains(&path) {
                    let value = MetadataValue::Unsupported(format!("binary data, {length} bytes"));
                    self.push(&group, picture, &group, value);
                }
            }
        }
        for error in errors {
            self.note(format!(
                "The EXIF data could not be read to its end ({error}); what comes before is shown."
            ));
        }
    }
}

/// Every tag of the EXIF segments of a photo, in the order of the file (SPEC.md §10.9).
/// Values are exact and are not formatted for display. The maker note is one entry that says it
/// is present and not decoded, with its size. A damaged or too large directory gives what could
/// be read and a note (`ExifTool:Warning`, as the oracle names it): the note is a tag of the
/// snapshot, so a check after a write sees a new one. A photo without EXIF gives nothing.
///
/// Several occurrences of a tag in one place are numbered in their order, from 0 (not as ExifTool
/// numbers its copies, which count over all groups). Reads no file and makes no change; a photo
/// that is cut off or no JPEG gives what comes before the cut.
pub fn read_exif(source: &[u8]) -> Vec<TagOccurrence> {
    let mut reading = ExifReading {
        place: "JPEG-APP1",
        ..ExifReading::default()
    };
    let (segments, too_many) = exif_segments(source);
    for segment in &segments {
        reading.read(segment);
    }
    if too_many {
        reading.note(format!(
            "The photo has more than {EXIF_SEGMENTS} EXIF segments; the others are not read."
        ));
    }
    reading.occurrences
}

/// The same of EXIF blocks outside of a JPEG, each the TIFF data alone, with the number that a place in it is
/// counted from: where the block is in the file, or 0 where the oracle shows places as they are stored.
pub(crate) fn read_exif_blocks(blocks: &[(&[u8], usize)], place: &'static str) -> Vec<TagOccurrence> {
    let mut reading = ExifReading {
        place,
        ..ExifReading::default()
    };
    for (tiff, base) in blocks {
        reading.read(&ExifSegment { tiff, base: *base });
    }
    reading.occurrences
}

// ---------------------------------------------------------------------------------------------
// A whole photo

/// The bytes that a segment of extended XMP starts with. Behind them: the name of the whole (its MD5
/// in 32 hexadecimal digits), its length, where this part of it starts, and the part.
const EXTENDED_XMP: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

/// The places of the tags of the two parts of a photo's XMP.
const STANDARD_PLACE: &str = "JPEG-APP1-XMP";
const EXTENDED_PLACE: &str = "JPEG-APP1-ExtendedXMP";

/// The most XMP segments of one photo that are read. A sound photo has one at most.
const XMP_SEGMENTS: usize = 8;

/// The extended XMP out of its parts (what is behind the identifier of each segment, in the order
/// of the file): complete, without an overlap, with the MD5 that it is named after, and named by the
/// standard packet. `None` where there is none, or why it cannot be read.
fn extended_xmp(parts: &[&[u8]], standard: Option<&xmp::Packet>) -> std::result::Result<Option<xmp::Packet>, String> {
    let named = standard.map(xmp::Packet::extended_parts).unwrap_or_default();
    if parts.is_empty() {
        return match named.is_empty() {
            true => Ok(None),
            false => Err("its XMP names an extended part that is not there".to_string()),
        };
    }
    let mut whole: Option<(&[u8; 32], u32)> = None;
    let mut read: Vec<(usize, &[u8])> = Vec::with_capacity(parts.len());
    for part in parts {
        let fields = part.split_first_chunk::<32>().and_then(|(name, rest)| {
            let (length, rest) = rest.split_first_chunk::<4>()?;
            let (at, content) = rest.split_first_chunk::<4>()?;
            Some((name, u32::from_be_bytes(*length), u32::from_be_bytes(*at), content))
        });
        let Some((name, length, at, content)) = fields.filter(|(.., content)| !content.is_empty()) else {
            return Err("a segment of its extended XMP is too short".to_string());
        };
        if *whole.get_or_insert((name, length)) != (name, length) {
            return Err("the parts of its extended XMP differ in the name or the length of the whole".to_string());
        }
        read.push((at as usize, content));
    }
    let (name, length) = whole.map_or((&[0; 32], 0), |(name, length)| (name, length as usize));
    let is_named = |one: &Option<&str>| one.is_some_and(|one| one.as_bytes() == name);
    if named.len() != 1 || !named.iter().all(is_named) {
        return Err("its extended XMP is not the part that its XMP packet names".to_string());
    }
    if length > xmp::MAX_BYTES {
        return Err(format!(
            "its extended XMP is larger than {} MiB",
            xmp::MAX_BYTES / (1024 * 1024)
        ));
    }
    read.sort_by_key(|(at, _)| *at);
    let mut content = Vec::new();
    for (at, part) in read {
        if at != content.len() || part.len() > length - content.len() {
            return Err("a part of its extended XMP is missing, or is there more than once".to_string());
        }
        content.extend_from_slice(part);
    }
    if content.len() != length {
        return Err("a part of its extended XMP is missing, or is there more than once".to_string());
    }
    if !hex(&Md5::digest(&content)).as_bytes().eq_ignore_ascii_case(name) {
        return Err("its extended XMP does not match its MD5".to_string());
    }
    let packet = xmp::Packet::parse(&content).map_err(|why| format!("in the extended part, {why}"))?;
    Ok(Some(packet))
}

/// The most Photoshop segments of one photo whose resource list is read together. A list is
/// split where it does not fit one segment; a photo with more than this is not read.
const PHOTOSHOP_SEGMENTS: usize = 64;

/// The most bytes of such a list, put together: what is copied to read it. Real lists are some
/// dozens of kilobytes; this is 32 segments of the largest size.
pub(crate) const PHOTOSHOP_JOINED: usize = 2 * 1024 * 1024;

/// The structures that are named by what they are; `(marker, identifier, name)`.
const STRUCTURES: [(u8, &[u8], &str); 10] = [
    (markers::APP0, JFIF, "JFIF"),
    (markers::APP0, JFXX, "JFXX"),
    (markers::APP2, b"ICC_PROFILE\0", "ICC_Profile"),
    (markers::APP2, b"MPF\0", "MPF"),
    (markers::APP2, b"FPXR\0", "FPXR"),
    (markers::APP6, b"GoPro\0", "GoPro"),
    (markers::APP11, b"JP", "JUMBF"),
    (markers::APP12, b"Ducky", "Ducky"),
    (markers::APP14, b"Adobe", "Adobe"),
    (markers::COM, b"", "Comment"),
];

/// Where a segment is, in the words of the paths of tags.
fn place_of(marker: u8) -> String {
    match marker {
        markers::COM => "JPEG-COM".to_string(),
        _ => format!("JPEG-APP{}", marker.saturating_sub(markers::APP0)),
    }
}

/// What the readers found in one photo, with what they did not decode.
pub(crate) struct Findings {
    /// The group of the structures that are only listed, and what several parts of one are called.
    format: (&'static str, &'static str),
    pub(crate) occurrences: Vec<TagOccurrence>,
    /// The structures that are only listed: name, place, bytes, segments.
    structures: Vec<(String, String, usize, usize)>,
    /// How many entries of each tag that says that a container is not decoded are among the first `counted`
    /// occurrences. Counted again for each new one, a file of thousands of them took quadratic time.
    marks: std::collections::HashMap<TagId, usize>,
    counted: usize,
}

impl Findings {
    pub(crate) fn new(format: (&'static str, &'static str), occurrences: Vec<TagOccurrence>) -> Findings {
        Findings {
            format,
            occurrences,
            structures: Vec::new(),
            marks: std::collections::HashMap::new(),
            counted: 0,
        }
    }

    /// A container that is there and is not (completely) read: the size, and why. It is the next copy of its tag
    /// among the occurrences.
    pub(crate) fn not_decoded(&mut self, family: &str, place: &str, size: usize, reason: &str) {
        let tag = TagId::new(family, NOT_DECODED);
        // Occurrences are only added, by this and by the readers.
        for added in self.occurrences.get(self.counted..).unwrap_or(&[]) {
            if added.tag.name == NOT_DECODED {
                *self.marks.entry(added.tag.clone()).or_default() += 1;
            }
        }
        self.counted = self.occurrences.len();
        let copy = self.marks.get(&tag).copied().unwrap_or(0);
        self.occurrences.push(TagOccurrence {
            family0: family.to_string(),
            tag,
            copy: u32::try_from(copy).unwrap_or(u32::MAX),
            path: place.to_string(),
            value: MetadataValue::Unsupported(format!("present, not decoded, {size} bytes: {reason}")),
            note_of: None,
        });
    }

    /// A structure that is listed with its kind and its size (SPEC.md §3.3). The segments of one
    /// that is split lie behind each other and are one structure.
    pub(crate) fn structure(&mut self, name: &str, place: String, size: usize) {
        match self.structures.last_mut() {
            Some((last, last_place, bytes, segments)) if *last == name && *last_place == place => {
                *bytes += size;
                *segments += 1;
            }
            _ => self.structures.push((name.to_string(), place, size, 1)),
        }
    }

    fn part(&mut self, part: &Part<'_>) {
        if !matches!(part.marker, markers::APP0..=markers::APP15 | markers::COM) {
            return;
        }
        let known = STRUCTURES
            .iter()
            .find(|(marker, identifier, _)| *marker == part.marker && part.contents.starts_with(identifier));
        let place = place_of(part.marker);
        match known {
            Some((_, _, name)) => self.structure(name, place, part.contents.len()),
            None => {
                let name = place.trim_start_matches("JPEG-").to_string();
                self.structure(&name, place, part.contents.len());
            }
        }
    }

    /// The snapshot of the photo, unless it has more tags than anybody looks at.
    pub(crate) fn finish(mut self) -> Refused<Snapshot> {
        let (group, parts) = self.format;
        let mut copies: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        for (name, path, size, segments) in self.structures {
            let several = match segments {
                1 => String::new(),
                n => format!(" in {n} {parts}"),
            };
            let copy = copies.entry(name.clone()).or_default();
            self.occurrences.push(TagOccurrence {
                family0: "File".to_string(),
                tag: TagId::new(group, &name),
                copy: *copy,
                path,
                value: MetadataValue::Unsupported(format!("present, not decoded, {size} bytes{several}")),
                note_of: None,
            });
            *copy += 1;
        }
        match self.occurrences.len() > OCCURRENCES {
            true => Err(too_large()),
            false => Ok(Snapshot {
                occurrences: self.occurrences,
            }),
        }
    }
}

/// The reason of a refusal without the words around it.
pub(crate) fn reason(refusal: &Refusal) -> &str {
    let reason = refusal.message.strip_prefix("This photo is read-only: ");
    reason.unwrap_or(&refusal.message).trim_end_matches('.')
}

/// Reads a photo (SPEC.md §10.2): every tag of its EXIF, IPTC and XMP, every Photoshop resource, and
/// one entry with kind and size for each other structure (§3.3). A container that cannot be read
/// to its last byte is one entry that says so ([`NOT_DECODED`]); it is never read as an empty one.
/// Refused is only what is no JPEG, no PNG and no HEIC, or is over the bounds. Reads no file.
pub fn read(source: &[u8]) -> Refused<Snapshot> {
    if source.len() as u64 > commit::LARGEST_PHOTO {
        return Err(too_large());
    }
    if native_png::is_png(source) {
        return native_png::read(source);
    }
    if native_heic::is_heic(source) {
        return native_heic::read(source);
    }
    if !source.starts_with(&[0xff, 0xd8]) {
        return Err(unsupported("it does not start as a JPEG, a PNG or a HEIC file does"));
    }
    let Header {
        parts,
        scan,
        too_many,
        stray,
        ..
    } = header(source);
    let mut behind = Vec::new();
    let mut too_many = too_many;
    let tail = scan.and_then(|at| source.get(at..)).unwrap_or(&[]);
    let end = behind_the_scan(tail, |part| {
        if matches!(part.marker, markers::APP0..=markers::APP15 | markers::COM) {
            match behind.len() < SEGMENTS {
                true => behind.push(part),
                false => too_many = true,
            }
        }
    });
    if too_many {
        return Err(too_large());
    }
    let mut found = Findings::new(("JPEG", "segments"), read_exif(source));
    let is_exif = |part: &Part<'_>| part.marker == markers::APP1 && part.contents.starts_with(EXIF);
    let size = |parts: &[&Part<'_>]| parts.iter().map(|part| part.contents.len()).sum::<usize>();
    // What the reader of the EXIF block could not read, it has noted.
    let noted = found.occurrences.iter().find_map(|o| match &o.value {
        MetadataValue::Scalar(text) if o.family0 == NOTES => Some(text.trim_end_matches('.').to_string()),
        _ => None,
    });
    if let Some(note) = noted {
        let blocks: Vec<&Part<'_>> = parts.iter().filter(|part| is_exif(part)).collect();
        found.not_decoded("EXIF", "JPEG-APP1", size(&blocks), &note);
    }

    let whole = |kind: MetadataSegment| -> Vec<&Part<'_>> {
        let is_one = |part: &&Part<'_>| !part.cut && kind.is(part.marker, part.contents);
        parts.iter().filter(is_one).collect()
    };
    fn content<'a>(kind: MetadataSegment, part: &Part<'a>) -> &'a [u8] {
        part.contents.strip_prefix(kind.identifier()).unwrap_or(&[])
    }
    // Those directly behind each other, with no other segment and no marker without contents between
    // them, hold one list of image resources together.
    let is_photoshop = |part: &Part<'_>| !part.cut && MetadataSegment::Photoshop.is(part.marker, part.contents);
    let is_behind = |one: &Part<'_>, next: &Part<'_>| {
        let run = source.get(one.at + one.contents.len()..next.at.saturating_sub(4));
        let mut items = between(run.unwrap_or(&[]));
        is_photoshop(one) && is_photoshop(next) && !items.any(|item| matches!(item, Item::Bare(_)))
    };
    let runs = parts.chunk_by(is_behind).filter(|run| run.iter().all(is_photoshop));
    let runs: Vec<Vec<&[u8]>> = runs
        .map(|run| {
            run.iter()
                .map(|part| content(MetadataSegment::Photoshop, part))
                .collect()
        })
        .collect();
    let read = joined(&runs).and_then(|lists| {
        let lists: Vec<&[u8]> = lists.iter().map(|list| &**list).collect();
        iptc::read(&lists).map_err(|refusal| reason(&refusal).to_string())
    });
    match read {
        Ok(tags) => found.occurrences.extend(tags),
        Err(why) => {
            let segments = whole(MetadataSegment::Photoshop);
            found.not_decoded("Photoshop", "JPEG-APP13", size(&segments), &why);
        }
    }
    let packets = whole(MetadataSegment::Xmp);
    let (read, left) = packets.split_at(packets.len().min(XMP_SEGMENTS));
    let mut standard = Vec::new();
    for segment in read {
        match xmp::Packet::parse(content(MetadataSegment::Xmp, segment)) {
            Ok(packet) => {
                found.occurrences.extend(packet.snapshot(STANDARD_PLACE).occurrences);
                standard.push(packet);
            }
            Err(why) => found.not_decoded("XMP", "JPEG-APP1", segment.contents.len(), &why.to_string()),
        }
    }
    if !left.is_empty() {
        let reason = format!("it has more than {XMP_SEGMENTS} XMP segments");
        found.not_decoded("XMP", "JPEG-APP1", size(left), &reason);
    }
    let is_extended = |part: &Part<'_>| part.marker == markers::APP1 && part.contents.starts_with(EXTENDED_XMP);
    let segments: Vec<&Part<'_>> = parts.iter().filter(|part| !part.cut && is_extended(part)).collect();
    let extended: Vec<&[u8]> = segments
        .iter()
        .filter_map(|part| part.contents.strip_prefix(EXTENDED_XMP))
        .collect();
    // Where there are several standard packets, none of them says what belongs to the photo.
    let only = standard.first().filter(|_| packets.len() == 1);
    match extended_xmp(&extended, only) {
        Ok(Some(packet)) => found.occurrences.extend(packet.snapshot(EXTENDED_PLACE).occurrences),
        Ok(None) => {}
        Err(why) => found.not_decoded("XMP", "JPEG-APP1", size(&segments), &why),
    }
    // A container that the file cuts off, or that is where nobody reads it.
    let family_of = |part: &Part<'_>| {
        let is_one = |kind: MetadataSegment| kind.is(part.marker, part.contents);
        match () {
            () if is_exif(part) => Some("EXIF"),
            () if is_one(MetadataSegment::Xmp) || is_extended(part) => Some("XMP"),
            () if is_one(MetadataSegment::Photoshop) => Some("Photoshop"),
            () => None,
        }
    };
    let cut: Vec<&Part<'_>> = parts.iter().filter(|part| part.cut).collect();
    let elsewhere: Vec<&Part<'_>> = behind.iter().collect();
    for (unread, why) in [
        (cut, "it is cut off"),
        (elsewhere, "it is behind the start of the picture data"),
    ] {
        for (family, place) in [("EXIF", "JPEG-APP1"), ("XMP", "JPEG-APP1"), ("Photoshop", "JPEG-APP13")] {
            let of_family: Vec<&Part<'_>> = unread
                .iter()
                .copied()
                .filter(|part| family_of(part) == Some(family))
                .collect();
            if !of_family.is_empty() {
                found.not_decoded(family, place, size(&of_family), why);
            }
        }
    }

    let decoded = |part: &Part<'_>| family_of(part).is_some();
    for part in parts.iter().chain(&behind).filter(|part| !decoded(part)) {
        found.part(part);
    }
    if stray > 0 {
        found.structure("BytesBetweenSegments", "JPEG".to_string(), stray);
    }
    let after = end.and_then(|end| tail.get(end..)).unwrap_or(&[]);
    if !after.is_empty() {
        found.structure("DataAfterTheImage", "Trailer".to_string(), after.len());
    }
    found.finish()
}

/// The orientation's number in IFD0 (TIFF 6.0, tag 274).
const ORIENTATION: u16 = 0x0112;

/// The TIFF type of a number of 16 bits.
const SHORT: u16 = 3;

/// The EXIF block of a photo with the effects of the footprint on it (SPEC.md §10.9): `tiff`
/// is the block behind its identifier, from the TIFF header on, or `None` where the photo has none. The one
/// tag that is written is the orientation of IFD0, and every other byte stays:
///
/// - where IFD0 has the orientation, as one number of 16 bits, its two bytes are changed in place;
/// - where it has none, a copy of IFD0 with the orientation among its entries is put behind the block,
///   and the header leads to the copy. Nothing in front of it moves, so every place that the block
///   gives (a maker note, a thumbnail, the other directories) stays right. The first IFD0 is left as
///   it is, and nothing leads to it any more;
/// - a photo without a block gets one with IFD0 alone, holding the orientation, in the byte order that
///   ExifTool gives a new one (Motorola).
pub(crate) fn edit_exif(tiff: Option<&[u8]>, footprint: &Footprint) -> Refused<Edited> {
    let mut effects = footprint
        .effects
        .iter()
        .filter(|e| e.container == jpeg::Container::Exif);
    let Some(effect) = effects.next() else {
        return Ok(Edited::Unchanged);
    };
    let unverified = |effect: &crate::plan::Effect| {
        Refusal::new(
            RefusalCode::UnverifiedMapping,
            format!("The tag {} has no verified write footprint.", effect.tag),
        )
    };
    if let Some(other) = effects.next() {
        return Err(unverified(other));
    }
    let value = match effect.value.as_deref() {
        Some([one]) if effect.tag == TagId::new("IFD0", "Orientation") => one.parse::<u16>().ok(),
        _ => None,
    };
    let Some(value) = value.filter(|value| (1..=8).contains(value)) else {
        return Err(unverified(effect));
    };
    let Some(tiff) = tiff else {
        let mut block = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        block.extend_from_slice(&ORIENTATION.to_be_bytes());
        block.extend_from_slice(&SHORT.to_be_bytes());
        block.extend_from_slice(&1u32.to_be_bytes());
        block.extend_from_slice(&value.to_be_bytes());
        block.extend_from_slice(&[0; 2 + 4]);
        return Ok(Edited::Content(block));
    };
    let unreadable = || not_for_this_edit("its EXIF block cannot be read to the end of its first directory");
    let little = match tiff.get(..4) {
        Some(b"II\x2a\0") => true,
        Some(b"MM\0\x2a") => false,
        _ => return Err(unreadable()),
    };
    let u16_at = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let u16_bytes = |n: u16| if little { n.to_le_bytes() } else { n.to_be_bytes() };
    let u32_bytes = |n: u32| if little { n.to_le_bytes() } else { n.to_be_bytes() };
    let ifd = u32_at(4).ok_or_else(unreadable)? as usize;
    let count = usize::from(u16_at(ifd).ok_or_else(unreadable)?);
    let entries_end = ifd + 2 + count * 12;
    if count > EXIF_ENTRIES || ifd < 8 || tiff.len() < entries_end + 4 {
        return Err(unreadable());
    }
    let entry = |n: usize| &tiff[ifd + 2 + n * 12..ifd + 2 + (n + 1) * 12];
    let tag_of = |n: usize| u16_at(ifd + 2 + n * 12).unwrap_or(0);
    let found: Vec<usize> = (0..count).filter(|n| tag_of(*n) == ORIENTATION).collect();
    match found.as_slice() {
        [at] => {
            let at = ifd + 2 + at * 12;
            if u16_at(at + 2) != Some(SHORT) || u32_at(at + 4) != Some(1) {
                return Err(not_for_this_edit(
                    "its EXIF orientation is not stored as one number of 16 bits",
                ));
            }
            if u16_at(at + 8) == Some(value) {
                return Ok(Edited::Unchanged);
            }
            let mut block = tiff.to_vec();
            block[at + 8..at + 10].copy_from_slice(&u16_bytes(value));
            Ok(Edited::Content(block))
        }
        [] => {
            if count == EXIF_ENTRIES {
                return Err(unreadable());
            }
            let mut block = tiff.to_vec();
            // A directory starts on an even place (TIFF 6.0).
            if block.len() % 2 == 1 {
                block.push(0);
            }
            let Ok(copy) = u32::try_from(block.len()) else {
                return Err(too_large());
            };
            let mut new = Vec::with_capacity(12);
            new.extend_from_slice(&u16_bytes(ORIENTATION));
            new.extend_from_slice(&u16_bytes(SHORT));
            new.extend_from_slice(&u32_bytes(1));
            new.extend_from_slice(&u16_bytes(value));
            new.extend_from_slice(&[0; 2]);
            // In the order of the numbers, where the entries are; the others keep theirs.
            let place = (0..count).find(|n| tag_of(*n) > ORIENTATION).unwrap_or(count);
            block.extend_from_slice(&u16_bytes(u16::try_from(count + 1).map_err(|_| unreadable())?));
            (0..place).for_each(|n| block.extend_from_slice(entry(n)));
            block.extend_from_slice(&new);
            (place..count).for_each(|n| block.extend_from_slice(entry(n)));
            block.extend_from_slice(&tiff[entries_end..entries_end + 4]);
            block[4..8].copy_from_slice(&u32_bytes(copy));
            Ok(Edited::Content(block))
        }
        _ => Err(not_for_this_edit(
            "its first EXIF directory holds the orientation more than once",
        )),
    }
}

/// Refuses a footprint that is about EXIF, which is not written in this format.
pub(crate) fn no_exif(footprint: &Footprint) -> Refused<()> {
    let mut effects = footprint.effects.iter();
    let Some(effect) = effects.find(|e| e.container == jpeg::Container::Exif) else {
        return Ok(());
    };
    Err(Refusal::new(
        RefusalCode::UnverifiedMapping,
        format!("The tag {} has no verified write footprint.", effect.tag),
    ))
}

/// What the writers make of the segments for this footprint: of the XMP segment, of each list of
/// image resources and of the EXIF segment. A segment that the footprint is not about is not looked at.
fn edited(container: &Container<'_>, footprint: &Footprint) -> Refused<(Edited, Vec<Edited>, Edited)> {
    let mut edited = (Edited::Unchanged, Vec::new(), Edited::Unchanged);
    let is_about = |container| footprint.effects.iter().any(|e| e.container == container);
    // Whatever the edit is: an extended part that is not complete makes the photo read-only.
    if let Some(extended) = container.extended_xmp()? {
        extended.allows_beside_it(footprint)?;
    }
    if is_about(jpeg::Container::Exif) {
        edited.2 = edit_exif(container.content(MetadataSegment::Exif)?.as_deref(), footprint)?;
    }
    if is_about(jpeg::Container::Xmp) {
        edited.0 = xmp::edit(container.content(MetadataSegment::Xmp)?.as_deref(), footprint)?;
    }
    if is_about(jpeg::Container::Iptc) || footprint.renew_digest {
        let lists = container.contents(MetadataSegment::Photoshop)?;
        let lists: Vec<&[u8]> = lists.iter().map(|list| &**list).collect();
        edited.1 = iptc::edit(&lists, footprint)?;
    }
    Ok(edited)
}

/// The metadata backend in native code (SPEC.md §10).
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeBackend;

impl MetadataBackend for NativeBackend {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        read(&reading.bytes).map_err(|refusal| Error::new(ErrorKind::Backend, refusal.message).at(&reading.path))
    }

    /// Everything that a preparation would do, but for the new file.
    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> Refused<()> {
        if native_png::is_png(photo) {
            return native_png::edited(photo, footprint).map(|_| ());
        }
        if native_heic::is_heic(photo) {
            return native_heic::edited(photo, footprint).map(|_| ());
        }
        let container = Container::parse(photo)?;
        let (xmp, photoshop, exif) = edited(&container, footprint)?;
        let photoshop: Vec<Edit<'_>> = photoshop.iter().map(Edited::as_edit).collect();
        let edits = Edits {
            xmp: xmp.as_edit(),
            photoshop: &photoshop,
            exif: exif.as_edit(),
        };
        container.items_with(&edits).map(|_| ())
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let refused = |refusal: Refusal| Error::new(ErrorKind::Backend, refusal.message).at(request.source);
        // The bytes that the coordinator read and hashed, where it hands them over; the hash is
        // checked again here, of exactly the bytes that are worked on.
        let read;
        let (source, sha256) = match request.source_bytes {
            Some(bytes) => (bytes, crate::model::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes))),
            None => {
                read = commit::read_photo(request.source)?;
                (read.0.as_slice(), read.1)
            }
        };
        if sha256 != request.source_sha256 {
            return Err(Error::new(ErrorKind::Io, "the photo changed before it was prepared").at(request.source));
        }
        if native_png::is_png(source) {
            let prepared = native_png::edited(source, request.footprint).map_err(refused)?;
            return commit::write_new(&request.output(), &prepared);
        }
        if native_heic::is_heic(source) {
            let prepared = native_heic::edited(source, request.footprint).map_err(refused)?;
            return commit::write_new(&request.output(), &prepared);
        }
        let container = Container::parse(source).map_err(refused)?;
        let (xmp, photoshop, exif) = edited(&container, request.footprint).map_err(refused)?;
        let photoshop: Vec<Edit<'_>> = photoshop.iter().map(Edited::as_edit).collect();
        let edits = Edits {
            xmp: xmp.as_edit(),
            photoshop: &photoshop,
            exif: exif.as_edit(),
        };
        let prepared = container.with(&edits).map_err(refused)?;
        commit::write_new(&request.output(), &prepared)
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        BackendDiagnostics {
            name: "FastTagger native".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jpeg::{self, SegmentClass};
    use crate::synth::{self, Coding, JpegSpec};

    const KINDS: [MetadataSegment; 2] = [MetadataSegment::Xmp, MetadataSegment::Photoshop];

    #[test]
    fn the_tag_tables_are_sorted_by_number_without_a_number_twice() {
        for table in [MAIN_TAGS, GPS_TAGS] {
            assert!(table.windows(2).all(|pair| pair[0].0 < pair[1].0));
            assert!(table.iter().all(|(_, name)| !name.is_empty() && !name.contains("_0x")));
        }
        assert!(BINARY_TAGS.windows(2).all(|pair| pair[0] < pair[1]));
        // Every tag that is shown as binary data has a name, and the pointers have none.
        assert!(
            BINARY_TAGS
                .iter()
                .all(|n| MAIN_TAGS.binary_search_by_key(n, |(n, _)| *n).is_ok())
        );
        for pointer in [0x8769, 0x8825, 0xa005] {
            assert!(MAIN_TAGS.binary_search_by_key(&pointer, |(n, _)| *n).is_err());
        }
        assert!(GPS_TAGS.iter().all(|(n, _)| *n <= 0xff));
    }

    #[test]
    fn numbers_are_written_as_c_does_with_g() {
        for (value, precision, shown) in [
            (0.004, 10, "0.004"),
            (-1.0 / 3.0, 10, "-0.3333333333"),
            (22.0 / 7.0, 10, "3.142857143"),
            (1e-5, 10, "1e-05"),
            (123_456_789.0, 10, "123456789"),
            (4_294_967_295.0, 10, "4294967295"),
            (12_345_678_901.0, 10, "1.23456789e+10"),
            (1.5e300, 15, "1.5e+300"),
            (1e20, 15, "1e+20"),
            (0.0001, 15, "0.0001"),
            (0.00001234, 15, "1.234e-05"),
            (100.0, 15, "100"),
            (f64::NAN, 15, "NaN"),
            (f64::INFINITY, 15, "Inf"),
            (f64::NEG_INFINITY, 15, "-Inf"),
            (0.0, 15, "0"),
        ] {
            assert_eq!(c_g(value, precision), shown, "{value} with {precision} digits");
        }
    }

    fn xmp(keywords: &[&str]) -> Vec<u8> {
        synth::xmp_packet(keywords).into_bytes()
    }

    fn photoshop(keywords: &[&str]) -> Vec<u8> {
        synth::iptc_segment(keywords).unwrap()[4 + 14..].to_vec()
    }

    fn content(kind: MetadataSegment, keywords: &[&str]) -> Vec<u8> {
        match kind {
            MetadataSegment::Xmp => xmp(keywords),
            MetadataSegment::Photoshop => photoshop(keywords),
            MetadataSegment::Exif => unreachable!("keywords are not in the EXIF block"),
        }
    }

    fn edits<'a>(kind: MetadataSegment, edit: &'a Edit<'a>) -> Edits<'a> {
        match kind {
            MetadataSegment::Xmp => Edits {
                xmp: *edit,
                ..Edits::default()
            },
            MetadataSegment::Photoshop => Edits {
                photoshop: std::slice::from_ref(edit),
                ..Edits::default()
            },
            MetadataSegment::Exif => Edits {
                exif: *edit,
                ..Edits::default()
            },
        }
    }

    fn apply(source: &[u8], kind: MetadataSegment, edit: Edit<'_>) -> Vec<u8> {
        Container::parse(source).unwrap().with(&edits(kind, &edit)).unwrap()
    }

    /// A valid file.
    struct Profile {
        name: String,
        bytes: Vec<u8>,
    }

    fn profiles() -> Vec<Profile> {
        let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
        // As large as a real split profile. Every set with an EXIF block has it, so that the image
        // ends behind byte 65535: the inspector takes any four bytes of the EXIF block that equal
        // the place of the trailer for a reference to it, and in a small file such bytes occur by
        // chance (the zeros of one field with the first bytes of the next).
        let icc = || {
            let part = |number, fill| {
                seg(
                    0xe2,
                    &[&b"ICC_PROFILE\0"[..], &[number, 2], vec![fill; 40_000].as_slice()].concat(),
                )
            };
            vec![part(1, b'a'), part(2, b'b')]
        };
        let thumbnail = synth::jpeg(&JpegSpec {
            width: 16,
            height: 16,
            seed: 9,
            ..JpegSpec::default()
        })
        .unwrap();
        let exif = || synth::exif_segment(6, Some(&thumbnail)).unwrap();
        let xmp_segment = || synth::xmp_segment(&synth::xmp_packet(&["old", "two"])).unwrap();
        let iptc = || synth::iptc_segment(&["old", "two"]).unwrap();
        let unknown = || seg(0xe9, b"MAKER\0\x01\x02\x03");
        let sets: Vec<(&str, Vec<Vec<u8>>, bool)> = vec![
            ("nothing extra", vec![], false),
            (
                "EXIF with a thumbnail, split ICC",
                [vec![exif()], icc()].concat(),
                false,
            ),
            (
                "JFXX, EXIF, split ICC",
                {
                    let mut all = vec![seg(0xe0, b"JFXX\0\x13"), exif()];
                    all.extend(icc());
                    all
                },
                false,
            ),
            (
                "EXIF, XMP, Photoshop, split ICC",
                {
                    let mut all = vec![exif(), xmp_segment(), iptc()];
                    all.extend(icc());
                    all
                },
                false,
            ),
            (
                "ICC, Photoshop, XMP, EXIF behind",
                {
                    let mut all = icc();
                    all.extend([iptc(), xmp_segment(), exif()]);
                    all
                },
                false,
            ),
            (
                "everything with a known place",
                {
                    let mut all = vec![
                        exif(),
                        xmp_segment(),
                        synth::gopro_segment("CAM").unwrap(),
                        seg(0xec, b"Ducky\0\x01\0\x04\0\0\0d"),
                        seg(0xee, b"Adobe\0d\0\0\0\0\x01"),
                        seg(0xfe, b"a comment"),
                    ];
                    all.extend(icc());
                    all
                },
                false,
            ),
            (
                "unknown segments",
                [vec![exif(), unknown(), xmp_segment(), unknown(), iptc()], icc()].concat(),
                true,
            ),
        ];
        let samsung = synth::samsung_trailer(&[(0x0a01, "Image_UTC_Data", b"1700000000000")]);
        let second = synth::jpeg(&JpegSpec {
            seed: 3,
            ..JpegSpec::default()
        })
        .unwrap();
        let further = [second.clone(), thumbnail.clone()];
        let mut profiles = Vec::new();
        for coding in [Coding::Baseline, Coding::BaselineMultiScan, Coding::Progressive] {
            for restart_interval in [0, 4] {
                for jfif in [true, false] {
                    for (set, segments, holds_unknown) in &sets {
                        let spec = |trailer: Vec<u8>| JpegSpec {
                            coding,
                            restart_interval,
                            jfif,
                            segments: segments.clone(),
                            trailer,
                            ..JpegSpec::default()
                        };
                        let mut add = |tail: &str, bytes| {
                            profiles.push(Profile {
                                name: format!("{coding:?}, restart {restart_interval}, JFIF {jfif}, {set}, {tail}"),
                                bytes,
                            })
                        };
                        add("no trailer", synth::jpeg(&spec(Vec::new())).unwrap());
                        add("Samsung trailer", synth::jpeg(&spec(samsung.clone())).unwrap());
                        // The inspector refuses what follows next to an unknown segment.
                        if !holds_unknown {
                            add("unlisted image", synth::jpeg(&spec(second.clone())).unwrap());
                            add("unlisted image, Samsung trailer", {
                                synth::jpeg(&spec([second.clone(), samsung.clone()].concat())).unwrap()
                            });
                            // The index is behind every segment that an edit can change.
                            for little in [true, false] {
                                let bytes =
                                    synth::multi_picture(&spec(samsung.clone()), segments.len(), &further, little);
                                add("index of further images, Samsung trailer", bytes.unwrap());
                            }
                        }
                    }
                }
            }
        }
        profiles
    }

    fn class(kind: MetadataSegment) -> (SegmentClass, jpeg::Container) {
        match kind {
            MetadataSegment::Xmp => (SegmentClass::Xmp, jpeg::Container::Xmp),
            MetadataSegment::Photoshop => (SegmentClass::PhotoshopIrb, jpeg::Container::Iptc),
            MetadataSegment::Exif => (SegmentClass::Exif, jpeg::Container::Exif),
        }
    }

    /// Where the inspector (independent code) sees the segment, or the segments: the start of the first
    /// and the end of the last.
    fn span(source: &[u8], kind: MetadataSegment) -> Option<(usize, usize)> {
        let of_class = |s: &&jpeg::Segment| s.class == class(kind).0;
        let segments = jpeg::inspect(source).segments;
        let found: Vec<&jpeg::Segment> = segments.iter().filter(of_class).collect();
        let (first, last) = (found.first()?, found.last()?);
        Some((first.offset as usize, (last.offset + last.length) as usize))
    }

    /// Behind the last EXIF segment (for XMP also the last Photoshop segment) and the APP0 segments
    /// that follow, and the stray bytes behind these, as the inspector sees them.
    fn place_of_a_new_one(source: &[u8], kind: MetadataSegment) -> usize {
        use SegmentClass::{Exif, Fill, PhotoshopIrb};
        let segments = jpeg::inspect(source).segments;
        let is_anchor =
            |s: &jpeg::Segment| s.class == Exif || (kind == MetadataSegment::Xmp && s.class == PhotoshopIrb);
        let behind = segments.iter().rposition(is_anchor).map_or(0, |last| last + 1);
        let is_passed = |s: &&jpeg::Segment| s.marker == 0xe0 || s.class.is_between();
        let more: Vec<_> = segments.iter().skip(behind).take_while(is_passed).collect();
        let more = more.iter().rposition(|s| s.class != Fill).map_or(0, |last| last + 1);
        let before = segments.iter().take(behind + more);
        2 + before.map(|s| s.length as usize).sum::<usize>()
    }

    /// What an edit must give, made without `img-parts`: the source with one stretch replaced.
    fn spliced(source: &[u8], kind: MetadataSegment, edit: Edit<'_>) -> Vec<u8> {
        let new = match edit {
            Edit::Set(content) => {
                let size = 65_533 - kind.identifier().len();
                let cuts: Vec<usize> = (1..content.len()).filter(|at| at % size == 0).collect();
                parts_of(kind, content, &cuts).concat()
            }
            _ => Vec::new(),
        };
        let place = place_of_a_new_one(source, kind);
        let (start, end) = span(source, kind).unwrap_or((place, place));
        [&source[..start], &new, &source[end..]].concat()
    }

    /// Applies the edit and checks it byte by byte and with the inspector's comparison.
    fn checked(profile: &Profile, source: &[u8], kind: MetadataSegment, edit: Edit<'_>) -> Vec<u8> {
        let prepared = apply(source, kind, edit);
        assert!(
            prepared == spliced(source, kind, edit),
            "{}: {kind:?} {edit:?}",
            profile.name
        );
        let violations = jpeg::compare(&jpeg::inspect(source), &jpeg::inspect(&prepared), &[class(kind).1]);
        assert_eq!(violations, Vec::<String>::new(), "{}: {kind:?}", profile.name);
        let expected = match edit {
            Edit::Set(content) => Some(content),
            _ => None,
        };
        let container = Container::parse(&prepared).unwrap();
        assert_eq!(container.content(kind).unwrap().as_deref(), expected);
        prepared
    }

    #[test]
    fn an_edit_changes_only_its_segment_and_its_inverse_gives_the_source_back() {
        let profiles = profiles();
        let mut unmoved = 0;
        for profile in &profiles {
            let source = &profile.bytes;
            let structure = jpeg::inspect(source);
            assert_eq!(structure.refusal(), None, "{} is a valid profile", profile.name);
            for kind in KINDS {
                let container = Container::parse(source).unwrap();
                let long = content(kind, &["one", "two", "three", "four", "a longer fifth keyword"]);
                let short = content(kind, &[]);
                let old = container.content(kind).unwrap().map(Cow::into_owned);
                // The file with the segment at the place where FastTagger creates it, or where
                // the file has it.
                let with = match &old {
                    Some(old) => {
                        assert!(apply(source, kind, Edit::Set(old)) == *source, "{}", profile.name);
                        let removed = checked(profile, source, kind, Edit::Remove);
                        let again = checked(profile, &removed, kind, Edit::Set(old));
                        // Created where it stood: the inverse is exact. Elsewhere the file had
                        // it at a place of its own.
                        if span(source, kind).unwrap().0 == place_of_a_new_one(&removed, kind) {
                            assert!(again == *source, "{}", profile.name);
                            unmoved += 1;
                        }
                        source.clone()
                    }
                    None => {
                        assert!(apply(source, kind, Edit::Remove) == *source, "{}", profile.name);
                        let inserted = checked(profile, source, kind, Edit::Set(&short));
                        assert!(
                            checked(profile, &inserted, kind, Edit::Remove) == *source,
                            "{}",
                            profile.name
                        );
                        inserted
                    }
                };
                let held = old.as_deref().unwrap_or(&short);
                for new in [&long, &content(kind, &["x"])] {
                    let replaced = checked(profile, &with, kind, Edit::Set(new));
                    assert!(
                        checked(profile, &replaced, kind, Edit::Set(held)) == with,
                        "{}",
                        profile.name
                    );
                }
                // Same length: nothing moves, whatever is behind it.
                let mut other = held.to_vec();
                if let Some(byte) = other.iter_mut().rev().find(|b| b.is_ascii_lowercase()) {
                    *byte = b'q';
                }
                assert_eq!(apply(&with, kind, Edit::Set(&other)).len(), with.len());
            }
        }
        assert!(profiles.len() > 300 && unmoved > 0);
    }

    #[test]
    fn both_segments_change_in_one_edit() {
        let (new_xmp, new_photoshop) = (xmp(&["a"]), photoshop(&["a"]));
        for profile in profiles() {
            let both = Edits {
                xmp: Edit::Set(&new_xmp),
                photoshop: &[Edit::Set(&new_photoshop)],
                ..Edits::default()
            };
            let prepared = Container::parse(&profile.bytes).unwrap().with(&both).unwrap();
            let photoshop_first = spliced(&profile.bytes, MetadataSegment::Photoshop, both.photoshop[0]);
            assert!(
                prepared == spliced(&photoshop_first, MetadataSegment::Xmp, both.xmp),
                "{}",
                profile.name
            );
            let gone = Edits {
                xmp: Edit::Remove,
                photoshop: &[Edit::Remove],
                ..Edits::default()
            };
            let removed = Container::parse(&prepared).unwrap().with(&gone).unwrap();
            let without = Container::parse(&profile.bytes).unwrap().with(&gone).unwrap();
            assert!(removed == without, "{}", profile.name);
            let unchanged = Container::parse(&profile.bytes)
                .unwrap()
                .with(&Edits::default())
                .unwrap();
            assert!(unchanged == profile.bytes, "{}", profile.name);
        }
    }

    /// A photo whose standard packet continues in an extended part of this text, in segments of
    /// `size` bytes.
    fn with_extended(text: &str, size: usize) -> Vec<u8> {
        let (name, parts) = synth::extended_xmp(text, size).unwrap();
        let note = format!("rdf:about='' xmlns:note='http://ns.adobe.com/xmp/note/' note:HasExtendedXMP='{name}'");
        let packet = synth::xmp_packet(&["old"]).replace("rdf:about=''", &note);
        let mut segments = vec![synth::xmp_segment(&packet).unwrap()];
        segments.extend(parts);
        synth::jpeg(&JpegSpec {
            segments,
            ..JpegSpec::default()
        })
        .unwrap()
    }

    fn part(filler: usize) -> String {
        let text = "word ".repeat(filler);
        synth::xmp_packet(&["x"])
            .replace("dc:subject", "dc:source")
            .replace("<rdf:li>x", &format!("<rdf:li>{text}"))
    }

    /// The inspector and this module judge the extended part with code of their own, and alike:
    /// with every byte of its segments, and of its name in the packet, changed in turn.
    #[test]
    fn the_inspector_and_the_reader_judge_every_damaged_extended_part_alike() {
        let sound = with_extended(&part(20), 150);
        assert_eq!(jpeg::inspect(&sound).refusal(), None);
        assert!(Container::parse(&sound).unwrap().extended_xmp().unwrap().is_some());
        let mut places: Vec<usize> = Vec::new();
        for segment in jpeg::inspect(&sound).segments {
            // The content behind the marker and the length.
            if segment.class == SegmentClass::ExtendedXmp {
                places.extend((segment.offset + 4) as usize..(segment.offset + segment.length) as usize);
            }
        }
        let name = synth::extended_xmp(&part(20), 150).unwrap().0;
        let start = sound.windows(32).position(|w| w == name.as_bytes()).unwrap();
        places.extend(start..start + 32);
        let mut refused = 0;
        for at in places {
            for flip in [1u8, 0x20] {
                let mut bytes = sound.clone();
                bytes[at] ^= flip;
                let inspected = jpeg::inspect(&bytes).refusal().is_some();
                let native = Container::parse(&bytes)
                    .and_then(|c| c.extended_xmp().map(|_| ()))
                    .is_err();
                assert_eq!(inspected, native, "byte {at} with {flip:#x}");
                refused += usize::from(inspected);
            }
        }
        assert!(refused > 1_000, "{refused}");
    }

    #[test]
    fn an_extended_part_with_something_unknown_keeps_the_photo_read_only() {
        let nothing = Footprint::nothing();
        let sound = with_extended(&part(20), 150);
        assert_eq!(NativeBackend.capabilities(&sound, &nothing), Ok(()));
        let odd = part(20).replace("</rdf:RDF>", "<rdf:Seq/></rdf:RDF>");
        let refusal = NativeBackend
            .capabilities(&with_extended(&odd, 150), &nothing)
            .unwrap_err();
        assert!(
            refusal
                .message
                .contains("its extended XMP holds something that FastTagger does not know"),
            "{}",
            refusal.message
        );
    }

    #[test]
    fn an_extended_part_is_read_up_to_the_limit_in_a_short_time() {
        let started = std::time::Instant::now();
        let most = part((xmp::MAX_BYTES - 2_000) / 5);
        let read = read(&with_extended(&most, 65_000)).unwrap();
        let of_the_part = read.occurrences.iter().filter(|o| o.path == EXTENDED_PLACE).count();
        assert!(of_the_part > 0);
        let photo = with_extended(&part(xmp::MAX_BYTES / 5 + 1), 65_000);
        let refusal = Container::parse(&photo).unwrap().extended_xmp().unwrap_err();
        assert!(refusal.message.contains("larger than 16 MiB"), "{}", refusal.message);
        // As many parts as a photo may have segments, all in one place.
        let many = with_extended(&part(3_000), 1);
        assert!(Container::parse(&many).unwrap().extended_xmp().unwrap().is_some());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn extended_xmp_is_not_the_xmp_segment() {
        let extended = synth::segment(0xe1, b"http://ns.adobe.com/xmp/extension/\0part").unwrap();
        let source = synth::jpeg(&JpegSpec {
            segments: vec![extended],
            ..JpegSpec::default()
        })
        .unwrap();
        assert_eq!(
            Container::parse(&source).unwrap().content(MetadataSegment::Xmp),
            Ok(None)
        );
        let new = xmp(&["a"]);
        let edit = Edit::Set(&new);
        assert!(apply(&source, MetadataSegment::Xmp, edit) == spliced(&source, MetadataSegment::Xmp, edit));
        assert!(apply(&source, MetadataSegment::Xmp, Edit::Remove) == source);
    }

    fn refusal(source: &[u8]) -> Refusal {
        Container::parse(source).map(|_| ()).expect_err("the photo is refused")
    }

    /// A photo with these segments, and the places of its segments up to the scan.
    fn with_places(segments: &[Vec<u8>], jfif: bool) -> (Vec<u8>, Vec<usize>) {
        let spec = JpegSpec {
            segments: segments.to_vec(),
            jfif,
            ..JpegSpec::default()
        };
        let photo = synth::jpeg(&spec).unwrap();
        let (_, scan) = in_front_of_the_scan(&photo);
        let segments = jpeg::inspect(&photo).segments.into_iter();
        let places = segments.map(|s| s.offset as usize).filter(|place| *place <= scan);
        (photo, places.collect())
    }

    /// Bytes between two segments stay where they are through each edit, whatever is around them
    /// (SPEC.md §10.4).
    #[test]
    fn bytes_between_the_segments_stay_through_every_edit() {
        let exif = || synth::exif_segment(6, None).unwrap();
        let xmp_segment = || synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap();
        let iptc = || synth::iptc_segment(&["old"]).unwrap();
        let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
        let (mut edited, mut refused) = (0, 0);
        for segments in [
            vec![],
            vec![exif(), seg(0xe0, b"JFXX\0\x13"), seg(0xfe, b"a comment")],
            vec![xmp_segment()],
            vec![exif(), iptc(), xmp_segment(), seg(0xfe, b"a comment")],
        ] {
            for (jfif, run) in [true, false].into_iter().flat_map(|jfif| {
                let runs: [&[u8]; 11] = [
                    b"\xff",
                    b"\xff\xff\xff",
                    b"\0",
                    b"stray",
                    b"stray\xff\xff",
                    // Markers without contents.
                    b"\xff\0",
                    b"\xff\x01",
                    b"\xff\xd3",
                    b"\xff\xff\xff\x01",
                    b"stray\xff\0stray",
                    b"\xff\x01\xff\0stray\xff\xff\xd3\xff",
                ];
                runs.map(|run| (jfif, run))
            }) {
                let (plain, places) = with_places(&segments, jfif);
                for place in places {
                    let bytes = [&plain[..place], run, &plain[place..]].concat();
                    // No program takes a file for a JPEG that does not start with three such bytes.
                    if place == 2 && run[0] != 0xff {
                        assert!(
                            refusal(&bytes)
                                .message
                                .contains("bytes that are no marker after its start")
                        );
                        assert!(jpeg::inspect(&bytes).refusal().is_some());
                        continue;
                    }
                    let name = format!("{run:?} at {place} of {}, JFIF {jfif}", segments.len());
                    let profile = Profile { name, bytes };
                    let source = &profile.bytes;
                    let container = Container::parse(source).unwrap();
                    assert!(container.with(&Edits::default()).unwrap() == *source);
                    assert_eq!(jpeg::inspect(source).refusal(), None, "{}", profile.name);
                    for kind in KINDS {
                        for new in [content(kind, &["one", "two", "three"]), content(kind, &[])] {
                            checked(&profile, source, kind, Edit::Set(&new));
                        }
                        // What is behind a segment that goes may not come to the start of the file.
                        match container.with(&edits(kind, &Edit::Remove)) {
                            Ok(_) => _ = checked(&profile, source, kind, Edit::Remove),
                            Err(refusal) => {
                                assert!(refusal.message.contains("the segment at the start of the file"));
                                let behind = span(source, kind).unwrap().1;
                                assert!(!jfif && source[behind] != 0xff && span(source, kind).unwrap().0 == 2);
                                refused += 1;
                            }
                        }
                    }
                    edited += 1;
                }
            }
        }
        assert!(edited > 200 && refused > 0, "{edited} {refused}");
    }

    /// Where a segment goes, what is in front of it and what is behind it come together.
    #[test]
    fn a_segment_goes_and_the_bytes_around_it_stay() {
        let segment = synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap();
        let iptc = synth::iptc_segment(&["old"]).unwrap();
        let both = Edits {
            xmp: Edit::Remove,
            photoshop: &[Edit::Remove],
            ..Edits::default()
        };
        let cases: [(&[u8], &[u8], &[u8]); 12] = [
            // A marker without contents stays with the fill bytes in front of it, and ends a stretch.
            (b"\xff\x01", b"stray", b"\xff\x01stray"),
            (b"one\xff", b"\xff\0two", b"one\xff\xff\0two"),
            (b"\xff\xff\xd3\xff", b"two\xff\x01", b"\xff\xff\xd3two\xff\x01"),
            (b"\xff\x01\xff", b"\xff\xff\x01\xff", b"\xff\x01\xff\xff\xff\x01\xff"),
            (b"", b"stray", b"stray"),
            (b"one", b"two", b"onetwo"),
            (b"\xff", b"\xff\xff", b"\xff\xff\xff"),
            (b"one", b"\xff", b"one\xff"),
            (b"one", b"two\xff\xff", b"onetwo\xff\xff"),
            // Fill bytes in front of stray bytes would be a marker. They are those of the segment.
            (b"\xff\xff", b"stray", b"stray"),
            (b"one\xff\xff", b"two", b"onetwo"),
            (b"one\xff\xff", b"two\xff", b"onetwo\xff"),
        ];
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        for (front, behind, together) in cases {
            for segments in [
                vec![segment.clone()],
                vec![iptc.clone()],
                vec![iptc.clone(), segment.clone()],
                vec![segment.clone(), iptc.clone()],
            ] {
                let photo = |middle: Vec<u8>| {
                    let all = vec![comment.clone(), middle, comment.clone()];
                    with_places(&all, true).0
                };
                let source = photo([front, &segments.concat(), behind].concat());
                let removed = Container::parse(&source).unwrap().with(&both).unwrap();
                assert!(removed == photo(together.to_vec()), "{front:?} {behind:?}");
                let (before, after) = (jpeg::inspect(&source), jpeg::inspect(&removed));
                let changed = [jpeg::Container::Xmp, jpeg::Container::Iptc];
                assert_eq!(
                    jpeg::compare(&before, &after, &changed),
                    Vec::<String>::new(),
                    "{front:?} {behind:?}"
                );
            }
        }
        // Both go, with fill bytes in front of each, and between them.
        for (front, middle, behind, together) in [
            (&b"\xff"[..], &b"\xff"[..], &b"stray"[..], &b"stray"[..]),
            (b"one\xff", b"\xff\xff", b"two\xff", b"onetwo\xff"),
            (b"\xff", b"one\xff", b"two", b"onetwo"),
            (b"\xff", b"\xff", b"\xff", b"\xff\xff\xff"),
            (b"\xff", b"\xff\x01", b"two", b"\xff\xff\x01two"),
            (b"\xff\0\xff", b"\xff", b"two", b"\xff\0two"),
            (b"\xff", b"\xff\xff\x01\xff", b"two", b"\xff\xff\xff\x01two"),
            (b"\xff\x01", b"one", b"\xff\0two", b"\xff\x01one\xff\0two"),
        ] {
            for pair in [[&segment, &iptc], [&iptc, &segment]] {
                let photo = |part: Vec<u8>| with_places(&[comment.clone(), part, comment.clone()], true).0;
                let source = photo([front, pair[0], middle, pair[1], behind].concat());
                let removed = Container::parse(&source).unwrap().with(&both).unwrap();
                assert!(removed == photo(together.to_vec()), "{front:?} {middle:?} {behind:?}");
                let (before, after) = (jpeg::inspect(&source), jpeg::inspect(&removed));
                let changed = [jpeg::Container::Xmp, jpeg::Container::Iptc];
                let found = jpeg::compare(&before, &after, &changed);
                assert_eq!(found, Vec::<String>::new(), "{front:?} {middle:?} {behind:?}");
            }
        }
        // At the start of the file, stray bytes may not be left.
        for (front, behind, is_made) in [
            (&b""[..], &b"stray"[..], false),
            (b"\xff", b"stray", false),
            (b"\xff", b"\xff", true),
            (b"", b"\xff", true),
            (b"\xff\x01", b"stray", true),
            (b"", b"\xff\0stray", true),
        ] {
            let all = [[front, &segment, behind].concat(), comment.clone()];
            let source = with_places(&all, false).0;
            let removed = Container::parse(&source).unwrap().with(&both);
            assert_eq!(removed.is_ok(), is_made, "{front:?} {behind:?}");
        }
    }

    #[test]
    fn what_is_no_segment_and_no_byte_between_two_is_refused() {
        let (plain, places) = with_places(&[synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap()], true);
        assert!(Container::parse(&plain).is_ok());
        // A second start of the image.
        let cases: [&[u8]; 4] = [
            b"\xff\xd8",
            b"\xff\xff\xd8",
            b"\xff\x01\xff\xd8",
            b"\xff\xd3stray\xff\xd8",
        ];
        for case in cases {
            for place in &places {
                let bytes = [&plain[..*place], case, &plain[*place..]].concat();
                let refused = refusal(&bytes);
                assert_eq!(refused.code, RefusalCode::UnsupportedProfile);
                assert!(
                    refused
                        .message
                        .contains("a second start-of-image marker before the picture data"),
                    "{case:?} at {place}: {}",
                    refused.message
                );
                // The inspector refuses it too, and says so first.
                assert!(jpeg::inspect(&bytes).refusal().is_some(), "{case:?} at {place}");
            }
        }
        // From the scan on, every byte is kept, so there is nothing to refuse.
        let end = plain.len() - 2;
        let filled = [&plain[..end], b"\xff\xff".as_slice(), &plain[end..]].concat();
        assert!(Container::parse(&filled).unwrap().with(&Edits::default()).unwrap() == filled);
        // A marker without contents is one of the segments that a photo may have.
        let many = |count| Container::parse(&with_segments(&plain, b"\xff\x01", count)).is_ok();
        let own = in_front_of_the_scan(&plain).0;
        assert!(many(SEGMENTS - own) && !many(SEGMENTS - own + 1));
        // Behind the start of the image data none has a length, so the segments behind it are seen.
        let packet = synth::xmp_segment(&synth::xmp_packet(&["late"])).unwrap();
        let comments = with_places(&[], true).0;
        let end = comments.len() - 2;
        let late = [&comments[..end], b"\xff\x01", &packet, &comments[end..]].concat();
        let container = Container::parse(&late).unwrap();
        assert!(container.positions(MetadataSegment::Xmp).is_err());
        assert!(jpeg::inspect(&late).problems.is_empty());
    }

    /// The places of the segments of a photo that ends in front of its scan.
    fn in_front_of_the_scan(photo: &[u8]) -> (usize, usize) {
        let segments = jpeg::inspect(photo).segments;
        let scan = segments.iter().position(|s| s.marker == 0xda).unwrap();
        (scan, segments[scan].offset as usize)
    }

    /// `count` segments, put in front of the scan.
    fn with_segments(photo: &[u8], segment: &[u8], count: usize) -> Vec<u8> {
        let (_, scan) = in_front_of_the_scan(photo);
        [&photo[..scan], &segment.repeat(count), &photo[scan..]].concat()
    }

    #[test]
    fn a_photo_is_read_and_edited_up_to_each_limit_and_not_over_it() {
        let plain = synth::jpeg(&JpegSpec::default()).unwrap();
        let empty = b"\xff\xfe\x00\x02";
        let is_refused = |photo: &[u8]| (read(photo).is_err(), Container::parse(photo).is_err());
        // Segments in front of the scan, and behind it.
        let (own, _) = in_front_of_the_scan(&plain);
        assert_eq!(
            is_refused(&with_segments(&plain, empty, SEGMENTS - own)),
            (false, false)
        );
        let over = with_segments(&plain, empty, SEGMENTS - own + 1);
        assert_eq!(is_refused(&over), (true, true));
        assert!(refusal(&over).message.contains("more than 20000 segments"));
        let end = plain.len() - 2;
        let behind = |count: usize| [&plain[..end], &empty.repeat(count), &plain[end..]].concat();
        assert_eq!(is_refused(&behind(SEGMENTS)), (false, false));
        assert!(read(&behind(SEGMENTS + 1)).is_err());
        // XMP and EXIF segments.
        let subjects = |count: usize| {
            let segment = synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
            let read = read(&with_segments(&plain, &segment, count)).unwrap();
            let marks = read.occurrences.iter().filter(|o| o.tag.name == NOT_DECODED).count();
            (read.occurrences.len() - marks, marks)
        };
        let (without, _) = subjects(0);
        assert_eq!(subjects(XMP_SEGMENTS), (without + XMP_SEGMENTS, 0));
        assert_eq!(subjects(XMP_SEGMENTS + 1), (subjects(XMP_SEGMENTS).0, 1));
        let exif = |count: usize| {
            let segment = synth::exif_segment(1, None).unwrap();
            read_exif(&with_segments(&plain, &segment, count)).len()
        };
        assert_eq!(exif(EXIF_SEGMENTS), EXIF_SEGMENTS * exif(1));
        // The one more is the note.
        assert_eq!(exif(EXIF_SEGMENTS + 1), EXIF_SEGMENTS * exif(1) + 1);
        // A list of image resources in several Photoshop segments: their number, and their bytes
        // together.
        let split = |list: &[u8], size: usize| {
            let parts = list.chunks(size).map(|part| {
                let contents = [MetadataSegment::Photoshop.identifier(), part].concat();
                synth::segment(0xed, &contents).unwrap()
            });
            let read = read(&with_segments(&plain, &parts.collect::<Vec<_>>().concat(), 1)).unwrap();
            let why = read.not_decoded("Photoshop").map(str::to_string);
            (read.has_family("Photoshop"), why.unwrap_or_default())
        };
        let list = |bytes: usize| {
            let size = u32::try_from(bytes - 12).unwrap();
            let mut list = [&b"8BIM\x04\x0a\0\0"[..], &size.to_be_bytes()].concat();
            list.resize(bytes, 7);
            list
        };
        assert_eq!(split(&list(2 * PHOTOSHOP_SEGMENTS), 2), (true, String::new()));
        let over = split(&list(2 * PHOTOSHOP_SEGMENTS + 2), 2).1;
        assert!(over.ends_with("it has more than 64 Photoshop segments"), "{over}");
        assert_eq!(split(&list(PHOTOSHOP_JOINED), 60_000), (true, String::new()));
        let over = split(&list(PHOTOSHOP_JOINED + 2), 60_000).1;
        assert!(over.ends_with("hold more than 2097152 bytes"), "{over}");
        // Tags, over all containers: each entry of an EXIF block is one, and so is each structure.
        let entry = [0x10, 0x9a, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0];
        let exif = synth::segment(0xe1, &[EXIF, &directory(&vec![entry; 5000])].concat()).unwrap();
        let properties = format!("{}</rdf:Description>", "<dc:a/>".repeat(9000));
        let packet = synth::xmp_packet(&["a"]).replace("</rdf:Description>", &properties);
        let full = with_segments(&plain, &exif, EXIF_SEGMENTS);
        let full = with_segments(&full, &synth::xmp_segment(&packet).unwrap(), XMP_SEGMENTS);
        let pair = b"\xff\xe9\x00\x02\xff\xea\x00\x02";
        let full = with_segments(&full, pair, SEGMENTS / 2 - 100);
        let left = OCCURRENCES - read(&full).unwrap().occurrences.len();
        let with = |more: usize| {
            let end = full.len() - 2;
            let single = &pair[..4 * (more % 2)];
            [&full[..end], &pair.repeat(more / 2), single, &full[end..]].concat()
        };
        assert_eq!(read(&with(left)).unwrap().occurrences.len(), OCCURRENCES);
        let over = read(&with(left + 1)).unwrap_err();
        assert!(over.message.contains("or 150000 tags"), "{}", over.message);
    }

    /// A TIFF block with one directory, its entries as they are stored (least significant byte
    /// first).
    fn directory(entries: &[[u8; 12]]) -> Vec<u8> {
        let count = u16::try_from(entries.len()).unwrap().to_le_bytes();
        [&b"II*\0\x08\0\0\0"[..], &count, &entries.concat(), &[0; 4]].concat()
    }

    #[test]
    fn an_exif_block_is_read_up_to_its_limits_and_not_over_them() {
        let photo = |tiff: &[u8]| {
            let segment = synth::segment(0xe1, &[EXIF, tiff].concat()).unwrap();
            with_segments(&synth::jpeg(&JpegSpec::default()).unwrap(), &segment, 1)
        };
        let is_read = |tiff: &[u8]| {
            let found = read_exif(&photo(tiff));
            let note = found.iter().any(|o| o.value == MetadataValue::Scalar(
                "The EXIF data has more than 8192 entries, or announces more than 256 KiB of values, so it is not read.".to_string(),
            ));
            !note
        };
        // Two directories with the same entries, the first of them through a pointer: entries are
        // counted where they are used.
        let entry = [0x10, 0x9a, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0];
        let blocks = |entries: usize| {
            let first = entries / 2;
            let mut list = vec![entry; first];
            // The second directory starts behind the first one: at its count.
            let behind = 8 + 2 + 12 * first + 4;
            let mut tiff = directory(&list);
            let mut pointer = [0x69, 0x87, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0];
            pointer[8..].copy_from_slice(&u32::try_from(behind).unwrap().to_le_bytes());
            list[0] = pointer;
            tiff.splice(.., directory(&list));
            let second = vec![entry; entries - first];
            tiff.extend(&directory(&second)[8..]);
            tiff
        };
        let (most, over) = (blocks(5000), blocks(EXIF_ENTRIES));
        assert_eq!(exif_announced(&most), (5000, 0));
        assert!(is_read(&most));
        assert!(
            over.len() > SEGMENT_LIMIT,
            "what fits a segment without an overlap is within the limit"
        );
        assert_eq!(exif_announced(&over), (EXIF_ENTRIES, 0));
        assert_eq!(exif_announced(&blocks(EXIF_ENTRIES + 1)).0, EXIF_ENTRIES + 1);
        // Values: sixteen of them that are the same 16 KiB.
        let values = |last: usize| {
            let value = |bytes: usize| {
                let mut entry = [0x10, 0x9a, 7, 0, 0, 0, 0, 0, 0, 1, 0, 0];
                entry[4..8].copy_from_slice(&u32::try_from(bytes).unwrap().to_le_bytes());
                entry
            };
            let mut list = vec![value(16 * 1024); 15];
            list.push(value(last));
            let mut tiff = directory(&list);
            tiff.resize(60_000, b'a');
            tiff
        };
        assert_eq!(exif_announced(&values(16 * 1024)), (16, EXIF_VALUE_BYTES));
        assert!(is_read(&values(16 * 1024)));
        assert!(!is_read(&values(16 * 1024 + 1)));
    }

    /// What the parser is given is within the limits, so the walk in front of it must not miss what
    /// the parser then follows: of no block does it read more than was counted.
    #[test]
    fn the_exif_parser_reads_no_more_than_was_counted() {
        let mut state = 0x5eed_0011u64;
        let mut next = |limit: usize| -> usize {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % limit
        };
        let (mut followed, mut read) = (0, 0);
        for _ in 0..40_000 {
            let little = next(2) == 0;
            let two = |n: usize| {
                if little {
                    (n as u16).to_le_bytes()
                } else {
                    (n as u16).to_be_bytes()
                }
            };
            let four = |n: usize| {
                if little {
                    (n as u32).to_le_bytes()
                } else {
                    (n as u32).to_be_bytes()
                }
            };
            let size = 100 + next(600);
            let mut tiff: Vec<u8> = (0..size).map(|_| (next(60) / 59) as u8).collect();
            let mut put = |at: usize, bytes: &[u8]| {
                for (place, byte) in tiff.iter_mut().skip(at).zip(bytes) {
                    *place = *byte;
                }
            };
            put(0, if little { b"II*\0" } else { b"MM\0*" });
            let places: Vec<usize> = (0..4).map(|_| 8 + next(size)).collect();
            put(4, &four(places[0]));
            for place in &places {
                let entries = next(6);
                put(*place, &two(entries));
                for entry in 0..entries {
                    let at = place + 2 + 12 * entry;
                    let tag = [0x8769, 0x8825, 0xa005, 0x010e, 0x9286][next(5)];
                    let kind = [1, 3, 3, 4, 4, 4, 2, 5, 7, 13][next(10)];
                    put(at, &[two(tag), two(kind)].concat());
                    put(at + 4, &four([0, 1, 1, 2, 5, 40][next(6)]));
                    let value = [places[next(4)], next(size), 0][next(3)];
                    match next(3) {
                        0 => put(at + 8, &two(value)),
                        _ => put(at + 8, &four(value)),
                    }
                }
                put(place + 2 + 12 * entries, &four([0, places[next(4)]][next(2)]));
            }
            let (entries, bytes) = exif_announced(&tiff);
            if bytes > EXIF_VALUE_BYTES {
                continue;
            }
            let parsed = exif::Reader::new().continue_on_error(true).read_raw(tiff.clone());
            let parsed = match parsed {
                Ok(parsed) => parsed,
                Err(exif::Error::PartialResult(partial)) => partial.into_inner().0,
                Err(_) => continue,
            };
            let fields = parsed.fields().count();
            // The size of a text counts a closing zero for each of its strings; the last may have none.
            let size = |value: &exif::Value| {
                exif_value_size(value) - usize::from(matches!(value, exif::Value::Ascii(all) if !all.is_empty()))
            };
            let held: usize = parsed.fields().map(|f| size(&f.value)).filter(|n| *n > 4).sum();
            assert!(
                fields <= entries && held <= bytes,
                "{fields} of {entries}, {held} of {bytes}: {tiff:?}"
            );
            followed += usize::from(parsed.fields().any(|f| f.tag.context() != exif::Context::Tiff));
            read += fields;
        }
        assert!(followed > 3_000 && read > 100_000, "{followed} {read}");
    }

    #[test]
    fn a_reserved_marker_hides_no_segments_from_the_bound() {
        let plain = synth::jpeg(&JpegSpec::default()).unwrap();
        // One segment for who takes the marker for one with a length, and thousands for who does
        // not.
        let inside = b"\xff\xfe\x00\x02".repeat(16_000);
        let hidden = [&[0xff, 0x02][..], &(inside.len() as u16 + 2).to_be_bytes(), &inside].concat();
        let photo = with_segments(&plain, &hidden, 3);
        assert!(read(&photo).is_ok());
        let refused = refusal(&photo);
        assert!(refused.message.contains("a reserved marker"), "{}", refused.message);
        assert!(!jpeg::inspect(&photo).problems.is_empty());
        for marker in 0x02..=0xbfu8 {
            let photo = with_segments(&plain, &[0xff, marker, 0, 2], 1);
            assert!(refusal(&photo).message.contains("a reserved marker"), "{marker:#x}");
        }
    }

    /// The Photoshop segments that an IPTC block is split over.
    fn photoshop_parts(block: &[u8]) -> Vec<u8> {
        let list = synth::photoshop_resource(0x0404, block).unwrap();
        let parts = list.chunks(65_000).map(|part| {
            let contents = [MetadataSegment::Photoshop.identifier(), part].concat();
            synth::segment(0xed, &contents).unwrap()
        });
        parts.collect::<Vec<_>>().concat()
    }

    /// The worst that the bounds allow: none of it is quadratic.
    #[test]
    fn the_worst_photos_within_the_bounds_are_read_in_a_moment() {
        let plain = synth::jpeg(&JpegSpec::default()).unwrap();
        let exif = |tiff: &[u8]| synth::segment(0xe1, &[EXIF, tiff].concat()).unwrap();
        // Entries that each give a tag, or an error, and the same in every segment.
        let tags = exif(&directory(&vec![[0x10, 0x9a, 5, 0, 1, 0, 0, 0, 0, 1, 0, 0]; 5000]));
        let errors = exif(&directory(&vec![
            [0x10, 0x9a, 5, 0, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0];
            5000
        ]));
        let packet = format!("{}{}", "<a>".repeat(90), "</a>".repeat(90));
        let packet = synth::xmp_packet(&["a"]).replace("</rdf:Description>", &{
            format!("{}</rdf:Description>", packet.repeat(100))
        });
        for (what, photo) in [
            ("many tags", with_segments(&plain, &tags, 8)),
            ("many errors", with_segments(&plain, &errors, 8)),
            (
                "many segments",
                with_segments(&plain, b"\xff\xe9\x00\x02\xff\xea\x00\x02", 9_990),
            ),
            (
                "many packets",
                with_segments(&plain, &synth::xmp_segment(&packet).unwrap(), 8),
            ),
            (
                "many datasets in several segments",
                with_segments(&plain, &photoshop_parts(&[0x1c, 4, 1, 0, 0].repeat(120_000)), 1),
            ),
            (
                "one list of keywords in several segments",
                with_segments(&plain, &photoshop_parts(&[0x1c, 2, 25, 0, 0].repeat(400_000)), 1),
            ),
            (
                "many blocks of EXIF that are not read",
                with_segments(&plain, &exif(b"II*\0\x08\0\0\0"), 19_000),
            ),
            ("stray bytes", [&plain[..2], &vec![0; 8 << 20], &plain[2..]].concat()),
            ("fill bytes", [&plain[..2], &vec![0xff; 8 << 20], &plain[2..]].concat()),
        ] {
            let start = std::time::Instant::now();
            let read = read(&photo).unwrap();
            let parsed = Container::parse(&photo).map(|container| {
                let _ = container.extended_xmp();
                let _ = container.content(MetadataSegment::Xmp);
            });
            let inspected = jpeg::inspect(&photo);
            let taken = start.elapsed();
            println!(
                "{what}: {} bytes, {} tags, editable {}, {} problems, {taken:?}",
                photo.len(),
                read.occurrences.len(),
                parsed.is_ok(),
                inspected.problems.len()
            );
            assert!(taken < std::time::Duration::from_secs(20), "{what}: {taken:?}");
        }
    }

    #[test]
    fn a_file_that_is_cut_off_or_no_photo_is_refused_without_a_panic() {
        for bytes in [
            &b""[..],
            b"\xff",
            b"\xff\xd8",
            b"not a photo",
            b"\x89PNG\r\n\x1a\n",
            b"\xff\xd8\xff\xe1\0\0",
        ] {
            assert_eq!(refusal(bytes).code, RefusalCode::UnsupportedProfile);
        }
        // Complete segments, but no image data.
        assert!(refusal(b"\xff\xd8\xff\xd9").message.contains("no picture data"));
        let whole = synth::jpeg(&JpegSpec {
            segments: vec![synth::iptc_segment(&["a"]).unwrap()],
            ..JpegSpec::default()
        })
        .unwrap();
        for length in 0..whole.len() {
            let cut = &whole[..length];
            if let Ok(container) = Container::parse(cut) {
                // Only behind the scan header; the inspector says that such a file is cut off.
                assert!(container.with(&Edits::default()).unwrap() == cut);
                assert!(!jpeg::inspect(cut).problems.is_empty());
                let _ = container.content(MetadataSegment::Photoshop);
            }
        }
    }

    #[test]
    fn a_doubled_segment_and_one_behind_the_scan_are_refused() {
        for kind in KINDS {
            let new = content(kind, &["a"]);
            let segment = synth::segment(kind.marker(), &[kind.identifier(), &new].concat()).unwrap();
            let spec = |segments| JpegSpec {
                coding: Coding::Progressive,
                segments,
                ..JpegSpec::default()
            };
            // Photoshop segments hold one list, or with others between them several.
            let comment = synth::segment(0xfe, b"between").unwrap();
            let between: &[&[u8]] = match kind {
                MetadataSegment::Xmp => &[b"", &comment, b"\xff\x01"],
                MetadataSegment::Photoshop | MetadataSegment::Exif => &[],
            };
            let doubled = between.iter().map(|between| {
                let segments = vec![[&segment[..], between, &segment].concat()];
                (synth::jpeg(&spec(segments)).unwrap(), "more than one XMP segment")
            });
            let plain = synth::jpeg(&spec(Vec::new())).unwrap();
            let scans: Vec<usize> = jpeg::inspect(&plain)
                .segments
                .iter()
                .filter(|s| s.marker == 0xda)
                .map(|s| s.offset as usize)
                .collect();
            // Between two scans, with a fill byte in front, and in front of the end marker.
            let mut cases: Vec<(Vec<u8>, &str)> = doubled.collect();
            for at in [scans[1], scans[3], plain.len() - 2] {
                for fill in [&b""[..], b"\xff"] {
                    let bytes = [&plain[..at], fill, &segment, &plain[at..]].concat();
                    cases.push((bytes, "behind the start of the picture data"));
                    // Also where there is one in front of it.
                    let bytes = [&plain[..20], &segment, &plain[20..at], fill, &segment, &plain[at..]].concat();
                    cases.push((bytes, "behind the start of the picture data"));
                }
            }
            for (bytes, reason) in cases {
                let container = Container::parse(&bytes).unwrap();
                for edit in [Edit::Set(&new), Edit::Remove] {
                    let refused = container.with(&edits(kind, &edit)).unwrap_err();
                    assert_eq!(refused.code, RefusalCode::UnsupportedProfile);
                    assert!(refused.message.contains(reason), "{}", refused.message);
                }
                assert!(container.content(kind).is_err());
                assert!(container.with(&Edits::default()).unwrap() == bytes);
            }
            // A further image has its own metadata: it is not this photo's.
            let further = synth::jpeg(&spec(vec![segment.clone()])).unwrap();
            let pair = [plain.clone(), further].concat();
            assert_eq!(Container::parse(&pair).unwrap().content(kind), Ok(None));
            let edit = Edit::Set(&new);
            assert!(apply(&pair, kind, edit) == spliced(&pair, kind, edit));
        }
    }

    /// The segments of a content that is cut at these places.
    fn parts_of(kind: MetadataSegment, content: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
        let bounds: Vec<usize> = [&[0], cuts, &[content.len()]].concat();
        let parts = bounds.windows(2).map(|w| &content[w[0]..w[1]]);
        let segment = |part| synth::segment(kind.marker(), &[kind.identifier(), part].concat());
        parts.map(|part| segment(part).unwrap()).collect()
    }

    /// The Photoshop segments of a list that is cut at these places.
    fn split_at(list: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
        parts_of(MetadataSegment::Photoshop, list, cuts)
    }

    /// The Photoshop segments of a list that is cut whenever there are so many bytes.
    fn split_every(list: &[u8], size: usize) -> Vec<Vec<u8>> {
        let cuts: Vec<usize> = (1..list.len()).filter(|at| at % size == 0).collect();
        split_at(list, &cuts)
    }

    /// An edit of the Keywords of both containers, or of the IPTC block alone.
    fn keywords(values: &[&str], xmp: bool, renew_digest: bool) -> Footprint {
        let mut footprint = Footprint::nothing();
        let places = [("IPTC", "Keywords"), ("XMP-dc", "Subject")];
        for (group, name) in places.into_iter().take(1 + usize::from(xmp)) {
            let tag = crate::plan::physical(&TagId::new(group, name)).unwrap();
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            footprint.effects.push(crate::plan::Effect {
                tag: tag.id(),
                container: tag.container,
                kind: tag.kind,
                value: Some(values).filter(|v| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            });
            footprint.containers.push(tag.container);
        }
        footprint.renew_digest = renew_digest;
        footprint.declare_utf8 = true;
        footprint
    }

    fn written(source: &[u8], footprint: &Footprint) -> Refused<Vec<u8>> {
        let container = Container::parse(source)?;
        let (xmp, photoshop, exif) = super::edited(&container, footprint)?;
        let photoshop: Vec<Edit<'_>> = photoshop.iter().map(Edited::as_edit).collect();
        container.with(&Edits {
            xmp: xmp.as_edit(),
            photoshop: &photoshop,
            exif: exif.as_edit(),
        })
    }

    /// A packet is never split, so the one that a write would make must fit its segment. It is refused
    /// before anything is prepared, and with its limit in the message.
    #[test]
    fn a_packet_that_does_not_fit_its_segment_is_refused() {
        let photo = synth::jpeg(&JpegSpec {
            segments: vec![synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap()],
            ..JpegSpec::default()
        });
        let photo = photo.unwrap();
        let subject = |value: &str| {
            let mut footprint = keywords(&[value], true, false);
            footprint.effects.retain(|e| e.container == jpeg::Container::Xmp);
            footprint.containers = vec![jpeg::Container::Xmp];
            footprint
        };
        let length = |bytes: &[u8]| {
            let container = Container::parse(bytes).unwrap();
            container.content(MetadataSegment::Xmp).unwrap().unwrap().len()
        };
        let room = MetadataSegment::Xmp.limit() - length(&photo) + "old".len();
        let fits = subject(&"x".repeat(room));
        assert_eq!(NativeBackend.capabilities(&photo, &fits), Ok(()));
        assert_eq!(length(&written(&photo, &fits).unwrap()), MetadataSegment::Xmp.limit());
        let too_long = subject(&"x".repeat(room + 1));
        for refused in [
            NativeBackend.capabilities(&photo, &too_long).unwrap_err(),
            written(&photo, &too_long).unwrap_err(),
        ] {
            assert_eq!(refused.code, RefusalCode::InvalidValue);
            assert!(refused.message.contains("holds at most"), "{}", refused.message);
        }
    }

    /// A list that is split over several Photoshop segments is edited as the same list in one segment
    /// is: what is written is the same, byte for byte, wherever it is cut. What changes nothing
    /// leaves the segments as they are.
    #[test]
    fn a_split_list_is_written_as_the_same_list_in_one_segment() {
        let resource = |id, data: &[u8]| synth::photoshop_resource(id, data).unwrap();
        let block = [
            &b"\x1c\x02\0\0\x02\0\x04"[..],
            b"\x1c\x02\x19\0\x03old",
            b"\x1c\x02\x78\0\x01c",
        ]
        .concat();
        let (first, last) = (resource(0x03ed, &[1; 16]), resource(0x040a, &[1]));
        let matching = resource(0x0425, &Md5::digest(&block));
        let only_the_tag = resource(0x0404, b"\x1c\x02\x19\0\x03old");
        let lists = [
            [&first[..], &resource(0x0404, &block), &matching, &last].concat(),
            // Without a digest, without a block, and with nothing but the tag that goes.
            [&resource(0x0404, &block)[..], &last[..last.len() - 1]].concat(),
            [&first[..], &last].concat(),
            [&only_the_tag[..], &last].concat(),
            only_the_tag.clone(),
        ];
        let (exif, comment) = (
            synth::exif_segment(6, None).unwrap(),
            synth::segment(0xfe, b"behind").unwrap(),
        );
        let packet = synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap();
        // The packet behind the list, in front of it, and not there.
        let layouts: [[Vec<Vec<u8>>; 2]; 3] = [
            [vec![exif.clone()], vec![packet.clone(), comment.clone()]],
            [vec![packet, exif.clone()], vec![comment.clone()]],
            [vec![exif], vec![comment]],
        ];
        let footprints = [
            keywords(&["old", "new"], false, false),
            keywords(&["old", "new"], true, true),
            keywords(&[], true, true),
            keywords(&["old"], false, false),
            keywords(&["old"], true, true),
        ];
        let (mut joined, mut left, mut gone) = (0, 0, 0);
        for list in &lists {
            for [front, behind] in &layouts {
                let photo = |parts: Vec<Vec<u8>>| {
                    let segments = [front.clone(), parts, behind.clone()].concat();
                    synth::jpeg(&JpegSpec {
                        segments,
                        ..JpegSpec::default()
                    })
                    .unwrap()
                };
                let whole = photo(split_at(list, &[]));
                for footprint in &footprints {
                    let expected = written(&whole, footprint).unwrap();
                    let is_changed = {
                        let of = |photo: &[u8]| {
                            Container::parse(photo)
                                .unwrap()
                                .content(MetadataSegment::Photoshop)
                                .unwrap()
                                .map(Cow::into_owned)
                        };
                        of(&whole) != of(&expected)
                    };
                    for cut in 0..=list.len() {
                        for cuts in [vec![cut], vec![cut / 3, cut, (cut + 5).min(list.len())]] {
                            let source = photo(split_at(list, &cuts));
                            let prepared = written(&source, footprint).unwrap();
                            let (s, p) = (jpeg::inspect(&source), jpeg::inspect(&prepared));
                            let mut found = jpeg::compare(&s, &p, &footprint.containers);
                            found.extend(jpeg::compare_inside((&s, &source), (&p, &prepared), footprint));
                            assert_eq!(found, Vec::<String>::new(), "{cuts:?} {footprint:?}");
                            if is_changed {
                                assert!(prepared == expected, "{cuts:?} {footprint:?}");
                                joined += 1;
                                gone += usize::from(!p.has(SegmentClass::PhotoshopIrb));
                                continue;
                            }
                            // Not joined, and an edit of the packet is made beside it.
                            let parts = |photo: &[u8]| -> Vec<String> {
                                let segments = jpeg::inspect(photo).segments.into_iter();
                                let parts = segments.filter(|s| s.class == SegmentClass::PhotoshopIrb);
                                parts.map(|s| s.sha256).collect()
                            };
                            assert_eq!(parts(&prepared), parts(&source), "{cuts:?} {footprint:?}");
                            assert_eq!(prepared == source, expected == whole, "{cuts:?} {footprint:?}");
                            left += 1;
                        }
                    }
                }
            }
        }
        assert!(joined > 5_000 && left > 2_000 && gone > 100, "{joined} {left} {gone}");
    }

    /// Of several lists of image resources, with other segments between them, an edit writes the one with
    /// the IPTC block, or the first where none has, and the one that the digest is in (SPEC.md §6.2, §10.5): in
    /// one segment where the first part of the list was, with every other resource as it was. Every other byte
    /// is the source's. Random lists, cuts and things between them.
    #[test]
    fn of_lists_that_lie_apart_only_those_with_the_block_and_its_digest_are_written() {
        type Resources = Vec<(u16, Vec<u8>)>;
        let mut state = 0x5eed_0000_0000_0008_u64;
        let mut below = move |n: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % n
        };
        // A list whose last resource has no padding, if it is said so and its length asks for one.
        let encoded = |list: &Resources, unpadded: bool| -> Vec<u8> {
            let resources = list
                .iter()
                .map(|(id, data)| synth::photoshop_resource(*id, data).unwrap());
            let mut bytes = resources.collect::<Vec<_>>().concat();
            let is_odd = list.last().is_some_and(|(_, data)| data.len() % 2 == 1);
            bytes.truncate(bytes.len() - usize::from(unpadded && is_odd));
            bytes
        };
        // Where a list is cut that does not fit one segment.
        let full_cuts = |list: &[u8]| -> Vec<usize> {
            let full = MetadataSegment::Photoshop.of_one_segment();
            (1..list.len().div_ceil(full)).map(|n| n * full).collect()
        };
        // The block of a list that holds nothing else.
        let block_of = |list: &[u8]| -> Vec<u8> {
            let size = u32::from_be_bytes(list[8..12].try_into().unwrap()) as usize;
            assert!(list.starts_with(b"8BIM\x04\x04\0\0") && list.len() == 12 + size.next_multiple_of(2));
            list[12..12 + size].to_vec()
        };
        let blocks = [
            [
                &b"\x1c\x02\0\0\x02\0\x04"[..],
                b"\x1c\x02\x19\0\x03old",
                b"\x1c\x02\x78\0\x01c",
            ]
            .concat(),
            b"\x1c\x02\x19\0\x03old".to_vec(),
        ];
        let comment = synth::segment(0xfe, b"between").unwrap();
        let separators = [
            comment.clone(),
            synth::segment(0xed, b"Adobe_CM\0\x01").unwrap(),
            b"\xff\x01".to_vec(),
            b"stray\xff\xff\xd3".to_vec(),
        ];
        let packet = synth::xmp_packet(&["old"]);
        let (mut tally, mut cut) = ([0usize; 8], 0);
        let (mut several, mut apart, mut three) = (0, 0, 0);
        for case in 0..2_500 {
            let count = 2 + below(3);
            let mut lists: Vec<Resources> = Vec::new();
            for _ in 0..count {
                let others = (0..below(3)).map(|_| {
                    let id = [0x03ed, 0x0bb7, 0x040a][below(3)];
                    (id, vec![7; below(20)])
                });
                let mut list: Resources = others.collect();
                // Some do not fit one segment, or only until they are edited.
                if below(12) == 0 {
                    list.push((0x0bb8, vec![7; [65_350, 90_000][below(2)] + below(200)]));
                }
                lists.push(list);
            }
            let unpadded: Vec<bool> = lists.iter().map(|_| below(3) == 0).collect();
            // Where the block and the digest are, if there are any: anywhere among the others, but not
            // behind a resource without its padding.
            let block = blocks[below(2)].clone();
            let place = |below: &mut dyn FnMut(usize) -> usize, lists: &[Resources]| {
                let list = below(count + 1);
                (list < count).then(|| (list, below(lists[list].len().max(1))))
            };
            let block_in = place(&mut below, &lists);
            if let Some((list, at)) = block_in {
                lists[list].insert(at, (0x0404, block.clone()));
            }
            // The block's digest, and others in its place or besides.
            let mut in_lists = std::collections::BTreeSet::new();
            let mut digests = 0;
            for _ in 0..[0, 1, 1, 1, 2, 2, 3, 4][below(8)] {
                if let Some((list, at)) = place(&mut below, &lists) {
                    let digest = [Md5::digest(&block).to_vec(), vec![1; 16], vec![2; 5]][below(3)].clone();
                    lists[list].insert(at, (0x0425, digest));
                    in_lists.insert(list);
                    digests += 1;
                }
            }
            let has_block = |list: &Resources| list.iter().any(|(id, _)| *id == 0x0404);
            // Where the packet is: between two lists, or in front of or behind them, or not there.
            let packet_at = Some(below(count + 2)).filter(|at| *at <= count);
            let between: Vec<Vec<u8>> = (0..count).map(|_| separators[below(4)].clone()).collect();
            let parts: Vec<Vec<Vec<u8>>> = lists
                .iter()
                .zip(&unpadded)
                .map(|(list, unpadded)| {
                    let list = encoded(list, *unpadded);
                    let mut cuts: Vec<usize> = (0..below(3)).map(|_| below(list.len() + 1)).collect();
                    cuts.extend(full_cuts(&list));
                    cuts.sort_unstable();
                    split_at(&list, &cuts)
                })
                .collect();
            let photo = |parts: &[Vec<Vec<u8>>], packet: Option<&Vec<u8>>| {
                let mut segments = Vec::new();
                for (n, list) in parts.iter().enumerate() {
                    if packet_at == Some(n) {
                        segments.extend(packet.cloned());
                    } else if n > 0 {
                        segments.push(between[n].clone());
                    }
                    segments.extend(list.iter().cloned());
                }
                segments.extend((packet_at == Some(count)).then(|| packet.cloned()).flatten());
                segments.push(comment.clone());
                synth::jpeg(&JpegSpec {
                    segments,
                    ..JpegSpec::default()
                })
                .unwrap()
            };
            let source = photo(&parts, Some(&synth::xmp_segment(&packet).unwrap()));
            let values: &[&str] = [&["old", "new"][..], &["old"], &[]][below(3)];
            let footprint = keywords(values, packet_at.is_some() && below(2) == 0, below(2) == 0);

            // What must come out: the block, as the edit of a photo with that block alone makes it, ...
            let alone = {
                let mut edit = footprint.clone();
                edit.renew_digest = false;
                let list = block_in.map(|_| encoded(&vec![(0x0404, block.clone())], false));
                let lists: Vec<&[u8]> = list.iter().map(Vec::as_slice).collect();
                iptc::edit(&lists, &edit).unwrap().remove(0)
            };
            let old_block = block_in.map(|_| block.clone());
            let new_block = match &alone {
                Edited::Unchanged => old_block.clone(),
                Edited::Content(list) => Some(block_of(list)),
                Edited::Removed => None,
            };
            let is_changed = new_block != old_block;
            // A last resource that has no padding goes on to be the last, and to have none; but a block that
            // is changed gets its padding.
            let ends_unpadded = |list: &Resources, n: usize| {
                let was_last = lists[n].last().map(|(id, _)| *id);
                let is_so = |(id, data): &(u16, Vec<u8>)| {
                    let is_new = *id == 0x0404 && is_changed;
                    data.len() % 2 == 1 && Some(*id) == was_last && !is_new
                };
                unpadded[n] && list.last().is_some_and(is_so)
            };
            // ... and each digest, each in the list that it is in.
            let home = block_in.map_or(0, |(list, _)| list);
            let mut after = lists.clone();
            let mut put = |id: u16, data: Option<Vec<u8>>| {
                let is_there = after.iter().flatten().any(|(of, _)| *of == id);
                match data {
                    Some(data) if is_there => {
                        for (_, old) in after.iter_mut().flatten().filter(|(of, _)| *of == id) {
                            *old = data.clone();
                        }
                    }
                    Some(data) => {
                        let at = after[home].len() - usize::from(ends_unpadded(&after[home], home));
                        after[home].insert(at, (id, data));
                    }
                    None => {
                        for list in &mut after {
                            list.retain(|(of, _)| *of != id);
                        }
                    }
                }
            };
            if is_changed {
                put(0x0404, new_block.clone());
            }
            if footprint.renew_digest && (old_block.is_some() || is_changed) {
                put(0x0425, new_block.as_ref().map(|block| Md5::digest(block).to_vec()));
            }
            let mut written_lists = 0;
            let expected: Vec<Vec<Vec<u8>>> = (0..count)
                .map(|n| {
                    if after[n] == lists[n] {
                        return parts[n].clone();
                    }
                    written_lists += 1;
                    let list = encoded(&after[n], ends_unpadded(&after[n], n));
                    cut += usize::from(list.len() > MetadataSegment::Photoshop.of_one_segment());
                    match list.is_empty() {
                        true => Vec::new(),
                        false => split_at(&list, &full_cuts(&list)),
                    }
                })
                .collect();
            let new_packet = match footprint.effects.len() {
                1 => Edited::Unchanged,
                _ => xmp::edit(Some(packet.as_bytes()), &footprint).unwrap(),
            };
            let expected_photo = match &new_packet {
                Edited::Unchanged => photo(&expected, Some(&synth::xmp_segment(&packet).unwrap())),
                Edited::Content(packet) => {
                    let packet = std::str::from_utf8(packet).unwrap();
                    photo(&expected, Some(&synth::xmp_segment(packet).unwrap()))
                }
                Edited::Removed => photo(&expected, None),
            };

            let what = format!("{case}: {lists:?} {footprint:?}");
            let s = jpeg::inspect(&source);
            assert_eq!(s.refusal_for(&footprint.containers), None, "{what}");
            // Two lists come together where the packet between them goes, and are one only if the first
            // has its padding.
            let is_unread = |list: &Vec<Vec<u8>>, next: &Vec<Vec<u8>>| {
                let content = |list: &Vec<Vec<u8>>| list.iter().map(|part| &part[18..]).collect::<Vec<_>>().concat();
                !iptc::is_list(&[content(list), content(next)].concat())
            };
            let comes_together = new_packet == Edited::Removed
                && packet_at.is_some_and(|at| at > 0 && at < count && is_unread(&expected[at - 1], &expected[at]));
            let prepared = written(&source, &footprint);
            if comes_together {
                let refused = prepared.unwrap_err();
                assert!(
                    refused.message.contains("could not be read together"),
                    "{}",
                    refused.message
                );
                assert_eq!(NativeBackend.capabilities(&source, &footprint), Err(refused));
                let p = jpeg::inspect(&expected_photo);
                assert!(!jpeg::compare(&s, &p, &footprint.containers).is_empty(), "{what}");
                tally[0] += 1;
                continue;
            }
            let prepared = prepared.unwrap_or_else(|refusal| unreachable!("{what}: {refusal:?}"));
            assert!(prepared == expected_photo, "{what}");
            let p = jpeg::inspect(&prepared);
            let mut found = jpeg::compare(&s, &p, &footprint.containers);
            found.extend(jpeg::compare_inside((&s, &source), (&p, &prepared), &footprint));
            assert_eq!(found, Vec::<String>::new(), "{what}");
            // What is read of the new file is the planned list, and a renewed digest is that of the block.
            let read = read(&prepared).unwrap();
            assert_eq!(read.not_decoded("Photoshop"), None, "{what}");
            let one = |group, name| read.first(&TagId::new(group, name)).map(|o| o.value.clone());
            let planned: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            let planned = Some(planned).filter(|v| !v.is_empty()).map(MetadataValue::OrderedList);
            assert_eq!(one("IPTC", "Keywords"), planned, "{what}");
            if footprint.renew_digest && (old_block.is_some() || is_changed) {
                let digest = TagId::new("Photoshop", "IPTCDigest");
                let found: Vec<MetadataValue> = read.all(&digest).map(|o| o.value.clone()).collect();
                let current = one("File", "CurrentIPTCDigest").into_iter();
                let all: Vec<MetadataValue> = current.flat_map(|current| vec![current; digests.max(1)]).collect();
                assert_eq!(found, all, "{what}");
                several += usize::from(digests > 1);
                apart += usize::from(in_lists.len() > 1);
            }
            // The same edit again has nothing left to do.
            assert!(written(&prepared, &footprint).unwrap() == prepared, "{what}");
            tally[1] += 1;
            tally[2 + written_lists.min(2)] += 1;
            three += usize::from(written_lists > 2);
            tally[5] += usize::from(new_packet == Edited::Removed && p.photoshop.len() < s.photoshop.len());
            tally[6] += usize::from(block_in.is_none() && is_changed);
            let is_behind_another = block_in.is_some_and(|(list, _)| list > 0 && !has_block(&lists[0]));
            tally[7] += usize::from(is_behind_another && is_changed);
        }
        // Refused, written; none, one and more lists written; lists that came together or went; a block
        // that was made, and one behind the first list.
        let at_least = [6, 2_400, 300, 900, 200, 80, 200, 300];
        assert!(tally.iter().zip(at_least).all(|(n, least)| *n >= least), "{tally:?}");
        assert!(cut > 100, "{cut}");
        // Several digests that are renewed or go with their block, in several lists, and three lists
        // written.
        assert!(several > 300 && apart > 200 && three > 80, "{several} {apart} {three}");
    }

    /// A new segment of image resources goes where it would go beside the packet, also where the packet
    /// goes in the same edit, as with ExifTool; but not in front of stray bytes, which lay behind it.
    #[test]
    fn where_a_new_segment_goes_is_told_by_the_source_also_where_the_packet_goes() {
        let (exif, packet) = (
            synth::exif_segment(6, None).unwrap(),
            synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap(),
        );
        let (jfxx, comment) = (
            synth::segment(0xe0, b"JFXX\0\x13").unwrap(),
            synth::segment(0xfe, b"a comment").unwrap(),
        );
        let short = photoshop(&["new"]);
        let long = synth::photoshop_resource(0x040a, &vec![7; 70_000]).unwrap();
        for content in [&short, &long] {
            let full = MetadataSegment::Photoshop.of_one_segment();
            let cuts: Vec<usize> = (1..content.len()).filter(|at| at % full == 0).collect();
            let new = split_at(content, &cuts).concat();
            let edits = Edits {
                xmp: Edit::Remove,
                photoshop: &[Edit::Set(content)],
                ..Edits::default()
            };
            type Parts<'p> = Vec<&'p [u8]>;
            let cases: [(Parts<'_>, Parts<'_>); 9] = [
                (
                    vec![&exif, &packet, &jfxx, &comment],
                    vec![&exif, &new, &jfxx, &comment],
                ),
                (vec![&packet, &jfxx], vec![&new, &jfxx]),
                (vec![&exif, &jfxx, &packet, &jfxx], vec![&exif, &jfxx, &new, &jfxx]),
                (vec![&comment, &packet, &jfxx], vec![&new, &comment, &jfxx]),
                (
                    vec![&exif, &packet, b"\xff\xff", &comment],
                    vec![&exif, &new, b"\xff\xff", &comment],
                ),
                (
                    vec![&exif, &packet, b"\xff\x01", &comment],
                    vec![&exif, &new, b"\xff\x01", &comment],
                ),
                (
                    vec![&exif, &packet, b"stray", &jfxx],
                    vec![&exif, b"stray", &new, &jfxx],
                ),
                (
                    vec![&exif, b"one", &packet, b"two\xff", &comment],
                    vec![&exif, b"onetwo", &new, b"\xff", &comment],
                ),
                (
                    vec![&exif, b"\xff", &packet, b"stray", &comment],
                    vec![&exif, b"stray", &new, &comment],
                ),
            ];
            for (n, (source, expected)) in cases.into_iter().enumerate() {
                let photo = |parts: Vec<&[u8]>| with_places(&[parts.concat()], true).0;
                let (source, expected) = (photo(source), photo(expected));
                let prepared = Container::parse(&source).unwrap().with(&edits).unwrap();
                assert!(prepared == expected, "{n}");
                let (s, p) = (jpeg::inspect(&source), jpeg::inspect(&prepared));
                let found = jpeg::compare(&s, &p, &[jpeg::Container::Xmp, jpeg::Container::Iptc]);
                let found: Vec<&String> = found.iter().filter(|v| !v.contains("a Photoshop resource")).collect();
                assert_eq!(found, Vec::<&String>::new(), "{n}");
            }
        }
    }

    /// An edit that is not about the image resources leaves them as they are, also where they are no
    /// list, or where two lists have an IPTC block; only a packet that keeps two lists apart may stay.
    #[test]
    fn an_edit_of_the_packet_leaves_lists_that_cannot_be_edited_as_they_are() {
        let odd = synth::photoshop_resource(0x0bb7, b"odd").unwrap();
        let unpadded = split_at(&odd[..odd.len() - 1], &[]).remove(0);
        let block = synth::iptc_segment(&["old"]).unwrap();
        let (comment, packet) = (
            synth::segment(0xfe, b"between").unwrap(),
            synth::xmp_segment(&synth::xmp_packet(&["old"])).unwrap(),
        );
        let photo = |segments: &[&Vec<u8>]| {
            let segments = segments.iter().map(|s| s.to_vec()).collect();
            synth::jpeg(&JpegSpec {
                segments,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let mut title = keywords(&["old"], true, false);
        title.effects.remove(0);
        title.containers.remove(0);
        for (words, changes) in [(&["old", "new"][..], true), (&[], false)] {
            let mut edit = title.clone();
            let words = words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
            edit.effects[0].value = Some(words).filter(|w| !w.is_empty());
            for segments in [
                vec![&packet, &unpadded, &block],
                vec![&unpadded, &block, &packet, &comment],
                vec![&block, &comment, &block, &packet],
                vec![&unpadded, &comment, &block, &packet],
            ] {
                let source = photo(&segments);
                let prepared = written(&source, &edit).unwrap();
                let (s, p) = (jpeg::inspect(&source), jpeg::inspect(&prepared));
                assert_eq!(jpeg::compare(&s, &p, &edit.containers), Vec::<String>::new());
                assert_eq!(p.has(SegmentClass::Xmp), changes);
                let others: Vec<&Vec<u8>> = segments.into_iter().filter(|s| **s != packet).collect();
                let kept = |bytes: &[u8]| -> Vec<Vec<u8>> {
                    let segments = jpeg::inspect(bytes).segments;
                    let whole = |s: &jpeg::Segment| bytes[s.offset as usize..(s.offset + s.length) as usize].to_vec();
                    segments
                        .iter()
                        .filter(|s| s.class != SegmentClass::Xmp)
                        .map(whole)
                        .collect()
                };
                assert!(kept(&prepared) == kept(&photo(&others)));
            }
            // Between the two it must stay: with it goes what keeps the second list readable.
            let refused = written(&photo(&[&unpadded, &packet, &block]), &edit);
            assert_eq!(refused.is_ok(), changes);
            assert!(written(&photo(&[&block, &packet, &unpadded]), &edit).is_ok());
        }
    }

    /// What is written of several lists is within the bounds of what is read, which are those of all
    /// lists together.
    #[test]
    fn several_lists_are_not_written_over_the_bounds_of_all_of_them() {
        let resource = |id, data: &[u8]| synth::photoshop_resource(id, data).unwrap();
        let block = resource(0x0404, b"\x1c\x02\x19\0\x03old");
        let full = MetadataSegment::Photoshop.of_one_segment();
        let cut = |list: &[u8]| {
            let cuts: Vec<usize> = (1..list.len()).filter(|at| at % full == 0).collect();
            split_at(list, &cuts)
        };
        let photo = |lists: Vec<Vec<Vec<u8>>>| {
            let between = || [0xff, 0x01].to_vec();
            let segments = lists.into_iter().flat_map(|list| [list, vec![between()]].concat());
            synth::jpeg(&JpegSpec {
                segments: segments.collect(),
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let edit = keywords(&["old", "new"], false, false);
        let check = |source: &[u8], words: Option<&str>| {
            assert_eq!(read(source).unwrap().not_decoded("Photoshop"), None);
            let written = written(source, &edit);
            let said = NativeBackend.capabilities(source, &edit);
            match words {
                None => {
                    let prepared = written.unwrap();
                    assert_eq!(said, Ok(()));
                    assert_eq!(read(&prepared).unwrap().not_decoded("Photoshop"), None);
                }
                Some(words) => {
                    let refused = written.unwrap_err();
                    assert!(refused.message.contains(words), "{}", refused.message);
                    assert_eq!(said, Err(refused));
                }
            }
        };
        // The bytes: what the edit adds is 24, with the byte that makes the length of the block even.
        let of_bytes = |bytes: usize| {
            let other = resource(0x040a, &vec![7; bytes - block.len() - 12]);
            photo(vec![cut(&block), cut(&other)])
        };
        check(&of_bytes(PHOTOSHOP_JOINED - 24), None);
        for left in [0, 2, 22] {
            let refused = Some("Photoshop data would have");
            check(&of_bytes(PHOTOSHOP_JOINED - left), refused);
        }
        // The segments: the list with the block is cut in two.
        let of_segments = |lists: usize, room: usize| {
            let filler = resource(0x040a, &vec![7; full - 1 - block.len() - 12 - room]);
            let mut lists = vec![cut(&resource(0x0bb7, b"other")); lists - 1];
            lists.push(cut(&[&block[..], &filler].concat()));
            photo(lists)
        };
        check(&of_segments(64, 40), None);
        check(&of_segments(63, 0), None);
        check(
            &of_segments(64, 0),
            Some("it would have more than 64 Photoshop segments"),
        );
    }

    /// Bytes between the parts of a split list stay when it is joined: all of them lie behind the one
    /// segment then, and only fill bytes go where stray bytes follow, which would be a marker.
    #[test]
    fn bytes_between_the_parts_of_a_split_list_stay_behind_it() {
        let resource = |id, data: &[u8]| synth::photoshop_resource(id, data).unwrap();
        let list = [
            &resource(0x03ed, &[1; 16])[..],
            &resource(0x0404, b"\x1c\x02\x19\0\x03old"),
            &resource(0x040a, &[1]),
        ]
        .concat();
        const RUNS: [&[u8]; 4] = [b"", b"\xff\xff", b"\0", b"stray\xff"];
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        // The bytes that are left of the runs, put together: fill bytes are such at their end only.
        let together = |runs: &[&[u8]]| -> Vec<u8> {
            let all = runs.concat();
            let end = all.len() - all.iter().rev().take_while(|b| **b == 0xff).count();
            let stray = all[..end].iter().copied().filter(|b| *b != 0xff);
            stray.chain(all[end..].iter().copied()).collect()
        };
        let mut checked = 0;
        for cuts in [[28, 40], [0, 33]] {
            let parts = split_at(&list, &cuts);
            for runs in (0..4usize.pow(4)).map(|n| [0, 1, 2, 3].map(|place| RUNS[n / 4usize.pow(place) % 4])) {
                let [front, one, two, behind] = runs;
                let photo = |middle: Vec<u8>| {
                    let all = vec![comment.clone(), middle, comment.clone()];
                    with_places(&all, true).0
                };
                let of_parts = [&parts[0][..], one, &parts[1], two, &parts[2]].concat();
                let source = photo([front, &of_parts, behind].concat());
                let container = Container::parse(&source).unwrap();
                assert!(container.content(MetadataSegment::Photoshop).unwrap().as_deref() == Some(&list[..]));
                let new = photoshop(&["new"]);
                // One that needs two segments, which lie directly behind each other.
                let long = [&new[..], &resource(0x0bb7, &[7; 70_000])].concat();
                let (segment, two_segments) = (split_at(&new, &[]).concat(), split_at(&long, &[65_519]).concat());
                for (edit, expected) in [
                    (
                        Edit::Set(&new),
                        photo([front, &segment, &together(&[one, two, behind])].concat()),
                    ),
                    (
                        Edit::Set(&long),
                        photo([front, &two_segments, &together(&[one, two, behind])].concat()),
                    ),
                    (Edit::Remove, photo(together(&[front, one, two, behind]))),
                    (Edit::Keep, source.clone()),
                ] {
                    let prepared = container.with(&edits(MetadataSegment::Photoshop, &edit)).unwrap();
                    assert!(prepared == expected, "{cuts:?} {runs:?} {edit:?}");
                    let (s, p) = (jpeg::inspect(&source), jpeg::inspect(&prepared));
                    let found = jpeg::compare(&s, &p, &[jpeg::Container::Iptc]);
                    assert_eq!(
                        found
                            .iter()
                            .filter(|v| !v.contains("a Photoshop resource"))
                            .collect::<Vec<_>>(),
                        Vec::<&String>::new(),
                        "{cuts:?} {runs:?} {edit:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 2 * 4 * 4 * 4 * 4 * 4);
    }

    /// A list that does not fit one segment is cut where a segment is full, as ExifTool cuts it:
    /// wherever the source was cut, also where it was in one segment, and at each length around
    /// one, two and three full segments. Every other resource is the same, byte for byte.
    #[test]
    fn a_list_that_does_not_fit_one_segment_is_cut_where_a_segment_is_full() {
        const FULL: usize = 65_519;
        let resource = |id, data: &[u8]| synth::photoshop_resource(id, data).unwrap();
        let photo = |segments: Vec<Vec<u8>>| {
            let around = [vec![synth::exif_segment(6, None).unwrap()], segments].concat();
            synth::jpeg(&JpegSpec {
                segments: [around, vec![synth::segment(0xfe, b"behind").unwrap()]].concat(),
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let of = |photo: &[u8]| {
            let container = Container::parse(photo).unwrap();
            container
                .content(MetadataSegment::Photoshop)
                .unwrap()
                .map(Cow::into_owned)
        };
        // Written, and nothing is found in it.
        let sound = |source: &[u8], footprint: &Footprint| {
            let prepared = written(source, footprint).unwrap();
            let (s, p) = (jpeg::inspect(source), jpeg::inspect(&prepared));
            let mut found = jpeg::compare(&s, &p, &footprint.containers);
            found.extend(jpeg::compare_inside((&s, source), (&p, &prepared), footprint));
            assert_eq!(found, Vec::<String>::new());
            assert!(read(&prepared).unwrap().not_decoded("Photoshop").is_none());
            prepared
        };
        let block = resource(0x0404, b"\x1c\x02\x19\0\x03old");
        let edit = keywords(&["old", "new"], false, false);
        // What the block alone becomes: the edit is the same, whatever stands beside it.
        let edited = of(&written(&photo(split_at(&block, &[])), &edit).unwrap()).unwrap();
        let (mut in_one, mut cut) = (0, 0);
        for length in [FULL, 2 * FULL, 3 * FULL].iter().flat_map(|full| full - 3..full + 4) {
            let data = vec![7; length - edited.len() - 12];
            // With its padding, and as the last of a list without it.
            let whole = resource(0x040a, &data);
            let short = &whole[..12 + data.len()];
            for other in [&whole[..], short] {
                let list = [&block[..], other].concat();
                let expected = [&edited[..], other].concat();
                let expected = split_every(&expected, FULL);
                assert!(expected.len() == 1 || expected[0].len() == 65_537);
                let mut sources = vec![
                    split_every(&list, 50_000),
                    split_every(&list, FULL),
                    split_every(&list, 4_000),
                ];
                sources.retain(|source| source.len() <= PHOTOSHOP_SEGMENTS);
                if list.len() <= FULL {
                    sources.push(split_at(&list, &[]));
                }
                for source in sources {
                    let source = photo(source);
                    assert!(sound(&source, &edit) == photo(expected.clone()), "{length}");
                    assert_eq!(NativeBackend.capabilities(&source, &edit), Ok(()));
                    in_one += usize::from(expected.len() == 1);
                    cut += usize::from(expected.len() > 1);
                }
            }
        }
        assert!(in_one > 10 && cut > 50, "{in_one} {cut}");

        // An edit of the packet leaves the segments as they are, and so does one that changes nothing.
        let list = [&block[..], &resource(0x040a, &[7; 70_000])].concat();
        let source = photo(split_every(&list, 50_000));
        let mut title = keywords(&["old"], true, false);
        title.effects[1].tag.name = "Title".to_string();
        title.effects[1].kind = crate::plan::TagKind::Text;
        let prepared = sound(&source, &title);
        let parts = |photo: &[u8]| -> Vec<String> {
            let segments = jpeg::inspect(photo).segments.into_iter();
            let of_class = segments.filter(|s| s.class == SegmentClass::PhotoshopIrb);
            of_class.map(|s| s.sha256).collect()
        };
        assert!(prepared != source && parts(&prepared) == parts(&source));

        // One that the edit makes shorter: from two segments to one, and from three to two.
        let caption = [&b"\x1c\x02\x19\0\x03old\x1c\x02\x78\x75\x30"[..], &vec![b'c'; 30_000]].concat();
        let mut shorter = keywords(&["x"], false, false);
        shorter.effects[0].tag.name = "Caption-Abstract".to_string();
        shorter.effects[0].kind = crate::plan::TagKind::Text;
        let text = [
            &b"\x1c\x01\0\0\x02\0\x04\x1c\x01\x5a\0\x03\x1b%G"[..],
            b"\x1c\x02\x19\0\x03old\x1c\x02\x78\0\x01x",
        ];
        for (filler, segments) in [(40_000, [2, 1]), (110_000, [3, 2])] {
            let other = resource(0x040a, &vec![7; filler]);
            let source = split_every(&[&resource(0x0404, &caption)[..], &other].concat(), 65_000);
            let list = [&resource(0x0404, &text.concat())[..], &other].concat();
            let expected = split_every(&list, FULL);
            assert_eq!([source.len(), expected.len()], segments);
            assert!(sound(&photo(source), &shorter) == photo(expected));
        }
        // One that loses its block, and is still longer than a segment.
        let other = resource(0x0bb7, &vec![7; 2 * FULL]);
        let source = photo(split_every(
            &[&resource(0x0404, b"\x1c\x02\x19\0\x03old")[..], &other].concat(),
            40_000,
        ));
        assert!(sound(&source, &keywords(&[], false, false)) == photo(split_every(&other, FULL)));

        // One that is created, behind the EXIF block.
        let words: Vec<String> = (0..3000).map(|n| format!("{n:060}")).collect();
        let many = keywords(&words.iter().map(String::as_str).collect::<Vec<_>>(), false, true);
        let plain = photo(vec![]);
        let prepared = sound(&plain, &many);
        let list = of(&prepared).unwrap();
        assert!(list.len() > 2 * FULL && prepared == photo(split_every(&list, FULL)));
        assert_eq!(sound(&prepared, &keywords(&[], false, true)), plain);
        // And one that grows from a short one.
        let source = photo(split_at(&resource(0x040a, &[1]), &[]));
        let list = of(&sound(&source, &many)).unwrap();
        assert!(list.len() > 2 * FULL && written(&source, &many).unwrap() == photo(split_every(&list, FULL)));
    }

    /// The bounds of what is written are those of what is read: the edit of a list over them is refused
    /// before anything is created.
    #[test]
    fn a_list_is_written_up_to_the_bounds_of_the_reader_and_not_over_them() {
        let resource = |id, data: &[u8]| synth::photoshop_resource(id, data).unwrap();
        let block = resource(0x0404, b"\x1c\x02\x19\0\x03old");
        let edit = keywords(&["old", "new"], false, false);
        let photo = |segments: Vec<Vec<u8>>| {
            synth::jpeg(&JpegSpec {
                segments,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let edited = written(&photo(split_at(&block, &[])), &edit).unwrap();
        let grown = Container::parse(&edited)
            .unwrap()
            .content(MetadataSegment::Photoshop)
            .unwrap()
            .unwrap()
            .len();
        let of_length = |length: usize| {
            let list = [&block[..], &resource(0x040a, &vec![7; length - grown - 12])].concat();
            photo(split_every(&list, 60_000))
        };
        // Exactly at the bound, which is in 33 segments, and is read again.
        let source = of_length(PHOTOSHOP_JOINED);
        let prepared = written(&source, &edit).unwrap();
        let (s, p) = (jpeg::inspect(&source), jpeg::inspect(&prepared));
        let mut found = jpeg::compare(&s, &p, &edit.containers);
        found.extend(jpeg::compare_inside((&s, &source), (&p, &prepared), &edit));
        assert_eq!(found, Vec::<String>::new());
        let parts = p.segments.iter().filter(|s| s.class == SegmentClass::PhotoshopIrb);
        assert_eq!(parts.count(), 33);
        let read_again = read(&prepared).unwrap();
        assert!(read_again.not_decoded("Photoshop").is_none() && read_again.has_family("IPTC"));
        // One more resource of the smallest size, which the source may have.
        let source = of_length(PHOTOSHOP_JOINED + 2);
        assert!(read(&source).unwrap().not_decoded("Photoshop").is_none());
        let refused = written(&source, &edit).unwrap_err();
        assert_eq!(refused.code, RefusalCode::InvalidValue);
        assert!(
            refused.message.contains("together hold at most 2097152"),
            "{}",
            refused.message
        );
        assert_eq!(NativeBackend.capabilities(&source, &edit), Err(refused));
        // The segments of the source.
        let empty = synth::segment(0xed, MetadataSegment::Photoshop.identifier()).unwrap();
        for (segments, is_written) in [(PHOTOSHOP_SEGMENTS, true), (PHOTOSHOP_SEGMENTS + 1, false)] {
            let mut parts = vec![empty.clone(); segments - 1];
            parts.extend(split_at(&block, &[]));
            let written = written(&photo(parts), &edit);
            match is_written {
                true => assert!(written == Ok(edited.clone())),
                false => assert!(written.unwrap_err().message.contains("more than 64 Photoshop segments")),
            }
        }
    }

    #[test]
    fn a_content_over_the_limit_is_refused() {
        let plain = synth::jpeg(&JpegSpec::default()).unwrap();
        for kind in KINDS {
            // Nothing, what fits one segment, and the most that is stored.
            let (one, all) = (vec![b' '; kind.of_one_segment()], vec![b' '; kind.limit()]);
            let most = if kind == MetadataSegment::Xmp { 1 } else { 33 };
            let mut prepared = plain.clone();
            for (full, segments) in [(&Vec::new(), 1), (&one, 1), (&all, most)] {
                let created = apply(&plain, kind, Edit::Set(full));
                assert!(created == spliced(&plain, kind, Edit::Set(full)));
                // In the place of the other.
                prepared = apply(&prepared, kind, Edit::Set(full));
                assert!(prepared == created);
                let found = jpeg::inspect(&prepared).segments;
                assert_eq!(found.iter().filter(|s| s.class == class(kind).0).count(), segments);
                let container = Container::parse(&prepared).unwrap();
                assert!(container.content(kind).unwrap().as_deref() == Some(full.as_slice()));
            }
            for too_long in [kind.limit() + 1, 1 << 22] {
                let content = vec![b' '; too_long];
                for source in [&plain, &prepared] {
                    let container = Container::parse(source).unwrap();
                    let refused = container.with(&edits(kind, &Edit::Set(&content))).unwrap_err();
                    assert_eq!(refused.code, RefusalCode::InvalidValue);
                    assert!(
                        refused.message.contains(&kind.limit().to_string()),
                        "{}",
                        refused.message
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod exif_tests {
    use super::*;
    use crate::plan::{Effect, TagKind};

    /// A footprint that writes this orientation.
    fn turn_to(value: &str) -> Footprint {
        Footprint {
            effects: vec![Effect {
                tag: TagId::new("IFD0", "Orientation"),
                container: jpeg::Container::Exif,
                kind: TagKind::Text,
                value: Some(vec![value.to_string()]),
                before: None,
                fields: vec!["Orientation".to_string()],
            }],
            containers: vec![jpeg::Container::Exif],
            ..Footprint::nothing()
        }
    }

    /// A TIFF block in this byte order, with IFD0 of these entries (tag, type, count, value field), a next
    /// directory at `next`, and `tail` behind it.
    fn block(little: bool, entries: &[(u16, u16, u32, [u8; 4])], next: u32, tail: &[u8]) -> Vec<u8> {
        let u16b = |n: u16| if little { n.to_le_bytes() } else { n.to_be_bytes() };
        let u32b = |n: u32| if little { n.to_le_bytes() } else { n.to_be_bytes() };
        let mut out = if little {
            b"II\x2a\0".to_vec()
        } else {
            b"MM\0\x2a".to_vec()
        };
        out.extend_from_slice(&u32b(8));
        out.extend_from_slice(&u16b(u16::try_from(entries.len()).unwrap()));
        for (tag, kind, count, value) in entries {
            out.extend_from_slice(&u16b(*tag));
            out.extend_from_slice(&u16b(*kind));
            out.extend_from_slice(&u32b(*count));
            out.extend_from_slice(value);
        }
        out.extend_from_slice(&u32b(next));
        out.extend_from_slice(tail);
        out
    }

    fn written(tiff: Option<&[u8]>, value: &str) -> Vec<u8> {
        match edit_exif(tiff, &turn_to(value)).unwrap() {
            Edited::Content(block) => block,
            other => panic!("{other:?}"),
        }
    }

    fn passes(before: Option<&[u8]>, after: &[u8], value: &str) {
        let footprint = turn_to(value);
        let effects: Vec<&Effect> = footprint.effects.iter().collect();
        assert_eq!(jpeg::compare_exif(before, Some(after), &effects), Vec::<String>::new());
        assert_eq!(jpeg::exif_facts(after).orientation, value.parse().ok());
    }

    #[test]
    fn the_orientation_is_changed_in_place_in_either_byte_order() {
        for little in [true, false] {
            let value = |n: u16| {
                let b = if little { n.to_le_bytes() } else { n.to_be_bytes() };
                [b[0], b[1], 0xaa, 0xbb]
            };
            let source = block(
                little,
                &[(0x010f, 2, 4, *b"Make"), (0x0112, 3, 1, value(1))],
                0,
                b"tail",
            );
            let after = written(Some(&source), "6");
            assert_eq!(after.len(), source.len());
            let differ: Vec<usize> = (0..source.len()).filter(|at| source[*at] != after[*at]).collect();
            assert_eq!(differ.len(), 1, "{little}: {differ:?}");
            passes(Some(&source), &after, "6");
            // What it holds already changes nothing.
            assert_eq!(edit_exif(Some(&source), &turn_to("1")).unwrap(), Edited::Unchanged);
        }
    }

    #[test]
    fn a_first_directory_without_the_orientation_is_copied_behind_the_block_with_it() {
        for little in [true, false] {
            for tail in [&b"odd"[..], b"even"] {
                let entries = [
                    (0x010f, 2, 4, *b"Make"),
                    (0x0128, 3, 1, [2, 0, 0, 0]),
                    (0x8769, 4, 1, [0; 4]),
                ];
                let source = block(little, &entries, 0x1234, tail);
                let after = written(Some(&source), "8");
                passes(Some(&source), &after, "8");
                // Everything that was there stays, but where the header says the directory is.
                assert_eq!(after[..4], source[..4]);
                assert_eq!(after[8..source.len()], source[8..]);
                // In the order of the numbers: Make, Orientation, ResolutionUnit, the EXIF directory.
                let copy = if little {
                    u32::from_le_bytes(after[4..8].try_into().unwrap())
                } else {
                    u32::from_be_bytes(after[4..8].try_into().unwrap())
                } as usize;
                assert_eq!(copy % 2, 0);
                assert!(copy >= source.len());
                let tags: Vec<[u8; 2]> = (0..4)
                    .map(|n| after[copy + 2 + n * 12..][..2].try_into().unwrap())
                    .collect();
                let numbers: Vec<u16> = tags
                    .iter()
                    .map(|b| {
                        if little {
                            u16::from_le_bytes(*b)
                        } else {
                            u16::from_be_bytes(*b)
                        }
                    })
                    .collect();
                assert_eq!(numbers, [0x010f, 0x0112, 0x0128, 0x8769]);
            }
        }
    }

    #[test]
    fn a_photo_without_a_block_gets_one_with_the_orientation_alone() {
        let after = written(None, "3");
        assert_eq!(
            after,
            b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x03\0\0\0\0\0\0"
        );
        passes(None, &after, "3");
    }

    #[test]
    fn what_cannot_be_changed_in_place_is_refused() {
        let short = [6, 0, 0, 0];
        let refused = |entries: &[(u16, u16, u32, [u8; 4])]| {
            let source = block(true, entries, 0, b"");
            edit_exif(Some(&source), &turn_to("3")).unwrap_err().message
        };
        assert!(refused(&[(0x0112, 4, 1, short)]).contains("one number of 16 bits"));
        assert!(refused(&[(0x0112, 3, 2, short)]).contains("one number of 16 bits"));
        assert!(refused(&[(0x0112, 3, 1, short), (0x0112, 3, 1, short)]).contains("more than once"));
        // A block that ends inside its first directory, and one that is no TIFF block.
        let source = block(true, &[(0x0112, 3, 1, short)], 0, b"");
        let cut = &source[..source.len() - 1];
        assert!(
            edit_exif(Some(cut), &turn_to("3"))
                .unwrap_err()
                .message
                .contains("cannot be read")
        );
        assert!(edit_exif(Some(b"XX\0\x2a\0\0\0\x08"), &turn_to("3")).is_err());
        // Nor is anything but an orientation of the eight written.
        for value in ["0", "9", "six", ""] {
            assert!(edit_exif(None, &turn_to(value)).is_err(), "{value}");
        }
        let mut other = turn_to("3");
        other.effects[0].tag = TagId::new("IFD0", "Make");
        assert!(edit_exif(None, &other).is_err());
    }
}
