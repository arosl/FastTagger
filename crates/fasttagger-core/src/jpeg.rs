//! The JpegInspector (SPEC.md §6, §6.2): a read-only walk over
//! the segments of a JPEG file. It knows nothing of ExifTool and shares no code with any writer,
//! so it can judge what a writer produced.
//!
//! It answers two questions:
//!
//! 1. Is this a file whose edit FastTagger can verify at all ([`JpegStructure::refusal`])? Files
//!    with extended XMP that is not complete, more than one XMP segment, an AFCP trailer, or a layout
//!    it does not fully understand are read-only. Where an edit keeps every byte outside the edited
//!    metadata and can still make something wrong, the edit is not refused but announced
//!    ([`JpegStructure::risks_for`]), and the review says so before the write.
//! 2. Did a prepared file keep everything it must keep ([`compare`])? All decoding-critical bytes
//!    (tables, frame and scan headers, entropy-coded data, JFIF and Adobe segments) must be
//!    byte-identical, every other segment outside the write footprint too, all data after the image,
//!    and nothing may be at another place than it was announced to be.
//!
//! **What may move** (SPEC.md §6.1: what ExifTool writes is written, where the result keeps at
//! least what ExifTool's result keeps): a segment, the EXIF block and the data after the image keep
//! their bytes and their order, and an edit in front of them moves them, as every other writer does.
//! A new container goes where ExifTool puts it ([`new_place`]), so an edit moves nothing that
//! ExifTool would leave where it is. ExifTool corrects one thing that this does not, the positions
//! inside an AFCP trailer, so such a photo stays read-only.
//!
//! **Bytes between the segments** are entries of the list of segments, so nothing of a file is
//! outside of it: fill bytes (0xFF in front of a marker), which ExifTool drops and which stay here,
//! and stray bytes behind a segment, which stay behind it. A marker without contents is a segment of
//! two bytes that the picture may need, and stays as it is.
//!
//! What the edit may make wrong is announced ([`Risk`]):
//!
//! - **Content credentials** (JUMBF) are signed over the file's bytes.
//! - **SPIFF, SEAL and SCALADO** segments that the edit moves: they hold positions, or a signature
//!   over the file.
//! - **An APP segment that the inspector does not read**, or stray bytes behind a segment, that the
//!   edit moves, when a search finds a number in it that the edit would make wrong ([`Opaque`]): the
//!   distance between two points of the file with the edit between them (SPEC.md §6.3).
//!   Nothing is announced for a segment of nothing but zero bytes, for Samsung's camera block, or
//!   where the search finds nothing. It is a search and no proof: it does not see a position that is
//!   stored as another kind of number.
//! - **The EXIF block with a maker note**, when the edit moves it: nothing says what the note
//!   counts from. And the place of a moved segment, when the EXIF block holds it.
//! - **The multi-picture index** (MPF, CIPA DC-007), which lists further images by their distance
//!   from itself, when the edit changes what lies between it and them, or when it does not lead
//!   exactly to its images as it is. The index is never rewritten, and ExifTool does not correct it.
//! - **Data after the end of the image** whose position something may hold: the film of a motion
//!   photo, other makers' trailers and padding, an image that no index lists in a photo with a maker
//!   note or a segment of an unknown kind, and data whose position a place that the inspector cannot
//!   follow (the EXIF block, a camera's text, a segment of an unknown kind) holds. Samsung's
//!   trailer is found from the end of the file, so nothing in it depends on where it is.
//!
//! **The EXIF block** (SPEC.md §6.1, §9.3) may be moved as a whole by an edit in front of it, with its
//! bytes unchanged: what it gives the place of counts from its own header, and [`moves`] measures
//! how far it moved, for the check of the positions that a reader shows.
//!
//! **Extended XMP** (SPEC.md §10.6) is never written. The inspector puts the parts together itself:
//! they must be one whole, of the length and with the MD5 that each of them gives, and the XMP
//! packet must name it. The same holds in the prepared file, with the same segments in the same
//! places between the others, and an edited property must not be in the extended part.
//!
//! **Inside the rewritten containers** (SPEC.md §9.3): [`compare`] leaves the segments of
//! the footprint's containers out. [`compare_inside`] looks into them, for a writer that edits
//! containers in place: what the footprint does not name is the same there too, byte for byte, and
//! what it names is exactly what was planned. Its readings of the Photoshop segment and of the XMP
//! packet are this module's own, so that a mistake of the writers or of their readers is not
//! repeated here. A list of image resources that is split over several Photoshop segments is put
//! together and compared as the one list that it is: in the prepared file it is in as few segments
//! as hold it, each but the last of them full, or the segments are the same ones.

use crate::model::{Refusal, RefusalCode, TagId, hex};
use crate::plan::{Effect, Footprint, TagKind, iptc_block, iptc_group, physical};
use md5::Md5;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// The bytes that a segment with an XMP packet, one with a part of extended XMP, and one with
/// Photoshop's image resources, starts with.
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
pub(crate) const EXIF_HEADER: &[u8] = b"Exif\0\0";
const EXTENDED_XMP_HEADER: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const PHOTOSHOP_HEADER: &[u8] = b"Photoshop 3.0\0";

/// The image resources of the IPTC block and of its digest.
const IPTC_BLOCK: u16 = 0x0404;
const IPTC_DIGEST: u16 = 0x0425;

/// The dataset that declares a character set (record, number), and the value for UTF-8: ESC % G.
const UTF8_DECLARATION: (u8, u8) = (1, 90);
const DECLARES_UTF8: &[u8] = &[0x1b, 0x25, 0x47];

// The bounds of SPEC.md §10.2. (Those of the XMP packet are with the comparison, below.)
/// The segments of a file, those of the images behind the first one among them. Real files have
/// some dozens, and some hundreds with a large part of extended XMP.
const SEGMENTS: usize = 20_000;
/// The parts of the data behind the first image.
const TRAILER_ITEMS: usize = 1000;
/// The entries of a TIFF directory. One with more than any camera writes is not read at all.
const IFD_ENTRIES: usize = 512;
/// The directories of a TIFF block whose entries are known for such.
const IFD_DIRECTORIES: usize = 16;
/// The distances that a segment of an unknown kind is searched for. Some 100 segments make as many.
const DISTANCES: usize = 1 << 19;
/// The most bytes that are searched as one: as large as a segment can be. Bytes between two segments
/// may be more.
const LARGEST_SEARCHED: usize = 65_537;
/// The segments whose place is looked for in the EXIF block. Real files have some few.
const EXIF_SEARCHES: usize = 64;
/// Entries inside entries of a GPMF stream.
const GPMF_DEPTH: u8 = 8;
/// The Photoshop segments, and the bytes in them, that are put together to one list of image
/// resources. Real lists are some dozens of kilobytes, and a few hundred at most.
const PHOTOSHOP_SEGMENTS: usize = 64;
const PHOTOSHOP_BYTES: usize = 2 * 1024 * 1024;
/// The IPTC blocks of a photo that an edit writes, each with the edit. Real photos have one, and two
/// at most.
const IPTC_BLOCKS: usize = 16;
/// The bytes of a full segment: its marker, and what its length can be.
const FULL_SEGMENT: u64 = 65_537;

/// What a segment is, as far as the inspector can tell from its marker and its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentClass {
    /// SOF, DHT, DQT, DRI, DAC, DNL, SOS together with its entropy-coded data, and the markers
    /// without contents outside of that data (FF 00, TEM, RST): two bytes, and no length.
    Decoding,
    Jfif,
    Jfxx,
    /// APP14 "Adobe": it tells a decoder how the colour components are coded.
    Adobe,
    Exif,
    Xmp,
    ExtendedXmp,
    Icc,
    /// Multi-Picture Format: offsets to further images after the first one.
    Mpf,
    /// APP13 "Photoshop 3.0": image resources, among them the IPTC block and its digest. A list of
    /// them may be cut anywhere and continue in the segments directly behind.
    PhotoshopIrb,
    /// APP11 JUMBF boxes (content credentials): they bind hashes of the rest of the file.
    Jumbf,
    /// APP12 "[picture info]" text of some cameras: no offsets inside.
    PictureInfo,
    /// APP12 "Ducky" quality record of Photoshop's Save for Web: no offsets inside.
    Ducky,
    /// APP6 "GoPro": the camera's settings as a GPMF stream, GoPro's open format of keys,
    /// lengths and values. It is recognised only when the whole payload reads as such a stream;
    /// the format has no positions in the file.
    GoPro,
    Comment,
    /// An APP segment of an unknown kind whose content is nothing but zero bytes: it can hold no
    /// position.
    Zeros,
    /// Samsung's camera block, recognised by its content ([`is_samsung_camera_block`]): the image
    /// processor's data about the shot, with no position in the file.
    SamsungCamera,
    /// SPIFF, SEAL and SCALADO: kinds that hold positions, or a signature over stretches of the
    /// file, that the inspector cannot follow.
    Bound,
    /// An APP segment the inspector does not recognise. It may hold offsets: an edit that moves it
    /// is announced where a search finds one that it would make wrong ([`Opaque`]).
    UnknownApp,
    /// Bytes behind a segment that are no segment, up to the next 0xFF. Decoders and ExifTool skip
    /// them. They may be what its length left out of the segment in front of them, so nothing is
    /// put between the two, and they may hold offsets as an unknown segment may.
    Stray,
    /// Fill bytes: 0xFF in front of a marker, as any marker may have them (ITU-T T.81, B.1.1.2).
    Fill,
}

impl SegmentClass {
    /// Part of the complete decoding-critical representation (SPEC.md §9.3).
    fn is_decoding_critical(self) -> bool {
        matches!(
            self,
            SegmentClass::Decoding | SegmentClass::Jfif | SegmentClass::Jfxx | SegmentClass::Adobe
        )
    }

    /// Not a kind that the inspector reads: an edit may move it only by the rules of SPEC.md §6.3.
    fn is_opaque(self) -> bool {
        matches!(
            self,
            SegmentClass::Zeros
                | SegmentClass::SamsungCamera
                | SegmentClass::Bound
                | SegmentClass::UnknownApp
                | SegmentClass::Stray
        )
    }

    /// Bytes between two segments, which have no marker, no length and no payload.
    pub fn is_between(self) -> bool {
        matches!(self, SegmentClass::Stray | SegmentClass::Fill)
    }
}

/// A segment, or a stretch of bytes between two segments ([`SegmentClass::is_between`]): the list of a
/// file's segments has every byte from behind its start-of-image marker to its end-of-image marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    /// 0 for bytes between two segments (and of FF 00: the class tells).
    pub marker: u8,
    pub class: SegmentClass,
    /// Where the segment's `FF` byte is in the file.
    pub offset: u64,
    /// All bytes of the segment: marker, length, payload, and for a scan its entropy-coded data.
    pub length: u64,
    pub sha256: String,
}

/// A metadata container that a write may change, create or remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    Exif,
    Iptc,
    Xmp,
    /// The properties of the items of a HEIC (`iprp`): how its pictures are turned. Only a HEIC has them.
    ItemProperties,
}

impl Container {
    /// The class of the segment that holds it. A JPEG has no segment for the properties of a HEIC's items.
    fn class(self) -> Option<SegmentClass> {
        match self {
            Container::Exif => Some(SegmentClass::Exif),
            Container::Xmp => Some(SegmentClass::Xmp),
            Container::Iptc => Some(SegmentClass::PhotoshopIrb),
            Container::ItemProperties => None,
        }
    }
}

/// Why a JPEG or a PNG is not written where an edit would change the properties of a HEIC's items.
pub const NO_ITEM_PROPERTIES: &str = "only a HEIC is turned by the properties of its pictures";

/// Something that an edit may make wrong although it changes no byte of it (SPEC.md §6.1): announced
/// in the review before the write, and held against what the prepared file really moved ([`compare`]).
/// Where it says a segment, it is the segment's number in the file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// JUMBF boxes of content credentials.
    ContentCredentials,
    /// A SPIFF, SEAL or SCALADO segment, and whether the edit moves it: what it signs may be
    /// anywhere in the file, and it may hold positions.
    Bound { segment: usize, moves: bool },
    /// A segment of an unknown kind with a number in it that the edit makes wrong.
    Unknown(usize),
    /// Bytes between two segments with a number in them that the edit makes wrong.
    Stray(usize),
    /// The EXIF block holds the place of a segment, and the edit makes it wrong.
    PlaceInExif(usize),
    /// The EXIF block moves, and has (or may have) a maker note.
    MakerNote,
    /// The edit changes what lies between the index of further images and those images.
    IndexMoves,
    /// The index of further images does not lead exactly to its images, as it is.
    IndexNotFollowed(&'static str),
    /// So many bytes after the image that are not recognised.
    DataBehind(u64),
    /// An image after the image that no index lists, which a place that is not followed may lead to.
    ImageBehind,
    /// A place that is not followed holds the position of the data after the image.
    DataBehindReferred(String),
    /// A chunk of a PNG with a digital signature (dSIG, SEAL) over the file's bytes.
    SignedPng,
    /// A PNG's index of its image data (Apple's iDOT), and the edit changes what lies between the two.
    ImageDataIndexMoves,
    /// A part of a HEIC that is not read holds a number that may be a position which the edit makes wrong.
    MayHoldPosition(String),
}

impl Risk {
    /// What the review says.
    pub fn sentence(&self) -> String {
        match self {
            Risk::ContentCredentials => {
                "The photo holds content credentials (JUMBF) that are signed over the file's bytes: programs that check them will find that it was changed.".to_string()
            }
            Risk::Bound { .. } => {
                "The photo holds a SPIFF, SEAL or SCALADO segment, and the edit would make the positions or the signature in it wrong.".to_string()
            }
            Risk::Unknown(_) => {
                "The photo holds a segment of an unknown kind, and a number in it may be a position that the edit would make wrong.".to_string()
            }
            Risk::Stray(_) => {
                "The photo holds bytes between its segments, and a number in them may be a position that the edit would make wrong.".to_string()
            }
            Risk::PlaceInExif(_) => {
                "The photo's EXIF block may hold the position of a camera segment or of bytes between the segments, which the edit would make wrong.".to_string()
            }
            Risk::MakerNote => {
                "The edit would move the photo's EXIF block, which has a maker note, and FastTagger cannot tell whether the note holds positions in the file.".to_string()
            }
            Risk::IndexMoves => {
                "The edit would change the length of what lies between the photo's index of further pictures (MPF) and those pictures. The index would then point to the wrong place.".to_string()
            }
            Risk::IndexNotFollowed(problem) => format!(
                "The photo's index of further pictures (MPF) {problem}, so FastTagger cannot tell whether the edit would make it wrong."
            ),
            Risk::DataBehind(bytes) => format!(
                "The photo holds {bytes} bytes after the end of the picture data that FastTagger does not recognise. They can be the film of a motion photo, or other data. They stay as they are and move, and whatever holds a position of theirs would then be wrong."
            ),
            Risk::ImageBehind => {
                "The photo holds a further picture after the end of the picture data, and no index lists it. A maker note, a segment of an unknown kind or bytes between its segments may refer to it by its position.".to_string()
            }
            Risk::DataBehindReferred(place) => format!(
                "In the photo, {place} holds the position of the data after the picture data, which the edit would move."
            ),
            Risk::SignedPng => {
                "The photo holds a digital signature (dSIG or SEAL) over the file's bytes: programs that check it will find that it was changed.".to_string()
            }
            Risk::ImageDataIndexMoves => {
                "The edit would change the length of what lies between the photo's index of its picture data (iDOT) and that data. The index would then point to the wrong place.".to_string()
            }
            Risk::MayHoldPosition(place) => format!(
                "In the photo, {place} holds a number that may be a position, which the edit would make wrong."
            ),
        }
    }
}

/// How the text of an IPTC block is coded, read from the block itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IptcText {
    /// The block declares UTF-8 (`CodedCharacterSet` is ESC % G).
    DeclaredUtf8,
    /// No declaration, and every byte is ASCII.
    Ascii,
    /// No declaration, and the non-ASCII bytes are valid UTF-8 (what FPT writes).
    UndeclaredUtf8,
    /// No declaration, and some bytes are not UTF-8: an older 8-bit code page. FastTagger
    /// cannot rewrite such text without guessing, so it does not.
    Legacy8Bit,
    /// The block declares ISO 8859-1.
    DeclaredLatin1,
    /// Another declared character set, beside which ASCII is what it always is.
    DeclaredOther,
    /// A declaration that says nothing known, or several that contradict each other: a plain
    /// letter may be another character.
    DeclaredUnknown,
}

/// One Photoshop image resource of the APP13 segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resource {
    pub id: u16,
    /// SHA-256 of the whole resource block (signature, ID, name, size, data, padding).
    pub sha256: String,
}

/// A list of image resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhotoshopInfo {
    /// The Photoshop segments that hold it, as indexes into the segments of the file: one, or several
    /// directly behind each other, with nothing but fill bytes and stray bytes between them.
    pub segments: Vec<usize>,
    pub resources: Vec<Resource>,
    /// The IPTC resource (0x0404) is present.
    pub has_iptc: bool,
    /// How the text of each IPTC block of the list is coded, in their order: one, mostly. The first is
    /// the one that a reader of the photo's IPTC tags takes.
    pub iptc_text: Vec<IptcText>,
    /// The datasets (record, number) that hold text with bytes that are not ASCII, each once, of all the
    /// blocks of the list.
    pub iptc_beyond_ascii: Vec<(u8, u8)>,
    /// The digest resource (0x0425) is present.
    pub has_digest: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExifInfo {
    pub orientation: Option<u16>,
    /// The MakerNote of the Exif directory: its offset from the TIFF header, its length and the
    /// SHA-256 of its bytes.
    pub maker_note: Option<(u64, u64, String)>,
    /// The Exif directory was read to its end, so `maker_note` says for certain whether it has one.
    pub understood: bool,
    /// The bytes of a directory entry for a maker note are somewhere in the block. Where this is
    /// false, the block has no maker note in any directory, whatever of it is damaged.
    pub maker_note_entry: bool,
    /// The embedded thumbnail's offset in the file and its length.
    pub thumbnail: Option<(u64, u64)>,
    /// The block says that the picture is in Adobe RGB (1998). Cameras say it this way and embed
    /// no colour profile. For showing the picture only.
    pub adobe_rgb: bool,
}

impl ExifInfo {
    /// Whether some directory of the block may have a maker note. `false` is certain.
    pub fn may_have_a_maker_note(&self) -> bool {
        self.maker_note.is_some() || self.maker_note_entry
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Frame {
    /// The SOF marker: 0xC0 baseline, 0xC2 progressive, …
    pub process: u8,
    pub width: u16,
    pub height: u16,
    pub components: u8,
}

/// What a part of the data after the end of the first image is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrailerKind {
    /// A complete further JPEG image.
    Image,
    /// Samsung's trailer: named blocks, and at the very end of the file a directory that finds
    /// each block by its distance from the directory.
    SamsungTrailer,
    /// Anything else. The inspector cannot tell what finds it.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TrailerItem {
    pub kind: TrailerKind,
    /// Counted from the end of the first image, so it is the same before and after an edit.
    pub offset: u64,
    pub length: u64,
}

/// One entry of the multi-picture index (MPF, CIPA DC-007) of the first image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MpEntry {
    pub attributes: u32,
    /// The image's length as the index records it. For the first image it is not checked:
    /// writers of metadata (ExifTool among them) leave it as the camera wrote it.
    pub size: u32,
    /// The image's place as the index records it: counted from the index's own header, and 0
    /// for the first image.
    pub offset: u32,
    /// The part of the trailing data that the entry leads to. `None` for the first image, and
    /// for an entry that does not lead exactly to a complete image of the recorded length.
    pub item: Option<usize>,
}

/// What the search found for one segment that the inspector does not read (SPEC.md §6.3).
///
/// A number is made wrong by an edit when it is the distance from a point in front of the edit to a
/// point behind it. So what is kept of each number found is where an edit would make it wrong, as
/// *gaps*: the gap `2 * k` is in front of the segment `k`, and the gap `2 * k + 1` is inside it
/// (behind the start of its content). The last gap is in front of the end-of-image marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Opaque {
    /// The segment, as an index into the segments of the file.
    pub segment: usize,
    /// The gaps where an edit makes a number in this segment wrong (of `UnknownApp` and `Stray` only).
    pub inside: Vec<Range<usize>>,
    /// The gaps where an edit makes a number in the EXIF block wrong that is the place of this
    /// segment.
    pub exif: Vec<Range<usize>>,
}

/// The structure of one JPEG file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JpegStructure {
    pub file_length: u64,
    pub segments: Vec<Segment>,
    /// SHA-256 over every decoding-critical segment, in file order.
    pub decoding_sha256: String,
    /// SHA-256 over all stray bytes ([`SegmentClass::Stray`]), in file order.
    pub stray_sha256: String,
    /// Bytes after the EOI marker of the first image.
    pub trailer_length: u64,
    /// What those bytes are, in file order and without a gap.
    pub trailer: Vec<TrailerItem>,
    /// SHA-256 over all bytes after the EOI marker of the first image.
    pub trailer_sha256: String,
    /// The entries of the first image's multi-picture index, the first image's own entry first.
    /// Empty when the file has no such index, has more than one, or has one that cannot be read.
    pub mpf: Vec<MpEntry>,
    /// The trailing data holds an AFCP trailer, which counts positions from the start of the file.
    pub afcp: bool,
    /// An EXIF block behind the first one has (or may have) a maker note.
    pub more_note: bool,
    /// The lists of image resources, in file order: Photoshop segments that lie directly behind each
    /// other hold one together, or where that is none, each its own.
    pub photoshop: Vec<PhotoshopInfo>,
    /// Some Photoshop segments that lie directly behind each other hold no list together.
    pub photoshop_misfit: bool,
    /// Places that the inspector cannot follow (the EXIF block with its maker note, a camera's
    /// text, a segment of an unknown kind) and that hold the position of a part of the trailing
    /// data.
    pub trailer_referrers: Vec<String>,
    /// The segments that the inspector does not read, and what the search found for each.
    pub opaque: Vec<Opaque>,
    /// Why the extended part of the XMP is not complete, if so. `None` too where there is none.
    pub extended_xmp_problem: Option<&'static str>,
    pub frame: Option<Frame>,
    pub exif: Option<ExifInfo>,
    /// Why the layout is not fully understood. Not empty means: fail closed.
    pub problems: Vec<String>,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Walks the segments of `bytes`, and says what the bytes after the image are and what refers
/// to them. It never fails: what it does not understand is in `problems`.
pub fn inspect(bytes: &[u8]) -> JpegStructure {
    let mut structure = image(bytes, SEGMENTS);
    let first_length = bytes.len() - structure.trailer_length as usize;
    let trailer = bytes.get(first_length..).unwrap_or(&[]);
    structure.trailer_sha256 = sha256_hex(trailer);
    if !structure.problems.is_empty() {
        return structure;
    }
    structure.trailer = trailer_items(trailer, SEGMENTS - structure.segments.len());
    structure.extended_xmp_problem = extended_xmp(&structure, bytes).err();
    let position_of = |item: &TrailerItem| first_length as u64 + item.offset;

    // The multi-picture index: every entry after the first must lead exactly to an image.
    let indexes: Vec<&Segment> = structure
        .segments
        .iter()
        .filter(|s| s.class == SegmentClass::Mpf)
        .collect();
    if let [index] = indexes.as_slice() {
        // The index's header follows the marker, the length and "MPF\0".
        let header = index.offset + 8;
        let end = (index.offset + index.length) as usize;
        match mp_entries(bytes.get(header as usize..end).unwrap_or(&[])) {
            Some(mut entries) if entries.first().is_some_and(|first| first.offset == 0) => {
                for i in 1..entries.len() {
                    let (before, rest) = entries.split_at_mut(i);
                    let Some(entry) = rest.first_mut() else { break };
                    let leads_to = header + u64::from(entry.offset);
                    entry.item = structure.trailer.iter().position(|item| {
                        item.kind == TrailerKind::Image
                            && position_of(item) == leads_to
                            && item.length == u64::from(entry.size)
                    });
                    // Two entries for one image: not an index the inspector understands.
                    if entry.item.is_some() && before.iter().any(|earlier| earlier.item == entry.item) {
                        entry.item = None;
                    }
                }
                structure.mpf = entries;
            }
            // Not an index that the inspector follows: an edit is announced ([`Risk::IndexNotFollowed`]).
            _ => {}
        }
    }
    structure.afcp = holds_afcp(trailer);

    // Does a place that the inspector cannot follow hold the position of the trailing data?
    if !structure.trailer.is_empty() {
        let positions = Positions::new(structure.trailer.iter().map(position_of));
        let mut referrers = Vec::new();
        for segment in &structure.segments {
            let whole = bytes
                .get(segment.offset as usize..(segment.offset + segment.length) as usize)
                .unwrap_or(&[]);
            match segment.class {
                SegmentClass::Exif => {
                    // Counted from the start of the file, of the TIFF block, or of the maker note.
                    let tiff = segment.offset + 10;
                    let mut bases = vec![0, tiff];
                    if let Some((note, _, _)) = structure.exif.as_ref().and_then(|e| e.maker_note.as_ref()) {
                        bases.push(tiff + note);
                    }
                    if positions.are_in(whole, &bases) {
                        referrers.push("its EXIF block".to_string());
                    }
                }
                SegmentClass::UnknownApp | SegmentClass::Bound => {
                    // Counted from the start of the file, of the segment, or of its payload.
                    let bases = [0, segment.offset, segment.offset + 4];
                    if positions.are_in(whole, &bases) {
                        referrers.push("a segment of an unknown kind".to_string());
                    }
                }
                // Counted from the start of the file, or of these bytes.
                SegmentClass::Stray if positions.are_in(whole, &[0, segment.offset]) => {
                    referrers.push("what lies between its segments".to_string());
                }
                // A camera's own text may spell a position out in digits.
                SegmentClass::PictureInfo | SegmentClass::Comment => {
                    let spelled = whole.split(|b| !b.is_ascii_digit()).any(|digits| {
                        let number = std::str::from_utf8(digits).ok().and_then(|d| d.parse::<u64>().ok());
                        number.is_some_and(|number| positions.contains(number))
                    });
                    if spelled {
                        referrers.push("a text segment".to_string());
                    }
                }
                _ => {}
            }
        }
        structure.trailer_referrers = referrers;
    }
    structure.opaque = opaque_segments(&structure, bytes);
    structure
}

/// A place that a number may count from or lead to: its position, and how many gaps ([`Opaque`]) are
/// in front of it.
#[derive(Clone, Copy)]
struct Point {
    position: u64,
    gaps: usize,
}

/// Distances in a file that are looked for as numbers, sorted, each with the gaps between its two
/// points: an edit in one of them makes the number wrong.
struct Distances {
    all: Vec<(u32, Range<u32>)>,
    /// Whether one of them has these lower sixteen bits, which is asked first.
    lower: Vec<bool>,
}

impl Distances {
    /// Those from each point of `from` back to each of `to` in each layout. `None` when there are
    /// more than the search looks for.
    fn between(layouts: &[(Vec<Point>, Vec<Point>)]) -> Option<Distances> {
        let pairs = layouts.iter().map(|(from, to)| from.len().saturating_mul(to.len()));
        if pairs.fold(0usize, usize::saturating_add) > DISTANCES {
            return None;
        }
        let mut all = Vec::new();
        for (from, to) in layouts {
            for front in from {
                for back in to.iter().filter(|back| front.gaps < back.gaps) {
                    let distance = u32::try_from(back.position.saturating_sub(front.position)).ok()?;
                    if distance != 0 {
                        all.push((distance, front.gaps as u32..back.gaps as u32));
                    }
                }
            }
        }
        all.sort_unstable_by_key(|(distance, gaps)| (*distance, gaps.start, gaps.end));
        all.dedup();
        let mut lower = vec![false; 1 << 16];
        for (distance, _) in &all {
            if let Some(lower) = lower.get_mut(usize::from(*distance as u16)) {
                *lower = true;
            }
        }
        Some(Distances { all, lower })
    }

    /// The gaps where an edit makes a number in `blob` wrong: the 32-bit numbers at every byte, in
    /// either byte order. A 64-bit number that is a distance holds it as a 32-bit one too. `skipped`
    /// are the places where no number is looked for, sorted.
    fn found_in(&self, blob: &[u8], skipped: &[usize], gaps: usize) -> Vec<Range<usize>> {
        let mut seen = HashSet::new();
        // How many of the stretches found start less how many end in front of each gap.
        let mut edges = vec![0i64; gaps + 1];
        for (at, window) in blob.windows(4).enumerate() {
            let number = [window[0], window[1], window[2], window[3]];
            for number in [u32::from_le_bytes(number), u32::from_be_bytes(number)] {
                let may_be_one = self.lower.get(usize::from(number as u16)) == Some(&true);
                if !may_be_one || skipped.binary_search(&at).is_ok() {
                    continue;
                }
                let first = self.all.partition_point(|(distance, _)| *distance < number);
                let same = self.all.iter().skip(first).take_while(|(d, _)| *d == number);
                // Each distance once, however often it is in the blob.
                if self.all.get(first).is_none_or(|(d, _)| *d != number) || !seen.insert(number) {
                    continue;
                }
                for (_, between) in same {
                    for (edge, by) in [(between.start, 1), (between.end, -1)] {
                        if let Some(edge) = edges.get_mut(edge as usize) {
                            *edge += by;
                        }
                    }
                }
            }
        }
        let mut found: Vec<Range<usize>> = Vec::new();
        let mut open = 0;
        for (gap, edge) in edges.iter().enumerate() {
            let before = open;
            open += edge;
            match (before > 0, open > 0) {
                (false, true) => found.push(gap..gap),
                (true, false) => found.iter_mut().last().into_iter().for_each(|last| last.end = gap),
                _ => {}
            }
        }
        found
    }
}

/// What the rules of SPEC.md §6.3 for the segments that the inspector does not read need to know:
/// the numbers in them, and those in the EXIF block that are their place.
fn opaque_segments(structure: &JpegStructure, bytes: &[u8]) -> Vec<Opaque> {
    let is_opaque = |(_, segment): &(usize, &Segment)| segment.class.is_opaque();
    let all = || structure.segments.iter().enumerate();
    if !all().any(|one| is_opaque(&one)) {
        return Vec::new();
    }
    let gaps = structure.segments.len() * 2 + 1;
    let whole = |segment: &Segment| {
        let range = segment.offset as usize..(segment.offset + segment.length) as usize;
        bytes.get(range).unwrap_or(&[])
    };
    // Everywhere: for what cannot be searched.
    let anywhere = || std::iter::once(0..gaps).collect();
    let layouts = layouts(structure);
    // Where a number may count from, and the places that it may lead to.
    let points = |layout: &Layout| {
        let start = |position| Point { position, gaps: 0 };
        let (mut from, mut to) = (vec![start(0), start(2)], Vec::new());
        for (k, segment) in all() {
            let Some(Some(offset)) = layout.offsets.get(k).copied() else {
                continue;
            };
            // Fill bytes are part of the marker behind them, and no place of their own.
            if segment.class == SegmentClass::Fill {
                continue;
            }
            let within = |by: u64| Point {
                position: offset + by,
                gaps: k * 2 + 1,
            };
            from.extend(starts(segment).iter().map(|by| within(*by)));
            to.extend(starts(segment).iter().map(|by| within(*by)));
            if segment.class == SegmentClass::Exif {
                from.push(within(10));
                to.push(within(10));
            }
            if segment.marker == 0xda {
                // The entropy-coded data, behind the scan's header.
                let header = whole(segment).get(2..4).map_or(0, |l| u16::from_be_bytes([l[0], l[1]]));
                to.push(within(2 + u64::from(header)));
            }
            to.push(Point {
                position: offset + segment.length,
                gaps: k * 2 + 2,
            });
        }
        let behind = |by: u64| Point {
            position: layout.image_end + by,
            gaps,
        };
        to.extend([behind(0), behind(2), behind(2 + structure.trailer_length)]);
        let parts = structure.trailer.iter();
        to.extend(parts.flat_map(|item| [behind(2 + item.offset), behind(2 + item.offset + item.length)]));
        (from, to)
    };
    let of_the_file = match structure.has(SegmentClass::UnknownApp) || structure.has(SegmentClass::Stray) {
        true => Distances::between(&layouts.iter().map(points).collect::<Vec<_>>()),
        false => None,
    };
    let exif = all().find(|(_, segment)| segment.class == SegmentClass::Exif);
    let skipped = exif.map_or_else(Vec::new, |(_, segment)| {
        entry_numbers(whole(segment).get(10..).unwrap_or(&[]), 10)
    });
    let note = structure.exif.as_ref().and_then(|e| e.maker_note.as_ref());
    // The place of a segment, counted from the file, from the EXIF block or from the maker note.
    let places_of = |(segment, opaque): (usize, &Segment), (e, _): (usize, &Segment)| {
        let of_layout = |layout: &Layout| {
            let at = |k: usize| layout.offsets.get(k).copied().flatten();
            let (Some(offset), Some(block)) = (at(segment), at(e)) else {
                return Default::default();
            };
            let start = |position| Point { position, gaps: 0 };
            let in_block = |by: u64| Point {
                position: block + by,
                gaps: e * 2 + 1,
            };
            let mut from = vec![start(0), start(2), in_block(0), in_block(4), in_block(10)];
            from.extend(note.map(|(at, _, _)| in_block(10 + at)));
            let to = starts(opaque).iter().map(|by| Point {
                position: offset + by,
                gaps: segment * 2 + 1,
            });
            let to: Vec<Point> = to.collect();
            // Whichever of the two is in front.
            [(from.clone(), to.clone()), (to, from)]
        };
        Distances::between(&layouts.iter().flat_map(of_layout).collect::<Vec<_>>())
    };
    let mut searched = 0;
    let found = all().filter(is_opaque).map(|(k, segment)| {
        let blob = whole(segment);
        let inside = match (segment.class, &of_the_file) {
            // Zeros hold no position, however many they are.
            (SegmentClass::Stray, _) if blob.iter().all(|b| *b == 0) => Vec::new(),
            (SegmentClass::UnknownApp | SegmentClass::Stray, Some(distances)) if blob.len() <= LARGEST_SEARCHED => {
                distances.found_in(blob, &[], gaps)
            }
            (SegmentClass::UnknownApp | SegmentClass::Stray | SegmentClass::Bound, _) => anywhere(),
            _ => Vec::new(),
        };
        // The block is read once for each such segment.
        searched += 1;
        let exif = exif.map_or_else(Vec::new, |exif| {
            let places = (searched <= EXIF_SEARCHES)
                .then(|| places_of((k, segment), exif))
                .flatten();
            places.map_or_else(anywhere, |places| places.found_in(whole(exif.1), &skipped, gaps))
        });
        Opaque {
            segment: k,
            inside,
            exif,
        }
    });
    found.collect()
}

/// Where a number may lead to at the start of a segment, as distances from its first byte: the
/// segment, and its content. Bytes that are no segment are their own content, and a marker without
/// contents has none.
fn starts(segment: &Segment) -> &'static [u64] {
    match segment.class.is_between() || segment.length < 4 {
        true => &[0],
        false => &[0, 4],
    }
}

/// Where the segments of a file are, or were: `None` for one that the layout does not have.
struct Layout {
    offsets: Vec<Option<u64>>,
    /// Where the end-of-image marker is.
    image_end: u64,
}

/// The layout of the file as it is, and those without its XMP, without its Photoshop segment (with
/// the IPTC block), and without both: how it may have been before a program added them.
fn layouts(structure: &JpegStructure) -> Vec<Layout> {
    let is_xmp = |s: &Segment| matches!(s.class, SegmentClass::Xmp | SegmentClass::ExtendedXmp);
    let is_iptc = |s: &Segment| s.class == SegmentClass::PhotoshopIrb;
    let (xmp, iptc) = (
        structure.segments.iter().any(is_xmp),
        structure.segments.iter().any(is_iptc),
    );
    let mut layouts = Vec::new();
    for (no_xmp, no_iptc) in [(false, false), (true, false), (false, true), (true, true)] {
        if (no_xmp && !xmp) || (no_iptc && !iptc) {
            continue;
        }
        let mut position = 2;
        let mut offsets = Vec::with_capacity(structure.segments.len());
        for segment in &structure.segments {
            let is_there = !(no_xmp && is_xmp(segment)) && !(no_iptc && is_iptc(segment));
            offsets.push(is_there.then_some(position));
            position += if is_there { segment.length } else { 0 };
        }
        layouts.push(Layout {
            offsets,
            image_end: position,
        });
    }
    layouts
}

/// Where the type and the count of the entries of a TIFF block's directories are, as places of
/// four bytes: those numbers are not positions, and "one SHORT" is the place of the segment behind an
/// EXIF block that is as large as one can be. `base` is where the block starts in what is searched.
/// A maker note that is one clean directory is one of them.
pub(crate) fn entry_numbers(tiff: &[u8], base: usize) -> Vec<usize> {
    let little = tiff.starts_with(b"II");
    let u16_at = |at: usize| {
        let b = tiff.get(at..at.checked_add(2)?)?;
        let b = [b[0], b[1]];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |at: usize| {
        let b = tiff.get(at..at.checked_add(4)?)?;
        let b = [b[0], b[1], b[2], b[3]];
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        } as usize)
    };
    let mut places = Vec::new();
    let mut visited = HashSet::new();
    let mut pending: Vec<usize> = u32_at(4).into_iter().collect();
    while let Some(directory) = pending.pop() {
        // A few directories are all that a block has.
        if visited.len() == IFD_DIRECTORIES || !visited.insert(directory) {
            continue;
        }
        let Some(count) = u16_at(directory).map(usize::from).filter(|n| *n <= IFD_ENTRIES) else {
            continue;
        };
        let entry = |i: usize| directory + 2 + i * 12;
        // Every type of TIFF and EXIF, so that other data is not taken for a directory.
        let is_clean = (0..count).all(|i| u16_at(entry(i) + 2).is_some_and(|kind| (1..=13).contains(&kind)));
        if count == 0 || !is_clean || tiff.len() < entry(count) {
            continue;
        }
        for i in 0..count {
            places.extend((2..5).map(|by| base + entry(i) + by));
            if let Some(0x8769 | 0x8825 | 0xa005 | 0x927c) = u16_at(entry(i)) {
                pending.extend(u32_at(entry(i) + 8));
            }
        }
        pending.extend(u32_at(entry(count)).filter(|next| *next != 0));
    }
    places.sort_unstable();
    places.dedup();
    places
}

/// Positions in the file that are looked for. There may be a thousand of them, and every byte of the
/// file may be a place to look at.
pub(crate) struct Positions {
    all: HashSet<u64>,
    /// Whether one of them has these lower sixteen bits, which is asked first.
    lower: Vec<bool>,
}

impl Positions {
    pub(crate) fn new(all: impl Iterator<Item = u64>) -> Positions {
        let mut positions = Positions {
            all: all.collect(),
            lower: vec![false; 1 << 16],
        };
        for position in &positions.all {
            if let Some(lower) = positions.lower.get_mut(usize::from(*position as u16)) {
                *lower = true;
            }
        }
        positions
    }

    fn contains(&self, position: u64) -> bool {
        self.lower.get(usize::from(position as u16)) == Some(&true) && self.all.contains(&position)
    }

    /// Whether `blob` holds one of them, counted from one of `bases`, as a 32-bit number in either
    /// byte order: the way TIFF blocks, maker notes and camera segments store positions.
    pub(crate) fn are_in(&self, blob: &[u8], bases: &[u64]) -> bool {
        let is_one = |number: u32| number != 0 && bases.iter().any(|base| self.contains(base + u64::from(number)));
        blob.windows(4).any(|w| {
            let bytes = [w[0], w[1], w[2], w[3]];
            is_one(u32::from_le_bytes(bytes)) || is_one(u32::from_be_bytes(bytes))
        })
    }
}

/// Says what the bytes after the first image are: complete images back to back, then possibly
/// a Samsung trailer up to the end of the file. Anything else is one unknown item up to the end.
/// `segments` is how many segments they may have together.
fn trailer_items(trailer: &[u8], mut segments: usize) -> Vec<TrailerItem> {
    let item = |kind, offset: usize, length: usize| TrailerItem {
        kind,
        offset: offset as u64,
        length: length as u64,
    };
    // A Samsung trailer is looked for from the end of the file, as its readers find it.
    let samsung = samsung_trailer(trailer);
    let images_end = samsung.unwrap_or(trailer.len());
    let mut items = Vec::new();
    let mut pos = 0;
    while pos < images_end {
        let rest = trailer.get(pos..images_end).unwrap_or(&[]);
        let further = image(rest, segments);
        // One place is left for a trailer behind the images.
        if !further.problems.is_empty() || items.len() + 1 == TRAILER_ITEMS {
            items.push(item(TrailerKind::Unknown, pos, trailer.len() - pos));
            return items;
        }
        let length = rest.len() - further.trailer_length as usize;
        items.push(item(TrailerKind::Image, pos, length));
        segments -= further.segments.len();
        pos += length;
    }
    if let Some(start) = samsung {
        items.push(item(TrailerKind::SamsungTrailer, start, trailer.len() - start));
    }
    items
}

fn u32_le(bytes: &[u8], at: usize) -> Option<usize> {
    let b = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

/// Where a complete Samsung trailer starts in `tail`, when `tail` ends with one. The layout was
/// read off real files and agrees with public descriptions of it (Samsung documents nothing):
///
/// - blocks back to back, each: two zero bytes, a two-byte type, the length of a name, the
///   name, the data;
/// - the directory: `SEFH`, a version, the number of blocks, and per block the block's first
///   four bytes, its distance back from the directory, and its length;
/// - the length of the directory, and `SEFT` as the last four bytes of the file.
///
/// The trailer is accepted only when the directory accounts for every byte of it.
fn samsung_trailer(tail: &[u8]) -> Option<usize> {
    let end = tail.len().checked_sub(8)?;
    if tail.get(end + 4..)? != b"SEFT" {
        return None;
    }
    let directory_length = u32_le(tail, end)?;
    let directory_start = end.checked_sub(directory_length)?;
    let directory = tail.get(directory_start..end)?;
    let count = u32_le(directory, 8)?;
    if !directory.starts_with(b"SEFH") || count == 0 || count.checked_mul(12)?.checked_add(12)? != directory.len() {
        return None;
    }
    let mut blocks = Vec::with_capacity(count);
    for entry in directory.get(12..)?.as_chunks::<12>().0 {
        let start = directory_start.checked_sub(u32_le(entry, 4)?)?;
        let length = u32_le(entry, 8)?;
        let block = tail.get(start..start.checked_add(length)?)?;
        // The block lies before the directory, starts as its entry does, and holds its name.
        let name_length = u32_le(block, 4)?;
        if start + length > directory_start || block.get(..4) != entry.get(..4) || name_length > length - 8 {
            return None;
        }
        blocks.push((start, length));
    }
    blocks.sort_unstable();
    let first = blocks.first()?.0;
    let mut pos = first;
    for (start, length) in blocks {
        if start != pos {
            return None;
        }
        pos = start + length;
    }
    (pos == directory_start).then_some(first)
}

/// Whether the data after the image holds an AFCP trailer (AXS File Concatenation Protocol): the
/// record in front of it and the one behind it are marked alike. It counts positions from the start
/// of the file, and ExifTool corrects them in every file that it writes (observed), which this
/// does not. A mark that is there once only is none.
fn holds_afcp(trailer: &[u8]) -> bool {
    [b"AXS!", b"AXS*"].into_iter().any(|mark| {
        let mut found = trailer.windows(4).enumerate().filter(|(_, window)| *window == mark);
        found
            .next()
            .is_some_and(|(first, _)| found.any(|(at, _)| at >= first + 12))
    })
}

/// Reads the entries of a multi-picture index from the TIFF-like block of an MPF segment (the
/// bytes after "MPF\0"). `None` when it is not a clean index. The entries' `item` is not set.
fn mp_entries(block: &[u8]) -> Option<Vec<MpEntry>> {
    let little = match block.get(..4)? {
        [b'I', b'I', 0x2a, 0x00] => true,
        [b'M', b'M', 0x00, 0x2a] => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b = block.get(at..at.checked_add(2)?)?;
        Some(if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |at: usize| {
        let b = block.get(at..at.checked_add(4)?)?;
        let b = [b[0], b[1], b[2], b[3]];
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    // Every place is counted from the header and must lie inside the block.
    let inside = |at: u32| Some(at as usize).filter(|at| *at < block.len());
    let directory = inside(u32_at(4)?)?;
    let (mut images, mut list) = (None, None);
    for i in 0..usize::from(u16_at(directory)?) {
        let at = directory + 2 + i * 12;
        let (tag, kind, count, value) = (u16_at(at)?, u16_at(at + 2)?, u32_at(at + 4)?, u32_at(at + 8)?);
        match (tag, kind) {
            // NumberOfImages: one 32-bit number.
            (0xb001, 4) if count == 1 => images = Some(value as usize),
            // MPEntry: sixteen bytes per image, at `value` from the header.
            (0xb002, 7) => list = Some((count as usize, inside(value)?)),
            (0xb001 | 0xb002, _) => return None,
            _ => {}
        }
    }
    let (images, (length, at)) = (images?, list?);
    if images == 0 || images.checked_mul(16)? != length {
        return None;
    }
    let mut entries = Vec::with_capacity(images.min(64));
    for i in 0..images {
        let at = at.checked_add(i * 16)?;
        entries.push(MpEntry {
            attributes: u32_at(at)?,
            size: u32_at(at + 4)?,
            offset: u32_at(at + 8)?,
            item: None,
        });
    }
    Some(entries)
}

/// Whether `data` is a clean GPMF stream (GoPro's open format): entries of a four-character
/// key, a type, the size of one value and the number of values, each entry padded to four
/// bytes. A type of zero holds further entries.
fn is_gpmf(data: &[u8], depth: u8) -> bool {
    let mut pos = 0;
    while pos < data.len() {
        let Some(head) = data.get(pos..pos + 8) else {
            return false;
        };
        let length = usize::from(head[5]) * usize::from(u16::from_be_bytes([head[6], head[7]]));
        let Some(value) = data.get(pos + 8..pos + 8 + length) else {
            return false;
        };
        let key_is_text = head.iter().take(4).all(u8::is_ascii_graphic);
        let nested_is_clean = head[4] != 0 || (depth > 0 && is_gpmf(value, depth - 1));
        if !key_is_text || !nested_is_clean {
            return false;
        }
        pos += 8 + length.next_multiple_of(4);
    }
    // The padding of the last entry must be there too.
    pos == data.len() && !data.is_empty()
}

/// Walks the one image that `bytes` starts with. What follows its end-of-image marker is only
/// counted (`trailer_length`); [`inspect`] says what it is. An image with more than `most` segments
/// is not walked to its end.
fn image(bytes: &[u8], most: usize) -> JpegStructure {
    let mut structure = JpegStructure {
        file_length: bytes.len() as u64,
        segments: Vec::new(),
        decoding_sha256: String::new(),
        stray_sha256: String::new(),
        trailer_length: 0,
        trailer: Vec::new(),
        trailer_sha256: String::new(),
        mpf: Vec::new(),
        afcp: false,
        more_note: false,
        photoshop: Vec::new(),
        photoshop_misfit: false,
        trailer_referrers: Vec::new(),
        opaque: Vec::new(),
        extended_xmp_problem: None,
        frame: None,
        exif: None,
        problems: Vec::new(),
    };
    let mut decoding = Sha256::new();
    let mut photoshop: Vec<(usize, &[u8])> = Vec::new();
    if !bytes.starts_with(&[0xff, 0xd8]) {
        structure
            .problems
            .push("the file does not start with a JPEG start-of-image marker".to_string());
        structure.decoding_sha256 = hex(&decoding.finalize());
        return structure;
    }
    let mut stray = Sha256::new();
    let mut pos = 2usize;
    let mut ended = false;
    while pos < bytes.len() {
        // Bytes between two segments. A file in which other bytes than 0xFF come directly behind its
        // start is no JPEG for other programs, ExifTool among them.
        let between = between(bytes, pos).filter(|(class, _)| pos > 2 || *class == SegmentClass::Fill);
        if let Some((class, end)) = between {
            if structure.segments.len() == most {
                structure.problems.push(format!("it has more than {SEGMENTS} segments"));
                break;
            }
            let whole = bytes.get(pos..end).unwrap_or(&[]);
            if class == SegmentClass::Stray {
                stray.update(whole);
            }
            structure.segments.push(Segment {
                marker: 0,
                class,
                offset: pos as u64,
                length: (end - pos) as u64,
                sha256: sha256_hex(whole),
            });
            pos = end;
            continue;
        }
        let (Some(0xff), Some(marker)) = (bytes.get(pos).copied(), bytes.get(pos + 1).copied()) else {
            structure
                .problems
                .push(format!("bytes that are not a segment at offset {pos}"));
            break;
        };
        match marker {
            0xd9 => {
                structure.trailer_length = (bytes.len() - pos - 2) as u64;
                ended = true;
                break;
            }
            0xd8 | 0xff => {
                structure
                    .problems
                    .push(format!("the marker {marker:#04x} is not allowed at offset {pos}"));
                break;
            }
            _ => {}
        }
        if structure.segments.len() == most {
            structure.problems.push(format!("it has more than {SEGMENTS} segments"));
            break;
        }
        // A marker without contents: nothing of it is read as a length.
        if matches!(marker, 0x00 | 0x01 | 0xd0..=0xd7) {
            let whole = [0xff, marker];
            decoding.update(whole);
            structure.segments.push(Segment {
                marker,
                class: SegmentClass::Decoding,
                offset: pos as u64,
                length: 2,
                sha256: sha256_hex(&whole),
            });
            pos += 2;
            continue;
        }
        let declared = bytes
            .get(pos + 2..pos + 4)
            .map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])));
        let Some(declared) = declared.filter(|l| *l >= 2 && pos + 2 + l <= bytes.len()) else {
            structure
                .problems
                .push(format!("the segment at offset {pos} is cut off"));
            break;
        };
        let mut end = pos + 2 + declared;
        let payload = bytes.get(pos + 4..end).unwrap_or(&[]);
        let class = classify(marker, payload);
        if marker == 0xda {
            // The entropy-coded data runs to the next marker that is neither a stuffed FF 00 nor
            // a restart marker.
            end = match scan_end(bytes, end) {
                Some(end) => end,
                None => {
                    structure
                        .problems
                        .push("the picture data runs to the end of the file".to_string());
                    bytes.len()
                }
            };
        }
        if matches!(marker, 0x02..=0xbf | 0xf0..=0xfd) {
            structure
                .problems
                .push(format!("the reserved marker {marker:#04x} at offset {pos}"));
        }
        let whole = bytes.get(pos..end).unwrap_or(&[]);
        if class.is_decoding_critical() {
            decoding.update(whole);
        }
        match class {
            SegmentClass::Decoding if is_frame(marker) && structure.frame.is_none() => {
                structure.frame = frame_of(marker, payload);
            }
            SegmentClass::Exif => {
                let info = exif_info(payload.get(6..).unwrap_or(&[]), (pos + 10) as u64);
                match structure.exif {
                    None => structure.exif = Some(info),
                    // Not read as one block with the first one.
                    Some(_) => structure.more_note |= info.may_have_a_maker_note(),
                }
            }
            SegmentClass::PhotoshopIrb => {
                let content = payload.get(PHOTOSHOP_HEADER.len()..).unwrap_or(&[]);
                photoshop.push((structure.segments.len(), content));
            }
            _ => {}
        }
        structure.segments.push(Segment {
            marker,
            class,
            offset: pos as u64,
            length: (end - pos) as u64,
            sha256: sha256_hex(whole),
        });
        pos = end;
    }
    match photoshop_lists(&structure.segments, &photoshop) {
        Some((lists, misfit)) => {
            structure.photoshop = lists;
            structure.photoshop_misfit = misfit;
        }
        None => structure
            .problems
            .push("the Photoshop segment is not a list of resources".to_string()),
    }
    if !ended && structure.problems.is_empty() {
        structure
            .problems
            .push("the file has no end-of-image marker".to_string());
    }
    if structure.frame.is_none() && structure.problems.is_empty() {
        structure.problems.push("the file has no frame header".to_string());
    }
    structure.decoding_sha256 = hex(&decoding.finalize());
    structure.stray_sha256 = hex(&stray.finalize());
    structure
}

/// What lies at `pos` that is no segment, and where it ends: stray bytes up to the next 0xFF, or the
/// fill bytes in front of a marker. `None` at a marker, and where no marker follows any more.
fn between(bytes: &[u8], pos: usize) -> Option<(SegmentClass, usize)> {
    let rest = bytes.get(pos..)?;
    let (class, length) = match rest.starts_with(&[0xff, 0xff]) {
        // The last one is the marker's own.
        true => (SegmentClass::Fill, rest.iter().position(|b| *b != 0xff)? - 1),
        false => (SegmentClass::Stray, rest.iter().position(|b| *b == 0xff)?),
    };
    (length > 0).then_some((class, pos + length))
}

fn is_frame(marker: u8) -> bool {
    matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

fn frame_of(marker: u8, payload: &[u8]) -> Option<Frame> {
    let height = u16::from_be_bytes([*payload.get(1)?, *payload.get(2)?]);
    let width = u16::from_be_bytes([*payload.get(3)?, *payload.get(4)?]);
    Some(Frame {
        process: marker,
        width,
        height,
        components: *payload.get(5)?,
    })
}

/// Where the entropy-coded data that starts at `from` ends: at the first real marker.
fn scan_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    loop {
        let rest = bytes.get(i..)?;
        let at = i + rest.iter().position(|b| *b == 0xff)?;
        match bytes.get(at + 1)? {
            0x00 | 0xd0..=0xd7 => i = at + 2,
            0xff => i = at + 1,
            _ => return Some(at),
        }
    }
}

fn classify(marker: u8, payload: &[u8]) -> SegmentClass {
    let starts = |prefix: &[u8]| payload.starts_with(prefix);
    match marker {
        0xe0 if starts(b"JFIF\0") => SegmentClass::Jfif,
        0xe0 if starts(b"JFXX\0") => SegmentClass::Jfxx,
        0xe1 if starts(EXIF_HEADER) => SegmentClass::Exif,
        0xe1 if starts(XMP_HEADER) => SegmentClass::Xmp,
        0xe1 if starts(EXTENDED_XMP_HEADER) => SegmentClass::ExtendedXmp,
        0xe2 if starts(b"ICC_PROFILE\0") => SegmentClass::Icc,
        0xe2 if starts(b"MPF\0") => SegmentClass::Mpf,
        0xe6 if starts(b"GoPro\0") && is_gpmf(payload.get(6..).unwrap_or(&[]), GPMF_DEPTH) => SegmentClass::GoPro,
        0xeb if starts(b"JP") => SegmentClass::Jumbf,
        0xec if starts(b"[picture info]") => SegmentClass::PictureInfo,
        0xec if starts(b"Ducky") => SegmentClass::Ducky,
        0xed if starts(PHOTOSHOP_HEADER) => SegmentClass::PhotoshopIrb,
        0xee if starts(b"Adobe") => SegmentClass::Adobe,
        // Whatever their marker is, and as their writers begin them.
        0xe0..=0xef if [&b"SPIFF"[..], b"SEAL", b"<seal", b"SCALADO"].into_iter().any(starts) => SegmentClass::Bound,
        0xe0..=0xef if payload.iter().all(|b| *b == 0) => SegmentClass::Zeros,
        0xe4..=0xe9 if is_samsung_camera_block(payload) => SegmentClass::SamsungCamera,
        0xe0..=0xef => SegmentClass::UnknownApp,
        0xfe => SegmentClass::Comment,
        _ => SegmentClass::Decoding,
    }
}

/// Whether `payload` is the data that Samsung's camera software copies into the photo, as its
/// published sources and real photos have it: the structure `camera2_udm` of the image processor,
/// of which two blocks are looked for (the exposure's and the large one behind it), then blocks that
/// Samsung's software names. Each of the two is the length of its data in bytes, and then
/// the data, which starts with a word that says what it is.
fn is_samsung_camera_block(payload: &[u8]) -> bool {
    // The least place behind a block that lies behind `from`: what follows may be behind that one.
    let behind_the_first = |from: usize, is_mark: fn(usize) -> bool| {
        let starts = (from.next_multiple_of(4)..payload.len()).step_by(4);
        let ends = starts.filter_map(|at| {
            let length = u32_le(payload, at).filter(|length| *length >= 4)?;
            let end = (at + 4).checked_add(length)?;
            let is_one = u32_le(payload, at + 4).is_some_and(is_mark) && end <= payload.len();
            is_one.then_some(end)
        });
        ends.min()
    };
    let exposure = behind_the_first(0, |word| word >> 24 == 0xae);
    let large = exposure.and_then(|end| behind_the_first(end, |word| word == 0xfcfc_fcfc));
    let names = large.and_then(|end| payload.get(end..)).unwrap_or(&[]);
    let has = |name: &[u8]| names.windows(name.len()).any(|window| window == name);
    has(b"ssois") || has(b"ssuniqueid")
}

/// The EXIF facts of a TIFF block on its own (for the thumbnail reader): the offsets are counted
/// from the TIFF header.
pub fn exif_facts(tiff: &[u8]) -> ExifInfo {
    exif_info(tiff, 0)
}

/// Reads the few EXIF facts the inspector needs from a TIFF block. `file_offset` is where the
/// TIFF header is in the file. Anything inconsistent simply yields less information: the EXIF
/// block itself is protected as a whole by its segment hash.
fn exif_info(tiff: &[u8], file_offset: u64) -> ExifInfo {
    // An entry starts with its tag and its type (every type has a number below 256), in the block's
    // byte order. ExifTool decodes a maker note in every directory (observed), so this does not
    // ask where the directories are.
    let maker_note_entry = tiff
        .windows(4)
        .any(|entry| matches!(entry, [0x7c, 0x92, _, 0] | [0x92, 0x7c, 0, _]));
    let mut info = ExifInfo {
        orientation: None,
        maker_note: None,
        understood: false,
        maker_note_entry,
        thumbnail: None,
        adobe_rgb: false,
    };
    let little = match tiff.get(..4) {
        Some([b'I', b'I', 0x2a, 0x00]) => true,
        Some([b'M', b'M', 0x00, 0x2a]) => false,
        _ => return info,
    };
    let u16_at = |at: usize| {
        tiff.get(at..at + 2).map(|b| {
            if little {
                u16::from_le_bytes([b[0], b[1]])
            } else {
                u16::from_be_bytes([b[0], b[1]])
            }
        })
    };
    let u32_at = |at: usize| {
        tiff.get(at..at + 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if little {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }
        })
    };
    // Each entry: tag, count, and where its value or offset field is. Returns the entries and
    // the offset of the next IFD.
    let entries = |ifd: usize| -> Option<IfdEntries> {
        let count = usize::from(u16_at(ifd)?);
        if count > IFD_ENTRIES {
            return None;
        }
        let mut list = Vec::new();
        for i in 0..count {
            let at = ifd + 2 + i * 12;
            list.push((u16_at(at)?, u32_at(at + 4)?, at + 8));
        }
        Some((list, u32_at(ifd + 2 + count * 12)? as usize))
    };
    let Some((ifd0, ifd1_offset)) = u32_at(4).and_then(|o| entries(o as usize)) else {
        return info;
    };
    let mut exif_ifd = None;
    for (tag, _count, value_at) in &ifd0 {
        match tag {
            0x0112 => info.orientation = u16_at(*value_at),
            0x8769 => exif_ifd = Some(u32_at(*value_at).map(|o| o as usize)),
            _ => {}
        }
    }
    // A maker note is an entry of the EXIF directory. Whether the block has one is certain only
    // when that directory, if the block has it, was read to its end and the note lies inside.
    info.understood = true;
    if let Some(at) = exif_ifd {
        match at.and_then(entries) {
            Some((exif, _)) => {
                // Once for the directory, and not for each entry that says it is one of these.
                let (mut note_at, mut interop_at) = (None, None);
                for (tag, count, value_at) in exif {
                    if tag == 0x927c {
                        let offset = if count <= 4 {
                            Some(value_at)
                        } else {
                            u32_at(value_at).map(|o| o as usize)
                        };
                        match offset.and_then(|o| tiff.get(o..o + count as usize).map(|bytes| (o, bytes))) {
                            Some(note) => note_at = Some(note),
                            None => info.understood = false,
                        }
                    }
                    match tag {
                        0xa001 => info.adobe_rgb |= u16_at(value_at) == Some(2),
                        0xa005 => interop_at = interop_at.or(u32_at(value_at)),
                        _ => {}
                    }
                }
                // ColorSpace 2, or the interoperability index "R03" of the DCF option file.
                info.adobe_rgb |= interop_at
                    .and_then(|o| entries(o as usize))
                    .is_some_and(|(interop, _)| {
                        interop
                            .iter()
                            .any(|(tag, _, at)| *tag == 1 && tiff.get(*at..*at + 3) == Some(b"R03"))
                    });
                info.maker_note = note_at.map(|(o, note)| (o as u64, note.len() as u64, sha256_hex(note)));
            }
            None => info.understood = false,
        }
    }
    if ifd1_offset != 0
        && let Some((entries, _)) = entries(ifd1_offset)
    {
        let value = |wanted: u16| {
            entries
                .iter()
                .find(|(tag, _, _)| *tag == wanted)
                .and_then(|(_, _, at)| u32_at(*at))
        };
        if let (Some(offset), Some(length)) = (value(0x0201), value(0x0202))
            && tiff
                .get(offset as usize..(offset as usize).saturating_add(length as usize))
                .is_some()
        {
            info.thumbnail = Some((file_offset + u64::from(offset), u64::from(length)));
        }
    }
    info
}

/// The entries of one TIFF directory as `(tag, count, position of the value field)`, and the
/// offset of the next directory.
type IfdEntries = (Vec<(u16, u32, usize)>, usize);

/// One image resource of a Photoshop segment, as it is in the file.
struct ImageResource<'a> {
    id: u16,
    /// The signature, the ID and the name.
    head: &'a [u8],
    data: &'a [u8],
    /// The byte that makes the length of the data even. The last resource may lack it.
    padding: &'a [u8],
    whole: &'a [u8],
}

/// Walks the image resources after the "Photoshop 3.0\0" header. `None` when the bytes are not a
/// clean list of resources.
fn image_resources(mut rest: &[u8]) -> Option<Vec<ImageResource<'_>>> {
    let mut found = Vec::new();
    while !rest.is_empty() {
        if !rest.starts_with(b"8BIM") {
            return None;
        }
        let id = u16::from_be_bytes([*rest.get(4)?, *rest.get(5)?]);
        // A Pascal string, padded so that length byte plus text is even.
        let name_length = usize::from(*rest.get(6)?);
        let name_field = (name_length + 1).next_multiple_of(2);
        let size_at = 6 + name_field;
        let size = rest
            .get(size_at..size_at + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)?;
        let end = (size_at + 4).checked_add(size)?;
        // The data is padded to an even length; the last resource may lack the padding byte.
        let total = end.checked_add(size % 2)?.min(rest.len());
        found.push(ImageResource {
            id,
            head: rest.get(..size_at)?,
            data: rest.get(size_at + 4..end)?,
            padding: rest.get(end..total)?,
            whole: rest.get(..total)?,
        });
        rest = rest.get(total..)?;
    }
    Some(found)
}

/// Parses the image resources after the "Photoshop 3.0\0" header. `None` when the bytes are not
/// a clean list of resources.
pub(crate) fn photoshop_info(data: &[u8], segments: &[usize]) -> Option<PhotoshopInfo> {
    let mut info = PhotoshopInfo {
        segments: segments.to_vec(),
        resources: Vec::new(),
        has_iptc: false,
        iptc_text: Vec::new(),
        iptc_beyond_ascii: Vec::new(),
        has_digest: false,
    };
    for resource in image_resources(data)? {
        match resource.id {
            IPTC_BLOCK => {
                let (datasets, _) = iptc_datasets(resource.data)?;
                info.has_iptc = true;
                info.iptc_text.push(iptc_text(&datasets));
                let beyond = datasets.iter().filter(|d| d.is_beyond_ascii());
                info.iptc_beyond_ascii.extend(beyond.map(|d| (d.record, d.number)));
                info.iptc_beyond_ascii.sort_unstable();
                info.iptc_beyond_ascii.dedup();
            }
            IPTC_DIGEST => info.has_digest = true,
            _ => {}
        }
        info.resources.push(Resource {
            id: resource.id,
            sha256: sha256_hex(resource.whole),
        });
    }
    Some(info)
}

/// The lists of image resources in the Photoshop segments of a photo, given as the place of each in the
/// list of segments and its content. Segments directly behind each other, with nothing but fill bytes
/// and stray bytes between them, hold one list that may be cut anywhere, and those with another segment
/// between them each their own, which is how ExifTool reads them (observed). Where what they hold
/// together is no list, or more than is put together, each of them is one, and the second value says
/// so. `None` when they are not.
fn photoshop_lists(segments: &[Segment], photoshop: &[(usize, &[u8])]) -> Option<(Vec<PhotoshopInfo>, bool)> {
    let is_behind = |(one, _): &(usize, &[u8]), (next, _): &(usize, &[u8])| {
        let between = segments.get(one + 1..*next);
        between.is_some_and(|between| between.iter().all(|s| s.class.is_between()))
    };
    let (mut lists, mut misfit) = (Vec::new(), false);
    for run in photoshop.chunk_by(is_behind) {
        let places: Vec<usize> = run.iter().map(|(place, _)| *place).collect();
        let contents: Vec<&[u8]> = run.iter().map(|(_, content)| *content).collect();
        let bytes: usize = contents.iter().map(|content| content.len()).sum();
        let is_put_together = contents.len() <= PHOTOSHOP_SEGMENTS && bytes <= PHOTOSHOP_BYTES;
        let together = is_put_together.then(|| photoshop_info(&contents.concat(), &places));
        match together.flatten() {
            Some(list) => lists.push(list),
            None => {
                misfit = true;
                for (place, content) in run {
                    lists.push(photoshop_info(content, &[*place])?);
                }
            }
        }
    }
    Some((lists, misfit))
}

/// One dataset of an IPTC block, as it is in the file.
struct IptcDataset<'a> {
    record: u8,
    number: u8,
    value: &'a [u8],
    whole: &'a [u8],
}

impl IptcDataset<'_> {
    /// Record 2 holds the editorial text, besides numbers (the record version, the format of the
    /// preview and its version) and binary data (the rasterized caption, the preview). A dataset
    /// without a name may be text.
    fn is_text(&self) -> bool {
        self.record == EDITORIAL_RECORD && !matches!(self.number, 0 | 125 | 200 | 201 | 202)
    }

    /// Text beyond ASCII that is read by the coding of the block: the editorial text, and the one text
    /// of another record (the picture number). The envelope is ASCII by the format.
    fn is_beyond_ascii(&self) -> bool {
        (self.is_text() || (self.record, self.number) == PICTURE_NUMBER) && !self.value.is_ascii()
    }
}

/// Walks the datasets of an IPTC block, up to the zero bytes that some writers pad it with, which
/// come second. `None` when the block is not a clean list of datasets.
fn iptc_datasets(mut rest: &[u8]) -> Option<(Vec<IptcDataset<'_>>, &[u8])> {
    let mut found = Vec::new();
    while rest.iter().any(|b| *b != 0) {
        let (0x1c, record, number) = (*rest.first()?, *rest.get(1)?, *rest.get(2)?) else {
            return None;
        };
        let short = u16::from_be_bytes([*rest.get(3)?, *rest.get(4)?]);
        if short & 0x8000 != 0 {
            // An extended dataset (longer than 32767 bytes): not something FastTagger rewrites.
            return None;
        }
        let end = 5 + usize::from(short);
        found.push(IptcDataset {
            record,
            number,
            value: rest.get(5..end)?,
            whole: rest.get(..end)?,
        });
        rest = rest.get(end..)?;
    }
    Some((found, rest))
}

/// Classifies the text coding of an IPTC block.
fn iptc_text(datasets: &[IptcDataset<'_>]) -> IptcText {
    let mut declarations = datasets
        .iter()
        .filter(|d| (d.record, d.number) == UTF8_DECLARATION)
        .map(|d| d.value);
    if let Some(declared) = declarations.next() {
        // Of several declarations, each must say the same.
        let contradicted = declarations.any(|other| other != declared);
        return match declared {
            _ if contradicted => IptcText::DeclaredUnknown,
            DECLARES_UTF8 => IptcText::DeclaredUtf8,
            b"\x1b-A" | b"\x1b.A" => IptcText::DeclaredLatin1,
            _ if leaves_ascii(declared) => IptcText::DeclaredOther,
            _ => IptcText::DeclaredUnknown,
        };
    }
    let mut texts = datasets.iter().filter(|d| d.is_text());
    let is_utf8 = |d: &IptcDataset<'_>| std::str::from_utf8(d.value).is_ok();
    if texts.clone().all(|d| d.value.is_ascii()) {
        IptcText::Ascii
    } else if texts.all(is_utf8) {
        IptcText::UndeclaredUtf8
    } else {
        IptcText::Legacy8Bit
    }
}

/// Whether a declaration is a list of ISO 2022 designations that leave the place of ASCII (G0) alone
/// or give it ASCII: three bytes each, ESC, what is designated (`)`, `*`, `+` and `-`, `.`, `/` are
/// sets for G1, G2 and G3; `(` is one for G0), and the set.
fn leaves_ascii(declared: &[u8]) -> bool {
    let (designations, rest) = declared.as_chunks::<3>();
    let leaves = |designation: &[u8; 3]| match designation {
        [0x1b, b')' | b'*' | b'+' | b'-' | b'.' | b'/', 0x40..=0x7e] => true,
        other => other == b"\x1b(B",
    };
    !designations.is_empty() && rest.is_empty() && designations.iter().all(leaves)
}

impl JpegStructure {
    fn count(&self, class: SegmentClass) -> usize {
        self.segments.iter().filter(|s| s.class == class).count()
    }

    pub fn has(&self, class: SegmentClass) -> bool {
        self.count(class) > 0
    }

    /// The segments of a class, as what their bytes hash to.
    fn bytes_of(&self, class: SegmentClass) -> Vec<&str> {
        let segments = self.segments.iter().filter(|s| s.class == class);
        segments.map(|s| s.sha256.as_str()).collect()
    }

    /// Whether the list of image resources with this place holds an IPTC block that an edit changes, or
    /// is the first, which an edit makes one in where no list has one.
    fn is_list_of_iptc(&self, list: usize) -> bool {
        let has_block = |list: &PhotoshopInfo| list.has_iptc;
        match self.photoshop.iter().any(has_block) {
            true => self.photoshop.get(list).is_some_and(has_block),
            false => list == 0,
        }
    }

    /// For each list of image resources, whether an edit of the IPTC blocks may change it: those with a
    /// block, and those with a digest.
    fn lists_of_iptc(&self) -> Vec<bool> {
        let lists = self.photoshop.iter().enumerate();
        lists
            .map(|(list, info)| self.is_list_of_iptc(list) || info.has_digest)
            .collect()
    }

    /// The lists of image resources that an edit changes: with `block` those with an IPTC block (or the one
    /// that gets one), with `digests` those with a digest.
    fn edited_lists(&self, block: bool, digests: bool) -> impl Iterator<Item = &PhotoshopInfo> {
        let lists = self.photoshop.iter().enumerate();
        let edited =
            lists.filter(move |(list, info)| (block && self.is_list_of_iptc(*list)) || (digests && info.has_digest));
        edited.map(|(_, info)| info)
    }

    /// Whether a list of image resources that an edit changes (as `edited_lists` takes them) is split over
    /// several Photoshop segments. The edit joins them where the first of them is, and cuts the list again
    /// only where a segment is full, as ExifTool does.
    pub fn has_split_photoshop(&self, block: bool, digests: bool) -> bool {
        self.edited_lists(block, digests).any(|list| list.segments.len() > 1)
    }

    /// Whether a list of image resources that an edit changes (as `edited_lists` takes them), or that it
    /// makes, with `more` bytes besides its present ones would not fit one segment.
    pub fn is_photoshop_too_long_with(&self, more: u64, block: bool, digests: bool) -> bool {
        let header = 4 + PHOTOSHOP_HEADER.len() as u64;
        let does_not_fit = |bytes: u64| bytes.saturating_add(more) > FULL_SEGMENT - header;
        let bytes_of = |list: &PhotoshopInfo| -> u64 {
            let parts = list.segments.iter().filter_map(|k| self.segments.get(*k));
            parts.map(|part| part.length.saturating_sub(header)).sum()
        };
        let mut lists = self.edited_lists(block, digests);
        (block && does_not_fit(0)) || lists.any(|list| does_not_fit(bytes_of(list)))
    }

    /// Whether these Photoshop segments, if there are any, lie directly behind each other, and each but
    /// the last of them is full: one segment, or a list that does not fit one and is cut as ExifTool
    /// cuts it (observed). The inspector's own copy of the rule.
    fn is_cut_where_full(&self, places: &[usize]) -> bool {
        let parts: Vec<&Segment> = places.iter().filter_map(|k| self.segments.get(*k)).collect();
        let Some((last, full)) = parts.split_last() else {
            return true;
        };
        let holds_something = last.length > 4 + PHOTOSHOP_HEADER.len() as u64;
        places
            .windows(2)
            .all(|pair| matches!(pair, [one, next] if one + 1 == *next))
            && full.iter().all(|part| part.length == FULL_SEGMENT)
            && (full.is_empty() || holds_something)
    }

    /// Whether the file has an IPTC block.
    pub fn has_iptc(&self) -> bool {
        self.photoshop.iter().any(|list| list.has_iptc)
    }

    /// How the text of the file's IPTC block is coded, where it has one; of several, of the first, whose
    /// tags readers take.
    pub fn iptc_text(&self) -> Option<IptcText> {
        self.iptc_texts().first().copied()
    }

    /// How the text of each IPTC block of the file is coded, in the order of the file.
    pub fn iptc_texts(&self) -> Vec<IptcText> {
        let texts = self.photoshop.iter().flat_map(|list| &list.iptc_text);
        texts.copied().collect()
    }

    /// Why no edit of this file can be verified, whatever the edit is (SPEC.md §6.2). `None`
    /// when the structure itself allows an edit. What an edit may make wrong without changing a
    /// byte of it is no refusal: [`JpegStructure::risks_for`] announces it.
    pub fn refusal(&self) -> Option<Refusal> {
        let reason = if let Some(problem) = self.problems.first() {
            format!("the file's structure is not fully understood ({problem})")
        } else if self.afcp {
            "the file holds an AFCP trailer after the end of the picture data. The trailer counts positions from the start of the file, and FastTagger does not correct them".to_string()
        } else if self.count(SegmentClass::Xmp) > 1 {
            "the file has more than one XMP segment".to_string()
        } else {
            self.extended_xmp_problem?.to_string()
        };
        Some(Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only: {reason}."),
        ))
    }

    /// Where a new segment with a container of this class goes, as the place in the list of
    /// segments: behind the last EXIF block, for XMP also behind the last Photoshop segment, and
    /// behind the APP0 segments that follow there. Where there is neither, behind the APP0 segments
    /// at the front. That is where ExifTool puts it (observed, with the segments of all kinds in
    /// random orders), so an edit moves nothing that ExifTool would leave in its place. Stray bytes
    /// stay behind their segment (as with ExifTool), and fill bytes in front of their marker. A marker
    /// without contents is a segment as any other (observed too). The inspector's own copy of it: the
    /// writers have theirs.
    fn new_place(&self, class: SegmentClass) -> usize {
        let is_anchor = |s: &Segment| {
            s.class == SegmentClass::Exif || (class == SegmentClass::Xmp && s.class == SegmentClass::PhotoshopIrb)
        };
        // What lies behind the start of the image data is no anchor.
        let scan = self.segments.iter().position(|s| s.marker == 0xda);
        let header = self.segments.get(..scan.unwrap_or(0)).unwrap_or(&[]);
        let mut place = header.iter().rposition(is_anchor).map_or(0, |last| last + 1);
        // Over the APP0 segments that follow, with what lies in front of each.
        let mut rest = header.iter().enumerate().skip(place);
        while let Some((next, segment)) = rest.find(|(_, s)| !s.class.is_between()) {
            if segment.marker != 0xe0 {
                break;
            }
            place = next + 1;
        }
        let stray = |s: &&Segment| s.class == SegmentClass::Stray;
        place + header.iter().skip(place).take_while(stray).count()
    }

    /// The gaps ([`Opaque`]) where an edit of `containers` may change a length: in front of, inside
    /// and behind a container that is there, and where one that is not goes.
    fn edit_gaps(&self, containers: &[Container]) -> Vec<usize> {
        let mut gaps = Vec::new();
        for container in containers {
            let Some(class) = container.class() else { continue };
            let places: Vec<usize> = match container {
                // Of several lists of image resources, those that the edit leaves as they are stay.
                Container::Iptc => {
                    let lists = self.photoshop.iter().zip(self.lists_of_iptc());
                    let lists = lists.filter(|(_, is_edited)| *is_edited);
                    lists.flat_map(|(list, _)| list.segments.iter().copied()).collect()
                }
                _ => {
                    let places = self.segments.iter().enumerate().filter(|(_, s)| s.class == class);
                    places.map(|(k, _)| k).collect()
                }
            };
            match places.is_empty() {
                true => gaps.push(self.new_place(class) * 2),
                false => gaps.extend(places.iter().flat_map(|k| [k * 2, k * 2 + 1, k * 2 + 2])),
            }
        }
        gaps
    }

    /// What is announced of a number in this segment that an edit makes wrong.
    fn number_in(&self, segment: usize) -> Risk {
        match self.segments.get(segment).map(|s| s.class) {
            Some(SegmentClass::Stray) => Risk::Stray(segment),
            _ => Risk::Unknown(segment),
        }
    }

    /// What an edit of `containers` may make wrong although it changes no byte of it (SPEC.md §6.1):
    /// said in the review, before the write. What the prepared file really moved is held against it
    /// ([`compare`]).
    pub fn risks_for(&self, containers: &[Container]) -> Vec<Risk> {
        let edits = self.edit_gaps(containers);
        if edits.is_empty() {
            return Vec::new();
        }
        let mut risks = Vec::new();
        // A segment that lies behind an edit moves.
        let moves = |segment: usize| edits.iter().any(|gap| *gap <= segment * 2);
        if self.has(SegmentClass::Jumbf) {
            risks.push(Risk::ContentCredentials);
        }
        let is_made_wrong = |found: &[Range<usize>]| edits.iter().any(|gap| found.iter().any(|r| r.contains(gap)));
        for opaque in &self.opaque {
            let segment = opaque.segment;
            if self.segments.get(segment).map(|s| s.class) == Some(SegmentClass::Bound) {
                let moves = moves(segment);
                risks.push(Risk::Bound { segment, moves });
            } else if is_made_wrong(&opaque.inside) {
                risks.push(self.number_in(segment));
            }
            if is_made_wrong(&opaque.exif) {
                risks.push(Risk::PlaceInExif(segment));
            }
        }
        // Everything that EXIF defines counts from the block's own header. A maker note is the
        // maker's: it is not decoded, and no search can find its numbers, which may lead to any byte
        // of the note itself.
        let exif = || {
            self.segments
                .iter()
                .enumerate()
                .filter(|(_, s)| s.class == SegmentClass::Exif)
        };
        let note = self.more_note || self.exif.as_ref().is_some_and(ExifInfo::may_have_a_maker_note);
        if note && exif().any(|(k, _)| moves(k)) {
            risks.push(Risk::MakerNote);
        }
        // The index of further images counts their places from itself, and no writer corrects it:
        // what lies between it and the images may not change its length.
        let index = self.segments.iter().position(|s| s.class == SegmentClass::Mpf);
        let followed = self.mpf.iter().any(|entry| entry.item.is_some());
        if let Some(index) = index.filter(|_| followed)
            && edits.iter().any(|gap| *gap > index * 2 + 1)
        {
            risks.push(Risk::IndexMoves);
        }
        let not_followed = match self.count(SegmentClass::Mpf) {
            0 => None,
            1 if self.mpf.is_empty() => Some("cannot be read"),
            1 if self.mpf.iter().skip(1).any(|entry| entry.item.is_none()) => {
                Some("points to a place where no such picture is")
            }
            1 => None,
            _ => Some("is there more than once"),
        };
        risks.extend(not_followed.map(Risk::IndexNotFollowed));
        // What lies after the image, and what refers to it.
        let unknown = self.trailer.iter().find(|item| item.kind == TrailerKind::Unknown);
        risks.extend(unknown.map(|item| Risk::DataBehind(item.length)));
        // An image that the index does not list is found by reading on after the first image.
        // That is certain only where nothing else could hold its position: no maker note (and
        // no EXIF block of which that cannot be said), no segment of an unknown kind, no bytes
        // between the segments.
        let listed = |index: usize| self.mpf.iter().any(|entry| entry.item == Some(index));
        let opaque = self.has(SegmentClass::UnknownApp)
            || self.has(SegmentClass::Bound)
            || self.has(SegmentClass::Stray)
            || note
            || self.exif.as_ref().is_some_and(|e| !e.understood);
        let images = self.trailer.iter().enumerate();
        let mut images = images.filter(|(_, item)| item.kind == TrailerKind::Image);
        if opaque && images.any(|(index, _)| !listed(index)) {
            risks.push(Risk::ImageBehind);
        }
        risks.extend(self.trailer_referrers.iter().cloned().map(Risk::DataBehindReferred));
        risks
    }

    /// Why a write that changes `containers` cannot be verified for this file. It adds the
    /// operation-specific rules to [`JpegStructure::refusal`].
    pub fn refusal_for(&self, containers: &[Container]) -> Option<Refusal> {
        if let Some(refusal) = self.refusal() {
            return Some(refusal);
        }
        let unsupported = |reason: &str| {
            Some(Refusal::new(
                RefusalCode::UnsupportedProfile,
                format!("This photo is read-only for this edit: {reason}."),
            ))
        };
        if containers.contains(&Container::ItemProperties) {
            return unsupported(NO_ITEM_PROPERTIES);
        }
        // The edit moves what is behind it, as one whole. Several EXIF blocks are not one. (Each of the
        // containers changes the place of what is behind it by as much as its own length changes.)
        let of_exif = || {
            let exif = self
                .segments
                .iter()
                .enumerate()
                .filter(|(_, s)| s.class == SegmentClass::Exif);
            exif.map(|(k, _)| k)
        };
        let moves_some = |gap: &usize| {
            let moves = |segment: usize| *gap <= segment * 2;
            of_exif().any(moves) && !of_exif().all(moves)
        };
        if self.edit_gaps(containers).iter().any(moves_some) {
            return unsupported("it has more than one EXIF segment, and the edit would move some of them only");
        }
        // Which of them readers take the orientation from is not known.
        if containers.contains(&Container::Exif) && of_exif().count() > 1 {
            return unsupported("it has more than one EXIF segment");
        }
        if containers.contains(&Container::Iptc) {
            if self.photoshop_misfit {
                return unsupported("it has Photoshop segments that do not hold one list of image resources together");
            }
            // Several blocks are written as ExifTool writes them, each with the edit (SPEC.md §10.5), where
            // the text of each is UTF-8: what an older code page keeps, or what a block would declare,
            // is decided for one block.
            let texts = self.iptc_texts();
            let is_utf8 = |text: &IptcText| {
                matches!(
                    text,
                    IptcText::DeclaredUtf8 | IptcText::Ascii | IptcText::UndeclaredUtf8
                )
            };
            if texts.len() > IPTC_BLOCKS {
                return unsupported(&format!("it has more than {IPTC_BLOCKS} IPTC blocks"));
            }
            if texts.len() > 1 && !texts.iter().all(is_utf8) {
                return unsupported("it has more than one IPTC block, and the text of one of them is not UTF-8");
            }
            if self.iptc_text() == Some(IptcText::DeclaredUnknown) {
                return unsupported(
                    "its IPTC block declares a character set in which a plain letter may be another character",
                );
            }
        }
        None
    }

    /// Whether the IPTC block holds text beyond ASCII in a tag that these effects do not write: what
    /// it is in an older 8-bit code page, nobody says, so it must stay as it is.
    pub fn keeps_iptc_text_beyond_ascii(&self, effects: &[Effect]) -> bool {
        keeps_text_beyond_ascii(&self.photoshop, effects)
    }
}

/// [`JpegStructure::keeps_iptc_text_beyond_ascii`] of the lists of image resources of any photo.
pub(crate) fn keeps_text_beyond_ascii(lists: &[PhotoshopInfo], effects: &[Effect]) -> bool {
    let edited = |dataset: &(u8, u8)| {
        let mut tags = IPTC_TAGS.iter();
        let tag = tags.find(|(_, number)| *dataset == (EDITORIAL_RECORD, *number));
        tag.is_some_and(|(name, _)| {
            let mut iptc = effects.iter().filter(|e| e.container == Container::Iptc);
            iptc.any(|e| e.tag.name == *name)
        })
    };
    let mut beyond = lists.iter().flat_map(|p| &p.iptc_beyond_ascii);
    beyond.any(|dataset| !edited(dataset))
}

/// Compares a prepared file with its source (SPEC.md §9.3). `changed` are the metadata
/// containers the write footprint may change, create or remove. Returns what was violated; an
/// empty list means the structure is preserved.
pub fn compare(source: &JpegStructure, prepared: &JpegStructure, changed: &[Container]) -> Vec<String> {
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
    if source.decoding_sha256 != prepared.decoding_sha256 {
        violations.push("the picture data or a decoding table changed".to_string());
    }
    // The data after the image is the same, byte for byte, and each entry of the index still
    // leads to the same part of it. (That the prepared file's own structure holds together
    // was checked just above; the index segment itself is compared with the other segments.)
    if prepared.trailer_length != source.trailer_length || prepared.trailer_sha256 != source.trailer_sha256 {
        violations.push("the data after the picture data changed".to_string());
    }
    // An edit that makes the index lead elsewhere is announced as such ([`Risk::IndexMoves`]). Its
    // own entries stay, as its segment does (compared below). An entry that led to no image is
    // announced too ([`Risk::IndexNotFollowed`]), and may come to lead to one.
    let announced: HashSet<Risk> = source.risks_for(changed).into_iter().collect();
    let leads_elsewhere = |(before, after): (&MpEntry, &MpEntry)| before.item.is_some() && before.item != after.item;
    let index_changed =
        source.mpf.len() != prepared.mpf.len() || source.mpf.iter().zip(&prepared.mpf).any(leads_elsewhere);
    if index_changed && !announced.contains(&Risk::IndexMoves) {
        violations.push("the index of further pictures (MPF) no longer leads to the same pictures".to_string());
    }
    // Which list of image resources became which is told by their order, and the edit may have taken
    // one out, or cut it otherwise: the file is right when one of the ways to tell them explains it.
    let ways = list_pairs(source, prepared, changed).into_iter().map(|pairs| {
        let mut found = violations.clone();
        found.extend(compare_segments(source, prepared, changed, &announced, &pairs));
        found
    });
    ways.min_by_key(Vec::len).unwrap_or(violations)
}

/// What became of a list of image resources: its Photoshop segments in the source and in the prepared
/// file, as indexes into their segments.
#[derive(Clone)]
struct ListPair {
    old: Vec<usize>,
    new: Vec<usize>,
}

/// The ways to tell which Photoshop segments of a prepared file are those of which list of the source, by
/// their order. A list that no edit of the IPTC block may change has as many as it had. One that it may
/// change (that of the block, and those with a digest) has what is left in its place between the segments
/// that stay. Two of them are in one place only where the packet is all that lies between them; then each
/// share of what is left is a way. A source without a list has a new one.
fn list_pairs(source: &JpegStructure, prepared: &JpegStructure, changed: &[Container]) -> Vec<Vec<ListPair>> {
    // Each Photoshop segment, and its place: the number of segments in front of it that stay.
    let places = |s: &JpegStructure| -> Vec<(usize, usize)> {
        let (mut in_front, mut found) = (0, Vec::new());
        for (k, segment) in s.segments.iter().enumerate() {
            let class = segment.class;
            if class == SegmentClass::PhotoshopIrb {
                found.push((in_front, k));
            } else if !class.is_between() && !changed.iter().any(|c| c.class() == Some(class)) {
                in_front += 1;
            }
        }
        found
    };
    let (old, found) = (places(source), places(prepared));
    let indexes = |places: &[(usize, usize)]| -> Vec<usize> { places.iter().map(|(_, k)| *k).collect() };
    if source.photoshop.is_empty() {
        let (old, new) = (indexes(&old), indexes(&found));
        return vec![vec![ListPair { old, new }]];
    }
    // Each list with its place, how many segments it has, and whether an edit of the IPTC block may change it.
    let place_of = |list: &PhotoshopInfo| -> Option<usize> {
        let first = old.binary_search_by_key(list.segments.first()?, |(_, k)| *k).ok()?;
        old.get(first).map(|(place, _)| *place)
    };
    let lists = source.photoshop.iter().zip(source.lists_of_iptc());
    let lists: Vec<(usize, usize, bool)> = lists
        .map(|(list, is_edited)| (place_of(list).unwrap_or_default(), list.segments.len(), is_edited))
        .collect();
    let others = |lists: &[(usize, usize, bool)]| -> usize {
        let others = lists.iter().filter(|(_, _, is_edited)| !is_edited);
        others.map(|(_, segments, _)| segments).sum()
    };
    // How many segments each of those that it may change has now, in each way.
    let mut shares: Vec<Vec<usize>> = vec![Vec::new()];
    for here in lists.chunk_by(|one, next| one.0 == next.0) {
        let place = here.first().map_or(0, |(place, _, _)| *place);
        let there = found.partition_point(|(of, _)| *of <= place) - found.partition_point(|(of, _)| *of < place);
        let left = there.saturating_sub(others(here));
        let edited = here.iter().filter(|(_, _, is_edited)| *is_edited).count();
        // (There is one packet, and so one place with two of them.)
        let first = match edited > 1 && shares.len() == 1 {
            true => 0..=left.min(PHOTOSHOP_SEGMENTS),
            false => left..=left,
        };
        let with = |front: &Vec<usize>| -> Vec<Vec<usize>> {
            let of_here = |share: usize| [share, left - share].into_iter().take(edited);
            let all = first.clone().map(|share| front.iter().copied().chain(of_here(share)));
            all.map(Iterator::collect).collect()
        };
        shares = shares.iter().flat_map(with).collect();
    }
    let left = found.len().saturating_sub(others(&lists));
    let way = |mut shares: Vec<usize>| {
        // The last one has all that is left, wherever it is: that it is elsewhere is found.
        if let Some((last, front)) = shares.split_last_mut() {
            *last = left.saturating_sub(front.iter().sum());
        }
        // A segment that is left over is of no list, and is compared as every other segment.
        let mut rest = found.as_slice();
        let mut shares = shares.into_iter();
        let pair = |(list, (_, segments, is_edited)): (&PhotoshopInfo, &(usize, usize, bool))| {
            let count = match is_edited {
                true => shares.next().unwrap_or_default(),
                false => *segments,
            };
            let (own, behind) = rest.split_at(count.min(rest.len()));
            rest = behind;
            let (old, new) = (list.segments.clone(), indexes(own));
            ListPair { old, new }
        };
        source.photoshop.iter().zip(&lists).map(pair).collect()
    };
    shares.into_iter().map(way).collect()
}

/// A container that an edit may change and did: its class, and which list of image resources it is.
type Own = (SegmentClass, usize);

/// The comparison of the segments ([`compare`]), with the lists of image resources told by `pairs`.
fn compare_segments(
    source: &JpegStructure,
    prepared: &JpegStructure,
    changed: &[Container],
    announced: &HashSet<Risk>,
    pairs: &[ListPair],
) -> Vec<String> {
    let mut violations = Vec::new();
    let hashes = |s: &JpegStructure, places: &[usize]| -> Vec<String> {
        let segments = places.iter().filter_map(|k| s.segments.get(*k));
        segments.map(|s| s.sha256.clone()).collect()
    };
    // Only what the edit may change and did: where it left a container as it is, its segments are
    // compared as all others.
    let is_edited = |class: SegmentClass| {
        let of_class = |container: &Container| container.class() == Some(class);
        changed.iter().any(of_class) && source.bytes_of(class) != prepared.bytes_of(class)
    };
    let of_iptc = source.lists_of_iptc();
    let photoshop_is_edited = is_edited(SegmentClass::PhotoshopIrb);
    let lists = pairs.iter().enumerate().filter(|(list, pair)| {
        // A photo without a list gets one.
        let may_change = photoshop_is_edited && of_iptc.get(*list).copied().unwrap_or(of_iptc.is_empty());
        may_change && hashes(source, &pair.old) != hashes(prepared, &pair.new)
    });
    let edited_lists: Vec<(usize, &ListPair)> = lists.collect();
    let owns = |s: &JpegStructure, is_source: bool| -> Vec<Option<Own>> {
        let own = |(k, segment): (usize, &Segment)| match segment.class {
            SegmentClass::PhotoshopIrb => edited_lists.iter().find_map(|(list, pair)| {
                let places = if is_source { &pair.old } else { &pair.new };
                places.contains(&k).then_some((segment.class, *list))
            }),
            class => is_edited(class).then_some((class, 0)),
        };
        s.segments.iter().enumerate().map(own).collect()
    };
    let (old_owns, new_owns) = (owns(source, true), owns(prepared, false));
    // Everything outside the footprint: the same segments, with the same bytes, in the same order,
    // and the same bytes between them. Where there are such, or several lists of image resources, a
    // container that is in both files does not change its place among them either.
    let has_between = source.segments.iter().any(|seg| seg.class.is_between());
    let stays = |own: &Own| {
        let is_there = |owns: &[Option<Own>]| owns.contains(&Some(*own));
        (has_between || pairs.len() > 1) && is_there(&old_owns) && is_there(&new_owns)
    };
    let kept = |s: &JpegStructure, owns: &[Option<Own>]| -> Vec<(u8, SegmentClass, String, u64)> {
        let mut kept: Vec<(u8, SegmentClass, String, u64)> = Vec::new();
        let mut placed: HashSet<Own> = HashSet::new();
        for (seg, own) in s.segments.iter().zip(owns) {
            let is_free = own.is_some();
            // The parts of a list of image resources that is split are one container, where the first is.
            if own.is_some_and(|own| !(stays(&own) && placed.insert(own))) {
                continue;
            }
            // Where a container goes, what was in front of it and what was behind it come together.
            // Fill bytes in front of stray bytes would be a marker: those of the container go with it.
            let is_in_front = |last: &mut (u8, SegmentClass, String, u64)| last.1 == SegmentClass::Fill;
            if seg.class == SegmentClass::Stray {
                kept.pop_if(is_in_front);
            }
            match kept.last_mut() {
                Some((_, class, _, length)) if seg.class.is_between() && *class == seg.class => *length += seg.length,
                // All fill bytes are alike, and the stray bytes have a hash of their own.
                _ if seg.class.is_between() => kept.push((seg.marker, seg.class, String::new(), seg.length)),
                _ if is_free => kept.push((seg.marker, seg.class, String::new(), 0)),
                _ => kept.push((seg.marker, seg.class, seg.sha256.clone(), seg.length)),
            }
        }
        kept
    };
    if kept(source, &old_owns) != kept(prepared, &new_owns) || source.stray_sha256 != prepared.stray_sha256 {
        violations.push("a segment outside the edit was changed, added, removed or reordered".to_string());
    }
    // Stray bytes may be what the length of their segment left out, so a container that the edit
    // makes is not put between the two.
    let is_put_between = |pair: &[Segment]| match pair {
        [front, stray] => {
            let is_made = is_edited(front.class) && !source.has(front.class);
            stray.class == SegmentClass::Stray && is_made
        }
        _ => false,
    };
    if prepared.segments.windows(2).any(is_put_between) {
        violations.push("a metadata segment was put between a segment and the bytes that follow it".to_string());
    }
    // The packet is free to change, and not to change places with its extended segments.
    let order = |s: &JpegStructure| -> Vec<SegmentClass> {
        let classes = s.segments.iter().map(|seg| seg.class);
        classes
            .filter(|class| matches!(class, SegmentClass::Xmp | SegmentClass::ExtendedXmp))
            .collect()
    };
    if source.has(SegmentClass::ExtendedXmp) && order(source) != order(prepared) {
        violations.push("the XMP packet is not where it was between its extended segments".to_string());
    }
    for class in [SegmentClass::Exif, SegmentClass::Xmp] {
        if is_edited(class) && prepared.count(class) > 1 {
            violations.push(format!("the prepared file has more than one {class:?} segment"));
        }
    }
    // A list of image resources may be longer than a segment. (One that is split and not changed stays
    // split as it is.)
    if !edited_lists
        .iter()
        .all(|(_, pair)| prepared.is_cut_where_full(&pair.new))
    {
        violations.push("the Photoshop data is not in full segments directly behind each other".to_string());
    }
    // A list of image resources stays between the same other segments; one that was split is
    // where the first part of it was.
    let in_front = |s: &JpegStructure, owns: &[Option<Own>], first: usize| {
        let segments = s.segments.iter().zip(owns).take(first);
        segments
            .filter(|(s, own)| own.is_none() && !s.class.is_between())
            .count()
    };
    let is_moved = |pair: &ListPair| match (pair.old.first(), pair.new.first()) {
        (Some(old), Some(new)) => in_front(source, &old_owns, *old) != in_front(prepared, &new_owns, *new),
        _ => false,
    };
    if edited_lists.iter().any(|(_, pair)| is_moved(pair)) {
        violations.push("the Photoshop segment is not where it was".to_string());
    }
    // Lists that a container lay between, which went, are one list then, and must hold one together.
    if prepared.photoshop_misfit && !source.photoshop_misfit {
        violations.push("Photoshop segments that came together do not hold one list of image resources".to_string());
    }
    // A number in a segment that the inspector does not read, or in the EXIF block, may be made
    // wrong only where that was announced: by what really changed its length here, and not by
    // what was planned. (Where the other segments are not the same ones, that is a violation
    // already.)
    let (edits, moved) = changed_gaps((source, &old_owns), (prepared, &new_owns)).unwrap_or_default();
    let is_announced = |risk: Risk| announced.contains(&risk);
    for opaque in &source.opaque {
        let is_made_wrong = |found: &[Range<usize>]| {
            let is_in = |gaps: &Range<usize>| found.iter().any(|r| r.start < gaps.end && gaps.start < r.end);
            edits.iter().any(is_in)
        };
        let segment = opaque.segment;
        let class = source.segments.get(segment).map(|s| s.class);
        if class == Some(SegmentClass::Bound) {
            if moved.contains(&segment) && !is_announced(Risk::Bound { segment, moves: true }) {
                violations.push("a SPIFF, SEAL or SCALADO segment moved".to_string());
            }
        } else if is_made_wrong(&opaque.inside) && !is_announced(source.number_in(segment)) {
            violations.push("a segment of an unknown kind moved, and a number in it may be wrong now".to_string());
        }
        if is_made_wrong(&opaque.exif) && !is_announced(Risk::PlaceInExif(segment)) {
            violations.push("a camera segment moved, and the EXIF block may hold its position".to_string());
        }
    }
    // Inside the Photoshop segments only the IPTC block and its digest may change.
    if changed.contains(&Container::Iptc) {
        fn others(s: &JpegStructure) -> Vec<&Resource> {
            let resources = s.photoshop.iter().flat_map(|list| &list.resources);
            resources
                .filter(|r| ![IPTC_BLOCK, IPTC_DIGEST].contains(&r.id))
                .collect()
        }
        if others(source) != others(prepared) {
            violations.push("a Photoshop resource other than the IPTC block and its digest changed".to_string());
        }
    }
    // A rewritten EXIF block must keep its MakerNote where it was, with the same bytes: maker
    // notes hold offsets that FastTagger cannot check (SPEC.md §9.3).
    if changed.contains(&Container::Exif) {
        let note = |s: &JpegStructure| s.exif.as_ref().and_then(|e| e.maker_note.clone());
        if note(source).is_some() && note(source) != note(prepared) {
            violations.push("the EXIF maker note moved or changed".to_string());
        }
    }
    // Nor may a block that may have one be at another place in the file, if that was not announced.
    let note = source.more_note || source.exif.as_ref().is_some_and(ExifInfo::may_have_a_maker_note);
    if note && exif_places(source) != exif_places(prepared) && !is_announced(Risk::MakerNote) {
        violations.push("the EXIF block moved, and it has a maker note".to_string());
    }
    violations
}

/// Where a prepared file has another length than its source, as gaps ([`Opaque`]) of the source, and
/// which segments of the source are at another place. Each file comes with its containers that changed.
/// `None` when the other segments are not the same ones, so that nothing can be said.
fn changed_gaps(
    (source, old_owns): (&JpegStructure, &[Option<Own>]),
    (prepared, new_owns): (&JpegStructure, &[Option<Own>]),
) -> Option<(Vec<Range<usize>>, HashSet<usize>)> {
    let (mut edits, mut moved) = (Vec::new(), HashSet::new());
    // Nothing counts from fill bytes or leads to them, and they are not searched.
    fn followed<'s>(
        structure: &'s JpegStructure,
        owns: &'s [Option<Own>],
    ) -> impl Iterator<Item = (usize, &'s Segment)> {
        let segments = structure.segments.iter().enumerate().zip(owns);
        let others = segments.filter(|((_, s), own)| own.is_none() && s.class != SegmentClass::Fill);
        others.map(|(segment, _)| segment)
    }
    let mut others = followed(prepared, new_owns).map(|(_, segment)| segment);
    // What is left of a stretch of stray bytes: where a container went, two became one.
    let mut left: Option<(u64, u64)> = None;
    // How far the last segment moved, and the first gap behind it.
    let (mut by, mut behind) = (0, 0);
    let place = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
    for (k, segment) in followed(source, old_owns) {
        let offset = if segment.class == SegmentClass::Stray {
            let (offset, length) = match left.take() {
                Some(stretch) => stretch,
                None => {
                    let stretch = others.next().filter(|s| s.class == SegmentClass::Stray)?;
                    (stretch.offset, stretch.length)
                }
            };
            let more = length.checked_sub(segment.length)?;
            left = (more > 0).then_some((offset + segment.length, more));
            offset
        } else {
            others.next().filter(|other| other.sha256 == segment.sha256)?.offset
        };
        let now = place(offset).saturating_sub(place(segment.offset));
        if now != by {
            edits.push(behind..k * 2 + 1);
        }
        if now != 0 {
            moved.insert(k);
        }
        (by, behind) = (now, k * 2 + 2);
    }
    let end = |s: &JpegStructure| place(s.file_length.saturating_sub(s.trailer_length));
    if end(prepared).saturating_sub(end(source)) != by {
        edits.push(behind..source.segments.len() * 2 + 1);
    }
    (left.is_none() && others.next().is_none()).then_some((edits, moved))
}

/// Where the EXIF segments of a file are.
fn exif_places(structure: &JpegStructure) -> Vec<u64> {
    let exif = structure.segments.iter().filter(|s| s.class == SegmentClass::Exif);
    exif.map(|segment| segment.offset).collect()
}

/// How many bytes further back a part of a photo starts in its prepared file (fewer than 0: further
/// to the front). A tag that gives a position of that part must have moved by exactly as much
/// (`plan::verify_snapshot`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Moves {
    /// The EXIF block; 0 where the two files do not have one each. Where there are several, how far
    /// all of them moved; 0 where they did not move by the same.
    pub exif: i64,
    /// The places of further images that the index (MPF) gives, as a reader of it shows them: they
    /// are counted from the index, and move with it. Where the index still leads to its images, that is
    /// how far the images moved ([`Moves::trailer`]). 0 where there is not one index in each file.
    pub images: i64,
    /// The data after the end of the first image.
    pub trailer: i64,
}

/// Measures how far the parts of a photo moved.
pub fn moves(source: &JpegStructure, prepared: &JpegStructure) -> Moves {
    let between = |before: u64, after: u64| {
        let place = |at: u64| i64::try_from(at).unwrap_or(i64::MAX);
        place(after).saturating_sub(place(before))
    };
    let trailer = |s: &JpegStructure| s.file_length.saturating_sub(s.trailer_length);
    let one_of = |class: SegmentClass| {
        let place = |s: &JpegStructure| {
            let mut of_class = s.segments.iter().filter(|seg| seg.class == class).map(|seg| seg.offset);
            of_class.next().filter(|_| of_class.next().is_none())
        };
        place(source)
            .zip(place(prepared))
            .map_or(0, |(before, after)| between(before, after))
    };
    let (before, after) = (exif_places(source), exif_places(prepared));
    let shifts: HashSet<i64> = before.iter().zip(&after).map(|(b, a)| between(*b, *a)).collect();
    let exif = match (before.len() == after.len(), shifts.len()) {
        (true, 1) => shifts.into_iter().next().unwrap_or(0),
        _ => 0,
    };
    Moves {
        exif,
        images: one_of(SegmentClass::Mpf),
        trailer: between(trailer(source), trailer(prepared)),
    }
}

// ---------------------------------------------------------------------------------------------
// Inside the rewritten containers (SPEC.md §9.3)

/// The IPTC tags that FastTagger writes, with their dataset numbers. They are all of record 2.
const IPTC_TAGS: &[(&str, u8)] = &[
    ("ObjectName", 5),
    ("Keywords", 25),
    ("By-line", 80),
    ("City", 90),
    ("Country-PrimaryLocationName", 101),
    ("Headline", 105),
    ("CopyrightNotice", 116),
    ("Caption-Abstract", 120),
];

const EDITORIAL_RECORD: u8 = 2;

/// The one dataset of a later record that holds text.
const PICTURE_NUMBER: (u8, u8) = (3, 10);

/// The value of the version dataset of a record that FastTagger creates.
const RECORD_VERSION: &[u8] = &[0, 4];

const DUBLIN_CORE: &str = "http://purl.org/dc/elements/1.1/";
const LIGHTROOM: &str = "http://ns.adobe.com/lightroom/1.0/";
const PHOTOSHOP: &str = "http://ns.adobe.com/photoshop/1.0/";
const XMP_BASIC: &str = "http://ns.adobe.com/xap/1.0/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const META: &str = "adobe:ns:meta/";
const XMP_NOTE: &str = "http://ns.adobe.com/xmp/note/";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

/// The XMP tags that FastTagger writes: the group and the name of the tag, the namespace and the
/// name of the property, and the container of a new one that is not a single text (SPEC.md §10.6).
const XMP_TAGS: &[(&str, &str, &str, &str, &str)] = &[
    ("XMP-dc", "Subject", DUBLIN_CORE, "subject", "Bag"),
    ("XMP-dc", "Title", DUBLIN_CORE, "title", "Alt"),
    ("XMP-dc", "Description", DUBLIN_CORE, "description", "Alt"),
    ("XMP-dc", "Rights", DUBLIN_CORE, "rights", "Alt"),
    ("XMP-dc", "Creator", DUBLIN_CORE, "creator", "Seq"),
    ("XMP-lr", "HierarchicalSubject", LIGHTROOM, "hierarchicalSubject", "Bag"),
    ("XMP-photoshop", "City", PHOTOSHOP, "City", ""),
    ("XMP-photoshop", "Country", PHOTOSHOP, "Country", ""),
    ("XMP-photoshop", "Headline", PHOTOSHOP, "Headline", ""),
    ("XMP-xmp", "Rating", XMP_BASIC, "Rating", ""),
];

/// Compares the inside of the metadata containers of a prepared file with the source (SPEC.md §9.3
/// "Inside the rewritten containers"), for a writer that edits containers in place. It adds
/// to [`compare`], which leaves the containers of the footprint out:
///
/// - the **Photoshop segments**: every image resource outside the footprint is the same, byte for
///   byte, in its list and in its order; in the IPTC block every dataset outside the footprint too;
///   the planned values are there; the block and its digest are in the lists that they were in, a new
///   block in the first one, and a new digest in the list with the block; the digest, where the
///   footprint renews it, is the digest of the block that is there; and of the side effects only
///   those of the footprint: the declaration of UTF-8, and the version of a record that is new;
/// - the **XMP packet**: what is outside of the edited properties is the same, byte for byte, so
///   its XML tree is the same node by node, with its comments and its white space; an edited
///   property holds exactly the planned values, and nothing else of it changed (its container, its
///   qualifiers, its other languages and the items that stay). Only for new properties, and with
///   nothing else between the tags, an empty-element tag of a description may become two tags, and
///   a packet without a description may get one, about nothing but the photo.
///
/// `source` and `prepared` are each the structure of a photo and the bytes that it was read from.
/// Returns what was violated, naming tags and containers and never values.
pub fn compare_inside(
    source: (&JpegStructure, &[u8]),
    prepared: (&JpegStructure, &[u8]),
    footprint: &Footprint,
) -> Vec<String> {
    let mut violations = Vec::new();
    let effects_in = |container| -> Vec<&Effect> {
        let effects = footprint.effects.iter();
        effects.filter(|effect| effect.container == container).collect()
    };
    // Where nothing is planned and no byte of such a segment differs, there is nothing to understand:
    // not even that there are several of them.
    let is_same = |class: SegmentClass| source.0.bytes_of(class) == prepared.0.bytes_of(class);
    let exif = effects_in(Container::Exif);
    if !exif.is_empty() || !is_same(SegmentClass::Exif) {
        let block = |photo| match contents(photo, SegmentClass::Exif, EXIF_HEADER)?.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(*one)),
            _ => Err("there is more than one"),
        };
        match (block(source), block(prepared)) {
            (Ok(before), Ok(after)) => violations.extend(compare_exif(before, after, &exif)),
            (Err(why), _) | (_, Err(why)) => violations.push(format!("the EXIF block cannot be compared: {why}")),
        }
    }
    let iptc = effects_in(Container::Iptc);
    if !iptc.is_empty() || footprint.renew_digest || !is_same(SegmentClass::PhotoshopIrb) {
        violations.extend(compare_lists(source, prepared, &iptc, footprint));
    }
    let xmp = effects_in(Container::Xmp);
    match (xmp_packet(source), xmp_packet(prepared)) {
        _ if xmp.is_empty() && is_same(SegmentClass::Xmp) => {}
        (Ok(before), Ok(after)) => violations.extend(compare_xmp(before, after, &xmp)),
        (Err(why), _) | (_, Err(why)) => violations.push(format!("the XMP packet cannot be compared: {why}")),
    }
    if !xmp.is_empty() {
        violations.extend(compare_extended(source, prepared, &xmp));
    }
    violations.extend(effects_in(Container::ItemProperties).into_iter().map(not_checkable));
    violations
}

/// What an XMP edit must not do where the XMP continues in extended segments (SPEC.md §10.6): the
/// extended part is the same before and after, and holds no property of the edit, under its name or
/// under the same name in other capitals.
fn compare_extended(
    source: (&JpegStructure, &[u8]),
    prepared: (&JpegStructure, &[u8]),
    effects: &[&Effect],
) -> Vec<String> {
    let (before, after) = (extended_xmp(source.0, source.1), extended_xmp(prepared.0, prepared.1));
    let (before, after) = match (before, after) {
        (Ok(before), Ok(after)) => (before.concat(), after.concat()),
        (Err(why), _) | (_, Err(why)) => {
            return vec![format!("the extended part of the XMP cannot be compared: {why}")];
        }
    };
    if before != after {
        return vec!["the extended part of the XMP changed".to_string()];
    }
    if before.is_empty() {
        return Vec::new();
    }
    let xml = std::str::from_utf8(&before).ok().and_then(Xml::parse);
    let Some(names) = xml.as_ref().and_then(Xml::property_names) else {
        return vec!["the extended part of the XMP cannot be compared: it is not understood".to_string()];
    };
    let held = effects.iter().filter(|effect| {
        let mut tags = XMP_TAGS
            .iter()
            .filter(|tag| tag.0 == effect.tag.group && tag.1 == effect.tag.name);
        tags.any(|(_, _, namespace, local, _)| {
            let is_it = |(n, l): &&XmlName<'_>| n == namespace && l.eq_ignore_ascii_case(local);
            names.iter().any(is_it)
        })
    });
    held.map(|effect| format!("{} is in the extended part of the XMP too", effect.tag))
        .collect()
}

/// The EXIF tags that FastTagger writes, with their directory and number: the orientation alone.
const EXIF_TAGS: &[(&str, &str, u16)] = &[("IFD0", "Orientation", 0x0112)];

/// The first directory of a TIFF block, as the comparison reads it.
struct FirstDirectory<'a> {
    little: bool,
    /// Where it starts, from the TIFF header.
    at: usize,
    /// Its entries, of 12 bytes each.
    entries: Vec<&'a [u8]>,
    /// Where the next directory is, as stored.
    next: &'a [u8],
    /// Where it ends.
    end: usize,
}

impl FirstDirectory<'_> {
    fn number(&self, bytes: &[u8]) -> u32 {
        let read = |b: &[u8], at: usize| u32::from(b.get(at).copied().unwrap_or(0));
        let pair = |b: &[u8]| match self.little {
            true => read(b, 0) | read(b, 1) << 8,
            false => read(b, 0) << 8 | read(b, 1),
        };
        match bytes.len() {
            2 => pair(bytes),
            _ => match self.little {
                true => pair(bytes) | pair(bytes.get(2..).unwrap_or(&[])) << 16,
                false => pair(bytes) << 16 | pair(bytes.get(2..).unwrap_or(&[])),
            },
        }
    }

    /// The entries of the orientation, by their places.
    fn orientations(&self) -> Vec<usize> {
        let is_it = |entry: &&[u8]| self.number(entry.get(..2).unwrap_or(&[])) == u32::from(EXIF_TAGS[0].2);
        let found = self.entries.iter().enumerate().filter(|(_, entry)| is_it(entry));
        found.map(|(place, _)| place).collect()
    }
}

fn first_directory(block: &[u8]) -> Option<FirstDirectory<'_>> {
    let little = match block.get(..4)? {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return None,
    };
    let mut directory = FirstDirectory {
        little,
        at: 0,
        entries: Vec::new(),
        next: &[],
        end: 0,
    };
    directory.at = usize::try_from(directory.number(block.get(4..8)?)).ok()?;
    let count = usize::try_from(directory.number(block.get(directory.at..directory.at.checked_add(2)?)?)).ok()?;
    if count > IFD_ENTRIES || directory.at < 8 {
        return None;
    }
    let entries = directory.at + 2;
    directory.entries = block.get(entries..entries + count * 12)?.chunks(12).collect();
    directory.end = entries + count * 12 + 4;
    directory.next = block.get(directory.end - 4..directory.end)?;
    Some(directory)
}

/// Compares the EXIF block of a prepared file with the source's (SPEC.md §9.3), as TIFF blocks behind
/// their identifier, `None` where there is none. Only the orientation of IFD0 is written, with the planned
/// value, as one number of 16 bits, once. Everything else stays: where IFD0 had the orientation, every byte but
/// the two of its value; where it had none, every byte, and behind them is a copy of IFD0 with the orientation
/// as one more entry, with nothing else, which the header leads to; where there was no block, the new one is
/// IFD0 with the orientation alone. Nothing planned means the same bytes.
pub(crate) fn compare_exif(before: Option<&[u8]>, after: Option<&[u8]>, effects: &[&Effect]) -> Vec<String> {
    let mut planned = None;
    for effect in effects {
        let known = EXIF_TAGS
            .iter()
            .any(|(group, name, _)| effect.tag == TagId::new(group, name));
        let value = match effect.value.as_deref() {
            Some([one]) => one.parse::<u16>().ok(),
            _ => None,
        };
        match (known, value) {
            (true, Some(value)) if planned.is_none() => planned = Some(value),
            _ => return vec![not_checkable(effect)],
        }
    }
    let violation = |what: &str| vec![format!("the EXIF block {what}")];
    let Some(value) = planned else {
        return match before == after {
            true => Vec::new(),
            false => violation("changed, and the edit is not about it"),
        };
    };
    let Some(after) = after else {
        return violation("is gone");
    };
    let Some(new) = first_directory(after) else {
        return violation("cannot be read to the end of its first directory");
    };
    // The rest of the value field of a new entry is zero (TIFF 6.0); of one that was there, it stays.
    let at_planned = |entry: &[u8]| {
        let part = |range: Range<usize>| new.number(entry.get(range).unwrap_or(&[]));
        let empty = entry.get(10..) == Some(&[0, 0]) || before.is_some_and(|b| b.len() == after.len());
        part(2..4) == 3 && part(4..8) == 1 && part(8..10) == u32::from(value) && empty
    };
    let [orientation] = new.orientations()[..] else {
        return violation("does not hold the orientation exactly once");
    };
    if !at_planned(new.entries[orientation]) {
        return violation("does not hold the planned orientation as one number of 16 bits");
    }
    let Some(before) = before else {
        // A new one.
        let alone = new.entries.len() == 1 && new.next == [0; 4] && new.end == after.len();
        return match alone {
            true => Vec::new(),
            false => violation("that is new holds more than the orientation"),
        };
    };
    let Some(old) = first_directory(before) else {
        return violation("of the photo cannot be read to the end of its first directory");
    };
    if old.little != new.little {
        return violation("has another byte order");
    }
    match old.orientations()[..] {
        // Changed in place: the two bytes of the value, and nothing else.
        [place] if after.len() == before.len() => {
            let value_at = old.at + 2 + place * 12 + 8;
            let differs = before
                .iter()
                .zip(after)
                .enumerate()
                .any(|(at, (b, a))| b != a && !(value_at..value_at + 2).contains(&at));
            match differs || new.at != old.at {
                true => violation("changed outside the value of the orientation"),
                false => Vec::new(),
            }
        }
        [] if after.len() > before.len() => {
            let kept = after.get(..4) == before.get(..4) && after.get(8..before.len()) == before.get(8..);
            let gap = after.get(before.len()..new.at).unwrap_or(&[1]);
            let behind = new.at >= before.len() && new.at % 2 == 0 && gap.len() <= 1 && gap.iter().all(|b| *b == 0);
            let mut entries = new.entries.clone();
            entries.remove(orientation);
            let copy = entries == old.entries && new.next == old.next && new.end == after.len();
            match (kept, behind && copy) {
                (false, _) => violation("changed in front of the copy of its first directory"),
                (true, false) => {
                    violation("does not end with a copy of its first directory with the orientation added")
                }
                (true, true) => Vec::new(),
            }
        }
        _ => violation("changed otherwise than by the orientation of its first directory"),
    }
}

pub(crate) fn not_checkable(effect: &Effect) -> String {
    format!("the tag {} cannot be checked inside its container", effect.tag)
}

/// The contents of the segments of a class, behind their header.
fn contents<'a>(
    (structure, bytes): (&JpegStructure, &'a [u8]),
    class: SegmentClass,
    header: &[u8],
) -> std::result::Result<Vec<&'a [u8]>, &'static str> {
    let segments = structure.segments.iter().filter(|s| s.class == class);
    segments.map(|segment| content_of(bytes, segment, header)).collect()
}

/// The content of one segment, behind its header.
fn content_of<'a>(bytes: &'a [u8], segment: &Segment, header: &[u8]) -> std::result::Result<&'a [u8], &'static str> {
    let whole = bytes.get(segment.offset as usize..(segment.offset + segment.length) as usize);
    // The marker and the length are in front of the header.
    let content = whole.and_then(|whole| whole.get(4..)?.strip_prefix(header));
    content.ok_or("the segment is not where the structure says it is")
}

/// The XMP packet, or `None` when there is none.
fn xmp_packet<'a>(photo: (&JpegStructure, &'a [u8])) -> std::result::Result<Option<&'a [u8]>, &'static str> {
    match contents(photo, SegmentClass::Xmp, XMP_HEADER)?.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        _ => Err("there is more than one"),
    }
}

/// The comparison of the lists of image resources of two photos (see [`compare_inside`]), each put
/// together from its Photoshop segments. Which of them became which is told as in [`compare`].
fn compare_lists(
    source: (&JpegStructure, &[u8]),
    prepared: (&JpegStructure, &[u8]),
    effects: &[&Effect],
    footprint: &Footprint,
) -> Vec<String> {
    if source.0.photoshop_misfit || prepared.0.photoshop_misfit {
        let why = "there is more than one list of image resources";
        return vec![format!("the Photoshop segment cannot be compared: {why}")];
    }
    let content = |photo: (&JpegStructure, &[u8]), places: &[usize]| -> std::result::Result<Vec<u8>, &'static str> {
        let segments = places.iter().filter_map(|k| photo.0.segments.get(*k));
        let contents = segments.map(|s| content_of(photo.1, s, PHOTOSHOP_HEADER));
        Ok(contents.collect::<std::result::Result<Vec<&[u8]>, _>>()?.concat())
    };
    let way = |pairs: Vec<ListPair>| {
        let mut lists = (Vec::new(), Vec::new());
        for pair in pairs {
            match (content(source, &pair.old), content(prepared, &pair.new)) {
                (Ok(before), Ok(after)) => {
                    lists.0.push(before);
                    lists.1.push(after);
                }
                (Err(why), _) | (_, Err(why)) => {
                    return vec![format!("the Photoshop segment cannot be compared: {why}")];
                }
            }
        }
        let before: Vec<&[u8]> = lists.0.iter().map(Vec::as_slice).collect();
        let after: Vec<&[u8]> = lists.1.iter().map(Vec::as_slice).collect();
        compare_photoshop(&before, &after, effects, footprint)
    };
    let changed = [&[Container::Iptc], footprint.containers.as_slice()].concat();
    let ways = list_pairs(source.0, prepared.0, &changed).into_iter().map(way);
    ways.min_by_key(Vec::len).unwrap_or_default()
}

/// The first element in which the two lists differ: the one of `before` that is missing or moved,
/// or the one of `after` that was not there.
fn first_difference<'l, T: PartialEq>(before: &'l [T], after: &'l [T]) -> Option<&'l T> {
    let same = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let (before, after) = (before.get(same..)?, after.get(same..)?);
    match (before.first(), after.first()) {
        (Some(old), Some(new)) => Some(if after.contains(old) { new } else { old }),
        (old, new) => old.or(new),
    }
}

/// The comparison of lists of image resources (see [`compare_inside`]), each with what became of it: an
/// empty one where it was not there, or is not there any more.
pub(crate) fn compare_photoshop(
    before: &[&[u8]],
    after: &[&[u8]],
    effects: &[&Effect],
    footprint: &Footprint,
) -> Vec<String> {
    fn resources<'a>(lists: &[&'a [u8]]) -> Option<Vec<Vec<ImageResource<'a>>>> {
        lists.iter().map(|list| image_resources(list)).collect()
    }
    let (Some(before), Some(after)) = (resources(before), resources(after)) else {
        return vec!["the Photoshop segment is not a list of image resources".to_string()];
    };
    // What the footprint may change, create or remove. Everything else is compared as a whole.
    let free = |id: u16| match id {
        IPTC_BLOCK => !effects.is_empty(),
        IPTC_DIGEST => footprint.renew_digest,
        _ => false,
    };
    /// The resources with this ID, each with the list that it is in and its place there.
    type Found<'l, 'a> = Vec<(usize, usize, &'l ImageResource<'a>)>;
    fn all<'l, 'a>(lists: &'l [Vec<ImageResource<'a>>], id: u16) -> Found<'l, 'a> {
        let resources = lists.iter().enumerate();
        let resources =
            resources.flat_map(|(list, resources)| resources.iter().enumerate().map(move |(at, r)| (list, at, r)));
        resources.filter(|(_, _, r)| r.id == id).collect()
    }
    let (old, new) = (all(&before, IPTC_BLOCK), all(&after, IPTC_BLOCK));
    if old.len() > IPTC_BLOCKS || new.len() > IPTC_BLOCKS {
        return vec![format!(
            "the Photoshop segment holds more than {IPTC_BLOCKS} IPTC blocks"
        )];
    }
    let mut violations = Vec::new();
    // Each block has the effects of the group that names it (one block mostly; SPEC.md §10.5). An
    // effect of a block that is not there cannot be checked.
    let of_block = |number: usize| -> Vec<&Effect> {
        let group = iptc_group(number);
        effects.iter().copied().filter(|e| e.tag.group == group).collect()
    };
    let blocks = old.len().max(1);
    let of_none = effects
        .iter()
        .filter(|e| !iptc_block(&e.tag.group).is_some_and(|n| n <= blocks));
    violations.extend(of_none.map(|effect| not_checkable(effect)));
    // Which block became which: one that the edit empties goes, each other is the next block of the
    // prepared photo, and a photo without one may get one.
    let mut news = new.iter().map(|(_, _, block)| *block);
    let mut pairs = Vec::new();
    let mut gone: HashSet<(usize, usize)> = HashSet::new();
    // Of several blocks that readers show, one with an envelope stays (as with ExifTool).
    let shown =
        |block: &&(usize, usize, &ImageResource<'_>)| iptc_datasets(block.2.data).is_some_and(|(d, _)| !d.is_empty());
    let several = old.iter().filter(shown).count() > 1;
    let removed = |block: &[u8], effects: &[&Effect]| {
        compare_iptc(Some(block), None, effects, footprint.declare_utf8, several).is_empty()
    };
    for (k, (list, at, block)) in old.iter().enumerate() {
        let effects = of_block(k + 1);
        let goes = free(IPTC_BLOCK) && removed(block.data, &effects);
        if goes {
            gone.insert((*list, *at));
        }
        pairs.push((Some(*block), if goes { None } else { news.next() }, effects));
    }
    if old.is_empty() {
        pairs.push((None, news.next(), of_block(1)));
    }
    let is_not_kept = |id: u16| {
        format!("the image resource {id:#06x} of the Photoshop segment changed, moved, or was added or removed")
    };
    if news.next().is_some() {
        violations.push(is_not_kept(IPTC_BLOCK));
    }
    // In their order: the resources outside the footprint with all their bytes, and of those in
    // it the ones that stay.
    let kept = |(list, resources): (usize, &Vec<ImageResource<'_>>),
                other: &[ImageResource<'_>],
                is_source: bool|
     -> Vec<(u16, Option<Vec<u8>>)> {
        let there = [IPTC_BLOCK, IPTC_DIGEST].map(|id| (id, other.iter().any(|o| o.id == id)));
        let resources = resources.iter().enumerate();
        let stays = resources.filter(|(at, r)| {
            (!free(r.id) || there.contains(&(r.id, true))) && !(is_source && gone.contains(&(list, *at)))
        });
        stays
            .map(|(_, r)| (r.id, (!free(r.id)).then(|| r.whole.to_vec())))
            .collect()
    };
    for (list, (old_list, new_list)) in before.iter().zip(&after).enumerate() {
        let (was, is) = (
            kept((list, old_list), new_list, true),
            kept((list, new_list), old_list, false),
        );
        if let Some((id, _)) = first_difference(&was, &is) {
            violations.push(is_not_kept(*id));
        }
    }
    // The lists that they are in: those that they were in, and of several digests each. A new block is in
    // the first list, and a new digest with the last block.
    let (was, is) = (all(&before, IPTC_DIGEST), all(&after, IPTC_DIGEST));
    let places = |found: &Found<'_, '_>| -> Vec<usize> { found.iter().map(|(list, _, _)| *list).collect() };
    let stay = old.iter().filter(|(list, at, _)| !gone.contains(&(*list, *at)));
    let stay: Vec<usize> = stay.map(|(list, _, _)| *list).collect();
    let behind_the_last: Vec<usize> = new.last().map(|(list, _, _)| *list).into_iter().collect();
    for (id, was, is, made) in [
        (
            IPTC_BLOCK,
            if old.is_empty() { Vec::new() } else { stay },
            places(&new),
            vec![0],
        ),
        (IPTC_DIGEST, places(&was), places(&is), behind_the_last),
    ] {
        let expected = if was.is_empty() { made } else { was };
        if free(id) && !is.is_empty() && is != expected {
            violations.push(is_not_kept(id));
        }
    }
    if free(IPTC_BLOCK) {
        for (old, new, effects) in &pairs {
            if !is_framed_as(*old, *new, IPTC_BLOCK) {
                violations.push("the image resource of the IPTC block is not made as it must be".to_string());
            }
            violations.extend(compare_iptc(
                old.map(|r| r.data),
                new.map(|r| r.data),
                effects,
                footprint.declare_utf8,
                several,
            ));
        }
    }
    if free(IPTC_DIGEST) {
        // Each of several, as the digest of the last block.
        let (was, is): (Vec<_>, Vec<_>) = (was.iter().map(|w| w.2).collect(), is.iter().map(|i| i.2).collect());
        let as_it_must_be = match (old.is_empty(), new.last()) {
            (_, Some((_, _, block))) => {
                let digest = Md5::digest(block.data);
                !is.is_empty() && is.iter().all(|r| r.data == &digest[..])
            }
            // The digest goes with its blocks, and stays where there never was one.
            (false, None) => is.is_empty(),
            (true, None) => was.iter().map(|r| r.whole).eq(is.iter().map(|r| r.whole)),
        };
        let mut made_from = was.iter().copied();
        let is_framed = |r: &&ImageResource<'_>| is_framed_as(made_from.next(), Some(r), IPTC_DIGEST);
        if !as_it_must_be || !is.iter().all(is_framed) {
            violations.push("the IPTC digest is not the digest of the IPTC block that is there".to_string());
        }
    }
    violations
}

/// Whether a resource that was edited or created has the head of the one it was made from, and
/// the padding that its length asks for.
fn is_framed_as(old: Option<&ImageResource<'_>>, new: Option<&ImageResource<'_>>, id: u16) -> bool {
    let Some(new) = new else { return true };
    let [high, low] = id.to_be_bytes();
    let plain = [b'8', b'B', b'I', b'M', high, low, 0, 0];
    let (head, padding) = match old {
        Some(old) if old.data == new.data => (old.head, old.padding),
        Some(old) => (old.head, &[0][..new.data.len() % 2]),
        None => (&plain[..], &[0][..new.data.len() % 2]),
    };
    new.head == head && new.padding == padding
}

/// The bytes of a new value in a block whose text is not UTF-8, where every character of it has a
/// known code there.
fn known_code(text: IptcText, value: &str) -> Option<Vec<u8>> {
    let code = |c: char| match (text, u8::try_from(c)) {
        (IptcText::DeclaredUnknown, _) => None,
        (_, Ok(byte)) if byte.is_ascii() => Some(byte),
        (IptcText::DeclaredLatin1, Ok(byte @ 0xa0..)) => Some(byte),
        _ => None,
    };
    value.chars().map(code).collect()
}

/// The bytes that a tag held as this value, which is what the reader showed of one of its datasets
/// (`before`, one value for each). `None` where nothing was shown so, or where one value was shown of
/// two datasets with other bytes.
fn held_code(before: &[String], held: &[Vec<u8>], value: &str) -> Option<Vec<u8>> {
    if before.len() != held.len() {
        return None;
    }
    let mut shown_so = before.iter().zip(held).filter(|(shown, _)| *shown == value);
    let (_, bytes) = shown_so.next()?;
    shown_so.all(|(_, other)| other == bytes).then(|| bytes.clone())
}

/// The comparison of an IPTC block with what became of it: `None` where it is not there (any more).
/// `several`: the photo has more than one block with datasets, so one with an envelope does not go.
fn compare_iptc(
    before: Option<&[u8]>,
    after: Option<&[u8]>,
    effects: &[&Effect],
    declare_utf8: bool,
    several: bool,
) -> Vec<String> {
    let (Some((old, old_zeros)), Some((new, new_zeros))) = (
        iptc_datasets(before.unwrap_or(&[])),
        iptc_datasets(after.unwrap_or(&[])),
    ) else {
        return vec!["the IPTC block is not a list of datasets".to_string()];
    };
    let mut violations = Vec::new();
    let mut edited: Vec<(u8, u8)> = Vec::new();
    let mut changed = false;
    let was = iptc_text(&old);
    for effect in effects {
        let number = IPTC_TAGS.iter().find(|(name, _)| *name == effect.tag.name);
        let Some((_, number)) = number.filter(|_| iptc_block(&effect.tag.group).is_some()) else {
            violations.push(not_checkable(effect));
            continue;
        };
        let dataset = (EDITORIAL_RECORD, *number);
        let values = |list: &[IptcDataset<'_>]| -> Vec<Vec<u8>> {
            let of_tag = list.iter().filter(|d| (d.record, d.number) == dataset);
            of_tag.map(|d| d.value.to_vec()).collect()
        };
        let (held, is) = (values(&old), values(&new));
        let planned = effect.value.iter().flatten();
        let planned: Option<Vec<Vec<u8>>> = match was {
            IptcText::DeclaredUtf8 | IptcText::Ascii | IptcText::UndeclaredUtf8 => {
                Some(planned.map(|item| item.as_bytes().to_vec()).collect())
            }
            // All text of unknown characters goes, so the block becomes one that declares UTF-8.
            IptcText::Legacy8Bit if declare_utf8 => Some(planned.map(|item| item.as_bytes().to_vec()).collect()),
            // New are only characters whose code is known. What the tag held stays as it was.
            text => {
                let before = effect.before.as_deref().unwrap_or(&[]);
                planned
                    .map(|item| known_code(text, item).or_else(|| held_code(before, &held, item)))
                    .collect()
            }
        };
        if planned.as_ref() != Some(&is) {
            violations.push(format!(
                "the IPTC block does not hold the planned values of {}",
                effect.tag
            ));
        }
        changed |= held != is;
        edited.push(dataset);
    }
    let outside = |d: &&IptcDataset<'_>| !edited.contains(&(d.record, d.number));
    let name = |(record, number): (u8, u8)| format!("the IPTC dataset {record}:{number}");
    if changed && was == IptcText::Legacy8Bit && after.is_some() {
        if !declare_utf8 && iptc_text(&new) != was {
            violations.push("the text of the IPTC block would be read in another character set".to_string());
        }
        if declare_utf8 && old.iter().filter(outside).any(IptcDataset::is_beyond_ascii) {
            violations.push("the IPTC block would declare that text in an older code page is UTF-8".to_string());
        }
    }

    if after.is_none() {
        // The block goes with its last tag: nothing else is in it but what says nothing alone. Of several,
        // an envelope says that the block is there.
        let says_nothing = |d: &IptcDataset<'_>| match (d.record, d.number) {
            (EDITORIAL_RECORD, 0) => true,
            _ if several => false,
            (1, 0) => true,
            dataset => dataset == UTF8_DECLARATION && d.value == DECLARES_UTF8,
        };
        if before.is_some() && !(changed && old.iter().filter(outside).all(says_nothing)) {
            violations
                .push("the IPTC block was removed, although it holds more than what the edit removes".to_string());
        }
        return violations;
    }

    // What the edit adds besides its values. An edit that changes no value adds nothing.
    let mut expected: Vec<((u8, u8), &[u8])> = Vec::new();
    if changed && declare_utf8 && !old.iter().any(|d| (d.record, d.number) == UTF8_DECLARATION) {
        expected.push((UTF8_DECLARATION, DECLARES_UTF8));
    }
    let is_new = |record: u8| !old.iter().any(|d| d.record == record);
    if !expected.is_empty() && is_new(UTF8_DECLARATION.0) {
        expected.push(((UTF8_DECLARATION.0, 0), RECORD_VERSION));
    }
    if changed && is_new(EDITORIAL_RECORD) {
        expected.push(((EDITORIAL_RECORD, 0), RECORD_VERSION));
    }
    let kept: Vec<((u8, u8), &[u8])> = old
        .iter()
        .filter(outside)
        .map(|d| ((d.record, d.number), d.whole))
        .collect();
    let mut found: Vec<&IptcDataset<'_>> = new.iter().filter(outside).collect();
    for (dataset, value) in expected {
        match found
            .iter()
            .position(|d| (d.record, d.number) == dataset && d.value == value)
        {
            Some(at) => {
                found.remove(at);
            }
            None => violations.push(format!("{} that goes with the edit is not there", name(dataset))),
        }
    }
    let found: Vec<((u8, u8), &[u8])> = found.into_iter().map(|d| ((d.record, d.number), d.whole)).collect();
    if let Some((dataset, _)) = first_difference(&kept, &found) {
        violations.push(format!(
            "{} outside the edit changed, moved, or was added or removed",
            name(*dataset)
        ));
    }
    if new_zeros != old_zeros {
        violations.push("the zero bytes at the end of the IPTC block changed".to_string());
    }
    if old.is_sorted_by_key(|d| d.record) && !new.is_sorted_by_key(|d| d.record) {
        violations.push("the records of the IPTC block are not in their order any more".to_string());
    }
    violations
}

// The XMP packet: a reading of the XML as it is written, with the place of everything in it. It
// accepts well-formed XML without a document type; what it is not sure of it does not accept.

/// Elements inside elements, attributes of one element, and bytes of a name or of a namespace: more
/// than any packet needs, and no less than what is read and edited (SPEC.md §10.2).
const XML_DEPTH: usize = 200;
const XML_ATTRIBUTES: usize = 500;
const XML_NAME: usize = 500;

/// A namespace and a name in it.
type XmlName<'t> = (String, &'t str);

struct XmlAttribute<'t> {
    /// The whole attribute, and its value without the quotes.
    at: Range<usize>,
    inside: Range<usize>,
    written: &'t str,
    /// Nothing for a namespace declaration.
    name: Option<XmlName<'t>>,
    value: String,
}

struct XmlElement<'t> {
    at: Range<usize>,
    /// The start tag.
    open: Range<usize>,
    /// What is between the tags; `None` for an empty-element tag.
    inside: Option<Range<usize>>,
    written: &'t str,
    name: XmlName<'t>,
    attributes: Vec<XmlAttribute<'t>>,
    nodes: Vec<XmlNode<'t>>,
}

enum XmlNode<'t> {
    Element(XmlElement<'t>),
    Text(&'t str),
    /// A CDATA section, with its marks.
    Cdata(&'t str),
    Comment(&'t str),
    Instruction(&'t str),
}

struct Xml<'t> {
    text: &'t str,
    nodes: Vec<XmlNode<'t>>,
}

fn is_xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// The text that a written one stands for: line ends as XML reads them, references replaced, and
/// in an attribute a space for other white space.
fn xml_value(written: &str, in_attribute: bool) -> Option<String> {
    let lines = written.replace("\r\n", "\n").replace('\r', "\n");
    let plain = |text: &str| match in_attribute {
        true => text.replace(['\t', '\n'], " "),
        false => text.to_string(),
    };
    let mut parts = lines.split('&');
    let mut value = plain(parts.next()?);
    for part in parts {
        let (reference, behind) = part.split_once(';')?;
        value.push(match reference {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = reference.strip_prefix('#')?;
                let (digits, radix) = number.strip_prefix('x').map_or((number, 10), |hex| (hex, 16));
                if !digits.chars().all(|c| c.is_digit(radix)) {
                    return None;
                }
                char::from_u32(u32::from_str_radix(digits, radix).ok()?)?
            }
        });
        value.push_str(&plain(behind));
    }
    Some(value)
}

/// The namespace declarations in scope: how deep their element is, the prefix, the namespace.
type Scope<'t> = Vec<(usize, &'t str, String)>;

impl<'t> XmlElement<'t> {
    /// Reads the start tag at `start`. Its namespace declarations go into `scope`.
    fn open(text: &'t str, start: usize, depth: usize, scope: &mut Scope<'t>) -> Option<XmlElement<'t>> {
        let mut at = start + 1;
        // Everything up to the first character that is not of the kind.
        let take = |at: &mut usize, is_kind: fn(char) -> bool| -> Option<&'t str> {
            let rest = text.get(*at..)?;
            let taken = rest.get(..rest.find(|c| !is_kind(c))?)?;
            *at += taken.len();
            Some(taken)
        };
        let in_name: fn(char) -> bool =
            |c| !is_xml_space(c) && !c.is_control() && !matches!(c, '/' | '>' | '<' | '=' | '"' | '\'' | '&');
        let is_name = |name: &&str| (1..=XML_NAME).contains(&name.len());
        let written = take(&mut at, in_name).filter(is_name)?;
        let mut attributes: Vec<XmlAttribute<'t>> = Vec::new();
        let is_empty = loop {
            let space = take(&mut at, is_xml_space)?;
            let rest = text.get(at..)?;
            if rest.starts_with("/>") {
                break true;
            }
            if rest.starts_with('>') {
                break false;
            }
            let from = at;
            let name = take(&mut at, in_name).filter(|name| is_name(name) && !space.is_empty())?;
            take(&mut at, is_xml_space)?;
            text.get(at..)?.strip_prefix('=')?;
            at += 1;
            take(&mut at, is_xml_space)?;
            let in_quotes: fn(char) -> bool = match text.get(at..)?.chars().next()? {
                '"' => |c| !matches!(c, '"' | '<'),
                '\'' => |c| !matches!(c, '\'' | '<'),
                _ => return None,
            };
            let quote = text.get(at..at + 1)?;
            at += 1;
            let inside = at..at + take(&mut at, in_quotes)?.len();
            text.get(at..)?.strip_prefix(quote)?;
            at += 1;
            if attributes.len() == XML_ATTRIBUTES || attributes.iter().any(|a| a.written == name) {
                return None;
            }
            attributes.push(XmlAttribute {
                at: from..at,
                value: xml_value(text.get(inside.clone())?, true)?,
                inside,
                written: name,
                name: None,
            });
        };
        let open = start..at + if is_empty { 2 } else { 1 };
        for attribute in &attributes {
            let prefix = match attribute.written.strip_prefix("xmlns") {
                Some("") => "",
                Some(prefix) if prefix.starts_with(':') => &prefix[1..],
                _ => continue,
            };
            if attribute.value.len() > XML_NAME {
                return None;
            }
            scope.push((depth, prefix, attribute.value.clone()));
        }
        let namespace = |prefix: &str| -> Option<String> {
            let declared = scope.iter().rev().find(|(_, p, _)| *p == prefix);
            declared.map(|(_, _, namespace)| namespace.clone())
        };
        for attribute in &mut attributes {
            attribute.name = match attribute.written.split_once(':') {
                None if attribute.written == "xmlns" => None,
                Some(("xmlns", _)) => None,
                Some((prefix, local)) => Some((namespace(prefix)?, local)),
                // Without a prefix, an attribute is in no namespace.
                None => Some((String::new(), attribute.written)),
            };
        }
        let name = match written.split_once(':') {
            Some((prefix, local)) => (namespace(prefix)?, local),
            None => (namespace("").unwrap_or_default(), written),
        };
        Some(XmlElement {
            at: open.clone(),
            inside: (!is_empty).then_some(open.end..open.end),
            open,
            written,
            name,
            attributes,
            nodes: Vec::new(),
        })
    }

    fn is(&self, namespace: &str, local: &str) -> bool {
        self.name.0 == namespace && self.name.1 == local
    }

    fn attribute(&self, namespace: &str, local: &str) -> Option<&XmlAttribute<'t>> {
        let is_it = |a: &&XmlAttribute<'t>| a.is(namespace, local);
        self.attributes.iter().find(is_it)
    }

    fn elements(&self) -> impl Iterator<Item = &XmlElement<'t>> {
        self.nodes.iter().filter_map(|node| match node {
            XmlNode::Element(element) => Some(element),
            _ => None,
        })
    }

    /// Nothing but elements, comments and white space.
    fn has_only_elements(&self) -> bool {
        self.nodes.iter().all(|node| match node {
            XmlNode::Element(_) | XmlNode::Comment(_) => true,
            XmlNode::Text(text) => text.chars().all(is_xml_space),
            XmlNode::Cdata(_) | XmlNode::Instruction(_) => false,
        })
    }

    /// Nothing but text.
    fn has_only_text(&self) -> bool {
        self.nodes.iter().all(|node| matches!(node, XmlNode::Text(_)))
    }

    /// The text of an element that holds no other one.
    fn text(&self) -> Option<String> {
        let mut value = String::new();
        for node in &self.nodes {
            match node {
                XmlNode::Element(_) => return None,
                XmlNode::Text(text) => value.push_str(&xml_value(text, false)?),
                XmlNode::Cdata(marked) => {
                    let inside = marked.strip_prefix("<![CDATA[")?.strip_suffix("]]>")?;
                    value.push_str(&inside.replace("\r\n", "\n").replace('\r', "\n"));
                }
                XmlNode::Comment(_) | XmlNode::Instruction(_) => {}
            }
        }
        Some(value)
    }
}

impl XmlAttribute<'_> {
    fn is(&self, namespace: &str, local: &str) -> bool {
        self.name.as_ref().is_some_and(|(n, l)| n == namespace && *l == local)
    }
}

impl<'t> Xml<'t> {
    fn parse(text: &'t str) -> Option<Xml<'t>> {
        let mut nodes = Vec::new();
        let mut open: Vec<XmlElement<'t>> = Vec::new();
        let mut scope: Scope<'t> = vec![(0, "xml", XML.to_string())];
        let mut at = 0;
        while at < text.len() {
            let rest = text.get(at..)?;
            let up_to =
                |mark: &str, from: usize| -> Option<usize> { Some(from + rest.get(from..)?.find(mark)? + mark.len()) };
            let (node, length) = if rest.starts_with("<!--") {
                let length = up_to("-->", 4)?;
                (XmlNode::Comment(rest.get(..length)?), length)
            } else if rest.starts_with("<![CDATA[") {
                let length = up_to("]]>", 9)?;
                (XmlNode::Cdata(rest.get(..length)?), length)
            } else if rest.starts_with("<?") {
                let length = up_to("?>", 2)?;
                (XmlNode::Instruction(rest.get(..length)?), length)
            } else if rest.starts_with("<!") {
                return None;
            } else if rest.starts_with("</") {
                let length = up_to(">", 2)?;
                let mut element = open.pop()?;
                let name = rest.get(2..length - 1)?.trim_end_matches(is_xml_space);
                if element.written != name {
                    return None;
                }
                element.inside = Some(element.open.end..at);
                element.at.end = at + length;
                (XmlNode::Element(element), length)
            } else if rest.starts_with('<') {
                let element = XmlElement::open(text, at, open.len() + 1, &mut scope)?;
                let length = element.open.len();
                if element.inside.is_some() {
                    open.push(element);
                    at += length;
                    if open.len() > XML_DEPTH {
                        return None;
                    }
                    continue;
                }
                (XmlNode::Element(element), length)
            } else {
                let length = rest.find('<').unwrap_or(rest.len());
                (XmlNode::Text(rest.get(..length)?), length)
            };
            at += length;
            // What the element that just ended has declared ends with it.
            while scope.last().is_some_and(|(depth, _, _)| *depth > open.len()) {
                scope.pop();
            }
            match open.last_mut() {
                Some(parent) => parent.nodes.push(node),
                None => nodes.push(node),
            }
        }
        open.is_empty().then_some(Xml { text, nodes })
    }

    fn slice(&self, range: Range<usize>) -> &'t str {
        self.text.get(range).unwrap_or("")
    }

    /// The `rdf:RDF` element of a packet: the root, or the first one in the root.
    fn rdf(&self) -> Option<(&XmlElement<'t>, &XmlElement<'t>)> {
        let mut elements = self.nodes.iter().filter_map(|node| match node {
            XmlNode::Element(element) => Some(element),
            _ => None,
        });
        let (root, second) = (elements.next()?, elements.next());
        if second.is_some() {
            return None;
        }
        if root.is(RDF, "RDF") {
            return Some((root, root));
        }
        let is_envelope = root.is(META, "xmpmeta") || root.is(META, "xapmeta");
        let rdf = root.elements().find(|e| e.is(RDF, "RDF"))?;
        is_envelope.then_some((root, rdf))
    }
}

impl<'x, 't> Xml<'t> {
    /// The descriptions of a packet.
    fn descriptions(&'x self) -> Option<impl Iterator<Item = &'x XmlElement<'t>>> {
        let (_, rdf) = self.rdf()?;
        Some(rdf.elements().filter(|e| e.is(RDF, "Description")))
    }

    /// The name of every property of the packet. `None` where something else than descriptions
    /// could hold one.
    fn property_names(&'x self) -> Option<Vec<&'x XmlName<'t>>> {
        let (root, rdf) = self.rdf()?;
        let beside = !std::ptr::eq(root, rdf) && root.elements().count() > 1;
        if beside || !rdf.elements().all(|e| e.is(RDF, "Description")) {
            return None;
        }
        let of = |e: &'x XmlElement<'t>| {
            let attributes = e.attributes.iter().filter_map(|a| a.name.as_ref());
            attributes.chain(e.elements().map(|property| &property.name))
        };
        Some(self.descriptions()?.flat_map(of).collect())
    }

    /// The names of the extended parts that the packet says it continues in (one, or none), each
    /// `None` where it is not a plain text.
    fn extended_parts(&'x self) -> Option<Vec<Option<String>>> {
        const NAME: &str = "HasExtendedXMP";
        let of = |e: &'x XmlElement<'t>| {
            let attributes = e.attributes.iter().filter(|a| a.is(XMP_NOTE, NAME));
            let elements = e.elements().filter(|property| property.is(XMP_NOTE, NAME));
            let elements = elements.map(|p| p.text().filter(|_| p.has_only_text() && p.has_no_attributes()));
            attributes.map(|a| Some(a.value.clone())).chain(elements)
        };
        Some(self.descriptions()?.flat_map(of).collect())
    }
}

impl XmlElement<'_> {
    /// Nothing in the start tag but namespace declarations.
    fn has_no_attributes(&self) -> bool {
        self.attributes.iter().all(|a| a.name.is_none())
    }

    /// Nothing in the start tag of a description but that it is about the photo itself.
    fn says_nothing_itself(&self) -> bool {
        let is_about = |a: &XmlAttribute<'_>| a.is(RDF, "about") || a.is("", "about");
        self.attributes.iter().all(|a| is_about(a) && a.value.is_empty())
    }
}

/// The pieces of the extended XMP of a photo, in the order in which they make one whole (none for a
/// photo without extended XMP), or why they do not: every segment must be in front of the image
/// data and give the same name and the same total length, the pieces must follow each other without
/// a gap or an overlap, their MD5 must be the name, and the XMP packet must have that name as the
/// one part it continues in.
fn extended_xmp<'a>(structure: &JpegStructure, bytes: &'a [u8]) -> std::result::Result<Vec<&'a [u8]>, &'static str> {
    const NAME: usize = 32;
    const NUMBER: usize = 4;
    let named = match xmp_packet((structure, bytes)) {
        // Without these letters in it, it has no property of this name.
        Ok(Some(packet)) => std::str::from_utf8(packet)
            .ok()
            .filter(|text| text.contains("HasExtendedXMP"))
            .and_then(Xml::parse)
            .and_then(|xml| xml.extended_parts())
            .unwrap_or_default(),
        Ok(None) | Err(_) => Vec::new(),
    };
    let scan = structure.segments.iter().position(|s| s.marker == 0xda);
    let mut whole: Option<(&[u8], u64)> = None;
    let mut pieces: Vec<(u64, &[u8])> = Vec::new();
    for (index, segment) in structure.segments.iter().enumerate() {
        if segment.class != SegmentClass::ExtendedXmp {
            continue;
        }
        if scan.is_some_and(|scan| index > scan) {
            return Err("a segment of the file's extended XMP is behind the start of the picture data");
        }
        let end = (segment.offset + segment.length) as usize;
        let payload = bytes.get(segment.offset as usize + 4 + EXTENDED_XMP_HEADER.len()..end);
        let payload = payload.unwrap_or(&[]);
        let number = |at: usize| {
            payload
                .get(at..)?
                .first_chunk()
                .map(|b| u64::from(u32::from_be_bytes(*b)))
        };
        let name = payload
            .get(..NAME)
            .filter(|name| name.iter().all(u8::is_ascii_hexdigit));
        let piece = payload.get(NAME + 2 * NUMBER..).filter(|piece| !piece.is_empty());
        let (Some(name), Some(length), Some(at), Some(piece)) = (name, number(NAME), number(NAME + NUMBER), piece)
        else {
            return Err("a segment of the file's extended XMP cannot be read");
        };
        if whole.is_some_and(|whole| whole != (name, length)) {
            return Err("the parts of the file's extended XMP do not have the same name and length");
        }
        whole = Some((name, length));
        pieces.push((at, piece));
    }
    let Some((name, length)) = whole else {
        return match named.is_empty() {
            true => Ok(Vec::new()),
            false => Err("the file's XMP names an extended part that is not there"),
        };
    };
    if !matches!(named.as_slice(), [Some(one)] if one.as_bytes() == name) {
        return Err("the file's extended XMP is not the part that its XMP packet names");
    }
    // Stable, so of two pieces at one place the second is the one that overlaps.
    pieces.sort_by_key(|(at, _)| *at);
    let mut md5 = Md5::new();
    let mut reached = 0u64;
    for (at, piece) in &pieces {
        if *at > reached {
            return Err("a part of the file's extended XMP is missing");
        }
        if *at < reached {
            return Err("the parts of the file's extended XMP overlap");
        }
        reached += piece.len() as u64;
        md5.update(piece);
    }
    if reached < length {
        return Err("a part of the file's extended XMP is missing");
    }
    if reached > length {
        return Err("the file's extended XMP is longer than it says");
    }
    if !hex(&md5.finalize()).as_bytes().eq_ignore_ascii_case(name) {
        return Err("the file's extended XMP does not have the MD5 that it is named after");
    }
    Ok(pieces.into_iter().map(|(_, piece)| piece).collect())
}

/// An effect of the footprint with what it means in a packet.
struct XmpEffect<'f> {
    effect: &'f Effect,
    namespace: &'static str,
    local: &'static str,
    /// The container of a new property, or nothing for a single text.
    container: &'static str,
    /// A list of values, where the others have one.
    is_list: bool,
    /// A text with language alternatives: the one of the default language is meant.
    has_languages: bool,
    planned: Vec<String>,
}

/// How a text is stored.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stored {
    /// Between two tags, and nothing else is there.
    Between,
    /// Between two tags, with comments, instructions or CDATA sections in it.
    Mixed,
    /// As the target of an `rdf:resource`.
    Link,
    /// As an `rdf:value` attribute.
    Attribute,
}

/// One text: the value of a property, of an item of a list, or of `rdf:value`.
struct XmpText {
    value: String,
    stored: Stored,
    /// The element as it is written, without the value. Two elements with the same frame differ
    /// in their value only.
    frame: String,
    language: Option<String>,
    /// It has an `xml:lang` or an `rdf:datatype`, which say something of the value only.
    has_notes: bool,
    /// It has other qualifiers.
    has_data: bool,
}

impl XmpText {
    /// Whether the new value is stored as it must be: as a plain text, or as the attribute that it
    /// was.
    fn is_stored_as(&self, old: &XmpText) -> bool {
        match old.stored {
            Stored::Attribute => self.stored == Stored::Attribute,
            Stored::Between | Stored::Mixed | Stored::Link => self.stored == Stored::Between,
        }
    }
}

/// A list, an array or alternatives.
struct XmpList<'x, 't> {
    /// What is around the items as it is written, with the place of the list.
    frame: String,
    /// It has qualifiers of its own, besides a language and a type.
    has_data: bool,
    items: Vec<&'x XmlElement<'t>>,
    /// What is in front of each item and behind the last: the white space, and everything else.
    gaps: Vec<(String, String)>,
}

/// The tags of an element as they are written, without one of the attributes. An empty-element tag
/// as the two tags that it becomes when something is put in.
fn tags_without(xml: &Xml<'_>, element: &XmlElement<'_>, left_out: Option<&XmlAttribute<'_>>) -> String {
    let start = xml.slice(element.open.clone()).trim_end_matches(['/', '>']).len() + element.open.start;
    let gap = left_out.map_or(start..start, |attribute| attribute.at.clone());
    let end = match &element.inside {
        Some(inside) => xml.slice(inside.end..element.at.end).to_string(),
        None => format!("</{}>", element.written),
    };
    let (front, back) = (element.open.start..gap.start, gap.end..start);
    format!("{}{}>{end}", xml.slice(front), xml.slice(back))
}

/// Reads an element as one text (ISO 16684-1 §7); `None` when it is something else.
fn xmp_text(xml: &Xml<'_>, element: &XmlElement<'_>) -> Option<XmpText> {
    let (mut resource, mut value) = (None, None);
    let mut text = XmpText {
        value: String::new(),
        stored: Stored::Between,
        frame: String::new(),
        language: element.attribute(XML, "lang").map(|a| a.value.clone()),
        has_notes: element.attribute(XML, "lang").is_some() || element.attribute(RDF, "datatype").is_some(),
        has_data: false,
    };
    if let Some((stored, has_data)) = qualified(element) {
        text.has_data = has_data;
        match stored {
            Form::Attribute(stored) => {
                text.value.clone_from(&stored.value);
                text.stored = Stored::Attribute;
                text.frame = framed(xml, element, &stored.at, stored.written);
            }
            Form::Element(stored) => {
                let inner = xmp_text(xml, stored)?;
                text.frame = framed(xml, element, &stored.at, &inner.frame);
                text.value = inner.value;
                text.stored = inner.stored;
                text.has_data |= inner.has_data;
                text.has_notes |= inner.has_notes;
                text.language = text.language.or(inner.language);
            }
        }
        return Some(text);
    }
    for attribute in &element.attributes {
        match &attribute.name {
            None => {}
            Some((namespace, "lang")) if namespace == XML => {}
            Some((namespace, "datatype")) if namespace == RDF => {}
            Some((namespace, "resource")) if namespace == RDF => resource = Some(attribute),
            Some((namespace, "value")) if namespace == RDF => value = Some(attribute),
            Some((namespace, _)) if [RDF, XML, ""].contains(&namespace.as_str()) => return None,
            Some(_) => text.has_data = true,
        }
    }
    let (stored, left_out) = match (resource, value) {
        (None, None) if !text.has_data && element.has_only_text() => (Stored::Between, None),
        (None, None) if !text.has_data => (Stored::Mixed, None),
        (Some(link), None) if element.nodes.is_empty() => (Stored::Link, Some(link)),
        (None, Some(value)) if element.nodes.is_empty() => (Stored::Attribute, Some(value)),
        _ => return None,
    };
    text.value = match left_out {
        Some(attribute) => attribute.value.clone(),
        None => element.text()?,
    };
    text.stored = stored;
    text.frame = tags_without(xml, element, left_out);
    Some(text)
}

/// An element as it is written, with something else in one place of it.
fn framed(xml: &Xml<'_>, element: &XmlElement<'_>, at: &Range<usize>, with: &str) -> String {
    let (before, behind) = (element.at.start..at.start, at.end..element.at.end);
    format!("{}{with}{}", xml.slice(before), xml.slice(behind))
}

/// Where the value of an element with qualifiers is: its one `rdf:value`. And whether it has other
/// qualifiers than `xml:lang` and `rdf:datatype`. `None` for an element in another form.
fn qualified<'x, 't>(element: &'x XmlElement<'t>) -> Option<(Form<'x, 't>, bool)> {
    let is_note = |a: &XmlAttribute<'_>| a.name.is_none() || a.is(XML, "lang") || a.is(RDF, "datatype");
    let is_resource = |a: &XmlAttribute<'_>| a.is(RDF, "parseType") && a.value == "Resource";
    let mut others = element.attributes.iter().filter(|a| !is_note(a));
    let (mut values, mut has_data) = (Vec::new(), false);
    let holder = match (others.next(), others.next()) {
        (Some(only), None) if is_resource(only) => element,
        (None, _) => {
            let mut elements = element.elements();
            let (first, second) = (elements.next()?, elements.next());
            if second.is_some() || !first.is(RDF, "Description") {
                return None;
            }
            for attribute in &first.attributes {
                let is_about = attribute.is(RDF, "about") || attribute.is("", "about");
                if attribute.is(RDF, "value") {
                    values.push(Form::Attribute(attribute));
                } else if attribute.name.is_some() && !(is_about && attribute.value.is_empty()) {
                    has_data = true;
                }
            }
            first
        }
        _ => return None,
    };
    if !element.has_only_elements() || !holder.has_only_elements() {
        return None;
    }
    for child in holder.elements() {
        if child.is(RDF, "value") {
            values.push(Form::Element(child));
        } else {
            has_data = true;
        }
    }
    match values.as_slice() {
        [value] => Some((*value, has_data)),
        _ => None,
    }
}

/// Reads an element as a list; `None` when it is something else.
fn xmp_list<'x, 't>(xml: &Xml<'t>, element: &'x XmlElement<'t>) -> Option<XmpList<'x, 't>> {
    if let Some((Form::Element(stored), has_data)) = qualified(element) {
        let inner = xmp_list(xml, stored)?;
        return Some(XmpList {
            frame: framed(xml, element, &stored.at, &inner.frame),
            has_data: inner.has_data || has_data,
            ..inner
        });
    }
    let says_something = |a: &XmlAttribute<'_>| a.name.is_some() && !a.is(XML, "lang") && !a.is(RDF, "datatype");
    let mut elements = element.elements();
    let (list, second) = (elements.next()?, elements.next());
    let is_list = second.is_none()
        && ["Bag", "Seq", "Alt"].iter().any(|kind| list.is(RDF, kind))
        && !element.attributes.iter().any(says_something)
        && list.attributes.iter().all(|a| a.name.is_none())
        && element.has_only_elements()
        && list.has_only_elements()
        && list.elements().all(|item| item.is(RDF, "li"));
    if !is_list {
        return None;
    }
    let mut gaps = vec![(String::new(), String::new())];
    for node in &list.nodes {
        match (node, gaps.last_mut()) {
            (XmlNode::Element(_), _) => gaps.push((String::new(), String::new())),
            (XmlNode::Text(text), Some((space, _))) => space.push_str(text),
            (XmlNode::Comment(text), Some((_, other))) => other.push_str(text),
            _ => return None,
        }
    }
    let inside = element.inside.clone()?;
    let around = [
        tags_without(xml, element, None),
        xml.slice(inside.start..list.at.start).to_string(),
        tags_without(xml, list, None),
        xml.slice(list.at.end..inside.end).to_string(),
    ];
    Some(XmpList {
        frame: around.join("\n"),
        has_data: false,
        items: list.elements().collect(),
        gaps,
    })
}

fn is_default_language(language: Option<&str>) -> bool {
    language.is_none_or(|language| language.trim().replace('_', "-").eq_ignore_ascii_case("x-default"))
}

/// An item of a list.
struct XmpItem<'x, 't> {
    element: &'x XmlElement<'t>,
    written: &'t str,
    /// `None` when it is something else than a text.
    text: Option<XmpText>,
}

fn xmp_items<'x, 't>(xml: &Xml<'t>, list: &XmpList<'x, 't>) -> Vec<XmpItem<'x, 't>> {
    let item = |element: &&'x XmlElement<'t>| XmpItem {
        element,
        written: xml.slice(element.at.clone()),
        text: xmp_text(xml, element),
    };
    list.items.iter().map(item).collect()
}

/// Where the items of a list were and where they are that stay: for each of the new ones in turn, the
/// next of the old ones with the same key. So there is one answer to which of several with a value is
/// the one that stays. It is the answer that the footprint has for their notes.
fn items_that_stay(old: &[&str], new: &[&str]) -> Vec<(usize, usize)> {
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, key) in old.iter().enumerate().rev() {
        places.entry(key).or_default().push(i);
    }
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (j, key) in new.iter().enumerate() {
        let next = pairs.last().map_or(0, |(i, _)| i + 1);
        let Some(left) = places.get_mut(key) else { continue };
        while left.pop_if(|i| *i < next).is_some() {}
        pairs.extend(left.pop().map(|i| (i, j)));
    }
    pairs
}

/// Where the items were and where they are that do not stay, and are found at another place, each
/// once.
fn moved_items(
    old: &[XmpItem<'_, '_>],
    new: &[XmpItem<'_, '_>],
    stays: &[(usize, usize)],
) -> (HashSet<usize>, HashSet<usize>) {
    let kept_old: HashSet<usize> = stays.iter().map(|(i, _)| *i).collect();
    let kept_new: HashSet<usize> = stays.iter().map(|(_, j)| *j).collect();
    let mut left: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, item) in old.iter().enumerate().rev().filter(|(i, _)| !kept_old.contains(i)) {
        left.entry(item.written).or_default().push(i);
    }
    let (mut went, mut came) = (HashSet::new(), HashSet::new());
    for (j, item) in new.iter().enumerate().filter(|(j, _)| !kept_new.contains(j)) {
        if let Some(i) = left.get_mut(item.written).and_then(Vec::pop) {
            went.insert(i);
            came.insert(j);
        }
    }
    (went, came)
}

/// What a comparison of a property found, in words behind the name of the tag.
type Verdict = std::result::Result<(), &'static str>;

const WRONG_VALUE: &str = "there are not exactly the planned values";
const QUALIFIER: &str = "a qualifier was changed or lost, or a value is written otherwise";
const LANGUAGE: &str = "another language was changed or lost";
const FORM: &str = "the form was changed";
const ITEMS: &str = "something between the items was changed";

impl XmpEffect<'_> {
    /// Compares one edited property: it holds the planned values, and nothing but its values
    /// changed.
    fn compare<'t>(
        &self,
        was: Option<(&Xml<'t>, &Found<'_, 't>)>,
        is: Option<(&Xml<'t>, &Found<'_, 't>)>,
        outside_is_same: bool,
    ) -> Verdict {
        let Some((new_xml, new)) = is else {
            // Taken out. What says something besides the value would be lost with it.
            if !self.planned.is_empty() {
                return Err(WRONG_VALUE);
            }
            return match was {
                Some((xml, old)) => self.may_go(xml, old.form),
                None => Ok(()),
            };
        };
        // Where what is around it has changed, the place says nothing.
        let is_moved = outside_is_same && was.is_some_and(|(_, old)| old.behind != new.behind);
        // Without a value, the property may only stay for its other languages.
        let is_left_empty = match new.form {
            Form::Element(element) if self.has_languages => {
                xmp_list(new_xml, element).is_some_and(|list| list.items.is_empty())
            }
            _ => self.planned.is_empty(),
        };
        if is_left_empty || self.values(new_xml, new.form).as_ref() != Some(&self.planned) {
            return Err(WRONG_VALUE);
        }
        let Some((old_xml, old)) = was else {
            return match new.form {
                Form::Element(element) if self.is_new(new_xml, element) => Ok(()),
                _ => Err(FORM),
            };
        };
        match (old.form, new.form) {
            // A text where a list belongs becomes a list, which is always an element.
            (Form::Attribute(_), Form::Element(element)) if self.is_list => {
                let is_new = self.is_new(new_xml, element);
                if is_new { Ok(()) } else { Err(FORM) }
            }
            _ if is_moved => Err("the place was changed"),
            (Form::Attribute(old), Form::Attribute(new)) => {
                if old_xml.slice(old.at.clone()) == new_xml.slice(new.at.clone()) {
                    return Ok(());
                }
                let around = |xml: &Xml<'t>, a: &XmlAttribute<'t>| {
                    let (before, behind) = (a.at.start..a.inside.start, a.inside.end..a.at.end);
                    format!("{}{}", xml.slice(before), xml.slice(behind))
                };
                let is_edit = !self.is_list && old.value != new.value;
                let same = around(old_xml, old) == around(new_xml, new);
                if is_edit && same { Ok(()) } else { Err(FORM) }
            }
            (Form::Element(old), Form::Element(new)) => self.compare_elements(old_xml, old, new_xml, new),
            _ => Err(FORM),
        }
    }

    /// The values of a property as the footprint says them: of the default language, where it has
    /// languages. `None` when it holds something else.
    fn values(&self, xml: &Xml<'_>, form: Form<'_, '_>) -> Option<Vec<String>> {
        let element = match form {
            Form::Attribute(attribute) => return Some(vec![attribute.value.clone()]),
            Form::Element(element) => element,
        };
        let is_meant = |text: &XmpText| !self.has_languages || is_default_language(text.language.as_deref());
        let Some(list) = xmp_list(xml, element) else {
            let text = xmp_text(xml, element)?;
            return Some(if is_meant(&text) { vec![text.value] } else { Vec::new() });
        };
        let mut values = Vec::new();
        for item in list.items {
            match xmp_text(xml, item) {
                Some(text) if is_meant(&text) => values.push(text.value),
                Some(_) => {}
                // A structure in another language is none of the edit's business.
                None => {
                    let language = item.attribute(XML, "lang").map(|a| a.value.as_str());
                    if !self.has_languages || is_default_language(language) {
                        return None;
                    }
                }
            }
        }
        Some(values)
    }

    /// Whether a property may be taken out with all it has: nothing is lost but the values of the
    /// edit, with their own language and type.
    fn may_go(&self, xml: &Xml<'_>, form: Form<'_, '_>) -> Verdict {
        let Form::Element(element) = form else { return Ok(()) };
        let may_go = |text: Option<XmpText>| -> Verdict {
            match text {
                Some(text) if text.has_data => Err(QUALIFIER),
                Some(text) if self.has_languages && !is_default_language(text.language.as_deref()) => Err(LANGUAGE),
                Some(_) => Ok(()),
                None => Err("something that is not a text was lost"),
            }
        };
        // A comment between the items goes with them: there is nothing left for it to stand in.
        match xmp_list(xml, element) {
            Some(list) if list.has_data => Err(QUALIFIER),
            Some(list) => list.items.iter().try_for_each(|item| may_go(xmp_text(xml, item))),
            None => may_go(xmp_text(xml, element)),
        }
    }

    /// Whether an item is written as a new one is: a text between the tags, and the default
    /// language where it needs one.
    fn is_standard_item(&self, item: &XmlElement<'_>) -> bool {
        let attributes = match (self.has_languages, item.attributes.as_slice()) {
            (false, []) => true,
            (true, [language]) => language.is(XML, "lang") && language.value == "x-default",
            _ => false,
        };
        attributes && item.is(RDF, "li") && item.has_only_text()
    }

    /// Whether a property is written as a new one is. It declares no prefix but its own.
    fn is_new(&self, xml: &Xml<'_>, element: &XmlElement<'_>) -> bool {
        let own = match element.written.split_once(':') {
            Some((prefix, _)) => format!("xmlns:{prefix}"),
            None => "xmlns".to_string(),
        };
        element.attributes.iter().all(|a| a.written == own) && self.is_standard(xml, element, 0)
    }

    /// Whether a property has the form of a new one: no attributes but namespace declarations, and
    /// its text or a list of plain items. `others` is how many further items its list may have.
    fn is_standard(&self, xml: &Xml<'_>, element: &XmlElement<'_>, others: usize) -> bool {
        if element.attributes.iter().any(|a| a.name.is_some()) {
            return false;
        }
        if self.container.is_empty() {
            return element.has_only_text();
        }
        let Some(list) = xmp_list(xml, element) else {
            return false;
        };
        let standard = list.items.len().saturating_sub(others);
        // The list is in the property itself, and nothing is written into it but the items.
        element
            .elements()
            .all(|list| list.is(RDF, self.container) && list.attributes.is_empty())
            && list.gaps.iter().all(|(_, other)| other.is_empty())
            && element.nodes.iter().all(|node| !matches!(node, XmlNode::Comment(_)))
            && standard > 0
            && list.items.iter().take(standard).all(|item| self.is_standard_item(item))
    }

    fn compare_elements(
        &self,
        old_xml: &Xml<'_>,
        old: &XmlElement<'_>,
        new_xml: &Xml<'_>,
        new: &XmlElement<'_>,
    ) -> Verdict {
        if old_xml.slice(old.at.clone()) == new_xml.slice(new.at.clone()) {
            return Ok(());
        }
        match (xmp_list(old_xml, old), xmp_list(new_xml, new)) {
            (Some(old), Some(new)) => return self.compare_lists(old_xml, &old, new_xml, &new),
            (Some(_), None) => return Err(FORM),
            (None, Some(new_list)) => {
                // One text becomes a list of values, or one of two languages.
                let text = xmp_text(old_xml, old)
                    .filter(|_| old.elements().next().is_none())
                    .ok_or(FORM)?;
                let resource = old.attribute(RDF, "resource");
                let language = old.attribute(XML, "lang");
                if self.is_list && !text.has_notes && !text.has_data {
                    let tags = tags_without(old_xml, old, resource) == tags_without(new_xml, new, None);
                    let is_standard = tags && self.is_standard(new_xml, new, 0);
                    return if is_standard { Ok(()) } else { Err(FORM) };
                }
                let is_other = self.has_languages && !is_default_language(text.language.as_deref());
                let (Some(language), [_, other]) = (language, new_list.items.as_slice()) else {
                    return Err(FORM);
                };
                let tags = tags_without(old_xml, old, Some(language)) == tags_without(new_xml, new, None);
                let inside = |xml: &Xml<'_>, e: &XmlElement<'_>| e.inside.clone().map(|at| xml.slice(at).to_string());
                let is_kept = match other.attributes.as_slice() {
                    [only] => old_xml.slice(language.at.clone()) == new_xml.slice(only.at.clone()),
                    _ => false,
                };
                if !is_kept || inside(old_xml, old) != inside(new_xml, other) {
                    return Err(LANGUAGE);
                }
                let is_standard = is_other && tags && self.is_standard(new_xml, new, 1);
                return if is_standard { Ok(()) } else { Err(FORM) };
            }
            (None, None) => {}
        }
        let (old, new) = (xmp_text(old_xml, old).ok_or(FORM)?, xmp_text(new_xml, new).ok_or(FORM)?);
        if self.has_languages && !is_default_language(old.language.as_deref()) {
            return Err(LANGUAGE);
        }
        if !new.is_stored_as(&old) {
            return Err(FORM);
        }
        if old.frame != new.frame {
            return Err(QUALIFIER);
        }
        // A value that stays is not written anew, and a list is not left as one text.
        if self.is_list || old.value == new.value {
            return Err(FORM);
        }
        Ok(())
    }

    /// What an item that stays is found by: its value, or as it is written among the languages of a
    /// text, where only the default one is the edit's.
    fn key_of<'i>(&self, item: &'i XmpItem<'_, '_>) -> &'i str {
        match &item.text {
            Some(text) if !self.has_languages => &text.value,
            _ => item.written,
        }
    }

    /// Compares two lists: the items that stay are the same, and so is what is around them.
    fn compare_lists(
        &self,
        old_xml: &Xml<'_>,
        old: &XmpList<'_, '_>,
        new_xml: &Xml<'_>,
        new: &XmpList<'_, '_>,
    ) -> Verdict {
        if old.frame != new.frame {
            return Err(FORM);
        }
        let (old_items, new_items) = (xmp_items(old_xml, old), xmp_items(new_xml, new));
        let old_keys: Vec<&str> = old_items.iter().map(|item| self.key_of(item)).collect();
        let new_keys: Vec<&str> = new_items.iter().map(|item| self.key_of(item)).collect();
        let mut stays = items_that_stay(&old_keys, &new_keys);
        // A value that stays where it was is not written anew.
        let written_anew = |old: &XmpText, new: &XmpText| if old.frame == new.frame { FORM } else { QUALIFIER };
        for (was, is) in stays.iter().map(|(i, j)| (&old_items[*i], &new_items[*j])) {
            if was.written != is.written {
                let texts = was.text.as_ref().zip(is.text.as_ref());
                return Err(texts.map_or(FORM, |(old, new)| written_anew(old, new)));
            }
        }
        let is_single = !self.is_list;
        // An item of a list may get another place, with all it has: where each of these was, and
        // where it is.
        let (went, came) = if is_single {
            (HashSet::new(), HashSet::new())
        } else {
            moved_items(&old_items, &new_items, &stays)
        };
        stays.push((old_items.len(), new_items.len()));
        let mut gone: Vec<&XmpText> = Vec::new();
        // The values that are written anew.
        let mut anew: HashSet<&str> = HashSet::new();
        let had_default = old_items.iter().any(|item| {
            let text = item.text.as_ref();
            text.is_some_and(|text| is_default_language(text.language.as_deref()))
        });
        let others = |gaps: &[(String, String)]| -> String { gaps.iter().map(|(_, other)| other.as_str()).collect() };
        let (mut i, mut j) = (0, 0);
        for (next_i, next_j) in stays {
            // The items that do not stay, and whether another value is in their place.
            let mut left: Vec<(usize, &XmpText, bool)> = Vec::new();
            let mut all_kept = true;
            for (n, item) in old_items.iter().enumerate().take(next_i).skip(i) {
                let text = item.text.as_ref().ok_or("something that is not a text was lost")?;
                if self.has_languages && !is_default_language(text.language.as_deref()) {
                    return Err(LANGUAGE);
                }
                left.push((n, text, false));
            }
            for (n, item) in new_items.iter().enumerate().take(next_j).skip(j) {
                let text = item.text.as_ref().ok_or(FORM)?;
                if came.contains(&n) {
                    all_kept = false;
                    continue;
                }
                if let Some((_, old, _)) = left.iter().find(|(_, old, _)| old.value == text.value) {
                    return Err(written_anew(old, text));
                }
                anew.insert(&text.value);
                // An item takes another value in its place. With a qualifier only the one value
                // of a text does.
                let takes = |old: &XmpText| is_single || !(old.has_notes || old.has_data);
                let in_place = left.iter_mut().find(|(_, old, is_taken)| {
                    !*is_taken && old.frame == text.frame && text.is_stored_as(old) && takes(old)
                });
                if let Some((_, _, is_taken)) = in_place {
                    *is_taken = true;
                    continue;
                }
                all_kept = false;
                // Otherwise it is new. The one value of a text keeps what it has, and the default
                // language is the first one of the alternatives.
                if !self.is_standard_item(item.element) || (is_single && left.len() == 1) {
                    return Err(QUALIFIER);
                }
                if self.has_languages && (had_default || n > 0) {
                    return Err(FORM);
                }
            }
            for (n, text, is_taken) in left {
                all_kept &= is_taken;
                if !is_taken && !went.contains(&n) {
                    gone.push(text);
                }
            }
            // An item that comes or goes has white space of its own. Nothing else between the
            // items changes, and no white space where each one has kept its place.
            let was = old.gaps.get(i..=next_i).unwrap_or(&[]);
            let is = new.gaps.get(j..=next_j).unwrap_or(&[]);
            if (all_kept && was != is) || others(was) != others(is) {
                return Err(ITEMS);
            }
            (i, j) = (next_i + 1, next_j + 1);
        }
        for text in gone {
            // A value that stays in the list keeps what it has.
            let is_back = text.has_notes && anew.contains(text.value.as_str());
            if text.has_data || is_back {
                return Err(QUALIFIER);
            }
        }
        Ok(())
    }
}

/// An edited property where it stands in a packet.
struct Found<'x, 't> {
    /// Which effect it belongs to.
    of: usize,
    /// How much of what is not edited is in front of it.
    behind: usize,
    form: Form<'x, 't>,
}

#[derive(Clone, Copy)]
enum Form<'x, 't> {
    Attribute(&'x XmlAttribute<'t>),
    Element(&'x XmlElement<'t>),
}

/// A packet without the edited properties.
struct Rest<'x, 't> {
    xml: &'x Xml<'t>,
    effects: &'x [XmpEffect<'x>],
    text: String,
    /// What the text consists of: where each part starts, and what it is.
    parts: Vec<(usize, String)>,
    found: Vec<Found<'x, 't>>,
    /// Nothing is in it but the tags around the properties, the toolkit note and white space.
    says_nothing: bool,
    /// The description that was added for the edited properties.
    added: Option<&'x XmlElement<'t>>,
    /// The descriptions whose empty-element tag became two tags for the edited properties.
    filled: Vec<&'x XmlElement<'t>>,
}

impl<'x, 't> Rest<'x, 't> {
    /// `made_from` is the packet that this one was made from. Where it has no description, one was
    /// added for the edited properties.
    fn of(xml: &'x Xml<'t>, effects: &'x [XmpEffect<'x>], made_from: Option<&Xml<'_>>) -> Option<Rest<'x, 't>> {
        let (root, rdf) = xml.rdf()?;
        let mut rest = Rest {
            xml,
            effects,
            text: String::new(),
            parts: Vec::new(),
            found: Vec::new(),
            says_nothing: true,
            added: None,
            filled: Vec::new(),
        };
        if let Some(source) = made_from {
            let was: Vec<&XmlElement<'_>> = source.descriptions()?.collect();
            let is: Vec<&'x XmlElement<'t>> = xml.descriptions()?.collect();
            match (was.as_slice(), is.as_slice()) {
                ([], [only]) if rest.holds_only_edited(only) && only.says_nothing_itself() => rest.added = Some(*only),
                _ => {
                    let both = was.iter().zip(is);
                    let filled = both.filter(|(was, is)| was.inside.is_none() && rest.holds_only_edited(is));
                    rest.filled = filled.map(|(_, is)| is).collect();
                }
            }
        }
        for node in &xml.nodes {
            match node {
                XmlNode::Element(_) if std::ptr::eq(root, rdf) => rest.rdf(rdf),
                XmlNode::Element(_) => rest.envelope(root, rdf),
                node => rest.node(node, "the packet", true),
            }
        }
        Some(rest)
    }

    /// Whether there is nothing between the two tags of a description but properties of the edit.
    fn holds_only_edited(&self, description: &XmlElement<'_>) -> bool {
        let is_edited = |node: &XmlNode<'_>| match node {
            XmlNode::Element(property) => self.effect_of(&property.name).is_some(),
            _ => false,
        };
        let inside = description.inside.as_ref();
        let end_tag = inside.map(|inside| self.xml.slice(inside.end..description.at.end));
        let is_plain = end_tag.is_some_and(|tag| tag == format!("</{}>", description.written));
        is_plain && !description.nodes.is_empty() && description.nodes.iter().all(is_edited)
    }

    fn effect_of(&self, (namespace, local): &XmlName<'_>) -> Option<usize> {
        self.effects
            .iter()
            .position(|e| e.namespace == namespace && e.local == *local)
    }

    fn put(&mut self, text: &str, what: String) {
        if !text.is_empty() {
            self.parts.push((self.text.len(), what));
            self.text.push_str(text);
        }
    }

    fn found(&mut self, of: usize, form: Form<'x, 't>) {
        self.found.push(Found {
            of,
            behind: self.text.len(),
            form,
        });
    }

    /// What is neither the packet's frame nor an edited property, as it is written.
    fn node(&mut self, node: &XmlNode<'t>, within: &str, in_wrapper: bool) {
        match node {
            XmlNode::Element(element) => {
                self.says_nothing = false;
                let text = self.xml.slice(element.at.clone());
                self.put(text, format!("the property {}", element.written));
            }
            XmlNode::Text(text) => {
                // Around the packet there may be a byte order mark and NUL bytes.
                let is_quiet = |c: char| is_xml_space(c) || (in_wrapper && matches!(c, '\u{feff}' | '\0'));
                self.says_nothing &= text.chars().all(is_quiet);
                self.put(text, format!("the white space or the text in {within}"));
            }
            XmlNode::Cdata(text) => {
                self.says_nothing = false;
                self.put(text, format!("the text in {within}"));
            }
            XmlNode::Comment(text) => {
                self.says_nothing = false;
                self.put(text, format!("a comment in {within}"));
            }
            XmlNode::Instruction(text) => {
                self.says_nothing &= in_wrapper && (text.starts_with("<?xpacket ") || text.starts_with("<?xml "));
                self.put(text, format!("an instruction in {within}"));
            }
        }
    }

    /// A start tag. `is_quiet` are the attributes that say nothing alone.
    fn start(&mut self, element: &'x XmlElement<'t>, is_quiet: fn(&XmlAttribute<'t>) -> bool, has_properties: bool) {
        let tag = || format!("the tag {}", element.written);
        let mut at = element.open.start + 1 + element.written.len();
        self.put(self.xml.slice(element.open.start..at), tag());
        for attribute in &element.attributes {
            let space = at..attribute.at.start;
            at = attribute.at.end;
            let effect = attribute.name.as_ref().filter(|_| has_properties);
            if let Some(of) = effect.and_then(|name| self.effect_of(name)) {
                self.put(self.xml.slice(space), tag());
                self.found(of, Form::Attribute(attribute));
                continue;
            }
            self.says_nothing &= attribute.name.is_none() || is_quiet(attribute);
            let what = match attribute.name {
                Some(_) => format!("the attribute {} of {}", attribute.written, element.written),
                None => format!("the namespace declaration {}", attribute.written),
            };
            self.put(self.xml.slice(space.start..attribute.at.end), what);
        }
        self.put(self.xml.slice(at..element.open.end), tag());
    }

    fn end(&mut self, element: &XmlElement<'t>) {
        if let Some(inside) = &element.inside {
            let tag = self.xml.slice(inside.end..element.at.end);
            self.put(tag, format!("the end tag {}", element.written));
        }
    }

    fn envelope(&mut self, root: &'x XmlElement<'t>, rdf: &'x XmlElement<'t>) {
        self.start(root, |a| a.is(META, "xmptk") || a.is(META, "xaptk"), false);
        for node in &root.nodes {
            match node {
                XmlNode::Element(element) if std::ptr::eq(element, rdf) => self.rdf(rdf),
                node => self.node(node, root.written, false),
            }
        }
        self.end(root);
    }

    fn rdf(&mut self, rdf: &'x XmlElement<'t>) {
        self.start(rdf, |_| false, false);
        if rdf.inside.is_none() {
            // An empty-element tag, as the two tags that it becomes when a description is added.
            if self.text.ends_with("/>") {
                self.text.truncate(self.text.len() - 2);
            }
            let tags = format!("></{}>", rdf.written);
            self.put(&tags, format!("the end tag {}", rdf.written));
            return;
        }
        for node in &rdf.nodes {
            match node {
                XmlNode::Element(element) if self.added.is_some_and(|added| std::ptr::eq(element, added)) => {
                    for property in element.elements() {
                        if let Some(of) = self.effect_of(&property.name) {
                            self.found(of, Form::Element(property));
                        }
                    }
                }
                XmlNode::Element(element) if element.is(RDF, "Description") => self.description(element),
                node => self.node(node, rdf.written, false),
            }
        }
        self.end(rdf);
    }

    fn description(&mut self, description: &'x XmlElement<'t>) {
        let is_quiet = |a: &XmlAttribute<'t>| (a.is(RDF, "about") || a.is("", "about")) && a.value.is_empty();
        self.start(description, is_quiet, true);
        let is_filled = self.filled.iter().any(|filled| std::ptr::eq(*filled, description));
        if is_filled {
            // The empty-element tag that it was.
            self.text.pop();
            self.put("/>", format!("the tag {}", description.written));
        }
        for node in &description.nodes {
            match node {
                XmlNode::Element(element) => match self.effect_of(&element.name) {
                    Some(of) => self.found(of, Form::Element(element)),
                    None => self.node(node, description.written, false),
                },
                node => self.node(node, description.written, false),
            }
        }
        if !is_filled {
            self.end(description);
        }
    }

    /// What is at this place of the text.
    fn part(&self, at: usize) -> &str {
        let part = self.parts.iter().rev().find(|(start, _)| *start <= at);
        part.filter(|_| at < self.text.len())
            .map_or("the end of the packet", |(_, what)| what)
    }

    fn all(&self, of: usize) -> Vec<&Found<'x, 't>> {
        self.found.iter().filter(|found| found.of == of).collect()
    }
}

/// The comparison of two XMP packets (see [`compare_inside`]); `None` for a photo without one.
pub(crate) fn compare_xmp(before: Option<&[u8]>, after: Option<&[u8]>, effects: &[&Effect]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut known = Vec::new();
    for effect in effects {
        let is_it = |tag: &&(&str, &str, &str, &str, &str)| tag.0 == effect.tag.group && tag.1 == effect.tag.name;
        match (XMP_TAGS.iter().find(is_it), physical(&effect.tag)) {
            (Some((_, _, namespace, local, container)), Some(tag)) => known.push(XmpEffect {
                effect,
                namespace,
                local,
                container: if tag.lang_alt || tag.kind == TagKind::List {
                    container
                } else {
                    ""
                },
                is_list: tag.kind == TagKind::List,
                has_languages: tag.lang_alt,
                planned: effect.value.clone().unwrap_or_default(),
            }),
            _ => violations.push(not_checkable(effect)),
        }
    }
    // A packet that is there must be read: an unreadable one is never taken for none.
    fn xml(packet: Option<&[u8]>) -> Option<Option<Xml<'_>>> {
        packet.map(|bytes| Xml::parse(std::str::from_utf8(bytes).ok()?))
    }
    let (old_xml, new_xml) = (xml(before), xml(after));
    let not_understood =
        |whose: &str| format!("the XMP packet of the {whose} cannot be compared: it is not understood");
    let (old, new) = match (&old_xml, &new_xml) {
        (Some(None), _) => return [violations, vec![not_understood("photo")]].concat(),
        (_, Some(None)) => return [violations, vec![not_understood("prepared file")]].concat(),
        (old, new) => (
            old.as_ref().and_then(Option::as_ref),
            new.as_ref().and_then(Option::as_ref),
        ),
    };
    let (old_rest, new_rest) = (
        old.map(|xml| Rest::of(xml, &known, None)),
        new.map(|xml| Rest::of(xml, &known, old)),
    );
    let (old, new) = match (old_rest, new_rest) {
        (Some(None), _) => return [violations, vec![not_understood("photo")]].concat(),
        (_, Some(None)) => return [violations, vec![not_understood("prepared file")]].concat(),
        (old, new) => (old.flatten(), new.flatten()),
    };
    let text = |rest: &Option<Rest<'_, '_>>| rest.as_ref().map(|rest| rest.text.clone());
    let outside_is_same = text(&old) == text(&new);
    match (&old, &new) {
        (Some(old), Some(new)) if !outside_is_same => {
            let same = old.text.bytes().zip(new.text.bytes()).take_while(|(a, b)| a == b);
            let at = same.count();
            let (was, is) = (old.part(at), new.part(at));
            violations.push(if was == is {
                format!("the XMP packet changed outside the edited properties: {was}")
            } else {
                format!("the XMP packet changed outside the edited properties: {was}; {is} is there now")
            });
        }
        (Some(old), None) if !old.says_nothing => {
            violations.push("the XMP packet was removed, although it holds more than what the edit removes".to_string())
        }
        (None, Some(new)) if !new.says_nothing => {
            violations.push("the new XMP packet holds more than the edited properties".to_string());
        }
        _ => {}
    }
    for (of, effect) in known.iter().enumerate() {
        let founds = |rest: &Option<Rest<'_, '_>>| rest.as_ref().map_or(0, |rest| rest.all(of).len());
        if founds(&old) > 1 || founds(&new) > 1 {
            violations.push(format!("the XMP packet holds {} more than once", effect.effect.tag));
            continue;
        }
        let was = old.as_ref().and_then(|rest| Some((rest.xml, *rest.all(of).first()?)));
        let is = new.as_ref().and_then(|rest| Some((rest.xml, *rest.all(of).first()?)));
        if let Err(what) = effect.compare(was, is, outside_is_same) {
            violations.push(format!("{} in the XMP packet: {what}", effect.effect.tag));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{self, Coding, JpegSpec};

    fn with(segments: Vec<Vec<u8>>) -> Vec<u8> {
        synth::jpeg(&JpegSpec {
            segments,
            ..JpegSpec::default()
        })
        .unwrap()
    }

    #[test]
    fn a_plain_file_is_understood_and_editable() {
        for coding in [Coding::Baseline, Coding::BaselineMultiScan, Coding::Progressive] {
            let bytes = synth::jpeg(&JpegSpec {
                coding,
                restart_interval: 4,
                ..JpegSpec::default()
            })
            .unwrap();
            let s = inspect(&bytes);
            assert_eq!(s.problems, Vec::<String>::new(), "{coding:?}");
            assert_eq!(s.trailer_length, 0);
            assert_eq!(s.frame.map(|f| (f.width, f.height, f.components)), Some((64, 48, 3)));
            assert_eq!(
                s.segments.iter().map(|x| x.length).sum::<u64>() + 4,
                bytes.len() as u64,
                "SOI and EOI are the rest"
            );
            assert_eq!(s.refusal(), None);
            assert_eq!(s.refusal_for(&[Container::Xmp, Container::Iptc]), None);
        }
    }

    #[test]
    fn segments_are_classified_by_their_first_bytes() {
        let bytes = with(vec![
            synth::segment(0xe1, b"Exif\0\0II*\0\x08\0\0\0\0\0\0\0\0\0").unwrap(),
            synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
            synth::iptc_segment(&["a"]).unwrap(),
            synth::segment(0xe2, b"ICC_PROFILE\0\x01\x01profile").unwrap(),
            synth::segment(0xee, b"Adobe\0d\0\0\0\0\x01").unwrap(),
            synth::segment(0xec, b"Ducky\0\x01\0\x04\0\0\0d").unwrap(),
            synth::segment(0xfe, b"a comment").unwrap(),
        ]);
        let classes: Vec<SegmentClass> = inspect(&bytes).segments.iter().map(|s| s.class).collect();
        use SegmentClass::*;
        assert_eq!(
            classes,
            [
                Jfif,
                Exif,
                Xmp,
                PhotoshopIrb,
                Icc,
                Adobe,
                Ducky,
                Comment,
                Decoding,
                Decoding,
                Decoding,
                Decoding,
                Decoding
            ]
        );
    }

    /// Structures that an edit leaves as they are and may still make wrong (SPEC.md §6.2): the edit is
    /// not refused, and the review says so of each kind that is there.
    #[test]
    fn structures_that_an_edit_may_make_wrong_are_announced() {
        let trailing = |trailer: Vec<u8>| {
            synth::jpeg(&JpegSpec {
                trailer,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "6 bytes after the end of the picture data that FastTagger does not recognise",
                trailing(b"MOTION".to_vec()),
            ),
            // Padding is not known to be only padding.
            (
                "512 bytes after the end of the picture data that FastTagger does not recognise",
                trailing(vec![0; 512]),
            ),
            (
                "index of further pictures (MPF) cannot be read",
                with(vec![synth::segment(0xe2, b"MPF\0MM\0*\0\0\0\x08").unwrap()]),
            ),
            (
                "index of further pictures (MPF) is there more than once",
                with(vec![
                    synth::mpf_segment(&[(0, 0, 0)], false).unwrap(),
                    synth::mpf_segment(&[(0, 0, 0)], false).unwrap(),
                ]),
            ),
            (
                "content credentials",
                with(vec![synth::segment(0xeb, b"JP\0\x01\0\0\0\x01jumb").unwrap()]),
            ),
        ];
        for (expected, bytes) in cases {
            let structure = inspect(&bytes);
            assert_eq!(structure.problems, Vec::<String>::new(), "{expected}");
            for containers in [&[Container::Xmp][..], &[Container::Iptc], &BOTH] {
                assert_eq!(structure.refusal_for(containers), None, "{expected}");
                let announced = said_of(&structure, containers);
                assert!(announced.contains(expected), "{expected}: {announced}");
            }
            // Nothing is announced for a photo that is not edited.
            assert_eq!(structure.risks_for(&[]), [], "{expected}");
        }
    }

    /// ExifTool corrects the positions inside an AFCP trailer in each file that it writes, and
    /// FastTagger does not: our result would keep less than its result keeps.
    #[test]
    fn an_afcp_trailer_keeps_the_photo_read_only() {
        let trailing = |trailer: Vec<u8>| {
            inspect(
                &synth::jpeg(&JpegSpec {
                    trailer,
                    ..JpegSpec::default()
                })
                .unwrap(),
            )
        };
        let record = |mark: &[u8], rest: &[u8]| [mark, rest].concat();
        for mark in [b"AXS!", b"AXS*"] {
            let body = [record(mark, &[1, 0, 1, 0, 0, 0, 0, 0]), b"IPTC-data".to_vec()].concat();
            let end = record(mark, &[0, 0, 2, 0x67, 0, 0, 0, 0]);
            let whole = [body.clone(), end.clone()].concat();
            let cases: [Vec<u8>; 4] = [
                whole.clone(),
                // Something else in front of it, behind it, and a further image.
                [b"junk in front of it".to_vec(), whole.clone()].concat(),
                [
                    whole.clone(),
                    synth::samsung_trailer(&[(0x0a01, "Image_UTC_Data", b"1700000000000")]),
                ]
                .concat(),
                [small(2), whole.clone()].concat(),
            ];
            for trailer in cases {
                let structure = trailing(trailer);
                let refusal = structure.refusal().unwrap();
                assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
                assert!(refusal.message.contains("an AFCP trailer"), "{}", refusal.message);
                assert!(structure.refusal_for(&[Container::Xmp]).is_some());
            }
            // A mark that is there once only, or in two different forms, is no AFCP trailer: ExifTool
            // leaves such data as it is.
            let one = trailing(record(mark, b"whatever"));
            assert_eq!(one.refusal(), None);
            let other: &[u8] = if mark == b"AXS!" { b"AXS*" } else { b"AXS!" };
            let mixed = trailing([record(mark, b"12345678"), record(other, b"12345678")].concat());
            assert_eq!(mixed.refusal(), None);
            let near = trailing([mark.to_vec(), mark.to_vec()].concat());
            assert_eq!(near.refusal(), None);
        }
    }

    #[test]
    fn unverifiable_structures_are_read_only() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "extended XMP",
                with(vec![
                    synth::segment(0xe1, b"http://ns.adobe.com/xmp/extension/\0GUID").unwrap(),
                ]),
            ),
            (
                "more than one XMP segment",
                with(vec![
                    synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
                    synth::xmp_segment(&synth::xmp_packet(&["b"])).unwrap(),
                ]),
            ),
            ("not fully understood", with(vec![])[..200].to_vec()),
            ("not fully understood", b"not a jpeg at all".to_vec()),
        ];
        for (expected, bytes) in cases {
            let refusal = inspect(&bytes)
                .refusal()
                .unwrap_or_else(|| unreachable!("{expected} must be refused"));
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(refusal.message.contains(expected), "{expected}: {}", refusal.message);
        }
    }

    /// The packet of an extended part that holds a city.
    fn part_with(property: &str) -> String {
        format!(
            "<x:xmpmeta xmlns:x='{META}'><r:RDF xmlns:r='{RDF}'><r:Description r:about='' xmlns:dc='{DUBLIN_CORE}' \
             xmlns:photoshop='{PHOTOSHOP}'>{property}</r:Description></r:RDF></x:xmpmeta>"
        )
    }

    /// The standard packet with these keywords, which says in this way that it continues.
    fn continued(keywords: &[&str], note: &str) -> Vec<u8> {
        let about = format!("rdf:about='' xmlns:note='{XMP_NOTE}' {note}");
        synth::xmp_segment(&synth::xmp_packet(keywords).replace("rdf:about=''", &about)).unwrap()
    }

    /// A photo with extended XMP in parts of 100 bytes: the standard packet first.
    fn with_extended(keywords: &[&str], property: &str) -> Vec<Vec<u8>> {
        let (name, mut segments) = synth::extended_xmp(&part_with(property), 100).unwrap();
        segments.insert(0, continued(keywords, &format!("note:HasExtendedXMP='{name}'")));
        segments
    }

    const CITY: &str = "<photoshop:City>Oslo</photoshop:City>";

    #[test]
    fn extended_xmp_is_editable_only_when_it_is_complete_and_named() {
        let sound = with_extended(&["old"], CITY);
        assert_eq!(sound.len(), 4, "the packet and three parts");
        let says = |segments: Vec<Vec<u8>>| inspect(&with(segments)).refusal().map(|r| r.message);
        assert_eq!(says(sound.clone()), None);
        // In any order of the segments.
        let mut turned = sound.clone();
        turned.rotate_left(2);
        assert_eq!(says(turned), None);
        let parts = sound[1..].to_vec();
        let (name, _) = synth::extended_xmp(&part_with(CITY), 100).unwrap();
        let noted = |note: String| says([vec![continued(&["old"], &note)], parts.clone()].concat());
        // The name as an attribute, under any prefix; the digits of the MD5 in either case, as long
        // as the two say it alike.
        assert_eq!(noted(format!("note:HasExtendedXMP='{name}'")), None);
        let lower = part_with(CITY);
        let (_, small) = synth::extended_xmp(&lower, 100).unwrap();
        let small: Vec<Vec<u8>> = small
            .iter()
            .map(|segment| {
                let mut segment = segment.clone();
                let at = 4 + EXTENDED_XMP_HEADER.len();
                segment[at..at + 32].make_ascii_lowercase();
                segment
            })
            .collect();
        let packet = continued(
            &["old"],
            &format!("note:HasExtendedXMP='{}'", name.to_ascii_lowercase()),
        );
        assert_eq!(says([vec![packet], small].concat()), None);
        // As an element.
        let element = format!("<note:HasExtendedXMP>{name}</note:HasExtendedXMP></rdf:Description>");
        let as_element = |text: &str| {
            let packet = synth::xmp_packet(&["old"])
                .replace("rdf:about=''", &format!("rdf:about='' xmlns:note='{XMP_NOTE}'"))
                .replace("</rdf:Description>", text);
            says([vec![synth::xmp_segment(&packet).unwrap()], parts.clone()].concat())
        };
        assert_eq!(as_element(&element), None);
        // Named twice, in another way than as a text, in other letters, in another namespace, or
        // not at all; and as the text of something else.
        let not_named = "the file's extended XMP is not the part that its XMP packet names";
        let doubled = format!("note:HasExtendedXMP='{name}' xmlns:n2='{XMP_NOTE}' n2:HasExtendedXMP='{name}'");
        for refused in [
            noted(doubled),
            noted(format!("note:HasExtendedXMP=' {name}'")),
            noted(format!("note:HasExtendedXMP='{}'", name.to_ascii_lowercase())),
            noted(format!("note:hasExtendedXMP='{name}'")),
            noted(format!("xmlns:o='urn:o' o:HasExtendedXMP='{name}'")),
            noted(String::new()),
            noted(format!("xmlns:o='urn:o' o:text='HasExtendedXMP={name}'")),
            as_element(
                &element
                    .replace("HasExtendedXMP>", "HasExtendedXMP xml:lang='en'>")
                    .replacen("</note:HasExtendedXMP xml:lang='en'>", "</note:HasExtendedXMP>", 1),
            ),
            as_element(&element.replace(&name, &format!("<r:li xmlns:r='{RDF}'>{name}</r:li>"))),
        ] {
            assert!(
                refused.as_deref().is_some_and(|message| message.contains(not_named)),
                "{refused:?}"
            );
        }
        // A packet that only speaks of it does not continue anywhere.
        let spoken = synth::xmp_segment(&synth::xmp_packet(&["HasExtendedXMP"])).unwrap();
        assert_eq!(says(vec![spoken]), None);

        let segment = |length: u32, at: u32, part: &[u8]| synth::extended_xmp_segment(&name, length, at, part).unwrap();
        let whole = part_with(CITY).into_bytes();
        let length = whole.len() as u32;
        let packet = sound[0].clone();
        let cases: Vec<(&str, Vec<Vec<u8>>)> = vec![
            ("names an extended part that is not there", vec![packet.clone()]),
            ("is missing", sound[..sound.len() - 1].to_vec()),
            ("is missing", [vec![packet.clone()], sound[2..].to_vec()].concat()),
            ("overlap", [sound.clone(), vec![sound[2].clone()]].concat()),
            (
                "overlap",
                vec![
                    packet.clone(),
                    segment(length, 0, &whole[..50]),
                    segment(length, 49, &whole[49..]),
                ],
            ),
            (
                "longer than it says",
                vec![packet.clone(), segment(length - 1, 0, &whole)],
            ),
            (
                "the same name and length",
                vec![
                    packet.clone(),
                    segment(length, 0, &whole[..50]),
                    segment(length + 1, 50, &whole[50..]),
                ],
            ),
            (
                "does not have the MD5",
                vec![
                    packet.clone(),
                    segment(length, 0, part_with(CITY).replace("Oslo", "Bonn").as_bytes()),
                ],
            ),
            (
                "cannot be read",
                [sound.clone(), vec![segment(length, length, b"")]].concat(),
            ),
            (
                "more than one XMP segment",
                [
                    sound.clone(),
                    vec![synth::xmp_segment(&synth::xmp_packet(&["b"])).unwrap()],
                ]
                .concat(),
            ),
        ];
        for (words, segments) in cases {
            let message = says(segments).expect(words);
            assert!(message.contains(words), "{words}: {message}");
        }
        // Behind the start of the image data.
        let photo = with(sound[..sound.len() - 1].to_vec());
        let end = photo.len() - 2;
        let behind = [&photo[..end], sound.last().unwrap(), &photo[end..]].concat();
        let message = inspect(&behind).refusal().unwrap().message;
        assert!(message.contains("behind the start of the picture data"), "{message}");
    }

    /// Every byte of the extended segments and every byte of the name in the packet counts: the
    /// prepared file is refused when one of them is another.
    #[test]
    fn no_byte_of_the_extended_part_can_be_another_in_a_prepared_file() {
        let source = with(with_extended(&["old"], CITY));
        let edited = with(with_extended(&["old", "new"], CITY));
        let (before, after) = (inspect(&source), inspect(&edited));
        assert_eq!(compare(&before, &after, &[Container::Xmp]), Vec::<String>::new());
        let plan = footprint(&[("XMP-dc", "Subject", &["old", "new"])], false, false);
        let inside = |bytes: &[u8]| compare_inside((&before, &source), (&inspect(bytes), bytes), &plan);
        nothing_found(inside(&edited), "the edit");
        let mut tampered = 0;
        for segment in after.segments.iter().filter(|s| s.class == SegmentClass::ExtendedXmp) {
            for at in segment.offset..segment.offset + segment.length {
                let mut bytes = edited.clone();
                bytes[at as usize] ^= 1;
                assert!(
                    !compare(&before, &inspect(&bytes), &[Container::Xmp]).is_empty(),
                    "byte {at}"
                );
                tampered += 1;
            }
        }
        assert!(tampered > 500, "{tampered}");
        let (name, _) = synth::extended_xmp(&part_with(CITY), 100).unwrap();
        let start = edited.windows(32).position(|w| w == name.as_bytes()).unwrap();
        for at in start..start + 32 {
            let mut bytes = edited.clone();
            bytes[at] ^= 1;
            assert!(
                !compare(&before, &inspect(&bytes), &[Container::Xmp]).is_empty(),
                "{at}"
            );
            assert!(!inside(&bytes).is_empty(), "{at}");
        }

        let found = |segments: Vec<Vec<u8>>, words: &str| {
            let bytes = with(segments);
            finds(&compare(&before, &inspect(&bytes), &[Container::Xmp]), words, words);
        };
        let of = || with_extended(&["old", "new"], CITY);
        // A part that is gone, a part that moved, and a packet that changed places with a part: the
        // extended part is complete in the last two.
        let last = of().len() - 1;
        found(of()[..last].to_vec(), "is missing");
        let mut moved = of();
        moved.swap(1, 2);
        found(moved, "changed, added, removed or reordered");
        let mut changed_places = of();
        changed_places.swap(0, 1);
        found(changed_places, "not where it was between its extended segments");
        // All of it taken into the packet, as the oracle does it; or a new, complete part.
        found(
            vec![continued(&["old", "new"], "")],
            "changed, added, removed or reordered",
        );
        found(
            with_extended(&["old", "new"], "<photoshop:City>Bonn</photoshop:City>"),
            "changed, added, removed or reordered",
        );
        let other = with(with_extended(&["old", "new"], "<photoshop:City>Bonn</photoshop:City>"));
        finds(&inside(&other), "the extended part of the XMP changed", "another part");
    }

    #[test]
    fn an_edited_property_that_is_in_the_extended_part_is_found() {
        let keyword = |name: &str| format!("<dc:{name}><r:Bag><r:li>extended</r:li></r:Bag></dc:{name}>");
        let cases = [
            (CITY.to_string(), None),
            (
                keyword("subject"),
                Some("XMP-dc:Subject is in the extended part of the XMP too"),
            ),
            (
                keyword("Subject"),
                Some("XMP-dc:Subject is in the extended part of the XMP too"),
            ),
            // Inside of another property, it is a part of that one.
            (
                "<photoshop:City r:parseType='Resource'><dc:subject>a</dc:subject></photoshop:City>".to_string(),
                None,
            ),
        ];
        let plan = footprint(&[("XMP-dc", "Subject", &["old", "new"])], false, false);
        for (property, expected) in cases {
            let source = with(with_extended(&["old"], &property));
            let prepared = with(with_extended(&["old", "new"], &property));
            let found = compare_inside((&inspect(&source), &source), (&inspect(&prepared), &prepared), &plan);
            match expected {
                None => nothing_found(found, &property),
                Some(words) => finds(&found, words, &property),
            }
        }
        // As an attribute; and an extended part that is not understood, or holds something beside.
        let odd = |text: String, words: &str| {
            let (name, parts) = synth::extended_xmp(&text, 100).unwrap();
            let of = |keywords: &[&str]| {
                let packet = continued(keywords, &format!("note:HasExtendedXMP='{name}'"));
                with([vec![packet], parts.clone()].concat())
            };
            let (source, prepared) = (of(&["old"]), of(&["old", "new"]));
            let found = compare_inside((&inspect(&source), &source), (&inspect(&prepared), &prepared), &plan);
            finds(&found, words, words);
        };
        odd(
            part_with("").replace("r:about=''", "r:about='' dc:subject='x'"),
            "XMP-dc:Subject is in the extended part",
        );
        odd("<a>no packet</a>".to_string(), "it is not understood");
        odd(part_with(CITY).replace("</x:xmpmeta>", ""), "it is not understood");
        odd(
            part_with(CITY).replace("</r:RDF>", "</r:RDF><r:RDF><r:Description/></r:RDF>"),
            "it is not understood",
        );
        odd(
            part_with(CITY).replace("</r:Description>", "</r:Description><r:Seq/>"),
            "it is not understood",
        );
    }

    const BOTH: [Container; 2] = [Container::Xmp, Container::Iptc];

    /// What is said of an edit of these containers: the refusal, or everything that is announced.
    /// Empty: nothing is.
    fn said_of(structure: &JpegStructure, containers: &[Container]) -> String {
        match structure.refusal_for(containers) {
            Some(refusal) => format!("REFUSED {}", refusal.message),
            None => structure
                .risks_for(containers)
                .iter()
                .map(Risk::sentence)
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    /// What is said of an edit of the XMP packet and the IPTC block ([`said_of`]).
    fn said_for_both(bytes: &[u8]) -> String {
        said_of(&inspect(bytes), &BOTH)
    }

    /// Such bytes, and a number next to one of them, are no distance in these small files.
    const FILLER: u8 = 3;

    /// A segment of an unknown kind with this number in it, behind `before` bytes that hold no
    /// position. The content is as long for every number.
    fn holding(number: &[u8], before: usize) -> Vec<u8> {
        let mut payload = vec![FILLER; 40];
        payload[before..before + number.len()].copy_from_slice(number);
        synth::segment(0xe4, &payload).unwrap()
    }

    /// Where the parts of a file are, as `(name, position)`.
    fn parts_of(bytes: &[u8], is: impl Fn(&Segment) -> bool) -> Vec<Segment> {
        inspect(bytes).segments.into_iter().filter(|s| is(s)).collect()
    }

    /// Rules 1, 2 and 4 of SPEC.md §6.3, with rule 3 for what is none of these: which class a segment
    /// has, and whether it may move.
    #[test]
    fn a_segment_that_is_not_read_may_move_by_what_its_content_is() {
        use SegmentClass::{Bound, SamsungCamera, UnknownApp, Zeros};
        let samsung = synth::samsung_camera_block(0x1357_2468);
        let real = "the edit would make the positions or the signature in it wrong";
        // Of no number in these is the distance between two points of the file.
        let cases: Vec<(u8, Vec<u8>, SegmentClass, &str)> = vec![
            (0xeb, vec![0; 2], Zeros, ""),
            (0xe5, vec![0; 60_000], Zeros, ""),
            (0xe9, vec![], Zeros, ""),
            (0xe5, [vec![0; 400], vec![1]].concat(), UnknownApp, ""),
            (0xe4, samsung.clone(), SamsungCamera, ""),
            (0xe9, samsung.clone(), SamsungCamera, ""),
            (0xeb, samsung.clone(), UnknownApp, ""),
            (0xe7, b"camera-private-data".to_vec(), UnknownApp, ""),
            (0xe8, b"SPIFF\0\x01\x02".to_vec(), Bound, real),
            (0xe8, b"SEAL\0<seal seal=1 b=F~S,s~f/>".to_vec(), Bound, real),
            (0xe9, b"<seal seal=1 b=F~S,s~f/>".to_vec(), Bound, real),
            (0xe4, b"SCALADO\0\0\0\0\0".to_vec(), Bound, real),
        ];
        for (marker, payload, class, words) in cases {
            let what = format!("APP{} of {} bytes, {class:?}", marker & 0x0f, payload.len());
            let segment = synth::segment(marker, &payload).unwrap();
            let before = with(vec![segment.clone()]);
            assert!(inspect(&before).has(class), "{what}");
            let announced = said_for_both(&before);
            assert!(announced.contains(words), "{what}: {announced}");
            assert_eq!(announced.is_empty(), words.is_empty(), "{what}: {announced}");
            assert!(!announced.contains("REFUSED"), "{what}: {announced}");
            // The prepared file: it moved, and nothing else is different. What was announced is
            // accepted.
            let packet = synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
            let after = with(vec![packet.clone(), segment.clone()]);
            let found = compare(&inspect(&before), &inspect(&after), &[Container::Xmp]);
            assert_eq!(found, Vec::<String>::new(), "{what}");
            // In front of an EXIF block no edit moves it, so that was not announced, and a writer that
            // puts the packet in front of it is found. (Where nothing is searched for in it.)
            if class != UnknownApp {
                let exif = synth::exif_segment(6, None).unwrap();
                let before = inspect(&with(vec![segment.clone(), exif.clone()]));
                let found = said_of(&before, &[Container::Xmp]);
                assert_eq!(found.is_empty(), class != Bound, "{what}: {found}");
                let moved = with(vec![packet, segment.clone(), exif]);
                let found = compare(&before, &inspect(&moved), &[Container::Xmp]);
                let expected: &[&str] = match class {
                    Bound => &["a SPIFF, SEAL or SCALADO segment moved"],
                    _ => &[],
                };
                assert_eq!(found, expected, "{what}");
            }
            let before = with(vec![segment.clone()]);
            // Its bytes are still compared, and its order.
            let mut other = payload.clone();
            other.push(0);
            let changed = with(vec![synth::segment(marker, &other).unwrap()]);
            let found = compare(&inspect(&before), &inspect(&changed), &[Container::Xmp]);
            assert!(
                found.iter().any(|v| v.contains("outside the edit")),
                "{what}: {found:?}"
            );
        }
        // Content credentials are announced with every edit, whatever else is in the segment.
        let credentials = inspect(&with(vec![synth::segment(0xeb, b"JP\0\x01\0\0").unwrap()]));
        assert_eq!(credentials.refusal_for(&BOTH), None);
        assert_eq!(said(&credentials).matches("JUMBF").count(), 1);
        for container in BOTH {
            assert!(said_of(&credentials, &[container]).contains("JUMBF"));
        }
        assert_eq!(credentials.risks_for(&[]), []);
    }

    #[test]
    fn samsungs_camera_block_is_recognised_only_with_all_its_parts_in_their_order() {
        let block = synth::samsung_camera_block(0x1357_2468);
        assert!(is_samsung_camera_block(&block));
        let place = |of: &[u8]| block.windows(of.len()).position(|w| w == of).unwrap();
        let (exposure, large) = (place(&0xae00_0107u32.to_le_bytes()), place(&[0xfc; 4]));
        let no = |what: &str, change: &dyn Fn(&mut Vec<u8>)| {
            let mut changed = block.clone();
            change(&mut changed);
            assert!(!is_samsung_camera_block(&changed), "{what}");
        };
        no("no mark of the exposure block", &|b| b[exposure + 3] = 0xad);
        no("no mark of the large block", &|b| b[large] = 0xfd);
        no("the exposure block does not fit", &|b| b[exposure - 2] = 1);
        no("the large block does not fit", &|b| b[large - 2] = 1);
        no("the exposure block is empty", &|b| b[exposure - 4..exposure].fill(0));
        no("the exposure block runs into the large one", &|b| b[exposure - 3] = 2);
        no("no name", &|b| {
            let name = b.len() - b"ssois\0\0\0\x10\0\0\0optics of a shotssuniqueid\0\0\0\0".len();
            b.truncate(name);
        });
        no("not at a word", &|b| b.insert(0, 1));
        // Either name will do, and only behind the large block.
        let named = |name: &[u8], at: usize| {
            let mut changed = block[..place(b"ssois")].to_vec();
            let at = at.min(changed.len());
            changed.splice(at..at, name.iter().copied());
            is_samsung_camera_block(&changed)
        };
        assert!(named(b"ssois", usize::MAX) && named(b"ssuniqueid", usize::MAX));
        assert!(!named(b"ssoi", usize::MAX) && !named(b"ssois\0\0\0", 0));
        // Any cut of it is something else, until the first name is complete.
        let complete = place(b"ssois") + 5;
        for length in 0..block.len() {
            assert_eq!(
                is_samsung_camera_block(&block[..length]),
                length >= complete,
                "{length}"
            );
        }
    }

    /// Rule 3 of SPEC.md §6.3: every position of a part behind the edit, counted from every point in
    /// front of it, is found, in each byte order and as a 32-bit and a 64-bit number; and a number
    /// that no edit makes wrong is not.
    #[test]
    fn a_number_that_the_edit_would_make_wrong_is_announced_for_a_segment_of_an_unknown_kind() {
        let words = "a number in it may be a position that the edit would make wrong";
        let block = || synth::exif_segment(6, None).unwrap();
        let file = |number: &[u8], before: usize| {
            synth::jpeg(&JpegSpec {
                segments: vec![block(), holding(number, before)],
                trailer: synth::samsung_trailer(&[(0x0a01, "Image_UTC_Data", b"1700000000000")]),
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let plain = file(&[], 0);
        assert_eq!(said_for_both(&plain), "");
        let structure = inspect(&plain);
        let find = |class| structure.segments.iter().find(|s| s.class == class).unwrap();
        let (exif, unknown) = (find(SegmentClass::Exif).offset, find(SegmentClass::UnknownApp));
        let jfif = find(SegmentClass::Jfif).offset;
        let scan = structure.segments.iter().find(|s| s.marker == 0xda).unwrap();
        let image_end = structure.file_length - structure.trailer_length;
        let header = u64::from(plain[scan.offset as usize + 3]);
        // In front of the edit, which is behind the EXIF block.
        let bases = [0, 2, jfif, jfif + 4, exif, exif + 4, exif + 10];
        let mut places = vec![
            scan.offset + 2 + header,
            image_end - 2,
            image_end,
            structure.file_length,
        ];
        for s in structure.segments.iter().filter(|s| s.offset >= unknown.offset) {
            places.extend([s.offset, s.offset + 4, s.offset + s.length]);
        }
        let mut tried = 0;
        for base in bases {
            for place in &places {
                let number = place - base;
                let (narrow, wide) = (number as u32, number);
                let forms: [&[u8]; 4] = [
                    &narrow.to_le_bytes(),
                    &narrow.to_be_bytes(),
                    &wide.to_le_bytes(),
                    &wide.to_be_bytes(),
                ];
                for (form, at) in forms.into_iter().zip([0, 7, 13, 30]) {
                    let found = said_for_both(&file(form, at));
                    // A position of the data behind the image is another rule's, and found there too.
                    let of_the_trailer = "holds the position of the data after the picture data";
                    assert!(
                        found.contains(words) || (*place >= image_end && found.contains(of_the_trailer)),
                        "{place} counted from {base}: {found}"
                    );
                    tried += 1;
                }
            }
        }
        assert!(tried > 500, "{tried}");

        // What no edit makes wrong, as long as it is not by chance one of the distances above:
        // lengths, and distances between two points that lie both behind the edit, or both in front.
        let wrong: HashSet<u64> = bases
            .iter()
            .flat_map(|base| places.iter().map(move |place| place - base))
            .collect();
        let mut right = vec![exif - jfif, exif + 10 - jfif, structure.trailer_length];
        for s in structure.segments.iter().filter(|s| s.offset >= unknown.offset) {
            right.extend([
                s.length,
                s.length - 4,
                // (The place behind that marker is the trailer's: the rule about what refers to it.)
                image_end - 2 - s.offset,
                scan.offset.abs_diff(s.offset),
            ]);
        }
        right.retain(|number| *number > 0 && !wrong.contains(number));
        assert!(right.len() > 10, "{right:?}");
        for number in right {
            let bytes = file(&(number as u32).to_le_bytes(), 12);
            assert_eq!(said_for_both(&bytes), "", "{number}");
        }
        // Nor is the number one off, or a number of 16 bits, found: those are the limits of a search.
        let near = scan.offset as u32 + 1;
        assert!(!wrong.contains(&u64::from(near)));
        assert_eq!(said_for_both(&file(&near.to_le_bytes(), 12)), "");
        assert_eq!(said_for_both(&file(&(scan.offset as u16).to_le_bytes(), 12)), "");
    }

    /// The layout before a program added its XMP packet or its IPTC block is searched too, and the
    /// edit that is asked for decides: what lies wholly behind it is not made wrong.
    #[test]
    fn the_search_knows_the_layout_before_an_earlier_write_and_where_the_edit_is() {
        let words = "a number in it may be a position that the edit would make wrong";
        let block = || synth::exif_segment(6, None).unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
        let iptc = synth::iptc_segment(&["river"]).unwrap();
        let unknown = |number: u32| holding(&number.to_le_bytes(), 8);
        let place = |file: &[u8]| parts_of(file, |s| s.class == SegmentClass::UnknownApp)[0].offset as u32;
        let scan = |file: &[u8]| parts_of(file, |s| s.marker == 0xda)[0].offset as u32;
        for added in [
            vec![packet.clone()],
            vec![iptc.clone()],
            vec![packet.clone(), iptc.clone()],
        ] {
            let before = |n| with(vec![block(), unknown(n)]);
            let after = |n| with([vec![block()], added.clone(), vec![unknown(n)]].concat());
            assert_eq!(said_for_both(&after(0)), "");
            for old in [place(&before(0)), scan(&before(0))] {
                assert_ne!(place(&before(0)), place(&after(0)));
                assert!(said_for_both(&after(old)).contains(words), "{old}");
            }
        }
        // Only the IPTC block was added, to a photo that had XMP.
        let old = scan(&with(vec![block(), packet.clone(), unknown(0)]));
        let now = with(vec![block(), packet.clone(), iptc.clone(), unknown(old)]);
        assert!(said_for_both(&now).contains(words));

        // A distance to a point in front of the edit of one container only: an edit there makes it
        // wrong. (The packet is in front of the segment, so its edit does not. A new packet would go
        // behind the IPTC block, as ExifTool puts it.)
        let from_the_segment = |n| {
            with(vec![
                block(),
                packet.clone(),
                synth::segment(0xfe, b"a comment").unwrap(),
                unknown(n),
                iptc.clone(),
            ])
        };
        let distance = scan(&from_the_segment(0)) - place(&from_the_segment(0));
        let s = inspect(&from_the_segment(distance));
        let announced = said_of(&s, &[Container::Iptc]);
        assert!(announced.contains(words), "the block between them changes: {announced}");
        assert_eq!(said_of(&s, &[Container::Xmp]), "", "both points move together");
    }

    /// The comparison judges what the writer really did, and not what was expected of it.
    #[test]
    fn the_comparison_finds_a_number_that_the_written_file_makes_wrong() {
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
        let unknown = |n: u32| holding(&n.to_le_bytes(), 8);
        // The segment holds its distance from the comment: the edit in front of both is right.
        let file = |n| with(vec![comment.clone(), unknown(n)]);
        let parts = parts_of(&file(0), |s| {
            matches!(s.class, SegmentClass::Comment | SegmentClass::UnknownApp)
        });
        let source = file((parts[1].offset - parts[0].offset) as u32);
        let source = inspect(&source);
        let n = (parts[1].offset - parts[0].offset) as u32;
        assert_eq!(said_of(&source, &[Container::Xmp]), "");
        let in_front = inspect(&with(vec![packet.clone(), comment.clone(), unknown(n)]));
        assert_eq!(compare(&source, &in_front, &[Container::Xmp]), Vec::<String>::new());
        let between = inspect(&with(vec![comment.clone(), packet.clone(), unknown(n)]));
        assert_eq!(
            compare(&source, &between, &[Container::Xmp]),
            ["a segment of an unknown kind moved, and a number in it may be wrong now"]
        );
        // Behind it: it did not move.
        let behind = inspect(&with(vec![comment.clone(), unknown(n), packet.clone()]));
        assert_eq!(compare(&source, &behind, &[Container::Xmp]), Vec::<String>::new());
        // A place in the file is made wrong by the planned edit: it was announced, and accepted.
        let at = file(0);
        let position = parts_of(&at, |s| s.marker == 0xda)[0].offset as u32;
        let source = inspect(&file(position));
        assert!(said_of(&source, &[Container::Xmp]).contains("a number in it may be a position"));
        for k in [0, 1, 2] {
            let mut segments = vec![comment.clone(), unknown(position)];
            segments.insert(k, packet.clone());
            let found = compare(&source, &inspect(&with(segments)), &[Container::Xmp]);
            assert_eq!(found, Vec::<String>::new(), "{k}");
        }
        // Not of another segment: what is announced for one does not cover a second one, here one
        // whose number the planned edit leaves right.
        let pair = |first: u32, second: u32| vec![comment.clone(), unknown(first), holding(&second.to_le_bytes(), 20)];
        let empty = with(pair(0, 0));
        let parts = parts_of(&empty, |s| s.class == SegmentClass::UnknownApp);
        let scan = parts_of(&empty, |s| s.marker == 0xda)[0].offset as u32;
        let between = (parts[1].offset - parts[0].offset) as u32;
        let source = inspect(&with(pair(scan, between)));
        let risks = source.risks_for(&[Container::Xmp]);
        assert_eq!(risks, [Risk::Unknown(parts_index(&source, 0))]);
        let mut segments = pair(scan, between);
        segments.insert(2, packet.clone());
        let found = compare(&source, &inspect(&with(segments)), &[Container::Xmp]);
        assert_eq!(
            found,
            ["a segment of an unknown kind moved, and a number in it may be wrong now"]
        );
        // Counted from the start of the packet that gets longer: it stays, and what is behind it moves.
        // The edit of the packet is announced for that segment.
        let of_packet = |packet: &Vec<u8>, n: u32| inspect(&with(vec![packet.clone(), unknown(n)]));
        let longer = synth::xmp_segment(&synth::xmp_packet(&["river", "lake"])).unwrap();
        let before = of_packet(&packet, packet.len() as u32);
        assert!(said_of(&before, &[Container::Xmp]).contains("a number in it may be a position"));
        let found = compare(&before, &of_packet(&longer, packet.len() as u32), &[Container::Xmp]);
        assert_eq!(found, Vec::<String>::new());
        // Six is the place of JFIF's content: wholly in front of the edit.
        let source = inspect(&file(6));
        assert_eq!(said_of(&source, &[Container::Xmp]), "");
        let after = inspect(&with(vec![packet.clone(), comment.clone(), unknown(6)]));
        assert_eq!(compare(&source, &after, &[Container::Xmp]), Vec::<String>::new());
        // Without JFIF the edit is in front of the first segment, right behind the start marker.
        let bare = |segments: Vec<Vec<u8>>| {
            let spec = JpegSpec {
                jfif: false,
                segments,
                ..JpegSpec::default()
            };
            inspect(&synth::jpeg(&spec).unwrap())
        };
        let scan_of = |s: &JpegStructure| s.segments.iter().find(|s| s.marker == 0xda).unwrap().offset as u32;
        for base in [0, 2] {
            let number = scan_of(&bare(vec![unknown(0)])) - base;
            let source = bare(vec![unknown(number)]);
            let announced = said_of(&source, &[Container::Xmp]);
            assert!(
                announced.contains("a number in it may be a position"),
                "{base}: {announced}"
            );
            let after = bare(vec![packet.clone(), unknown(number)]);
            assert_eq!(
                compare(&source, &after, &[Container::Xmp]),
                Vec::<String>::new(),
                "{base}"
            );
        }
        // A packet that changes its length where it is, and one that goes away.
        let two = |packets: Vec<Vec<u8>>| with([packets, vec![unknown(0)]].concat());
        let scan = parts_of(&two(vec![packet.clone()]), |s| s.marker == 0xda)[0].offset as u32;
        let with_number = |packets: Vec<Vec<u8>>| inspect(&with([packets, vec![unknown(scan)]].concat()));
        let longer = synth::xmp_segment(&synth::xmp_packet(&["river", "lake"])).unwrap();
        for after in [vec![longer], vec![]] {
            let before = with_number(vec![packet.clone()]);
            assert!(said_of(&before, &[Container::Xmp]).contains("a number in it may be a position"));
            let found = compare(&before, &with_number(after), &[Container::Xmp]);
            assert_eq!(found, Vec::<String>::new());
        }
    }

    /// Which of the segments of an unknown kind this is, in the list of the file's segments.
    fn parts_index(structure: &JpegStructure, nth: usize) -> usize {
        let of_kind = structure.segments.iter().enumerate();
        let mut of_kind = of_kind.filter(|(_, s)| s.class == SegmentClass::UnknownApp);
        of_kind.nth(nth).unwrap().0
    }

    /// Rule 5 of SPEC.md §6.3: the place of a segment that moves, in the EXIF block or its maker note.
    #[test]
    fn a_segment_whose_place_the_exif_block_holds_moves_only_where_that_is_announced() {
        let words = "EXIF block may hold the position of a camera segment";
        for payload in [
            vec![0u8; 2],
            synth::samsung_camera_block(0x1357_2468),
            b"private".to_vec(),
        ] {
            let marker = 0xe4;
            let file = |note: &[u8]| {
                with(vec![
                    synth::exif_maker_note_segment(note).unwrap(),
                    synth::segment(marker, &payload).unwrap(),
                ])
            };
            let plain = file(&[FILLER; 12]);
            assert_eq!(said_for_both(&plain), "");
            let parts = parts_of(&plain, |s| s.class == SegmentClass::Exif || s.class.is_opaque());
            let (exif, at) = (parts[0].offset, parts[1].offset);
            for place in [at, at + 4] {
                for base in [0, 2, exif, exif + 4, exif + 10, exif + 10 + 44] {
                    let number = (place - base) as u32;
                    for bytes in [number.to_le_bytes(), number.to_be_bytes()] {
                        let mut note = [FILLER; 12];
                        note[5..9].copy_from_slice(&bytes);
                        let found = said_for_both(&file(&note));
                        assert!(found.contains(words), "{place} from {base}: {found}");
                        let source = inspect(&file(&note));
                        let xmp = synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
                        let note_segment = synth::exif_maker_note_segment(&note).unwrap();
                        let camera = synth::segment(marker, &payload).unwrap();
                        let segments = vec![note_segment.clone(), xmp.clone(), camera.clone()];
                        let found = compare(&source, &inspect(&with(segments)), &[Container::Xmp]);
                        assert_eq!(found, Vec::<String>::new(), "announced, and accepted");
                        // The same file with the packet behind: the edit moves nothing in front
                        // of it, so nothing was announced, and a writer that puts the packet in
                        // front of it is found.
                        let source = inspect(&with(vec![note_segment.clone(), camera.clone(), xmp.clone()]));
                        assert_eq!(said_of(&source, &[Container::Xmp]), "", "{place} from {base}");
                        let edited = synth::xmp_segment(&synth::xmp_packet(&["b"])).unwrap();
                        let moved = vec![note_segment.clone(), edited, camera.clone()];
                        assert_eq!(
                            compare(&source, &inspect(&with(moved)), &[Container::Xmp]),
                            ["a camera segment moved, and the EXIF block may hold its position"]
                        );
                        // Nor may a packet that did not change be at another place.
                        let moved = inspect(&with(vec![note_segment, xmp, camera]));
                        assert_eq!(
                            compare(&source, &moved, &[Container::Xmp]),
                            ["a segment outside the edit was changed, added, removed or reordered"]
                        );
                    }
                }
            }
            let mut note = [FILLER; 12];
            note[5..9].copy_from_slice(&(at as u32 + 1).to_le_bytes());
            assert_eq!(said_for_both(&file(&note)), "", "one off is no place");
        }
    }

    /// A false hit of the search: an EXIF block that fills its segment puts the next one at 65539,
    /// which is also "one SHORT" in every directory of a little-endian block.
    #[test]
    fn the_type_and_the_count_of_an_exif_entry_are_no_place() {
        let full = |value: u32, at: usize| {
            let mut segment = synth::exif_segment(6, None).unwrap();
            segment.resize(65_537, FILLER);
            segment[2..4].copy_from_slice(&65_535u16.to_be_bytes());
            if at > 0 {
                segment[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            synth::jpeg(&JpegSpec {
                jfif: false,
                segments: vec![segment, synth::segment(0xe4, b"private").unwrap()],
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let plain = full(0, 0);
        assert_eq!(
            parts_of(&plain, |s| s.class == SegmentClass::UnknownApp)[0].offset,
            65_539
        );
        let count = plain.windows(4).filter(|w| *w == 65_539u32.to_le_bytes()).count();
        assert_eq!(count, 1, "the entry of the orientation");
        assert_eq!(said_for_both(&plain), "");
        // The same number at any other place counts.
        assert!(said_for_both(&full(65_539, 30_000)).contains("EXIF block may hold"));

        // The directories: the first, its neighbours, and a maker note that is one clean directory.
        let segment = |note: &[u8]| synth::exif_maker_note_segment(note).unwrap()[10..].to_vec();
        let entry = [1u8, 0, 3, 0, 1, 0, 0, 0, 9, 0, 0, 0];
        let clean = [&[1u8, 0][..], &entry, &[0; 4]].concat();
        assert!(entry_numbers(&segment(&clean), 0).contains(&(44 + 2 + 2)));
        let mut odd = clean.clone();
        odd[4] = 77; // no type of TIFF
        assert!(!entry_numbers(&segment(&odd), 0).contains(&(44 + 2 + 2)));
        // Directories that lead to each other, or to nowhere, end.
        let mut circle = segment(&clean);
        circle[4..8].copy_from_slice(&44u32.to_le_bytes());
        circle[44 + 2 + 12..44 + 2 + 16].copy_from_slice(&44u32.to_le_bytes());
        assert!(entry_numbers(&circle, 0).len() == 3);
        for cut in 0..circle.len() {
            entry_numbers(&circle[..cut], 0);
        }
    }

    /// What cannot be searched in full counts as found.
    #[test]
    fn more_than_the_search_looks_for_counts_as_found() {
        let comments = |count: usize| {
            let mut segments = vec![synth::segment(0xfe, b"c").unwrap(); count];
            segments.push(synth::segment(0xe7, b"private-data").unwrap());
            segments
        };
        assert_eq!(said_for_both(&with(comments(20))), "");
        assert!(said_for_both(&with(comments(400))).contains("unknown kind"));
        // Zeros need no search inside, however many segments there are.
        let mut zeros = comments(400);
        zeros.pop();
        zeros.push(synth::segment(0xeb, &[0, 0]).unwrap());
        assert_eq!(said_for_both(&with(zeros)), "");
        // More segments than the EXIF block is searched for.
        let many = |count: usize| {
            // Far from the small numbers of the block.
            let profile = [&b"ICC_PROFILE\0\x01\x01"[..], &[b'p'; 60_000]].concat();
            let mut segments = vec![
                synth::exif_segment(6, None).unwrap(),
                synth::segment(0xe2, &profile).unwrap(),
            ];
            segments.extend(vec![synth::segment(0xeb, &[0, 0]).unwrap(); count]);
            with(segments)
        };
        assert_eq!(said_for_both(&many(EXIF_SEARCHES)), "");
        assert!(said_for_both(&many(EXIF_SEARCHES + 1)).contains("EXIF block may hold"));
    }

    /// A small complete picture, as a camera stores a preview after the first image.
    fn small(seed: u32) -> Vec<u8> {
        synth::jpeg(&JpegSpec {
            width: 16,
            height: 8,
            seed,
            jfif: false,
            ..JpegSpec::default()
        })
        .unwrap()
    }

    fn with_trailer(segments: Vec<Vec<u8>>, trailer: Vec<u8>) -> JpegStructure {
        inspect(
            &synth::jpeg(&JpegSpec {
                segments,
                trailer,
                ..JpegSpec::default()
            })
            .unwrap(),
        )
    }

    /// What is said of an edit of both containers, with [`said_of`].
    fn said(structure: &JpegStructure) -> String {
        said_of(structure, &BOTH)
    }

    /// `bytes` with its one segment of `class` replaced by `with`, as a writer does it that
    /// rewrites a container where it is.
    fn replace_segment(bytes: &[u8], class: SegmentClass, with: &[u8]) -> Vec<u8> {
        let structure = inspect(bytes);
        let segment = structure.segments.iter().find(|s| s.class == class).unwrap();
        let (start, end) = (segment.offset as usize, (segment.offset + segment.length) as usize);
        [&bytes[..start], with, &bytes[end..]].concat()
    }

    #[test]
    fn further_images_that_the_index_lists_are_followed() {
        for little in [false, true] {
            let further = vec![small(2), small(3)];
            let bytes = synth::multi_picture(&JpegSpec::default(), 0, &further, little).unwrap();
            let s = inspect(&bytes);
            assert_eq!(s.problems, Vec::<String>::new());
            let (second, third) = (further[0].len() as u64, further[1].len() as u64);
            assert_eq!(s.trailer_length, second + third);
            let image = |offset, length| TrailerItem {
                kind: TrailerKind::Image,
                offset,
                length,
            };
            assert_eq!(s.trailer, [image(0, second), image(second, third)]);
            assert_eq!(
                s.mpf.iter().map(|e| e.item).collect::<Vec<_>>(),
                [None, Some(0), Some(1)]
            );
            // The places are counted from the index's own header, not from the start of the file.
            let header = s.segments.iter().find(|x| x.class == SegmentClass::Mpf).unwrap().offset + 8;
            assert_eq!(header + u64::from(s.mpf[1].offset), bytes.len() as u64 - second - third);
            assert_eq!(s.refusal(), None, "little-endian: {little}");
            assert_eq!(s.refusal_for(&[Container::Xmp, Container::Iptc]), None);
        }
        // An index of the first image alone refers to nothing after it.
        let alone = inspect(&with(vec![
            synth::mpf_segment(&[(0x0003_0000, 700, 0)], false).unwrap(),
        ]));
        assert_eq!((alone.mpf.len(), alone.refusal()), (1, None));
    }

    #[test]
    fn an_index_that_does_not_lead_exactly_to_an_image_is_announced() {
        let nowhere = "points to a place where no such picture is";
        let good = synth::multi_picture(&JpegSpec::default(), 0, &[small(2), small(3)], false).unwrap();
        let index = inspect(&good)
            .segments
            .iter()
            .find(|s| s.class == SegmentClass::Mpf)
            .unwrap()
            .offset as usize;
        // The entries follow the index's header (8 bytes into the segment) at 50; each has the
        // attributes, the length and the place as four bytes, most significant first.
        let entry = |number: usize| index + 8 + 50 + 16 * number;
        let patched = |patch: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = good.clone();
            patch(&mut bytes);
            said(&inspect(&bytes))
        };
        assert_eq!(patched(&|_| {}), "");
        // A place one byte off, and a length one byte off.
        assert!(patched(&|b| b[entry(1) + 11] ^= 1).contains(nowhere));
        assert!(patched(&|b| b[entry(2) + 7] ^= 1).contains(nowhere));
        // Two entries for one image.
        assert!(patched(&|b| b.copy_within(entry(1)..entry(1) + 16, entry(2))).contains(nowhere));
        // The first entry must be the first image itself.
        assert!(patched(&|b| b[entry(0) + 11] = 1).contains("cannot be read"));
        // The images are gone, or only one is left.
        let first = good.len() - small(2).len() - small(3).len();
        assert!(patched(&|b| b.truncate(first)).contains(nowhere));
        assert!(patched(&|b| b.truncate(first + small(2).len())).contains(nowhere));
        // An image that is cut off is not an image.
        assert!(patched(&|b| b.truncate(b.len() - 1)).contains("does not recognise"));
    }

    #[test]
    fn an_image_that_no_index_lists_is_announced_where_something_could_point_to_it() {
        let plain = with_trailer(vec![], small(2));
        assert_eq!(plain.trailer.len(), 1);
        assert_eq!(plain.trailer[0].kind, TrailerKind::Image);
        assert_eq!(plain.refusal(), None);
        assert_eq!(plain.refusal_for(&[Container::Xmp, Container::Iptc]), None);
        // An EXIF block without a maker note changes nothing.
        let exif = with_trailer(vec![synth::exif_segment(1, None).unwrap()], small(2));
        assert_eq!(said(&exif), "");
        // A maker note, or a segment of an unknown kind, might hold the image's position.
        let note = with_trailer(
            vec![synth::exif_maker_note_segment(b"camera-private").unwrap()],
            small(2),
        );
        assert!(said(&note).contains("no index lists"), "{}", said(&note));
        let unknown = with_trailer(vec![synth::segment(0xe4, b"camera-private").unwrap()], small(2));
        assert!(said(&unknown).contains("no index lists"));
        // With an index that lists the image, the same maker note is no obstacle.
        let spec = JpegSpec {
            segments: vec![synth::exif_maker_note_segment(b"camera-private").unwrap()],
            ..JpegSpec::default()
        };
        let listed = inspect(&synth::multi_picture(&spec, 1, &[small(2)], false).unwrap());
        assert_eq!(said(&listed), "");
        // Of two images after the first, the index lists one: the other is not listed.
        let mut two = synth::multi_picture(&spec, 1, &[small(2)], false).unwrap();
        two.extend_from_slice(&small(3));
        assert!(said(&inspect(&two)).contains("no index lists"));
    }

    #[test]
    fn a_samsung_trailer_is_recognised_only_when_its_directory_accounts_for_every_byte() {
        let trailer = synth::samsung_trailer(&[
            (0x0a01, "Image_UTC_Data", b"1700000000000"),
            (0x0aa1, "MCC_Data", b"242"),
        ]);
        let s = with_trailer(vec![], trailer.clone());
        assert_eq!(
            s.trailer,
            [TrailerItem {
                kind: TrailerKind::SamsungTrailer,
                offset: 0,
                length: trailer.len() as u64
            }]
        );
        assert_eq!(s.refusal(), None);
        assert_eq!(s.refusal_for(&[Container::Xmp, Container::Iptc]), None);
        // After further images, as a phone with two cameras writes it.
        let both = with_trailer(vec![], [small(2), trailer.clone()].concat());
        assert_eq!(
            both.trailer.iter().map(|item| item.kind).collect::<Vec<_>>(),
            [TrailerKind::Image, TrailerKind::SamsungTrailer]
        );
        assert_eq!(both.refusal(), None);

        let damaged = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = trailer.clone();
            change(&mut bytes);
            let s = with_trailer(vec![], bytes);
            assert_eq!(
                s.trailer.iter().map(|item| item.kind).collect::<Vec<_>>(),
                [TrailerKind::Unknown]
            );
            assert!(said(&s).contains("does not recognise"), "{}", said(&s));
        };
        let end = trailer.len();
        damaged(&|b| b[end - 1] = b'X'); // not the closing mark
        damaged(&|b| b[end - 8] += 12); // a directory length that is not the directory's
        damaged(&|b| b[end - 12] -= 1); // a block that ends before the directory starts
        damaged(&|b| b[end - 16] += 1); // a block that starts where no block starts
        damaged(&|b| b[2] ^= 0xff); // a block whose type is not its directory entry's
        damaged(&|b| b[4] = 0xff); // a name longer than its block
        damaged(&|b| b.insert(0, 0)); // a byte that no block holds
        damaged(&|b| b.truncate(7));
        // A directory of no blocks.
        let empty = [
            &b"SEFH"[..],
            &107u32.to_le_bytes(),
            &[0; 4],
            &12u32.to_le_bytes(),
            b"SEFT",
        ]
        .concat();
        damaged(&|b| b.clone_from(&empty));
    }

    #[test]
    fn a_position_of_the_trailing_data_in_a_place_that_cannot_be_followed_is_announced() {
        // The second image's position depends only on the lengths before it, so a first pass
        // with a note of the same length tells it.
        let file = |note: &[u8]| {
            let spec = JpegSpec {
                segments: vec![synth::exif_maker_note_segment(note).unwrap()],
                ..JpegSpec::default()
            };
            synth::multi_picture(&spec, 1, &[small(2)], false).unwrap()
        };
        let first_pass = file(&[0; 12]);
        let position = (first_pass.len() - small(2).len()) as u32;
        let exif = inspect(&first_pass)
            .segments
            .iter()
            .find(|s| s.class == SegmentClass::Exif)
            .unwrap()
            .offset as u32;
        // Counted from the start of the file, of the TIFF block (10 bytes into the segment),
        // and of the maker note (44 bytes into the TIFF block); in both byte orders.
        for base in [0, exif + 10, exif + 10 + 44] {
            for bytes in [(position - base).to_le_bytes(), (position - base).to_be_bytes()] {
                let mut note = [0u8; 12];
                note[5..9].copy_from_slice(&bytes);
                let s = inspect(&file(&note));
                assert_eq!(s.trailer_referrers, ["its EXIF block"], "base {base}");
                assert!(said(&s).contains("its EXIF block holds the position"), "{}", said(&s));
            }
        }
        // Any other number is not a position of the trailing data.
        let mut note = [0u8; 12];
        note[5..9].copy_from_slice(&(position + 1).to_le_bytes());
        assert_eq!(inspect(&file(&note)).refusal(), None);

        // The same for a segment of an unknown kind.
        let with_unknown = |payload: &[u8]| {
            let spec = JpegSpec {
                segments: vec![synth::segment(0xe4, payload).unwrap()],
                ..JpegSpec::default()
            };
            inspect(&synth::multi_picture(&spec, 0, &[small(2)], true).unwrap())
        };
        let position = (with_unknown(&[0; 8]).file_length - small(2).len() as u64) as u32;
        let s = with_unknown(&[&[1, 2, 3, 4][..], &position.to_be_bytes()].concat());
        assert!(
            said(&s).contains("a segment of an unknown kind holds the position"),
            "{}",
            said(&s)
        );
        assert_eq!(with_unknown(&[0; 8]).refusal(), None);

        // A camera's text that spells the position of an image that no index lists.
        let with_text = |text: &str| {
            let info = format!("[picture info]\r\nResolution=1\r\n{text}\r\n");
            with_trailer(vec![synth::segment(0xec, info.as_bytes()).unwrap()], small(2))
        };
        let position = with_text("PreviewAt=000000").file_length - small(2).len() as u64;
        let s = with_text(&format!("PreviewAt={position:06}"));
        assert!(said(&s).contains("a text segment holds the position"), "{}", said(&s));
        assert_eq!(with_text(&format!("PreviewAt={:06}", position + 1)).refusal(), None);
        assert_eq!(with_text(&format!("PreviewAt=1{position:05}")).refusal(), None);
    }

    #[test]
    fn an_exif_block_that_cannot_be_read_to_its_end_counts_as_one_with_a_maker_note() {
        // The EXIF directory lies outside the block: whether there is a maker note is not known.
        let mut segment = synth::exif_maker_note_segment(b"camera-private").unwrap();
        let pointer = 4 + 6 + 8 + 2 + 8; // the value of the first directory's one entry
        segment[pointer..pointer + 4].copy_from_slice(&60_000u32.to_le_bytes());
        let s = with_trailer(vec![segment], small(2));
        let exif = s.exif.as_ref().unwrap();
        assert!(exif.maker_note.is_none() && !exif.understood);
        assert!(said(&s).contains("no index lists"), "{}", said(&s));
        // A maker note that runs past the end of the block.
        let mut segment = synth::exif_maker_note_segment(b"camera-private").unwrap();
        let count = 4 + 6 + 26 + 2 + 4; // the number of bytes of the note
        segment[count..count + 4].copy_from_slice(&60_000u32.to_le_bytes());
        let s = with_trailer(vec![segment], small(2));
        assert!(!s.exif.as_ref().unwrap().understood);
        assert!(said(&s).contains("no index lists"));
        // Blocks that were read to their end, with and without a note.
        let read = |segment: Vec<u8>| inspect(&with(vec![segment])).exif.unwrap();
        assert!(read(synth::exif_segment(6, None).unwrap()).understood);
        let noted = read(synth::exif_maker_note_segment(b"camera-private").unwrap());
        assert!(noted.understood && noted.maker_note.is_some_and(|note| (note.0, note.1) == (44, 14)));
    }

    #[test]
    fn an_edit_that_would_change_what_lies_between_the_index_and_its_images_is_announced() {
        let between = "between the photo's index of further pictures";
        let layout = |segments: Vec<Vec<u8>>, index_at: usize| {
            let spec = JpegSpec {
                segments,
                ..JpegSpec::default()
            };
            inspect(&synth::multi_picture(&spec, index_at, &[small(2)], false).unwrap())
        };
        let xmp = || synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
        let iptc = || synth::iptc_segment(&["a"]).unwrap();
        let exif = || synth::exif_segment(1, None).unwrap();
        let said = |s: &JpegStructure, containers: &[Container]| said_of(s, containers);
        let nothing =
            |s: &JpegStructure, containers: &[Container]| assert_eq!(said(s, containers), "", "{containers:?}");

        // Everything that changes is before the index: the index and the images move together.
        let before = layout(vec![exif(), xmp(), iptc()], 3);
        nothing(&before, &BOTH);
        // A container behind the index would be rewritten there.
        let behind = layout(vec![exif(), xmp(), iptc()], 2);
        assert_eq!(behind.refusal(), None, "the structure itself is fine");
        assert!(said(&behind, &[Container::Iptc]).contains(between));
        nothing(&behind, &[Container::Xmp]);
        // A container that does not exist yet is created behind the EXIF block.
        let exif_behind = layout(vec![exif()], 0);
        assert!(said(&exif_behind, &[Container::Xmp]).contains(between));
        nothing(&layout(vec![exif()], 1), &[Container::Xmp]);
        // Without an EXIF block it is created at the front.
        nothing(&layout(vec![], 0), &BOTH);
        // An index that does not lead to its images, and one that is there twice, are announced with
        // every edit.
        let spec = JpegSpec {
            trailer: small(2),
            ..JpegSpec::default()
        };
        for indexes in [1, 2] {
            let index = synth::mpf_segment(&[(0, 0, 0), (0x0001_0001, 5, 5)], false).unwrap();
            let mut spec = spec.clone();
            spec.segments = vec![index; indexes];
            let s = inspect(&synth::jpeg(&spec).unwrap());
            assert_eq!(s.refusal(), None);
            let words = match indexes {
                1 => "points to a place where no such picture is",
                _ => "is there more than once",
            };
            assert!(said(&s, &BOTH).contains(words), "{}", said(&s, &BOTH));
        }
        let unread = layout(vec![synth::segment(0xe2, b"MPF\0MM\0*\0\0\0\x08").unwrap()], 0);
        assert!(said(&unread, &BOTH).contains("is there more than once"));
        let unread = inspect(&with(vec![synth::segment(0xe2, b"MPF\0MM\0*\0\0\0\x08").unwrap()]));
        assert_eq!(unread.problems, Vec::<String>::new());
        assert!(said(&unread, &BOTH).contains("cannot be read"));
    }

    /// An EXIF segment with these entries (tag, type, count, value) in its first directory, in its
    /// Exif directory, in the Interoperability directory, and in the second directory of the chain.
    fn exif_with(little: bool, directories: [&[(u16, u16, u32, u32)]; 4]) -> Vec<u8> {
        let u16_of = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let u32_of = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let [first, own, interop, second] = directories;
        let size = |entries: usize| (2 + 12 * entries + 4) as u32;
        let own_at = 8 + size(first.len() + 1);
        let interop_at = own_at + size(own.len() + 1);
        let second_at = interop_at + size(interop.len());
        let first = [first, &[(0x8769, 4, 1, own_at)]].concat();
        let own = [own, &[(0xa005, 4, 1, interop_at)]].concat();
        let mut tiff = if little { b"II\x2a\0" } else { b"MM\0\x2a" }.to_vec();
        tiff.extend(u32_of(8));
        for (entries, next) in [
            (first.as_slice(), second_at),
            (own.as_slice(), 0),
            (interop, 0),
            (second, 0),
        ] {
            tiff.extend(u16_of(entries.len() as u16));
            for (tag, kind, count, value) in entries {
                tiff.extend(u16_of(*tag));
                tiff.extend(u16_of(*kind));
                tiff.extend(u32_of(*count));
                tiff.extend(u32_of(*value));
            }
            tiff.extend(u32_of(next));
        }
        tiff.extend(b"the bytes of a note");
        synth::segment(0xe1, &[&b"Exif\0\0"[..], &tiff].concat()).unwrap()
    }

    #[test]
    fn a_maker_note_is_found_in_every_directory_and_in_a_damaged_block() {
        let read = |segment: Vec<u8>| inspect(&with(vec![segment])).exif.unwrap();
        let note = (0x927c, 7, 8, 20);
        for little in [true, false] {
            let none = read(exif_with(little, [&[], &[], &[], &[]]));
            assert!(none.understood && !none.may_have_a_maker_note());
            for directory in 0..4 {
                let mut directories: [&[(u16, u16, u32, u32)]; 4] = [&[]; 4];
                let entries = [note];
                directories[directory] = &entries;
                let segment = exif_with(little, directories);
                let exif = read(segment.clone());
                assert!(exif.may_have_a_maker_note(), "{little} {directory}");
                // The directory that a camera has it in.
                assert_eq!(exif.maker_note.is_some(), directory == 1);
                // Such a note may hold the position of an image that no index lists.
                let with_more = with_trailer(vec![segment.clone()], small(2));
                assert!(said(&with_more).contains("no index lists"), "{little} {directory}");
                // Whatever of the pointers to the directories is damaged.
                let mut damaged = segment;
                let first = 4 + 6 + 4;
                damaged[first..first + 4].copy_from_slice(&[0xee; 4]);
                let exif = read(damaged);
                assert!(!exif.understood && exif.maker_note.is_none() && exif.may_have_a_maker_note());
            }
            // Of any type, and an empty one.
            for note in [(0x927c, 1, 8, 20), (0x927c, 2, 0, 0), (0x927c, 129, 8, 20)] {
                assert!(read(exif_with(little, [&[note], &[], &[], &[]])).may_have_a_maker_note());
            }
        }
        // A camera's thumbnail is not taken for one, and what holds no directory has none.
        assert!(!read(synth::exif_segment(1, Some(&small(2))).unwrap()).may_have_a_maker_note());
        assert!(!read(synth::segment(0xe1, b"Exif\0\0").unwrap()).may_have_a_maker_note());
        assert!(!read(synth::segment(0xe1, b"Exif\0\0II*\0\xff\xff\xff\xff").unwrap()).may_have_a_maker_note());
    }

    #[test]
    fn an_edit_that_would_move_an_exif_block_with_a_maker_note_is_announced() {
        let note = || synth::exif_maker_note_segment(b"camera-private").unwrap();
        let unread = || {
            // The pointer to the Exif directory leads out of the block.
            let mut segment = note();
            segment[28..32].copy_from_slice(&60_000u32.to_le_bytes());
            segment
        };
        let in_the_first = || exif_with(false, [&[(0x927c, 7, 8, 20)], &[], &[], &[]]);
        let without = || synth::exif_segment(1, Some(&small(2))).unwrap();
        let xmp = |keywords: &[&str]| synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap();
        let iptc = || synth::iptc_segment(&["a"]).unwrap();
        let comment = || synth::segment(0xfe, b"a comment").unwrap();
        let jfxx = || synth::segment(0xe0, b"JFXX\0\x10").unwrap();
        let (x, i, both) = (
            &[Container::Xmp][..],
            &[Container::Iptc][..],
            &[Container::Xmp, Container::Iptc][..],
        );
        type Layout<'a> = &'a dyn Fn(Vec<u8>) -> Vec<Vec<u8>>;
        // What lies around the block, and which edits would move it.
        let cases: [(&str, Layout<'_>, [bool; 3]); 10] = [
            ("alone", &|e| vec![e], [false, false, false]),
            ("leading", &|e| vec![e, xmp(&["a"]), iptc()], [false, false, false]),
            (
                "behind what is leading too",
                &|e| vec![jfxx(), e, xmp(&["a"])],
                [false, false, false],
            ),
            // In front: it changes where it is.
            (
                "behind the packet",
                &|e| vec![xmp(&["a"]), e, iptc()],
                [true, false, true],
            ),
            (
                "behind the IPTC block",
                &|e| vec![iptc(), e, xmp(&["a"])],
                [false, true, true],
            ),
            ("behind both", &|e| vec![iptc(), xmp(&["a"]), e], [true, true, true]),
            // A new one goes behind the block, wherever it is, as ExifTool puts it (SPEC.md §6.2).
            ("behind a comment", &|e| vec![comment(), e], [false, false, false]),
            (
                "behind a comment, with a packet",
                &|e| vec![comment(), e, xmp(&["a"])],
                [false, false, false],
            ),
            (
                "behind a comment, with both",
                &|e| vec![comment(), e, iptc(), xmp(&["a"])],
                [false, false, false],
            ),
            (
                "behind the packet alone",
                &|e| vec![xmp(&["a"]), e],
                [true, false, true],
            ),
        ];
        for (name, layout, moved) in cases {
            for (containers, moved) in [x, i, both].into_iter().zip(moved) {
                for block in [note(), unread(), in_the_first()] {
                    let structure = inspect(&with(layout(block)));
                    assert_eq!(structure.refusal_for(containers), None, "{name} {containers:?}");
                    let announced = said_of(&structure, containers);
                    assert_eq!(!announced.is_empty(), moved, "{name} {containers:?}: {announced}");
                    if moved {
                        assert!(announced.contains("would move the photo's EXIF block, which has a maker note"));
                        assert_eq!(structure.risks_for(containers), [Risk::MakerNote]);
                    }
                }
                // A block without a note may move.
                let free = inspect(&with(layout(without())));
                assert_eq!(said_of(&free, containers), "", "{name} {containers:?}");
            }
        }

        // What was announced is accepted. A block that moved and was not announced to is found: the
        // block at another place, with the same bytes.
        let moved = "the EXIF block moved, and it has a maker note".to_string();
        for (block, violations) in [
            (note(), vec![moved.clone()]),
            (unread(), vec![moved.clone()]),
            (in_the_first(), vec![moved]),
            (without(), vec![]),
        ] {
            for (before, after, announced) in [
                (
                    vec![xmp(&["a"]), block.clone()],
                    vec![xmp(&["a", "b"]), block.clone()],
                    true,
                ),
                (
                    vec![comment(), block.clone()],
                    vec![xmp(&["a"]), comment(), block.clone()],
                    false,
                ),
                (vec![xmp(&["a"]), block.clone()], vec![block.clone()], true),
            ] {
                let (before, after) = (inspect(&with(before)), inspect(&with(after)));
                let expected = if announced { vec![] } else { violations.clone() };
                assert_eq!(compare(&before, &after, x), expected);
                assert_ne!(moves(&before, &after).exif, 0);
            }
            // What changes behind it, or nothing at all, does not move it.
            let before = inspect(&with(vec![block.clone(), xmp(&["a"])]));
            let after = inspect(&with(vec![block, xmp(&["a", "b"])]));
            assert_eq!(compare(&before, &after, x), Vec::<String>::new());
            assert_eq!(compare(&before, &before, x), Vec::<String>::new());
            assert_eq!(moves(&before, &after).exif, 0);
        }
    }

    /// Where the inspector expects a new container, which decides what an edit of it moves: behind the
    /// last EXIF block, for XMP also behind the last Photoshop segment, then behind the APP0 segments.
    #[test]
    fn a_new_container_goes_behind_the_exif_block_and_the_app0_segments_that_follow() {
        let (b, r, p, a, c) = (
            || synth::exif_segment(1, None).unwrap(),
            || synth::iptc_segment(&["a"]).unwrap(),
            || synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
            || synth::segment(0xe0, b"AVI1\0\0\0").unwrap(),
            || synth::segment(0xfe, b"a comment").unwrap(),
        );
        // Each layout behind JFIF (number 0): where XMP and IPTC go.
        let cases: Vec<(Vec<Vec<u8>>, usize, usize)> = vec![
            (vec![], 1, 1),
            (vec![a()], 2, 2),
            (vec![c()], 1, 1),
            // A late APP0 is none of the leading ones.
            (vec![c(), a()], 1, 1),
            (vec![b()], 2, 2),
            (vec![b(), a()], 3, 3),
            (vec![b(), a(), a(), c()], 4, 4),
            (vec![b(), c(), a()], 2, 2),
            (vec![a(), b()], 3, 3),
            (vec![c(), b()], 3, 3),
            (vec![p(), b()], 3, 3),
            (vec![b(), b(), c()], 3, 3),
            // XMP goes behind the Photoshop segment, and the next thing that is new behind the block.
            (vec![r()], 2, 1),
            (vec![b(), r()], 3, 2),
            (vec![b(), c(), r(), c()], 4, 2),
            (vec![r(), b()], 3, 3),
            (vec![r(), a()], 3, 1),
            // Behind the bytes that follow a segment and are none, and in front of the fill bytes of the
            // next marker. Each stretch has its own number.
            (vec![followed(&b(), b"stray"), c()], 3, 3),
            (vec![followed(&b(), b"stray\xff\xff"), c()], 3, 3),
            (vec![followed(&b(), b"stray\xff"), a(), c()], 5, 5),
            (vec![followed(&b(), b"stray"), followed(&a(), b"stray\xff"), c()], 5, 5),
            (vec![followed(&b(), b"\xff"), c()], 2, 2),
            (vec![followed(&b(), b"\xff"), a(), followed(&a(), b"\xff"), c()], 5, 5),
            (vec![followed(b"stray", &c())], 2, 2),
            (vec![followed(b"stray\xff", &a()), c()], 4, 4),
            (vec![followed(&c(), b"stray"), a()], 1, 1),
            (vec![followed(&r(), b"stray"), c()], 3, 1),
            // In front of a marker without contents, and of what lies around it.
            (vec![followed(b"\xff\x01", &a())], 1, 1),
            (vec![followed(&b(), b"\xff\x01"), a()], 2, 2),
            (vec![followed(&b(), b"stray\xff\xff\0stray"), a()], 3, 3),
            (vec![followed(&c(), b"\xff\xd3"), b(), r()], 5, 4),
        ];
        for (segments, xmp, iptc) in cases {
            let s = inspect(&with(segments));
            let what: Vec<SegmentClass> = s.segments.iter().map(|s| s.class).collect();
            assert_eq!(s.new_place(SegmentClass::Xmp), xmp, "XMP in {what:?}");
            assert_eq!(s.new_place(SegmentClass::PhotoshopIrb), iptc, "IPTC in {what:?}");
        }
        // What lies behind the start of the image data is no anchor: neither writer looks there.
        let plain = with(vec![b()]);
        let end = plain.len() - 2;
        let late = inspect(&[&plain[..end], &b(), &r(), &plain[end..]].concat());
        assert_eq!((late.refusal(), late.count(SegmentClass::Exif)), (None, 2));
        assert_eq!(late.new_place(SegmentClass::Xmp), 2);
        // So nothing in front of it is announced to move, and what is behind it is. The segment
        // holds its own place, which any edit in front of it makes wrong.
        let own = |front: &[Vec<u8>]| {
            let at = 20 + front.iter().map(Vec::len).sum::<usize>() as u32;
            synth::segment(0xe5, &[&b"own-place"[..], &at.to_le_bytes()].concat()).unwrap()
        };
        let moves = |front: Vec<Vec<u8>>, behind: Vec<Vec<u8>>, container| {
            let segment = own(&front);
            let s = inspect(&with([front, vec![segment], behind].concat()));
            s.risks_for(&[container]).iter().any(|r| matches!(r, Risk::Unknown(_)))
        };
        assert!(moves(vec![b()], vec![], Container::Xmp), "behind the block");
        assert!(!moves(vec![], vec![b()], Container::Xmp), "in front of the block");
        assert!(
            !moves(vec![b()], vec![r()], Container::Xmp),
            "in front of the Photoshop segment"
        );
        assert!(
            moves(vec![b()], vec![p()], Container::Iptc),
            "behind the block, in front of XMP"
        );
    }

    /// ExifTool keeps several EXIF blocks and moves them as they lie. An edit that would move some of them
    /// and leave others is refused: the positions that they give are counted from different places.
    #[test]
    fn several_exif_blocks_move_together_or_not_at_all() {
        let packet = |words: &[&str]| synth::xmp_segment(&synth::xmp_packet(words)).unwrap();
        let block = || synth::exif_segment(1, None).unwrap();
        let note = || synth::exif_maker_note_segment(b"a note").unwrap();
        let x = [Container::Xmp];
        // Neither moves, and neither is announced: the packet goes behind them.
        let none = inspect(&with(vec![block(), block()]));
        assert_eq!((none.refusal_for(&x), said_of(&none, &x)), (None, String::new()));
        // Both behind a packet that grows: they move together, and a reader of them follows.
        let before = inspect(&with(vec![packet(&["a"]), block(), block()]));
        let after = inspect(&with(vec![packet(&["a", "b"]), block(), block()]));
        assert_eq!(before.refusal_for(&x), None);
        assert_eq!(compare(&before, &after, &x), Vec::<String>::new());
        assert_eq!(
            moves(&before, &after).exif,
            i64::try_from(packet(&["a", "b"]).len() - packet(&["a"]).len()).unwrap()
        );
        // One in front of the packet and one behind it.
        let between = inspect(&with(vec![block(), packet(&["a"]), block()]));
        let refusal = between.refusal_for(&x).unwrap();
        assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
        assert!(
            refusal.message.contains("more than one EXIF segment"),
            "{}",
            refusal.message
        );
        assert_eq!(
            between.refusal_for(&[Container::Iptc]),
            None,
            "the block behind it goes behind both"
        );
        // Both behind one container, and one of them behind the other container: each moves, but not
        // by the same.
        let iptc = || synth::iptc_segment(&["a"]).unwrap();
        let apart = inspect(&with(vec![iptc(), block(), packet(&["a"]), block()]));
        assert_eq!(apart.refusal_for(&[Container::Iptc]), None);
        for containers in [&x[..], &[Container::Iptc, Container::Xmp]] {
            let refusal = apart.refusal_for(containers).unwrap();
            assert!(
                refusal.message.contains("more than one EXIF segment"),
                "{}",
                refusal.message
            );
        }
        let together = inspect(&with(vec![iptc(), packet(&["a"]), block(), block()]));
        assert_eq!(together.refusal_for(&[Container::Iptc, Container::Xmp]), None);
        // A maker note in the second block counts, when the blocks move.
        for blocks in [[block(), note()], [note(), block()]] {
            let noted = inspect(&with([vec![packet(&["a"])], blocks.to_vec()].concat()));
            assert_eq!(noted.risks_for(&x), [Risk::MakerNote]);
            // And in the prepared file, where that was not announced: the packet goes behind the
            // blocks, and a writer puts it in front of them.
            let before = inspect(&with(blocks.to_vec()));
            assert_eq!(said_of(&before, &x), "");
            let after = inspect(&with([vec![packet(&["a"])], blocks.to_vec()].concat()));
            let found = compare(&before, &after, &x);
            assert_eq!(found, ["the EXIF block moved, and it has a maker note"]);
        }
    }

    #[test]
    fn how_far_the_parts_of_a_photo_moved_is_measured() {
        let exif = || synth::exif_segment(1, Some(&small(2))).unwrap();
        let comment = |length: usize| synth::segment(0xfe, &vec![b'c'; length]).unwrap();
        let photo = |segments: Vec<Vec<u8>>| with_trailer(segments, small(3));
        let measured = |before: Vec<Vec<u8>>, after: Vec<Vec<u8>>| {
            let moved = moves(&photo(before), &photo(after));
            (moved.exif, moved.trailer)
        };
        // In front of the block, behind it, and on both sides.
        assert_eq!(measured(vec![comment(5), exif()], vec![comment(12), exif()]), (7, 7));
        assert_eq!(measured(vec![comment(12), exif()], vec![comment(5), exif()]), (-7, -7));
        assert_eq!(measured(vec![exif(), comment(5)], vec![exif(), comment(12)]), (0, 7));
        assert_eq!(
            measured(
                vec![comment(5), exif(), comment(5)],
                vec![comment(8), exif(), comment(1)]
            ),
            (3, -1)
        );
        // Several blocks move as one, or it is not known by how much.
        assert_eq!(
            measured(vec![comment(5), exif(), exif()], vec![comment(12), exif(), exif()]),
            (7, 7)
        );
        assert_eq!(
            measured(
                vec![comment(5), exif(), comment(5), exif()],
                vec![comment(5), exif(), comment(8), exif()]
            )
            .0,
            0
        );
        // Where there are not as many blocks before as after, none moved.
        for (before, after) in [
            (vec![comment(5)], vec![comment(12), exif()]),
            (vec![comment(5), exif()], vec![comment(12)]),
            (vec![comment(5), exif(), exif()], vec![comment(12), exif()]),
        ] {
            assert_eq!(measured(before, after).0, 0);
        }
        // The places of further images that the index gives move with the images, as long as it leads
        // to them, and otherwise with the index.
        let indexed = |index_at: usize, segments: Vec<Vec<u8>>| {
            let spec = JpegSpec {
                segments,
                ..JpegSpec::default()
            };
            inspect(&synth::multi_picture(&spec, index_at, &[small(3)], false).unwrap())
        };
        let (a, b) = (indexed(1, vec![comment(5)]), indexed(1, vec![comment(12)]));
        assert_eq!((moves(&a, &b).images, moves(&a, &b).trailer), (7, 7));
        let (a, b) = (indexed(0, vec![comment(5)]), indexed(0, vec![comment(12)]));
        assert_eq!((moves(&a, &b).images, moves(&a, &b).trailer), (0, 7));
    }

    #[test]
    fn comparison_follows_the_index_and_the_trailing_data_through_a_write() {
        let spec = JpegSpec {
            segments: vec![
                synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
                synth::iptc_segment(&["a"]).unwrap(),
            ],
            trailer: synth::samsung_trailer(&[(0x0a01, "Image_UTC_Data", b"1700000000000")]),
            ..JpegSpec::default()
        };
        let longer = synth::xmp_segment(&synth::xmp_packet(&["a", "a longer keyword"])).unwrap();
        let violations = |index_at: usize, change: &dyn Fn(&[u8]) -> Vec<u8>| {
            let bytes = synth::multi_picture(&spec, index_at, &[small(2), small(3)], false).unwrap();
            let source = inspect(&bytes);
            assert_eq!(source.refusal(), None);
            compare(&source, &inspect(&change(&bytes)), &[Container::Xmp])
        };
        // The XMP packet grows before the index: the index, the images and the trailer move
        // together, and nothing is violated.
        assert_eq!(
            violations(2, &|b| replace_segment(b, SegmentClass::Xmp, &longer)),
            Vec::<String>::new()
        );
        // It grows behind the index, and the index stays as it is: the index is detached, which was
        // announced.
        assert_eq!(
            violations(0, &|b| replace_segment(b, SegmentClass::Xmp, &longer)),
            Vec::<String>::new()
        );
        // The same, where no edit was to change anything behind the index: the packet is put there.
        let moved = violations(2, &|b| {
            let without = replace_segment(b, SegmentClass::Xmp, &[]);
            let mut index = inspect(&without).segments.into_iter();
            let index = index.find(|s| s.class == SegmentClass::Mpf).unwrap();
            let behind = (index.offset + index.length) as usize;
            [&without[..behind], &longer, &without[behind..]].concat()
        });
        assert!(
            moved.iter().any(|v| v.contains("no longer leads to the same pictures")),
            "{moved:?}"
        );
        // An entry that is one byte off leads to its image when the packet behind the index grows by one:
        // that the index is not followed was announced, and what it leads to now is no harm.
        let packet = |word| synth::xmp_segment(&synth::xmp_packet(&[word])).unwrap();
        let spec_of = |word| JpegSpec {
            segments: vec![packet(word)],
            ..JpegSpec::default()
        };
        let mut off = synth::multi_picture(&spec_of("a"), 0, &[small(2)], false).unwrap();
        let index = inspect(&off).segments.into_iter();
        let index = index.map(|s| (s.class, s.offset as usize));
        let (_, index) = index.clone().find(|(class, _)| *class == SegmentClass::Mpf).unwrap();
        off[index + 8 + 50 + 16 + 11] += 1;
        let (before, after) = (
            inspect(&off),
            inspect(&replace_segment(&off, SegmentClass::Xmp, &packet("ab"))),
        );
        assert_eq!((before.mpf[1].item, after.mpf[1].item), (None, Some(0)));
        assert!(said_of(&before, &[Container::Xmp]).contains("no such picture is"));
        assert_eq!(compare(&before, &after, &[Container::Xmp]), Vec::<String>::new());
        // One changed byte in an image after the first, or in the Samsung trailer.
        for from_end in [70, 30] {
            let changed = violations(2, &|b| {
                let mut out = replace_segment(b, SegmentClass::Xmp, &longer);
                let at = out.len() - from_end;
                out[at] ^= 0x01;
                out
            });
            assert!(
                changed.iter().any(|v| v.contains("after the picture data changed")),
                "{changed:?}"
            );
        }
        // The trailing data cut short, or gone.
        let cut = violations(2, &|b| b[..b.len() - 1].to_vec());
        assert!(
            cut.iter().any(|v| v.contains("after the picture data changed")),
            "{cut:?}"
        );
        let gone = violations(2, &|b| b[..b.len() - inspect(b).trailer_length as usize].to_vec());
        assert!(
            gone.iter().any(|v| v.contains("after the picture data changed")),
            "{gone:?}"
        );
    }

    #[test]
    fn a_gopro_segment_is_recognised_only_as_a_clean_stream() {
        let segment = synth::gopro_segment("Photo Global Settings").unwrap();
        let s = inspect(&with(vec![segment.clone()]));
        assert!(s.has(SegmentClass::GoPro));
        assert_eq!(
            s.refusal_for(&[Container::Xmp]),
            None,
            "it may move: nothing in it is a position"
        );
        // A stream that does not add up is a segment of an unknown kind.
        let damaged = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut payload = segment[4..].to_vec();
            change(&mut payload);
            let s = inspect(&with(vec![synth::segment(0xe6, &payload).unwrap()]));
            assert!(s.has(SegmentClass::UnknownApp), "{payload:?}");
            assert_eq!(s.opaque.len(), 1, "it is searched");
        };
        damaged(&|p| p.truncate(p.len() - 1)); // the last value is cut off
        damaged(&|p| p[13] += 4); // the device container is longer than what it holds
        damaged(&|p| p[6] = 0); // a key that is not four characters
        damaged(&|p| p.extend_from_slice(b"KEYS")); // half an entry at the end
        damaged(&|p| p.truncate(6)); // no stream at all
        // The same stream under another name is not GoPro's.
        let other = [&b"NoPro\0"[..], &segment[10..]].concat();
        assert!(inspect(&with(vec![synth::segment(0xe6, &other).unwrap()])).has(SegmentClass::UnknownApp));
    }

    #[test]
    fn iptc_text_coding_is_read_from_the_block() {
        let block = |datasets: &[Dataset<'_>]| iim(datasets);
        let iptc_text = |block: &[u8]| Some(super::iptc_text(&iptc_datasets(block)?.0));
        assert_eq!(
            iptc_text(&block(&[(2, 0, &[0, 4]), (2, 25, b"river")])),
            Some(IptcText::Ascii)
        );
        assert_eq!(
            iptc_text(&block(&[(2, 25, "blåbær".as_bytes())])),
            Some(IptcText::UndeclaredUtf8)
        );
        assert_eq!(
            iptc_text(&block(&[(2, 25, b"bl\xe5b\xe6r")])),
            Some(IptcText::Legacy8Bit)
        );
        assert_eq!(
            iptc_text(&block(&[(1, 90, &[0x1b, 0x25, 0x47]), (2, 25, b"bl\xe5")])),
            Some(IptcText::DeclaredUtf8)
        );
        // Declarations: of ISO 8859-1, of sets beside which ASCII is what it is, and what says nothing
        // known or may say that a plain letter is another character.
        let declares = |declared: &[u8]| iptc_text(&block(&[(1, 90, declared), (2, 25, b"bl\xe5")]));
        for latin_1 in [b"\x1b-A", b"\x1b.A"] {
            assert_eq!(declares(latin_1), Some(IptcText::DeclaredLatin1));
        }
        let beside_ascii: [&[u8]; 9] = [
            b"\x1b-B",
            b"\x1b.L",
            b"\x1b/A",
            b"\x1b)I",
            b"\x1b*I",
            b"\x1b+~",
            b"\x1b(B",
            b"\x1b(B\x1b-A",
            b"\x1b-A\x1b.B\x1b/L",
        ];
        for declared in beside_ascii {
            assert_eq!(declares(declared), Some(IptcText::DeclaredOther), "{declared:?}");
        }
        let unknown: [&[u8]; 16] = [
            b"",
            b"A",
            b"\x1b",
            b"\x1b-",
            b"\x1b-A\0",
            b"\x1b-A\x1b-",
            b"\x1b(A",
            b"\x1b(J",
            b"\x1b$B",
            b"\x1b$)C",
            b"\x1b,A",
            b"\x1b-\x3f",
            b"\x1b-\x7f",
            b"\x1b%@",
            b"\x1b%/I",
            b"\x1b-A\x1b(J",
        ];
        for declared in unknown {
            assert_eq!(declares(declared), Some(IptcText::DeclaredUnknown), "{declared:?}");
        }
        // Numbers and binary data say nothing about the text; a dataset without a name may be text.
        for dataset in [0, 125, 200, 201, 202] {
            let with_text = |text: &[u8]| iptc_text(&block(&[(2, 25, text), (2, dataset, b"\xff\xd8")]));
            assert_eq!(with_text(b"river"), Some(IptcText::Ascii));
            assert_eq!(with_text("blåbær".as_bytes()), Some(IptcText::UndeclaredUtf8));
            assert_eq!(with_text(b"bl\xe5"), Some(IptcText::Legacy8Bit));
        }
        assert_eq!(
            iptc_text(&block(&[(2, 25, b"river"), (2, 254, b"\xff\xd8")])),
            Some(IptcText::Legacy8Bit)
        );
        // Declarations that contradict each other, in either order, and that say the same.
        let (utf8, latin_1, other): (&[u8], &[u8], &[u8]) = (b"\x1b%G", b"\x1b-A", b"\x1b.A");
        for pair in [[utf8, latin_1], [latin_1, utf8], [latin_1, other]] {
            let both = block(&[(1, 90, pair[0]), (1, 90, pair[1]), (2, 25, b"x")]);
            assert_eq!(iptc_text(&both), Some(IptcText::DeclaredUnknown));
        }
        let three = block(&[(1, 90, utf8), (1, 90, utf8), (1, 90, latin_1)]);
        assert_eq!(iptc_text(&three), Some(IptcText::DeclaredUnknown));
        let twice = |declared| iptc_text(&block(&[(1, 90, declared), (1, 90, declared)]));
        assert_eq!(twice(utf8), Some(IptcText::DeclaredUtf8));
        assert_eq!(twice(latin_1), Some(IptcText::DeclaredLatin1));
        assert_eq!(
            iptc_text(b"\x1c\x02\x19\x00\x09short"),
            None,
            "a dataset that runs past the block"
        );

        let legacy = with(vec![synth::iptc_segment(&["ok"]).unwrap()]);
        let s = inspect(&legacy);
        assert_eq!(s.iptc_text(), Some(IptcText::Ascii));
        assert!(s.has_iptc());
        assert_eq!(s.refusal_for(&[Container::Iptc]), None);
    }

    #[test]
    fn what_is_known_of_iptc_text_that_is_not_utf8() {
        let of =
            |datasets: &[Dataset<'_>]| inspect(&with(vec![photoshop_segment(&[resource(IPTC_BLOCK, &iim(datasets))])]));
        // Only a declaration under which a plain letter may be another character refuses an edit.
        for (declared, text, refused) in [
            (None, IptcText::Legacy8Bit, false),
            (Some(&b"\x1b-A"[..]), IptcText::DeclaredLatin1, false),
            (Some(b"\x1b-B"), IptcText::DeclaredOther, false),
            (Some(b"\x1b(J"), IptcText::DeclaredUnknown, true),
        ] {
            let mut datasets = vec![(2, 25, &b"bl\xe5"[..])];
            datasets.splice(0..0, declared.map(|value| (1, 90, value)));
            let s = of(&datasets);
            assert_eq!((s.iptc_text(), s.refusal()), (Some(text), None));
            let refusal = s.refusal_for(&[Container::Iptc]).map(|refusal| refusal.message);
            let expected = "This photo is read-only for this edit: its IPTC block declares a character set in which a plain letter may be another character.";
            assert_eq!(refusal.as_deref(), refused.then_some(expected), "{text:?}");
            assert_eq!(s.refusal_for(&[Container::Xmp]), None);
        }
        assert_eq!(inspect(&with(vec![])).iptc_text(), None);

        // Which of the text beyond ASCII an edit leaves: every dataset of the editorial record that may
        // be text, also one without a name.
        let keeps = |datasets: &[Dataset<'_>], planned: Planned<'_>| {
            of(datasets).keeps_iptc_text_beyond_ascii(&footprint(planned, false, false).effects)
        };
        let keywords: Planned<'_> = &[("IPTC", "Keywords", &["new"])];
        let both: Planned<'_> = &[("IPTC", "Keywords", &["new"]), ("IPTC", "Caption-Abstract", &[])];
        let two: [Dataset<'_>; 4] = [
            (2, 25, b"bl\xe5"),
            (2, 25, b"elv"),
            (2, 90, b"Oslo"),
            (2, 120, b"caf\xe9"),
        ];
        assert!(keeps(&two, keywords) && keeps(&two, &[]) && !keeps(&two, both));
        assert!(keeps(
            &two,
            &[("XMP-dc", "Title", &["x"]), ("IPTC", "City", &["Bergen"])]
        ));
        assert!(!keeps(&two[..3], keywords) && keeps(&[(2, 254, b"\xff")], keywords));
        // Also text that is UTF-8, and the picture number, which is text of another record; and not what
        // is no text, or of the envelope.
        assert!(keeps(&[(2, 25, b"bl\xe5"), (2, 120, "é".as_bytes())], keywords));
        assert!(keeps(&[(2, 25, b"bl\xe5"), (3, 10, b"\xe5")], keywords));
        assert!(!keeps(&[(2, 25, b"bl\xe5"), (3, 10, b"42")], keywords));
        let no_text: [Dataset<'_>; 6] = [
            (1, 30, b"\xff"),
            (2, 25, b"bl\xe5"),
            (2, 0, b"\xff\xff"),
            (2, 202, b"\xff"),
            (3, 25, b"\xff"),
            (3, 70, b"\xff"),
        ];
        assert!(!keeps(&no_text, keywords));
        // A tag of another container does not write the dataset, whatever its name.
        let mut elsewhere = footprint(keywords, false, false);
        elsewhere.effects[0].container = Container::Xmp;
        assert!(of(&two[..1]).keeps_iptc_text_beyond_ascii(&elsewhere.effects));
    }

    #[test]
    fn a_second_iptc_block_is_written_where_each_is_utf8_and_refused_otherwise() {
        // Several blocks are written as ExifTool writes them, each with the edit (SPEC.md §10.5).
        let of = |blocks: &[&[u8]]| {
            let blocks = blocks.iter().map(|iim| synth::photoshop_resource(0x0404, iim).unwrap());
            let payload = [b"Photoshop 3.0\0".to_vec(), blocks.collect::<Vec<_>>().concat()].concat();
            inspect(&with(vec![synth::segment(0xed, &payload).unwrap()]))
        };
        let (ascii, utf8) = (
            &[0x1c, 0x02, 0x19, 0x00, 0x01, b'a'][..],
            "\x1c\x02\x19\x00\x02å".as_bytes(),
        );
        let declared = [&b"\x1c\x01\x5a\x00\x03\x1b%G"[..], "\x1c\x02\x19\x00\x02å".as_bytes()].concat();
        let both = [Container::Iptc, Container::Xmp];
        for blocks in [&[ascii, ascii][..], &[ascii, utf8, &declared[..]], &[&[]]] {
            let s = of(blocks);
            assert_eq!(s.iptc_texts().len(), blocks.len());
            assert_eq!(s.refusal_for(&both), None, "{blocks:?}");
        }
        // The text of one of them is in an older code page, or another set; and too many of them.
        let latin_1 = &[0x1c, 0x02, 0x19, 0x00, 0x01, 0xe5][..];
        let declared_latin_1 = [&b"\x1c\x01\x5a\x00\x03\x1b-A"[..], latin_1].concat();
        let many = vec![ascii; IPTC_BLOCKS + 1];
        for (blocks, words) in [
            (&[ascii, latin_1][..], "one of them is not UTF-8"),
            (&[&declared_latin_1[..], ascii], "one of them is not UTF-8"),
            (&many[..], "more than 16 IPTC blocks"),
        ] {
            let s = of(blocks);
            let refusal = s.refusal_for(&both).unwrap();
            assert!(refusal.message.contains(words), "{}", refusal.message);
            assert_eq!(s.refusal_for(&[Container::Xmp]), None);
        }
        // One block alone in such a code page is written as before.
        assert_eq!(of(&[latin_1]).refusal_for(&both), None);
        // The first block is the one whose coding counts for a reader.
        assert_eq!(of(&[latin_1, ascii]).iptc_text(), Some(IptcText::Legacy8Bit));
        assert_eq!(of(&[ascii, latin_1]).iptc_text(), Some(IptcText::Ascii));
    }

    #[test]
    fn comparison_allows_only_the_named_containers_to_change() {
        let comment = synth::segment(0xfe, b"keep me").unwrap();
        let source = inspect(&with(vec![
            synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
            comment.clone(),
        ]));
        let edited = inspect(&with(vec![
            synth::xmp_segment(&synth::xmp_packet(&["a", "b"])).unwrap(),
            comment.clone(),
        ]));
        assert_eq!(compare(&source, &edited, &[Container::Xmp]), Vec::<String>::new());
        // The same change without XMP in the footprint is a violation.
        assert_eq!(compare(&source, &edited, &[Container::Iptc]).len(), 1);
        // A removed XMP segment is within an XMP footprint; a changed comment never is.
        let removed = inspect(&with(vec![comment]));
        assert_eq!(compare(&source, &removed, &[Container::Xmp]), Vec::<String>::new());
        let other_comment = inspect(&with(vec![
            synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap(),
            synth::segment(0xfe, b"changed").unwrap(),
        ]));
        assert!(compare(&source, &other_comment, &[Container::Xmp])[0].contains("outside the edit"));
        // One packet and one EXIF block, however the edit makes them.
        let packet = synth::xmp_segment(&synth::xmp_packet(&["b"])).unwrap();
        let exif = |orientation| synth::exif_segment(orientation, None).unwrap();
        for (container, before, after, words) in [
            (
                Container::Xmp,
                vec![],
                vec![packet.clone(), packet],
                "more than one Xmp segment",
            ),
            (
                Container::Exif,
                vec![exif(1)],
                vec![exif(6), exif(1)],
                "more than one Exif segment",
            ),
        ] {
            let found = compare(&inspect(&with(before)), &inspect(&with(after)), &[container]);
            assert!(found.iter().any(|v| v.contains(words)), "{words}: {found:?}");
        }
    }

    #[test]
    fn comparison_finds_changed_image_data_and_moved_unknown_segments() {
        let source = inspect(
            &synth::jpeg(&JpegSpec {
                seed: 1,
                ..JpegSpec::default()
            })
            .unwrap(),
        );
        let other = inspect(
            &synth::jpeg(&JpegSpec {
                seed: 2,
                ..JpegSpec::default()
            })
            .unwrap(),
        );
        assert!(
            compare(&source, &other, &[Container::Xmp])
                .iter()
                .any(|v| v.contains("picture data"))
        );

        // It holds its own place: the edit that moves it is announced. One that is behind the EXIF
        // block is moved by no edit, and by a writer that puts the packet in front of it.
        let unknown = synth::segment(0xe7, &20u32.to_le_bytes()).unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
        let before = inspect(&with(vec![unknown.clone()]));
        let after = inspect(&with(vec![packet.clone(), unknown.clone()]));
        assert_eq!(compare(&before, &after, &[Container::Xmp]), Vec::<String>::new());
        assert!(said_of(&before, &[Container::Xmp]).contains("a number in it may be a position"));
        let exif = synth::exif_segment(1, None).unwrap();
        let before = inspect(&with(vec![unknown.clone(), exif.clone()]));
        assert_eq!(
            said_of(&before, &[Container::Xmp]),
            "",
            "the packet goes behind the EXIF block"
        );
        let after = inspect(&with(vec![packet, unknown, exif]));
        assert_eq!(
            compare(&before, &after, &[Container::Xmp]),
            ["a segment of an unknown kind moved, and a number in it may be wrong now"]
        );
    }

    /// `segment` with other bytes behind it.
    fn followed(segment: &[u8], by: &[u8]) -> Vec<u8> {
        [segment, by].concat()
    }

    /// Bytes between two segments are entries of the list, so that nothing of a file is outside of it
    /// (SPEC.md §10.4).
    #[test]
    fn the_list_of_segments_has_every_byte_of_the_image() {
        use SegmentClass::{Decoding, Fill, Stray};
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        for (run, expected) in [
            (&b""[..], &[][..]),
            (b"\xff", &[(Fill, 0)]),
            (b"\xff\xff\xff", &[(Fill, 0)]),
            (b"\0", &[(Stray, 0)]),
            (b"stray\xfe\0\x10", &[(Stray, 0)]),
            (b"stray\xff\xff", &[(Stray, 0), (Fill, 0)]),
            // Markers without contents.
            (b"\xff\0", &[(Decoding, 0)]),
            (b"\xff\x01", &[(Decoding, 1)]),
            (b"\xff\xd0\xff\xd7", &[(Decoding, 0xd0), (Decoding, 0xd7)]),
            (b"\xff\xff\xd3\xff", &[(Fill, 0), (Decoding, 0xd3), (Fill, 0)]),
            (b"one\xff\0two", &[(Stray, 0), (Decoding, 0), (Stray, 0)]),
        ] {
            let bytes = with(vec![comment.clone(), followed(&comment, run), comment.clone()]);
            let s = inspect(&bytes);
            assert_eq!((s.refusal(), s.problems.len()), (None, 0), "{run:?}");
            let between = s.segments.iter().filter(|s| s.class.is_between() || s.length == 2);
            let found: Vec<(SegmentClass, u8)> = between.map(|s| (s.class, s.marker)).collect();
            assert_eq!(found, expected, "{run:?}");
            let mut at = 2;
            for segment in &s.segments {
                assert_eq!(segment.offset, at, "{run:?}");
                at += segment.length;
                let whole = &bytes[segment.offset as usize..at as usize];
                assert_eq!(segment.sha256, sha256_hex(whole), "{run:?}");
            }
            assert_eq!(at + 2 + s.trailer_length, s.file_length, "{run:?}");
        }
        // Between the scans too; what lies in front of the next marker there is part of the scan.
        let progressive = synth::jpeg(&JpegSpec {
            coding: Coding::Progressive,
            ..JpegSpec::default()
        })
        .unwrap();
        let scans = parts_of(&progressive, |s| s.marker == 0xda);
        let at = scans[1].offset as usize;
        let late = [&progressive[..at], &comment, b"stray\xff", &progressive[at..]].concat();
        let classes: Vec<SegmentClass> = inspect(&late).segments.iter().map(|s| s.class).collect();
        assert!(classes.windows(3).any(|w| w == [SegmentClass::Comment, Stray, Fill]));
        assert_eq!(inspect(&late).refusal(), None);
        let late = [&progressive[..at], &comment, b"\xff\x01\xff\xd3", &progressive[at..]].concat();
        let markers: Vec<u8> = inspect(&late).segments.iter().map(|s| s.marker).collect();
        assert!(markers.windows(3).any(|w| w == [0xfe, 0x01, 0xd3]));
        assert_eq!(inspect(&late).refusal(), None);
        // What is no segment and lies between no two. JFIF ends at 20.
        let plain = with(vec![]);
        for (run, place, words) in [
            (&b"stray"[..], 2, "bytes that are not a segment at offset 2"),
            (b"\0", 2, "bytes that are not a segment at offset 2"),
            (b"\xff\xd8", 20, "the marker 0xd8 is not allowed at offset 20"),
            (b"\xff\x01\xff\xd8", 2, "the marker 0xd8 is not allowed at offset 4"),
            (b"\xff\x02\0\x02", 20, "the reserved marker 0x02 at offset 20"),
            (b"\xff\x73\0\x04ab", 20, "the reserved marker 0x73 at offset 20"),
        ] {
            let bytes = [&plain[..place], run, &plain[place..]].concat();
            assert_eq!(
                inspect(&bytes).problems.first().map(String::as_str),
                Some(words),
                "{run:?}"
            );
        }
        for (end, words) in [
            (&b"stray"[..], "bytes that are not a segment at offset 20"),
            (b"\xff\xff", "the marker 0xff is not allowed at offset 20"),
            (b"\xff", "bytes that are not a segment at offset 20"),
        ] {
            let bytes = followed(&plain[..20], end);
            assert_eq!(inspect(&bytes).problems, [words], "{end:?}");
        }
        // Each stretch is one of the segments that a file may have.
        let own = inspect(&plain).segments.len();
        let many = |count: usize| with(vec![followed(b"\xff\xfe\0\x02", b"\xff"); count]);
        let most = (SEGMENTS - own) / 2;
        assert_eq!(inspect(&many(most)).problems.len(), 0);
        assert_eq!(inspect(&many(most + 1)).problems, ["it has more than 20000 segments"]);
        // Also the very last one: a stretch behind a segment in front of the end.
        let last = |count: usize| {
            let photo = with(vec![b"\xff\xfe\0\x02".to_vec(); count]);
            let end = photo.len() - 2;
            let photo = [&photo[..end], b"\xff\xfe\0\x02stray", &photo[end..]].concat();
            inspect(&photo)
        };
        assert_eq!(last(SEGMENTS - own - 2).segments.len(), SEGMENTS);
        assert_eq!(last(SEGMENTS - own - 2).problems.len(), 0);
        assert_eq!(last(SEGMENTS - own - 1).problems, ["it has more than 20000 segments"]);
    }

    /// A marker without contents is kept as what the picture is decoded from.
    #[test]
    fn the_comparison_finds_every_change_of_a_marker_without_contents() {
        let packet = |words: &[&str]| synth::xmp_segment(&synth::xmp_packet(words)).unwrap();
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let file = |front: &[u8], words: &[&str], behind: &[u8]| {
            inspect(&with(vec![
                followed(&comment, front),
                followed(&packet(words), behind),
                comment.clone(),
            ]))
        };
        let xmp = [Container::Xmp];
        let source = file(b"\xff\x01\xff\0", &["a"], b"\xff\xd3");
        let edited = file(b"\xff\x01\xff\0", &["a", "b"], b"\xff\xd3");
        assert_eq!(compare(&source, &edited, &xmp), Vec::<String>::new());
        for (front, behind) in [
            (&b"\xff\x01"[..], &b"\xff\xd3"[..]),
            (b"\xff\0\xff\x01", b"\xff\xd3"),
            (b"\xff\x01\xff\0", b"\xff\xd4"),
            (b"\xff\x01\xff\0", b""),
            (b"\xff\x01\xff\0", b"\xff\xd3\xff\xd3"),
        ] {
            let found = compare(&source, &file(front, &["a", "b"], behind), &xmp);
            assert_eq!(found.len(), 2, "{front:?} {behind:?}: {found:?}");
            assert_eq!(found[0], "the picture data or a decoding table changed");
        }
        // The same markers, with another segment among them.
        let over = inspect(&with(vec![
            followed(&comment, b"\xff\x01"),
            packet(&["a"]),
            followed(&comment, b"\xff\0\xff\xd3"),
        ]));
        let outside = ["a segment outside the edit was changed, added, removed or reordered"];
        assert_eq!(compare(&source, &over, &xmp), outside);
        // The packet goes, and stray bytes behind it come behind the marker.
        let source = file(b"\xff\x01", &["a"], b"stray");
        let gone = inspect(&with(vec![followed(&comment, b"\xff\x01stray"), comment.clone()]));
        assert_eq!(compare(&source, &gone, &xmp), Vec::<String>::new());
    }

    #[test]
    fn the_comparison_finds_every_change_of_the_bytes_between_the_segments() {
        let packet = |words: &[&str]| synth::xmp_segment(&synth::xmp_packet(words)).unwrap();
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let file = |front: &[u8], words: &[&str], behind: &[u8], last: &[u8]| {
            inspect(&with(vec![
                followed(&comment, front),
                followed(&packet(words), behind),
                followed(&comment, last),
            ]))
        };
        let xmp = [Container::Xmp];
        let source = file(b"one\xff", &["a"], b"two", b"\xff\xff");
        let edited = file(b"one\xff", &["a", "b"], b"two", b"\xff\xff");
        assert_eq!(compare(&source, &edited, &xmp), Vec::<String>::new());
        let outside = ["a segment outside the edit was changed, added, removed or reordered"];
        for (front, behind, last) in [
            (&b"onE\xff"[..], &b"two"[..], &b"\xff\xff"[..]),
            (b"on\xff", b"two", b"\xff\xff"),
            (b"\xff", b"two", b"\xff\xff"),
            (b"one", b"two", b"\xff\xff"),
            (b"one\xff\xff", b"two", b"\xff\xff"),
            (b"one\xff", b"", b"\xff\xff"),
            (b"one\xff", b"two", b"\xff"),
            (b"one\xff", b"two", b""),
            (b"one\xff", b"two\xff", b"\xff\xff"),
            // The same bytes, and other ones behind their segments.
            (b"onetwo\xff", b"", b"\xff\xff"),
            (b"onet\xff", b"wo", b"\xff\xff"),
            (b"two\xff", b"one", b"\xff\xff"),
            (b"one", b"two\xff", b"\xff\xff"),
            (b"one\xff\xff", b"two", b"\xff"),
            (b"one\xff\xff\xff", b"two", b""),
        ] {
            let other = file(front, &["a", "b"], behind, last);
            assert_eq!(compare(&source, &other, &xmp), outside, "{front:?} {behind:?} {last:?}");
        }
        // Where only fill bytes are there, the packet does not change its place among them either.
        let filled = file(b"\xff", &["a"], b"", b"");
        let over = inspect(&with(vec![
            comment.clone(),
            followed(&packet(&["a"]), b"\xff"),
            comment.clone(),
        ]));
        assert_eq!(compare(&filled, &over, &xmp), outside);
        // The packet goes: what was around it comes together, and its fill bytes go with it.
        let gone =
            |front: &[u8], last: &[u8]| inspect(&with(vec![followed(&comment, front), followed(&comment, last)]));
        assert_eq!(
            compare(&source, &gone(b"onetwo", b"\xff\xff"), &xmp),
            Vec::<String>::new()
        );
        for (front, last) in [
            (&b"onetw"[..], &b"\xff\xff"[..]),
            (b"twoone", b"\xff\xff"),
            (b"one", b"\xff\xff"),
            (b"onetwo\xff", b"\xff\xff"),
            (b"onetwo", b"\xff"),
            (b"one", b"two\xff\xff"),
        ] {
            assert_eq!(
                compare(&source, &gone(front, last), &xmp),
                outside,
                "{front:?} {last:?}"
            );
        }
        let filled = file(b"\xff", &["a"], b"\xff\xff", b"");
        assert_eq!(
            compare(&filled, &gone(b"\xff\xff\xff", b""), &xmp),
            Vec::<String>::new()
        );
        assert_eq!(compare(&filled, &gone(b"\xff\xff", b""), &xmp), outside);
        // Where a length really changed is measured through such a stretch: JFIF is 0, the comment 1,
        // its bytes 2 and 3 (fill), the packet 4, its bytes 5, the last comment 6.
        let owns = |s: &JpegStructure| -> Vec<Option<Own>> {
            let own = |s: &Segment| (s.class == SegmentClass::Xmp).then_some((s.class, 0));
            s.segments.iter().map(own).collect()
        };
        let gaps = |gone: &JpegStructure| changed_gaps((&source, &owns(&source)), (gone, &owns(gone)));
        let (edits, moved) = gaps(&gone(b"onetwo", b"\xff\xff")).unwrap();
        assert_eq!(edits, [Range { start: 6, end: 11 }]);
        assert!(moved.contains(&5) && moved.contains(&6) && !moved.contains(&2));
        assert_eq!(gaps(&gone(b"onetwothree", b"")), None);
        assert_eq!(gaps(&gone(b"onetw", b"")), None);
    }

    /// Stray bytes may be what the length of the segment in front of them left out.
    #[test]
    fn nothing_is_put_between_a_segment_and_the_bytes_that_follow_it() {
        let exif = synth::exif_segment(1, None).unwrap();
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["a"])).unwrap();
        let iptc = synth::iptc_segment(&["a"]).unwrap();
        let put = ["a metadata segment was put between a segment and the bytes that follow it"];
        let before = inspect(&with(vec![followed(&exif, b"stray"), comment.clone()]));
        for (segment, container) in [(&packet, Container::Xmp), (&iptc, Container::Iptc)] {
            let found = |segments: Vec<Vec<u8>>| compare(&before, &inspect(&with(segments)), &[container]);
            assert_eq!(
                found(vec![followed(&exif, b"stray"), segment.clone(), comment.clone()]),
                Vec::<String>::new()
            );
            assert_eq!(
                found(vec![exif.clone(), followed(segment, b"stray"), comment.clone()]),
                put
            );
            assert_eq!(
                found(vec![followed(&exif, b"st"), followed(segment, b"ray"), comment.clone()]),
                put
            );
            // In front of the segment: the block moves, and has no maker note.
            assert_eq!(
                found(vec![segment.clone(), followed(&exif, b"stray"), comment.clone()]),
                Vec::<String>::new()
            );
        }
        // They stay behind a container that is edited.
        let before = inspect(&with(vec![followed(&packet, b"stray"), comment.clone()]));
        let longer = synth::xmp_segment(&synth::xmp_packet(&["a", "b"])).unwrap();
        let after = inspect(&with(vec![followed(&longer, b"stray"), comment]));
        assert_eq!(compare(&before, &after, &[Container::Xmp]), Vec::<String>::new());
    }

    /// What lies between the segments is searched as a segment of an unknown kind is.
    #[test]
    fn a_number_in_stray_bytes_that_the_edit_would_make_wrong_is_announced() {
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
        let words = "bytes between its segments, and a number in them may be a position";
        let number = |n: u32| [&[FILLER; 6][..], &n.to_le_bytes(), &[FILLER; 6]].concat();
        let file = |stray: &[u8]| with(vec![followed(&comment, stray)]);
        let said = |stray: &[u8]| said_of(&inspect(&file(stray)), &[Container::Xmp]);
        // Its own place, that of the scan, and the end of the file; in either byte order. The packet
        // goes in front of the comment.
        let length = file(&number(0)).len() as u32;
        let scan = parts_of(&file(&number(0)), |s| s.marker == 0xda)[0].offset as u32;
        for n in [33, scan, length] {
            assert!(said(&number(n)).contains(words), "{n}");
            assert!(said(&number(n.swap_bytes())).contains(words), "{n}");
        }
        // Its distance from the comment does not change with the edit in front of both. No distance
        // at all; zeros, also of any length; bytes that hold no position.
        for stray in [
            number(13),
            number(0x7f7f_0000),
            vec![0; 100_000],
            vec![FILLER; LARGEST_SEARCHED],
        ] {
            assert_eq!(said(&stray), "", "{} bytes", stray.len());
        }
        // More than the search looks through counts as found.
        assert!(said(&vec![FILLER; LARGEST_SEARCHED + 1]).contains(words));
        // Where the packet comes between the comment and its bytes, that is found twice.
        let source = inspect(&file(&number(13)));
        let between = inspect(&with(vec![comment.clone(), followed(&packet, &number(13))]));
        assert_eq!(
            compare(&source, &between, &[Container::Xmp]),
            [
                "a metadata segment was put between a segment and the bytes that follow it",
                "a segment of an unknown kind moved, and a number in it may be wrong now"
            ]
        );
        let in_front = inspect(&with(vec![packet, followed(&comment, &number(13))]));
        assert_eq!(compare(&source, &in_front, &[Container::Xmp]), Vec::<String>::new());
        // The position of the data after the image.
        let film = |stray: &[u8]| {
            let spec = JpegSpec {
                segments: vec![followed(&comment, stray)],
                trailer: b"MotionPhoto_Data".to_vec(),
                ..JpegSpec::default()
            };
            synth::jpeg(&spec).unwrap()
        };
        let at = film(&number(0)).len() - "MotionPhoto_Data".len();
        for base in [0, 33] {
            let structure = inspect(&film(&number((at - base) as u32)));
            assert_eq!(
                structure.trailer_referrers,
                ["what lies between its segments"],
                "{base}"
            );
        }
        assert_eq!(inspect(&film(&number(13))).trailer_referrers, Vec::<String>::new());
    }

    #[test]
    fn other_photoshop_resources_must_survive_an_iptc_edit() {
        let irb = |keyword: &[u8], other: &[u8]| {
            let mut iim = vec![0x1c, 0x02, 0x19, 0x00, keyword.len() as u8];
            iim.extend_from_slice(keyword);
            let mut payload = b"Photoshop 3.0\0".to_vec();
            payload.extend_from_slice(&synth::photoshop_resource(0x0404, &iim).unwrap());
            payload.extend_from_slice(&synth::photoshop_resource(0x040c, other).unwrap());
            inspect(&with(vec![synth::segment(0xed, &payload).unwrap()]))
        };
        let source = irb(b"one", b"thumbnail-resource");
        assert_eq!(
            compare(&source, &irb(b"two", b"thumbnail-resource"), &[Container::Iptc]),
            Vec::<String>::new()
        );
        let damaged = compare(&source, &irb(b"two", b"thumbnail-resourcE"), &[Container::Iptc]);
        assert!(damaged.iter().any(|v| v.contains("Photoshop resource")), "{damaged:?}");
    }

    #[test]
    fn exif_facts_are_read_from_the_tiff_block() {
        // A little-endian TIFF: IFD0 with Orientation and an ExifIFD pointer; the ExifIFD holds a
        // MakerNote of six bytes; IFD1 points to a thumbnail of four bytes.
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]); // Orientation = 6
        tiff.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 38, 0, 0, 0]); // ExifIFD at 38
        tiff.extend_from_slice(&56u32.to_le_bytes()); // IFD1 at 56
        assert_eq!(tiff.len(), 38);
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&[0x7c, 0x92, 7, 0, 6, 0, 0, 0, 86, 0, 0, 0]); // MakerNote: 6 bytes at 86
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), 56);
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&[0x01, 0x02, 4, 0, 1, 0, 0, 0, 92, 0, 0, 0]); // thumbnail at 92
        tiff.extend_from_slice(&[0x02, 0x02, 4, 0, 1, 0, 0, 0, 4, 0, 0, 0]); // of 4 bytes
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), 86);
        tiff.extend_from_slice(b"MAKER!");
        tiff.extend_from_slice(b"\xff\xd8\xff\xd9");
        let info = exif_info(&tiff, 1000);
        assert_eq!(info.orientation, Some(6));
        assert_eq!(info.maker_note.as_ref().map(|n| (n.0, n.1)), Some((86, 6)));
        assert_eq!(info.thumbnail, Some((1092, 4)));
        // Nonsense is not an error, only less information.
        assert_eq!(exif_info(b"II*\0\xff\xff\xff\xff", 0).orientation, None);
        assert_eq!(exif_info(b"", 0).maker_note, None);
    }

    // -----------------------------------------------------------------------------------------
    // Inside the rewritten containers

    /// Tags with their planned values; no value removes the tag.
    type Planned<'a> = &'a [(&'a str, &'a str, &'a [&'a str])];

    fn footprint(planned: Planned<'_>, renew_digest: bool, declare_utf8: bool) -> Footprint {
        let effect = |(group, name, values): &(&str, &str, &[&str])| {
            let tag = physical(&crate::model::TagId::new(group, name)).unwrap();
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            Effect {
                // (Of a further IPTC block, in its group.)
                tag: crate::model::TagId::new(group, name),
                container: tag.container,
                kind: tag.kind,
                value: Some(values).filter(|v| !v.is_empty()),
                before: None,
                fields: Vec::new(),
            }
        };
        let effects: Vec<Effect> = planned.iter().map(effect).collect();
        let mut containers: Vec<Container> = effects.iter().map(|e| e.container).collect();
        containers.sort();
        containers.dedup();
        Footprint {
            version: crate::plan::FOOTPRINT_VERSION,
            effects,
            notes: Vec::new(),
            renew_digest,
            declare_utf8,
            empties_application_record: false,
            outdates_digest: false,
            containers,
            side_effects: Vec::new(),
            risks: Vec::new(),
        }
    }

    fn inside(source: Vec<Vec<u8>>, prepared: Vec<Vec<u8>>, footprint: &Footprint) -> Vec<String> {
        let (source, prepared) = (with(source), with(prepared));
        compare_inside(
            (&inspect(&source), &source),
            (&inspect(&prepared), &prepared),
            footprint,
        )
    }

    fn nothing_found(found: Vec<String>, what: &str) {
        assert_eq!(found, Vec::<String>::new(), "{what}");
    }

    /// The finding is there, and no finding holds one of the values.
    fn finds(found: &[String], words: &str, what: &str) {
        assert!(found.iter().any(|v| v.contains(words)), "{what}: {words}: {found:?}");
        for value in ["elv", "Titre", "Bergen", "secret"] {
            assert!(!found.concat().contains(value), "{what}: {found:?}");
        }
    }

    #[test]
    fn every_writable_tag_is_known_to_the_comparison() {
        for tag in crate::plan::PHYSICAL_TAGS {
            let known = match tag.container {
                Container::Iptc => IPTC_TAGS.iter().any(|(name, _)| *name == tag.name) && tag.group == "IPTC",
                Container::Xmp => XMP_TAGS.iter().any(|t| {
                    let single = tag.kind == TagKind::Text && !tag.lang_alt;
                    (t.0, t.1) == (tag.group, tag.name) && t.4.is_empty() == single && (t.4 == "Alt") == tag.lang_alt
                }),
                Container::Exif => EXIF_TAGS.iter().any(|t| (t.0, t.1) == (tag.group, tag.name)),
                // A JPEG has none; heic.rs compares them.
                Container::ItemProperties => false,
            };
            assert!(known, "{}", tag.id());
        }
        // A tag that is not known is never taken for one that is as it must be.
        let mut unknown = footprint(&[("IPTC", "City", &["a"]), ("XMP-dc", "Title", &["a"])], false, false);
        unknown.effects[0].tag.name = "Credit".to_string();
        unknown.effects[1].tag.group = "XMP-own".to_string();
        let found = inside(vec![], vec![], &unknown);
        finds(&found, "the tag IPTC:Credit cannot be checked", "IPTC");
        finds(&found, "the tag XMP-own:Title cannot be checked", "XMP");
        unknown.effects[0].container = Container::Exif;
        let found = inside(vec![], vec![], &unknown);
        finds(&found, "the tag IPTC:Credit cannot be checked", "EXIF");
    }

    /// The comparison of EXIF blocks takes each of the three results that a writer may give,
    /// and finds every byte of them changed, every byte added at the end and every byte taken away.
    #[test]
    fn every_change_of_a_turned_exif_block_is_found() {
        let effect = |value: &str| Effect {
            tag: TagId::new("IFD0", "Orientation"),
            container: Container::Exif,
            kind: TagKind::Text,
            value: Some(vec![value.to_string()]),
            before: None,
            fields: vec![],
        };
        let six = effect("6");
        let effects = [&six];
        // IFD0 with Make (behind the directory) and the orientation 1; the same without the orientation.
        let with: Vec<u8> = [
            &b"II\x2a\0\x08\0\0\0\x02\0"[..],
            b"\x0f\x01\x02\0\x05\0\0\0\x26\0\0\0",
            b"\x12\x01\x03\0\x01\0\0\0\x01\0\0\0",
            b"\0\0\0\0",
            b"Make\0",
        ]
        .concat();
        let without: Vec<u8> = [
            &b"II\x2a\0\x08\0\0\0\x01\0"[..],
            b"\x0f\x01\x02\0\x05\0\0\0\x1a\0\0\0",
            b"\0\0\0\0",
            b"Make\0",
        ]
        .concat();
        let mut in_place = with.clone();
        in_place[30] = 6;
        let copied: Vec<u8> = [
            &b"II\x2a\0\x20\0\0\0\x01\0"[..],
            b"\x0f\x01\x02\0\x05\0\0\0\x1a\0\0\0",
            b"\0\0\0\0",
            b"Make\0",
            b"\0",
            b"\x02\0",
            b"\x0f\x01\x02\0\x05\0\0\0\x1a\0\0\0",
            b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0",
            b"\0\0\0\0",
        ]
        .concat();
        let new = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec();
        // The name of the case, the block before and the block after.
        type Case<'a> = (&'a str, Option<&'a [u8]>, &'a [u8]);
        let cases: [Case<'_>; 3] = [
            ("in place", Some(&with), &in_place),
            ("copied", Some(&without), &copied),
            ("new", None, &new),
        ];
        for (case, before, after) in cases {
            // The control: as written, nothing is found.
            assert_eq!(
                compare_exif(before, Some(after), &effects),
                Vec::<String>::new(),
                "{case}"
            );
            for at in 0..after.len() {
                for change in [0x01u8, 0x80, 0xff] {
                    let mut changed = after.to_vec();
                    changed[at] ^= change;
                    let found = compare_exif(before, Some(&changed), &effects);
                    assert!(!found.is_empty(), "{case}: byte {at} ^ {change:#x}");
                }
                let shorter = [&after[..at], &after[at + 1..]].concat();
                assert!(
                    !compare_exif(before, Some(&shorter), &effects).is_empty(),
                    "{case}: without byte {at}"
                );
            }
            for byte in [0u8, 1, 0xff] {
                let longer = [after, &[byte]].concat();
                assert!(
                    !compare_exif(before, Some(&longer), &effects).is_empty(),
                    "{case}: {byte} added"
                );
            }
            // Another value than the planned one, and no block.
            assert!(!compare_exif(before, Some(after), &[&effect("3")]).is_empty(), "{case}");
            assert!(!compare_exif(before, None, &effects).is_empty(), "{case}");
        }
        // Without an effect, the block is the same, byte for byte.
        assert_eq!(compare_exif(Some(&with), Some(&with), &[]), Vec::<String>::new());
        assert!(!compare_exif(Some(&with), Some(&in_place), &[]).is_empty());
        assert!(!compare_exif(None, Some(&new), &[]).is_empty());
        // A tag that is not the orientation cannot be checked.
        let mut make = effect("6");
        make.tag = TagId::new("IFD0", "Make");
        assert!(compare_exif(Some(&with), Some(&in_place), &[&make])[0].contains("cannot be checked"));
    }

    type Dataset<'a> = (u8, u8, &'a [u8]);

    fn iim(datasets: &[Dataset<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        for (record, number, value) in datasets {
            out.extend_from_slice(&[0x1c, *record, *number]);
            out.extend_from_slice(&(value.len() as u16).to_be_bytes());
            out.extend_from_slice(value);
        }
        out
    }

    fn photoshop_segment(resources: &[Vec<u8>]) -> Vec<u8> {
        synth::segment(0xed, &[PHOTOSHOP_HEADER, &resources.concat()].concat()).unwrap()
    }

    fn resource(id: u16, data: &[u8]) -> Vec<u8> {
        synth::photoshop_resource(id, data).unwrap()
    }

    fn block_and_digest(datasets: &[Dataset<'_>]) -> (Vec<u8>, Vec<u8>) {
        let block = iim(datasets);
        let digest = Md5::digest(&block).to_vec();
        (resource(IPTC_BLOCK, &block), resource(IPTC_DIGEST, &digest))
    }

    const ENVELOPE: Dataset<'_> = (1, 0, &[0, 4]);
    const DECLARED: Dataset<'_> = (1, 90, b"\x1b%G");
    const APPLICATION: Dataset<'_> = (2, 0, &[0, 2]);

    /// A block with three records, between other resources, before and after `+++delta`.
    const BEFORE: [Dataset<'_>; 8] = [
        ENVELOPE,
        DECLARED,
        APPLICATION,
        (2, 25, b"elv"),
        (2, 25, b"two"),
        (2, 120, b"secret caption"),
        (2, 254, b"secret"),
        (3, 10, b"42"),
    ];
    const AFTER: [Dataset<'_>; 9] = [
        ENVELOPE,
        DECLARED,
        APPLICATION,
        (2, 25, b"elv"),
        (2, 25, b"two"),
        (2, 25, b"delta"),
        (2, 120, b"secret caption"),
        (2, 254, b"secret"),
        (3, 10, b"42"),
    ];
    const KEYWORDS: Planned<'_> = &[("IPTC", "Keywords", &["elv", "two", "delta"])];

    /// The segment with this block and its digest, between two other resources.
    fn around(datasets: &[Dataset<'_>]) -> Vec<u8> {
        let (block, digest) = block_and_digest(datasets);
        photoshop_segment(&[resource(0x03ed, &[1; 16]), block, digest, resource(0x040a, &[1])])
    }

    #[test]
    fn an_edit_of_the_iptc_block_is_accepted_with_its_expected_side_effects() {
        let check = |before: Option<Vec<u8>>, after: Option<Vec<u8>>, footprint: &Footprint, what: &str| {
            let segments = |s: Option<Vec<u8>>| s.into_iter().collect();
            nothing_found(inside(segments(before), segments(after), footprint), what);
        };
        let keywords = footprint(KEYWORDS, true, false);
        check(Some(around(&BEFORE)), Some(around(&AFTER)), &keywords, "a keyword more");
        // Another place among the datasets of the record is as good.
        let mut elsewhere = AFTER;
        elsewhere[3..8].rotate_left(3);
        check(Some(around(&BEFORE)), Some(around(&elsewhere)), &keywords, "elsewhere");

        // A block that declares nothing gets the declaration, with a record of its own.
        let plain: [Dataset<'_>; 2] = [APPLICATION, (2, 25, b"elv")];
        let declared: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"two")];
        let only_block = |datasets: &[Dataset<'_>]| Some(photoshop_segment(&[block_and_digest(datasets).0]));
        let declaring = footprint(&[("IPTC", "Keywords", &["two"])], false, true);
        check(only_block(&plain), only_block(&declared), &declaring, "declared");
        // Where its envelope record is there already, it is not completed.
        let odd: [Dataset<'_>; 2] = [(1, 5, b"x"), (2, 25, b"elv")];
        let completed: [Dataset<'_>; 3] = [(1, 5, b"x"), DECLARED, (2, 25, b"two")];
        check(
            only_block(&odd),
            only_block(&completed),
            &declaring,
            "a record that exists",
        );

        // A new block, in a new segment or behind other resources, with a digest of its own.
        let new: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, (2, 0, &[0, 4]), (2, 25, b"two")];
        let (block, digest) = block_and_digest(&new);
        check(None, only_block(&new), &declaring, "a new segment");
        let with_digest = footprint(&[("IPTC", "Keywords", &["two"])], true, true);
        let other = resource(0x040a, &[1]);
        check(
            Some(photoshop_segment(std::slice::from_ref(&other))),
            Some(photoshop_segment(&[other.clone(), block.clone(), digest.clone()])),
            &with_digest,
            "a new block",
        );
        // A last resource without its padding stays the last one.
        let mut cut = other.clone();
        cut.pop();
        check(
            Some(photoshop_segment(std::slice::from_ref(&cut))),
            Some(photoshop_segment(&[block, digest, cut])),
            &with_digest,
            "behind the new ones",
        );

        // The block goes with its last tag, and its digest with it. Zeros behind it go too.
        let cleared = footprint(&[("IPTC", "Keywords", &[])], true, false);
        let only_keywords: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"elv")];
        check(
            Some(around(&only_keywords)),
            Some(photoshop_segment(&[resource(0x03ed, &[1; 16]), resource(0x040a, &[1])])),
            &cleared,
            "the last tag",
        );
        let padded = [iim(&only_keywords), vec![0, 0, 0]].concat();
        check(
            Some(photoshop_segment(&[resource(IPTC_BLOCK, &padded)])),
            None,
            &cleared,
            "the last tag, and the segment",
        );
        // An edit that has nothing to change leaves the segment alone.
        let same = footprint(&[("IPTC", "Keywords", &["elv", "two"])], true, true);
        check(Some(around(&BEFORE)), Some(around(&BEFORE)), &same, "no change");
        // An XMP edit does not look at a segment that it leaves alone, whatever is in it.
        let damaged = photoshop_segment(&[b"8BIM damaged".to_vec()]);
        let nothing = footprint(&[], false, false);
        check(Some(damaged.clone()), Some(damaged), &nothing, "not looked at");
        // Without a digest to renew, a digest is another resource.
        let (block, _) = block_and_digest(&AFTER);
        let stale = resource(IPTC_DIGEST, &[0x11; 16]);
        check(
            Some(photoshop_segment(&[block_and_digest(&BEFORE).0, stale.clone()])),
            Some(photoshop_segment(&[block, stale])),
            &footprint(KEYWORDS, false, false),
            "a stale digest",
        );
    }

    /// In a block that is not UTF-8, new values are in characters whose code is known, and what a tag
    /// held has the bytes that it had (SPEC.md §10.5).
    #[test]
    fn an_edit_of_iptc_text_that_is_not_utf8_is_held_against_the_bytes_that_were_there() {
        let compared = |before: &[Dataset<'_>], after: Option<&[Dataset<'_>]>, plan: &Footprint| {
            let after = after.map(iim);
            let effects: Vec<&Effect> = plan.effects.iter().collect();
            compare_iptc(Some(&iim(before)), after.as_deref(), &effects, plan.declare_utf8, false)
        };
        // The plan of a list of keywords that is shown as `shown` and becomes `planned`.
        let plan = |shown: &[&str], planned: &[&str], declare_utf8: bool| {
            let mut plan = footprint(&[("IPTC", "Keywords", planned)], false, declare_utf8);
            plan.effects[0].before = Some(shown.iter().map(|s| s.to_string()).collect());
            plan
        };
        const CAPTION: Dataset<'_> = (2, 120, b"caf\xe9");
        let block = |keywords: &[&'static [u8]]| -> Vec<Dataset<'static>> {
            let keywords = keywords.iter().map(|k| (2, 25, *k));
            [APPLICATION].into_iter().chain(keywords).chain([CAPTION]).collect()
        };
        let not_planned = "does not hold the planned values of IPTC:Keywords";
        let (shown, old): (&[&str], &[&'static [u8]]) = (&["blåbær", "elv"], &[b"bl\xe5b\xe6r", b"elv"]);

        // An older code page: a keyword more, one fewer, and both.
        let before = block(old);
        let more = plan(shown, &["blåbær", "elv", "new"], false);
        let exact = block(&[old[0], old[1], b"new"]);
        nothing_found(compared(&before, Some(&exact), &more), "a keyword more");
        let fewer = plan(shown, &["elv"], false);
        nothing_found(compared(&before, Some(&block(&[b"elv"])), &fewer), "one fewer");
        let other_order = plan(shown, &["elv", "blåbær"], false);
        nothing_found(
            compared(&before, Some(&block(&[old[1], old[0]])), &other_order),
            "order",
        );
        // The old keyword in another coding or another letter of it, a letter of the new one whose
        // code nobody knows, the declaration, another caption, and a block that is not there.
        for (what, keywords) in [
            ("as UTF-8", ["blåbær".as_bytes(), b"elv", b"new"]),
            ("another letter", [b"bl\xe5b\xe5r", b"elv", b"new"]),
            ("no letter", [b"bl?b?r", b"elv", b"new"]),
            ("another new one", [old[0], old[1], b"nev"]),
        ] {
            finds(&compared(&before, Some(&block(&keywords)), &more), not_planned, what);
        }
        let guessed = plan(shown, &["blåbær", "elv", "ørret"], false);
        for bytes in [&b"\xf8rret"[..], "ørret".as_bytes(), b"?rret"] {
            let after = [&exact[..3], &[(2, 25, bytes)], &exact[4..]].concat();
            finds(&compared(&before, Some(&after), &guessed), not_planned, "a guess");
        }
        let declared = [&[ENVELOPE, DECLARED], &exact[..]].concat();
        let found = compared(&before, Some(&declared), &more);
        finds(&found, "would be read in another character set", "declared");
        finds(&found, "1:0 outside the edit changed", "declared");
        let mut recoded = exact.clone();
        recoded[4] = (2, 120, "café".as_bytes());
        finds(
            &compared(&before, Some(&recoded), &more),
            "2:120 outside the edit changed",
            "caption",
        );
        // What was shown is the reader's word: it must be what the bytes say.
        for shown in [
            &["blåbær"][..],
            &["elv", "blåbær"],
            &["blåbæ", "elv"],
            &["blabær", "elv"],
            &["blåbær!", "elv"],
        ] {
            let wrong = plan(shown, &["blåbær", "elv", "new"], false);
            finds(&compared(&before, Some(&exact), &wrong), not_planned, "what was shown");
        }
        let nobody_said = footprint(&[("IPTC", "Keywords", &["blåbær", "elv", "new"])], false, false);
        finds(
            &compared(&before, Some(&exact), &nobody_said),
            not_planned,
            "nothing was shown",
        );
        // Two values that were shown alike with other bytes: which one is meant is not known.
        let alike = block(&[b"\xe5", b"\xe6", b"elv"]);
        let of_two = plan(&["å", "å", "elv"], &["å", "elv"], false);
        for left in [&b"\xe5"[..], b"\xe6"] {
            let after = [&alike[..1], &[(2, 25, left)], &alike[3..]].concat();
            finds(&compared(&alike, Some(&after), &of_two), not_planned, "shown alike");
        }

        // The text that stays must not change its reading with the edit.
        let mixed: [Dataset<'_>; 2] = [(2, 25, b"\xe5"), (2, 120, "é".as_bytes())];
        let ascii = plan(&["å"], &["elv"], false);
        finds(
            &compared(&mixed, Some(&[(2, 25, b"elv"), mixed[1]]), &ascii),
            "would be read in another character set",
            "what stays",
        );
        // Where none stays, the block declares UTF-8 and takes any character.
        let only: [Dataset<'_>; 2] = [APPLICATION, (2, 25, b"bl\xe5")];
        let retyped = plan(&["blå"], &["ørret"], true);
        let utf8: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, "ørret".as_bytes())];
        nothing_found(compared(&only, Some(&utf8), &retyped), "retyped");
        finds(
            &compared(&only, Some(&utf8[2..]), &retyped),
            "1:90 that goes with the edit",
            "undeclared",
        );
        let latin: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"\xf8rret")];
        finds(&compared(&only, Some(&latin), &retyped), not_planned, "not in UTF-8");
        let with_caption = [&utf8[..], &[CAPTION]].concat();
        finds(
            &compared(&[&only[..], &[CAPTION]].concat(), Some(&with_caption), &retyped),
            "would declare that text in an older code page is UTF-8",
            "with a caption",
        );
        // The last tag goes with its block, and nothing is asked of the text of a block that is gone.
        nothing_found(compared(&only, None, &plan(&["blå"], &[], true)), "the last tag");

        // A declared character set stays, and what it can hold is known: ISO 8859-1 in full, of another
        // one ASCII.
        let with =
            |declared: &'static [u8], keywords: &[&'static [u8]]| [&[(1, 90, declared)], &block(keywords)[..]].concat();
        let in_latin_1 = plan(shown, &["blåbær", "elv", "ørret\u{a0}ÿ"], false);
        for declared in [&b"\x1b-A"[..], b"\x1b.A"] {
            let before = with(declared, old);
            let exact = with(declared, &[old[0], old[1], b"\xf8rret\xa0\xff"]);
            nothing_found(compared(&before, Some(&exact), &in_latin_1), "ISO 8859-1");
            let other = with(declared, &[old[0], old[1], "ørret\u{a0}ÿ".as_bytes()]);
            finds(
                &compared(&before, Some(&other), &in_latin_1),
                not_planned,
                "UTF-8 in ISO 8859-1",
            );
            let utf8 = [&[DECLARED], &exact[1..]].concat();
            finds(
                &compared(&before, Some(&utf8), &in_latin_1),
                "1:90 outside the edit changed",
                "another declaration",
            );
        }
        // The control characters of ISO 8859-1 are what other programs mean as Windows Latin 1.
        for unsure in ["\u{80}", "€", "\u{100}", "☃"] {
            let before = with(b"\x1b-A", old);
            let plan = plan(shown, &["blåbær", "elv", unsure], false);
            let after = with(b"\x1b-A", &[old[0], old[1], b"\x80"]);
            finds(&compared(&before, Some(&after), &plan), not_planned, unsure);
        }
        for (declared, ascii_is_known) in [(&b"\x1b-B"[..], true), (b"\x1b(J", false)] {
            let before = with(declared, &[b"elv"]);
            let new = plan(&["elv"], &["elv", "new"], false);
            let found = compared(&before, Some(&with(declared, &[b"elv", b"new"])), &new);
            assert_eq!(found.is_empty(), ascii_is_known, "{found:?}");
            let guess = plan(&["elv"], &["elv", "ø"], false);
            for bytes in [&b"\xf8"[..], "ø".as_bytes()] {
                let mut after = with(declared, &[b"elv", b"x"]);
                after[3] = (2, 25, bytes);
                finds(&compared(&before, Some(&after), &guess), not_planned, "a guess");
            }
        }
    }

    /// What a container that the edit is not about holds is compared too, and several segments of it
    /// are the same when each is the same, byte for byte.
    #[test]
    fn a_container_that_the_edit_is_not_about_must_be_the_same() {
        let packet = |word: &str| synth::xmp_segment(&synth::xmp_packet(&[word])).unwrap();
        let list = |resources: &[Vec<u8>]| photoshop_segment(resources);
        let (one, two) = (list(&[resource(0x03ed, b"0123")]), list(&[resource(0x03ee, b"4567")]));
        let iptc_edit = footprint(KEYWORDS, true, false);
        let xmp_edit = footprint(&[("XMP-dc", "Subject", &["new"])], false, false);
        // An edit of the IPTC block leaves the packet, and an edit of the packet leaves the resources.
        let found = inside(
            vec![packet("river"), around(&BEFORE)],
            vec![packet("lake"), around(&AFTER)],
            &iptc_edit,
        );
        finds(&found, "the XMP packet", "a changed packet with an IPTC edit");
        let split = || vec![packet("river"), one.clone(), two.clone()];
        nothing_found(inside(split(), split(), &Footprint::nothing()), "nothing is planned");
        // Two segments of resources: an edit of the packet leaves them as they are.
        let found = inside(split(), vec![packet("new"), one.clone(), two.clone()], &xmp_edit);
        assert!(!found.iter().any(|v| v.contains("Photoshop")), "{found:?}");
        let moved = "of the Photoshop segment changed, moved, or was added or removed";
        let found = inside(split(), vec![packet("new"), two.clone(), one.clone()], &xmp_edit);
        finds(&found, moved, "the segments changed places");
        let found = inside(split(), vec![packet("new"), one.clone()], &xmp_edit);
        finds(&found, moved, "one of the segments is gone");
        // Not looked at either, where they are two lists (another segment lies between them).
        let comment = || synth::segment(0xfe, b"between").unwrap();
        let apart = |word: &str, two: &Vec<u8>| vec![packet(word), one.clone(), comment(), two.clone()];
        let found = inside(apart("river", &two), apart("new", &two), &xmp_edit);
        assert!(!found.iter().any(|v| v.contains("Photoshop")), "{found:?}");
        let found = inside(apart("river", &two), apart("new", &one), &xmp_edit);
        finds(&found, moved, "one of the lists changed");
        // Segments of which each is a list, and which are none together: the first has no padding.
        let short = |id| {
            let short = resource(id, b"odd");
            list(&[short[..short.len() - 1].to_vec()])
        };
        let misfit = |word: &str, id| vec![packet(word), short(id), one.clone()];
        let found = inside(misfit("river", 0x03ee), misfit("new", 0x03ee), &xmp_edit);
        assert!(!found.iter().any(|v| v.contains("Photoshop")), "{found:?}");
        let found = inside(misfit("river", 0x03ee), misfit("new", 0x03ef), &xmp_edit);
        finds(
            &found,
            "cannot be compared: there is more than one list of image resources",
            "parts of none changed",
        );
        // Two packets, of which nobody says which one is edited.
        let found = inside(
            vec![packet("a"), packet("b")],
            vec![packet("new"), packet("b")],
            &xmp_edit,
        );
        finds(
            &found,
            "the XMP packet cannot be compared: there is more than one",
            "two packets",
        );
    }

    /// The segments of a list of image resources that is cut at these places.
    fn split_at(list: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
        let bounds: Vec<usize> = [&[0], cuts, &[list.len()]].concat();
        let parts = bounds.windows(2).map(|w| list[w[0]..w[1]].to_vec());
        parts.map(|part| photoshop_segment(&[part])).collect()
    }

    /// Photoshop segments directly behind each other hold one list, cut anywhere (SPEC.md §10.5); what
    /// does not make one is refused for an IPTC edit, or not understood at all.
    #[test]
    fn a_split_list_of_image_resources_is_one_list() {
        let (block, digest) = block_and_digest(&BEFORE);
        let others = [resource(0x03ed, &[1; 16]), resource(0x040a, &[1])];
        let list = [&others[0][..], &block, &digest, &others[1]].concat();
        let whole = inspect(&with(vec![photoshop_segment(std::slice::from_ref(&list))]));
        let resources = |s: &JpegStructure| -> Vec<Vec<Resource>> {
            s.photoshop.iter().map(|list| list.resources.clone()).collect()
        };
        assert_eq!(whole.photoshop.len(), 1);
        assert_eq!((whole.photoshop[0].resources.len(), whole.photoshop_misfit), (4, false));
        assert!(!whole.has_split_photoshop(true, true));
        let both = [Container::Iptc, Container::Xmp];
        let is_one_list = |cuts: &[usize]| {
            let parts = split_at(&list, cuts);
            // Fill bytes and stray bytes between the parts are no other segment.
            for run in [&b""[..], b"\xff", b"stray", b"stray\xff\xff"] {
                let behind: Vec<Vec<u8>> = parts.iter().map(|part| followed(part, run)).collect();
                let s = inspect(&with(behind));
                assert_eq!(resources(&s), resources(&whole), "{cuts:?} {run:?}");
                assert_eq!(s.photoshop[0].segments.len(), parts.len(), "{cuts:?} {run:?}");
                assert!(!s.photoshop_misfit, "{cuts:?} {run:?}");
                assert!(s.has_split_photoshop(true, false) && s.has_iptc(), "{cuts:?} {run:?}");
                assert_eq!(s.refusal_for(&both), None, "{cuts:?} {run:?}");
            }
        };
        for cut in 0..=list.len() {
            is_one_list(&[cut]);
            is_one_list(&[cut / 2, cut]);
        }

        // With another segment between its parts it is cut there, also with a marker without contents.
        let comment = synth::segment(0xfe, b"between").unwrap();
        let separators = [&comment[..], b"\xff\x01", b"\xff\0", b"stray\xff\xd3stray"];
        for (cut, separator) in (1..list.len()).flat_map(|cut| separators.map(|separator| (cut, separator))) {
            let mut parts = split_at(&list, &[cut]);
            parts.insert(1, separator.to_vec());
            let s = inspect(&with(parts));
            // Between two resources, each part is a list of its own.
            let ends = [
                others[0].len(),
                others[0].len() + block.len(),
                list.len() - others[1].len(),
            ];
            assert_eq!(s.problems.is_empty(), ends.contains(&cut), "{cut}");
            if !s.problems.is_empty() {
                assert_eq!(s.problems[0], "the Photoshop segment is not a list of resources");
                continue;
            }
            let in_order = |s: &JpegStructure| resources(s).concat();
            assert_eq!((s.photoshop.len(), s.photoshop_misfit), (2, false), "{cut}");
            assert_eq!(in_order(&s), in_order(&whole), "{cut}");
            assert_eq!(
                s.photoshop.iter().position(|list| list.has_iptc),
                Some(usize::from(cut == ends[0]))
            );
            assert_eq!(s.iptc_text(), whole.iptc_text());
            assert!(!s.has_split_photoshop(true, true));
            for edit in [&both[..], &[Container::Xmp]] {
                assert_eq!(s.refusal_for(edit), None, "{cut}");
            }
        }

        // Directly behind each other, and each a list, but not together: the first one ends without
        // its padding. The oracle reads no list there, and refuses to write one.
        let cut_short = &others[1][..others[1].len() - 1];
        let s = inspect(&with(vec![
            photoshop_segment(&[cut_short.to_vec()]),
            photoshop_segment(std::slice::from_ref(&block)),
        ]));
        assert_eq!((s.photoshop.len(), s.photoshop_misfit), (2, true));
        assert!(s.has_iptc());
        assert_eq!(s.refusal(), None);
        assert_eq!(s.refusal_for(&[Container::Xmp]), None);
        assert_eq!(
            s.refusal_for(&both).unwrap().message,
            "This photo is read-only for this edit: it has Photoshop segments that do not hold one list of image resources together."
        );
        // With another segment between them they are two lists.
        let s = inspect(&with(vec![
            photoshop_segment(&[cut_short.to_vec()]),
            comment.clone(),
            photoshop_segment(std::slice::from_ref(&block)),
        ]));
        assert_eq!((s.photoshop.len(), s.photoshop_misfit), (2, false));
        assert_eq!(s.refusal_for(&both), None);
        // Parts that are no list, alone or together.
        for parts in [
            [&list[..30], &others[0][..]],
            [&block[..], b"8BIM damaged"],
            [b"damaged!", &block],
        ] {
            let parts = parts.map(|part| photoshop_segment(&[part.to_vec()]));
            assert!(!inspect(&with(parts.to_vec())).problems.is_empty());
        }
        // Two blocks in two segments, as in one.
        let twice = inspect(&with(vec![around(&BEFORE), around(&BEFORE)]));
        assert_eq!(twice.photoshop.len(), 1);
        let apart = inspect(&with(vec![around(&BEFORE), comment.clone(), around(&BEFORE)]));
        assert_eq!(apart.photoshop.len(), 2);
        // Both are written (SPEC.md §10.5).
        for doubled in [twice, apart] {
            assert_eq!(doubled.iptc_texts().len(), 2);
            assert_eq!(doubled.refusal_for(&both), None);
            assert_eq!(doubled.refusal_for(&[Container::Xmp]), None);
        }

        // The bounds: what is put together is so many segments and bytes.
        let filled = |bytes: usize| resource(0x040a, &vec![7; bytes - 12]);
        let of = |list: &[u8], size: usize| {
            let parts = list.chunks(size).map(|part| photoshop_segment(&[part.to_vec()]));
            inspect(&with(parts.collect()))
        };
        assert_eq!(of(&filled(2 * PHOTOSHOP_SEGMENTS), 2).photoshop.len(), 1);
        assert!(!of(&filled(2 * PHOTOSHOP_SEGMENTS + 2), 2).problems.is_empty());
        assert_eq!(of(&filled(PHOTOSHOP_BYTES), 60_000).photoshop.len(), 1);
        assert!(!of(&filled(PHOTOSHOP_BYTES + 2), 60_000).problems.is_empty());
        // More segments than that, and each of them a list: an edit of the packet can be verified.
        let many = inspect(&with(vec![photoshop_segment(&others); PHOTOSHOP_SEGMENTS + 1]));
        assert_eq!(
            (many.photoshop.len(), many.photoshop_misfit),
            (PHOTOSHOP_SEGMENTS + 1, true)
        );
        assert_eq!(many.refusal_for(&[Container::Xmp]), None);
        assert!(many.refusal_for(&both).is_some());
    }

    /// An edit of the IPTC block of a split list: what it must be, and what a writer may have done
    /// instead.
    #[test]
    fn an_edit_of_a_split_list_joins_it_where_its_first_part_was_and_keeps_every_resource() {
        let (block, digest) = block_and_digest(&BEFORE);
        let (new_block, new_digest) = block_and_digest(&AFTER);
        let (first, last) = (resource(0x03ed, &[1; 16]), resource(0x040a, &[1]));
        let of = |resources: &[&[u8]]| resources.concat();
        let source_list = of(&[&first, &block, &digest, &last]);
        let edited = of(&[&first, &new_block, &new_digest, &last]);
        let keywords = footprint(KEYWORDS, true, false);
        let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
        let (exif, comment) = (synth::exif_segment(1, None).unwrap(), seg(0xfe, b"a comment"));
        let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
        // What lies around the list stays there.
        let photo = |list: Vec<Vec<u8>>| [vec![exif.clone()], list, vec![comment.clone(), packet.clone()]].concat();
        let found = |cuts: &[usize], prepared: Vec<Vec<u8>>, footprint: &Footprint| {
            let (source, prepared) = (with(photo(split_at(&source_list, cuts))), with(prepared));
            let (s, p) = (inspect(&source), inspect(&prepared));
            let mut all = compare(&s, &p, &footprint.containers);
            all.extend(compare_inside((&s, &source), (&p, &prepared), footprint));
            all
        };
        let joined = |list: &[u8]| photo(split_at(list, &[]));
        let cuts: Vec<[usize; 2]> = (1..source_list.len()).map(|cut| [cut / 3, cut]).collect();
        for cuts in &cuts {
            nothing_found(found(cuts, joined(&edited), &keywords), "joined");
        }
        let cuts = [first.len(), first.len() + 20];
        let finds_for = |prepared: Vec<Vec<u8>>, words: &str| finds(&found(&cuts, prepared, &keywords), words, words);
        // Cut again, in two, or as it was: one segment it must be, as it fits one.
        let not_full = "not in full segments directly behind each other";
        finds_for(photo(split_at(&edited, &cuts)), not_full);
        finds_for(photo(split_at(&edited, &[first.len()])), not_full);
        finds_for(
            photo(vec![
                photoshop_segment(std::slice::from_ref(&edited)),
                photoshop_segment(&[]),
            ]),
            not_full,
        );
        // The whole list is in the first segment, and the other parts are still there.
        let mut kept = split_at(&source_list, &cuts);
        kept[0] = photoshop_segment(std::slice::from_ref(&edited));
        finds_for(photo(kept.clone()), not_full);
        finds_for(photo(kept), "image resource 0x0404 of the Photoshop segment");
        // At another place: behind what followed the list, and in front of what was before it.
        let elsewhere = |at: usize| {
            let mut segments = photo(vec![]);
            segments.insert(at, photoshop_segment(std::slice::from_ref(&edited)));
            segments
        };
        nothing_found(found(&cuts, elsewhere(1), &keywords), "the place of the first part");
        for at in [0, 2, 3] {
            finds_for(elsewhere(at), "the Photoshop segment is not where it was");
        }
        // Other segments that changed places with it are found as before.
        let mut swapped = joined(&edited);
        swapped.swap(2, 3);
        finds_for(
            swapped,
            "a segment outside the edit was changed, added, removed or reordered",
        );
        // A resource of any of the parts that is lost, changed, doubled or moved; the block too.
        let resources = "of the Photoshop segment changed, moved, or was added or removed";
        for list in [
            of(&[&new_block, &new_digest, &last]),
            of(&[&first, &new_block, &new_digest]),
            of(&[&last, &new_block, &new_digest, &first]),
            of(&[&new_block, &new_digest, &first, &last]),
            of(&[&first, &first, &new_block, &new_digest, &last]),
            of(&[&first, &new_block, &new_digest, &last, &last]),
            of(&[&first, &new_block, &new_digest, &resource(0x040a, &[2])]),
            of(&[&first, &new_block, &new_digest, &last, &resource(0x0426, b"new")]),
        ] {
            finds_for(joined(&list), resources);
        }
        finds_for(
            joined(&of(&[&first, &block, &digest, &last])),
            "does not hold the planned values",
        );
        finds_for(
            joined(&of(&[&first, &new_block, &digest, &last])),
            "the IPTC digest is not the digest",
        );
        finds_for(
            joined(&of(&[&first, &new_block, &block, &new_digest, &last])),
            "image resource 0x0404 of the Photoshop segment",
        );
        let mut padding = edited.clone();
        padding.pop();
        finds_for(joined(&padding), resources);
        // The segments are gone, although there is more in them.
        finds_for(photo(vec![]), resources);

        // Where the packet in front of the list goes in the same edit, the fill bytes around it come
        // together, and the list is where it was.
        let list = photoshop_segment(std::slice::from_ref(&edited));
        let parts = split_at(&source_list, &cuts).concat();
        let source = with(vec![
            [&b"\xff"[..], &packet, b"\xff\xff", &parts].concat(),
            comment.clone(),
        ]);
        let prepared = with(vec![[&b"\xff\xff\xff"[..], &list].concat(), comment.clone()]);
        let both = [Container::Iptc, Container::Xmp];
        nothing_found(
            compare(&inspect(&source), &inspect(&prepared), &both),
            "without its packet",
        );

        // The bytes between the parts stay behind the list, and nothing else of them is accepted.
        let with_runs = |runs: [&[u8]; 2], prepared: &[&[u8]]| {
            let [one, two] = split_at(&source_list, &[cuts[0]]).try_into().unwrap();
            let source = with(photo(vec![followed(&one, runs[0]), followed(&two, runs[1])]));
            let prepared = with(vec![exif.clone(), prepared.concat(), comment.clone(), packet.clone()]);
            let (s, p) = (inspect(&source), inspect(&prepared));
            let mut all = compare(&s, &p, &keywords.containers);
            all.extend(compare_inside((&s, &source), (&p, &prepared), &keywords));
            all
        };
        for (runs, kept) in [
            ([&b"stray"[..], &b""[..]], &b"stray"[..]),
            ([b"one", b"two"], b"onetwo"),
            ([b"\xff\xff", b"\xff"], b"\xff\xff\xff"),
            ([b"one\xff", b"two\xff"], b"onetwo\xff"),
            ([b"\xff", b"stray"], b"stray"),
        ] {
            nothing_found(with_runs(runs, &[&list, kept]), "behind the list");
            let outside = "a segment outside the edit was changed, added, removed or reordered";
            let mut other = kept.to_vec();
            other.pop();
            for prepared in [
                &[kept, &list][..],
                &[&list],
                &[&list, &other],
                &[&list, kept, kept],
                &[&list, kept, b"\xff"],
            ] {
                finds(&with_runs(runs, prepared), outside, &format!("{runs:?} {prepared:?}"));
            }
            if kept[0] != 0xff {
                other = kept.to_vec();
                other[0] ^= 1;
                finds(&with_runs(runs, &[&list, &other]), outside, "another byte");
            }
        }

        // An edit that changes nothing of the list leaves it split; what is then another cut is found.
        let same = footprint(&[("IPTC", "Keywords", &["elv", "two"])], true, true);
        let left = |other: &[usize]| found(&cuts, photo(split_at(&source_list, other)), &same);
        nothing_found(left(&cuts), "nothing to change");
        finds(&left(&[cuts[0]]), not_full, "cut otherwise");
        nothing_found(left(&[]), "joined without a change");
        // The bytes between its parts stay between them then.
        for (run, moved) in [
            (&b"stray"[..], &[&b""[..], b"stray"][..]),
            (b"\xff\xff", &[b"", b"\xff\xff"]),
        ] {
            let [one, two] = split_at(&source_list, &[cuts[0]]).try_into().unwrap();
            let of = |runs: &[&[u8]]| with(photo(vec![followed(&one, runs[0]), followed(&two, runs[1])]));
            let source = of(&[run, b""]);
            let check = |prepared: &[u8]| compare(&inspect(&source), &inspect(prepared), &same.containers);
            nothing_found(check(&source), "left as it is");
            let outside = "a segment outside the edit was changed, added, removed or reordered";
            finds(&check(&of(moved)), outside, "moved behind the list");
        }
        // So does an edit of the packet, which may not join it.
        let title = footprint(&[("XMP-dc", "Title", &["Titre"])], false, false);
        let found = found(&cuts, joined(&source_list), &title);
        finds(
            &found,
            "a segment outside the edit was changed",
            "joined by an XMP edit",
        );
        // The last tag: the block and its digest go, and what is left is in one segment; or all of it.
        let cleared = footprint(&[("IPTC", "Keywords", &[])], true, false);
        let (block, digest) = block_and_digest(&[APPLICATION, (2, 25, b"elv")]);
        for (left, others) in [
            (vec![], vec![]),
            (
                vec![photoshop_segment(&[first.clone(), last.clone()])],
                vec![&first, &last],
            ),
        ] {
            let list = [
                others.iter().map(|r| r.as_slice()).collect::<Vec<_>>().concat(),
                block.clone(),
                digest.clone(),
            ]
            .concat();
            let (source, prepared) = (with(photo(split_at(&list, &[5, 30]))), with(photo(left)));
            let (s, p) = (inspect(&source), inspect(&prepared));
            nothing_found(compare(&s, &p, &cleared.containers), "the last tag");
            nothing_found(compare_inside((&s, &source), (&p, &prepared), &cleared), "the last tag");
        }
    }

    /// The resources of one list.
    type List = Vec<Vec<u8>>;

    /// A photo with these lists of image resources, and what lies between each two of them. A list
    /// without a resource has no segment.
    fn lists_apart(lists: &[List], between: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut segments = vec![synth::exif_segment(1, None).unwrap()];
        for (n, list) in lists.iter().enumerate() {
            segments.extend((!list.is_empty()).then(|| photoshop_segment(list)));
            segments.extend(between.get(n).cloned());
        }
        segments
    }

    fn all_found(source: &[u8], prepared: &[u8], footprint: &Footprint) -> Vec<String> {
        let (s, p) = (inspect(source), inspect(prepared));
        let mut all = compare(&s, &p, &footprint.containers);
        all.extend(compare_inside((&s, source), (&p, prepared), footprint));
        all
    }

    /// Lists of image resources that other segments lie between (SPEC.md §6.2, §10.5): an edit of the IPTC
    /// block changes the list with the block and the list with its digest, wherever they are, and what
    /// a writer does to another list, or does besides to these two, is found.
    #[test]
    fn an_edit_of_lists_that_lie_apart_changes_the_one_with_the_block_and_the_one_with_its_digest() {
        let (block, digest) = block_and_digest(&BEFORE);
        let (new_block, new_digest) = block_and_digest(&AFTER);
        let own = [1u16, 2, 3].map(|n| resource(0x0bb6 + n, &[n as u8; 5]));
        // Each list begins with a resource of its own. The block and the digest come behind it.
        let lists = |block: (usize, &Vec<u8>), digest: Option<(usize, &Vec<u8>)>| -> Vec<List> {
            let list = |n: usize| {
                let block = (block.0 == n).then_some(block.1);
                let digest = digest.filter(|(list, _)| *list == n).map(|(_, digest)| digest);
                [Some(&own[n]), block, digest].into_iter().flatten().cloned().collect()
            };
            [0, 1, 2].map(list).to_vec()
        };
        let packet = |words: &[&str]| synth::xmp_segment(&synth::xmp_packet(words)).unwrap();
        let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
        let comment = seg(0xfe, b"a comment");
        let keywords = footprint(KEYWORDS, true, false);
        let both = footprint(
            &[KEYWORDS[0], ("XMP-dc", "Subject", &["elv", "two", "delta"])],
            true,
            false,
        );
        // What lies between the first two lists before and after the edit; a packet is edited with it.
        let separators = [
            (seg(0xe5, b"camera"), seg(0xe5, b"camera"), &keywords),
            (seg(0xed, b"Adobe_CM\0\x01"), seg(0xed, b"Adobe_CM\0\x01"), &keywords),
            (b"\xff\x01".to_vec(), b"\xff\x01".to_vec(), &keywords),
            (
                b"stray\xff\xff\xd3\xff".to_vec(),
                b"stray\xff\xff\xd3\xff".to_vec(),
                &keywords,
            ),
            (packet(&["river"]), packet(&["river"]), &keywords),
            (packet(&["river"]), packet(&["elv", "two", "delta"]), &both),
        ];
        let mut tampered = 0;
        for (n, (old, new, footprint)) in separators.iter().enumerate() {
            for (b, d) in (0..3).flat_map(|b| [None, Some(0), Some(1), Some(2)].map(|d| (b, d))) {
                let what = format!("{n}: the block in list {b}, the digest in {d:?}");
                let (old, new) = ([old.clone(), comment.clone()], [new.clone(), comment.clone()]);
                let source = with(lists_apart(&lists((b, &block), d.map(|d| (d, &digest))), &old));
                let s = inspect(&source);
                assert_eq!(
                    (s.photoshop.len(), s.refusal_for(&footprint.containers)),
                    (3, None),
                    "{what}"
                );
                // A new digest goes to the block.
                let d = d.unwrap_or(b);
                let after = lists((b, &new_block), Some((d, &new_digest)));
                nothing_found(all_found(&source, &with(lists_apart(&after, &new)), footprint), &what);

                // Of the lists: in each of them, and from each to each other.
                let mut others: Vec<(String, Vec<List>)> = Vec::new();
                let mut add = |what: String, change: &dyn Fn(&mut Vec<List>)| {
                    let mut other = after.clone();
                    change(&mut other);
                    others.push((what, other));
                };
                let take = |lists: &mut Vec<List>, from: usize, id: u16| -> Vec<u8> {
                    let is_it = |r: &Vec<u8>| r[4..6] == id.to_be_bytes();
                    let at = lists[from].iter().position(is_it).unwrap();
                    lists[from].remove(at)
                };
                for n in 0..3 {
                    let id = 0x0bb7 + n as u16;
                    add(format!("another byte in list {n}"), &|l| {
                        l[n][0] = resource(id, &[9; 5])
                    });
                    add(format!("a padding in list {n}"), &|l| *l[n][0].last_mut().unwrap() = 1);
                    add(format!("a resource less in list {n}"), &|l| _ = l[n].remove(0));
                    add(format!("a resource more in list {n}"), &|l| {
                        l[n].push(resource(0x0426, b"new"));
                    });
                    add(format!("a resource twice in list {n}"), &|l| {
                        let first = l[n][0].clone();
                        l[n].insert(0, first);
                    });
                    add(format!("without list {n}"), &|l| l[n].clear());
                    add(format!("the old block in list {n}"), &|l| l[n].push(block.clone()));
                    add(format!("the new block in list {n}"), &|l| l[n].push(new_block.clone()));
                    add(format!("the old digest in list {n}"), &|l| l[n].push(digest.clone()));
                    add(format!("the new digest in list {n}"), &|l| {
                        l[n].push(new_digest.clone())
                    });
                    for m in (0..3).filter(|m| *m != n) {
                        add(format!("list {n} for list {m}"), &|l| l.swap(n, m));
                        add(format!("a resource of list {n} in {m}"), &|l| {
                            let moved = take(l, n, id);
                            l[m].push(moved);
                        });
                        add(format!("list {n} behind list {m}"), &|l| {
                            let moved = std::mem::take(&mut l[n]);
                            l[m].extend(moved);
                        });
                    }
                }
                for m in 0..3 {
                    if m != b {
                        add(format!("the block in list {m}"), &|l| {
                            let moved = take(l, b, IPTC_BLOCK);
                            l[m].push(moved);
                        });
                    }
                    if m != d {
                        add(format!("the digest in list {m}"), &|l| {
                            let moved = take(l, d, IPTC_DIGEST);
                            l[m].push(moved);
                        });
                    }
                }
                add("no digest".to_string(), &|l| _ = take(l, d, IPTC_DIGEST));
                add("no block".to_string(), &|l| _ = take(l, b, IPTC_BLOCK));
                add("the old digest".to_string(), &|l| {
                    take(l, d, IPTC_DIGEST);
                    l[d].push(digest.clone());
                });
                add("the old block".to_string(), &|l| {
                    take(l, b, IPTC_BLOCK);
                    l[b].insert(1, block.clone());
                });
                // Of the segments: at another place, one more, and cut in two.
                let segments = lists_apart(&after, &new);
                let mut prepared: Vec<(String, Vec<Vec<u8>>)> = others
                    .into_iter()
                    .map(|(what, lists)| (what, lists_apart(&lists, &new)))
                    .collect();
                for at in 1..segments.len() - 1 {
                    let mut other = segments.clone();
                    other.swap(at, at + 1);
                    prepared.push((format!("{at} and {} swapped", at + 1), other));
                }
                for at in 1..=segments.len() {
                    let mut other = segments.clone();
                    other.insert(at, photoshop_segment(&[]));
                    prepared.push((format!("an empty list at {at}"), other));
                }
                for (list, resources) in after.iter().enumerate() {
                    let parts = split_at(&resources.concat(), &[17]);
                    let mut other = segments.clone();
                    other.splice(1 + list * 2..2 + list * 2, parts);
                    prepared.push((format!("list {list} in two segments"), other));
                }
                for (how, segments) in prepared {
                    let found = all_found(&source, &with(segments), footprint);
                    assert!(!found.is_empty(), "{what}: {how}");
                    tampered += 1;
                }
                // Of the bytes: no one of the three lists and what lies between them can be another.
                if (n, b, d) == (3, 1, 0) {
                    let prepared = with(segments);
                    let structure = inspect(&prepared);
                    let place = |list: usize| &structure.segments[structure.photoshop[list].segments[0]];
                    let end = (place(2).offset + place(2).length) as usize;
                    for at in place(0).offset as usize..end {
                        for bit in 0..8 {
                            let mut other = prepared.clone();
                            other[at] ^= 1 << bit;
                            let found = all_found(&source, &other, footprint);
                            assert!(!found.is_empty(), "{what}: the bit {bit} of the byte {at}");
                        }
                    }
                }
            }
        }
        assert!(tampered > 4_000, "{tampered}");
    }

    /// What is announced of an edit of the IPTC block is what it may make wrong in front of and behind the
    /// lists that it changes, and not in front of another (SPEC.md §6.3).
    #[test]
    fn what_lies_between_two_lists_is_announced_by_the_edit_of_the_first_only() {
        let (block, digest) = block_and_digest(&BEFORE);
        let (new_block, new_digest) = block_and_digest(&AFTER);
        let (one, two) = (resource(0x0bb7, b"one"), resource(0x0bb8, b"two"));
        let keywords = footprint(KEYWORDS, true, false);
        // A segment of an unknown kind between the lists, which holds its own place in the file.
        let photo = |first: &[&Vec<u8>], second: &[&Vec<u8>]| -> Vec<u8> {
            let list =
                |resources: &[&Vec<u8>]| photoshop_segment(&resources.iter().map(|r| r.to_vec()).collect::<Vec<_>>());
            let of = |place: u32| with(vec![list(first), holding(&place.to_le_bytes(), 8), list(second)]);
            let unknown = inspect(&of(0)).segments.into_iter().find(|s| s.marker == 0xe4).unwrap();
            of(unknown.offset as u32)
        };
        let iptc = [Container::Iptc];
        let said = |photo: &[u8]| said_of(&inspect(photo), &iptc);
        let behind = photo(&[&one], &[&two, &block, &digest]);
        assert_eq!(said(&behind), "");
        let prepared = photo(&[&one], &[&two, &new_block, &new_digest]);
        nothing_found(all_found(&behind, &prepared, &keywords), "the second list");
        for source in [
            photo(&[&one, &block, &digest], &[&two]),
            photo(&[&one, &digest], &[&two, &block]),
            photo(&[&one], &[&two]),
        ] {
            assert!(said(&source).contains("a number"), "{}", said(&source));
        }
    }

    /// Several digests of the IPTC block, in one list of image resources and in several (SPEC.md §10.5):
    /// an edit that renews the digest renews each where it is, one that does not leaves each as it is,
    /// and they go with their block. Whatever else becomes of one of them is found.
    #[test]
    fn each_of_several_digests_is_that_of_the_block_and_where_it_was() {
        let (block, digest) = block_and_digest(&BEFORE);
        let (new_block, new_digest) = block_and_digest(&AFTER);
        let (last_block, _) = block_and_digest(&[ENVELOPE, DECLARED, APPLICATION, (2, 25, b"elv")]);
        let stale = resource(IPTC_DIGEST, &[7; 16]);
        let own = [1u16, 2, 3].map(|n| resource(0x0bb6 + n, &[n as u8; 5]));
        // Each list: a resource of its own and the block if it is there, with the digests in front or behind.
        let lists = |block: Option<(usize, &Vec<u8>)>, digests: &[(usize, bool)], of: &[&Vec<u8>]| -> Vec<List> {
            let list = |n: usize| -> List {
                let there = |in_front: bool| {
                    let digests = digests.iter().zip(of).filter(move |(at, _)| **at == (n, in_front));
                    digests.map(|(_, digest)| *digest)
                };
                let block = block.filter(|(list, _)| *list == n).map(|(_, block)| block);
                let parts = there(true).chain([&own[n]]).chain(block).chain(there(false));
                parts.cloned().collect()
            };
            [0, 1, 2].map(list).to_vec()
        };
        let packet = |words: &[&str]| synth::xmp_segment(&synth::xmp_packet(words)).unwrap();
        let comment = synth::segment(0xfe, b"a comment").unwrap();
        let subject: (&str, &str, &[&str]) = ("XMP-dc", "Subject", &["elv", "two", "delta"]);
        let no_keywords: (&str, &str, &[&str]) = ("IPTC", "Keywords", &[]);
        let of = |planned: Planned<'_>| [true, false].map(|renews| footprint(planned, renews, false));
        let edits = [of(KEYWORDS), of(&[KEYWORDS[0], subject])];
        let removals = [of(&[no_keywords]), of(&[no_keywords, subject])];
        // What lies between the first two lists before and after the edit.
        let separators = [
            (comment.clone(), comment.clone()),
            (packet(&["river"]), packet(&["elv", "two", "delta"])),
        ];
        let places: Vec<(usize, bool)> = (0..3).flat_map(|list| [(list, true), (list, false)]).collect();
        let mut layouts: Vec<Vec<(usize, bool)>> = Vec::new();
        for (n, first) in places.iter().enumerate() {
            layouts.extend(places[n..].iter().map(|last| vec![*first, *last]));
        }
        layouts.push(vec![(0, false), (1, true), (2, false)]);
        layouts.push(vec![(0, true), (0, false), (0, false), (2, true)]);
        let (mut accepted, mut tampered) = (0, 0);
        for (n, (layout, b)) in layouts
            .iter()
            .flat_map(|layout| [0, 1, 2].map(|b| (layout, b)))
            .enumerate()
        {
            let (old, new) = &separators[n % 2];
            let between = |separator: &Vec<u8>| [separator.clone(), comment.clone()];
            // Those that match, and others, in turn.
            let olds: Vec<&Vec<u8>> = (0..layout.len()).map(|k| [&digest, &stale][(k + n / 2) % 2]).collect();
            let news = vec![&new_digest; layout.len()];
            let photo = |lists: &[List], separator: &Vec<u8>| with(lists_apart(lists, &between(separator)));
            let source = photo(&lists(Some((b, &block)), layout, &olds), old);
            let last_tag = photo(&lists(Some((b, &last_block)), layout, &olds), old);
            let s = inspect(&source);
            assert_eq!((s.photoshop.len(), s.refusal_for(&[Container::Iptc])), (3, None));

            // The edit and the removal of the last tag, with and without the digests.
            let edit = |renews: usize| &edits[n % 2][renews];
            let removal = |renews: usize| &removals[n % 2][renews];
            let renewed = lists(Some((b, &new_block)), layout, &news);
            let kept = lists(Some((b, &new_block)), layout, &olds);
            let (gone, left) = (lists(None, &[], &[]), lists(None, layout, &olds));
            let check = |source: &[u8], after: &[List], footprint: &Footprint, is_right: bool, how: &str| {
                let found = all_found(source, &photo(after, new), footprint);
                assert_eq!(found.is_empty(), is_right, "{layout:?}, block {b}, {how}: {found:?}");
            };
            for (source, after, footprint, others) in [
                (&source, &renewed, edit(0), [&kept, &gone, &left]),
                (&source, &kept, edit(1), [&renewed, &gone, &left]),
                (&last_tag, &gone, removal(0), [&renewed, &kept, &left]),
                (&last_tag, &left, removal(1), [&renewed, &kept, &gone]),
            ] {
                check(source, after, footprint, true, "as it must be");
                accepted += 1;
                for other in others {
                    check(source, other, footprint, false, "of another edit");
                }
                let mut others: Vec<(String, Vec<List>)> = Vec::new();
                let mut add = |how: String, change: &dyn Fn(&mut Vec<List>)| {
                    let mut other = after.clone();
                    change(&mut other);
                    // (Of two digests that are alike, one may take the other's place.)
                    if other != *after {
                        others.push((how, other));
                    }
                };
                for list in 0..3 {
                    for more in [&digest, &new_digest, &stale] {
                        for at in 0..=after[list].len() {
                            add(format!("one more in list {list} at {at}"), &|l| {
                                l[list].insert(at, more.clone())
                            });
                        }
                    }
                    for at in 0..after[list].len() {
                        if after[list][at][4..6] != IPTC_DIGEST.to_be_bytes() {
                            continue;
                        }
                        let how = |what: &str| format!("{what}: the digest {at} of list {list}");
                        add(how("gone"), &|l| _ = l[list].remove(at));
                        let mut named = after[list][at].clone();
                        named.splice(6..8, *b"\x01n");
                        let data = &after[list][at][12..];
                        let long = [data, &[0; 16]].concat();
                        for other in [
                            digest.clone(),
                            stale.clone(),
                            new_digest.clone(),
                            named,
                            resource(IPTC_DIGEST, &[]),
                            resource(IPTC_DIGEST, &data[..15]),
                            resource(IPTC_DIGEST, &long),
                            resource(IPTC_DIGEST + 1, data),
                        ] {
                            add(how("another"), &|l| l[list][at] = other.clone());
                        }
                        for to in (0..3).flat_map(|to| (0..=after[to].len()).map(move |at| (to, at))) {
                            add(how(&format!("moved to {to:?}")), &|l| {
                                let moved = l[list].remove(at);
                                let (to, at) = (to.0, to.1.min(l[to.0].len()));
                                l[to].insert(at, moved);
                            });
                        }
                    }
                }
                add("no digest".to_string(), &|l| {
                    for list in l {
                        list.retain(|r| r[4..6] != IPTC_DIGEST.to_be_bytes());
                    }
                });
                for (how, other) in others {
                    check(source, &other, footprint, false, &how);
                    tampered += 1;
                }
                // Each comparison alone finds a digest in a list that has neither the block nor a digest.
                for list in (0..3).filter(|n| *n != b && layout.iter().all(|(list, _)| list != n)) {
                    let mut other = after.clone();
                    other[list].push(new_digest.clone());
                    let prepared = photo(&other, new);
                    let (s, p) = (inspect(source), inspect(&prepared));
                    let outside = compare(&s, &p, &footprint.containers);
                    let inside = compare_inside((&s, source), (&p, &prepared), footprint);
                    assert!(
                        !outside.is_empty() && !inside.is_empty(),
                        "{layout:?}, block {b}, list {list}"
                    );
                }
            }
            // Without a block there is nothing that a digest could be of: each stays, whatever is planned.
            let orphans = photo(&left, old);
            check(&orphans, &left, removal(0), true, "no block");
            for other in [&gone, &renewed, &lists(None, layout, &news)] {
                check(&orphans, other, removal(0), false, "no block");
            }
        }
        assert!(accepted > 250 && tampered > 10_000, "{accepted} {tampered}");

        // Stray bytes between the parts of a list that is split, which come together where it is joined, in
        // front of a list with a digest.
        let first = [own[0].clone(), block].concat();
        let parts = split_at(&first, &[20, 40]);
        let stray = |part: &Vec<u8>| [&part[..], b"stray"].concat();
        let behind = [
            comment.clone(),
            photoshop_segment(&[own[1].clone(), digest.clone()]),
            comment.clone(),
            photoshop_segment(&[stale, own[2].clone()]),
        ];
        let segments: Vec<Vec<u8>> = parts.iter().map(stray).chain(behind).collect();
        let joined = photoshop_segment(&[own[0].clone(), new_block]);
        let after = |first: &Vec<u8>, last: &Vec<u8>| {
            with(vec![
                [&joined[..], b"straystraystray"].concat(),
                comment.clone(),
                photoshop_segment(&[own[1].clone(), first.clone()]),
                comment.clone(),
                photoshop_segment(&[last.clone(), own[2].clone()]),
            ])
        };
        let source = with(segments);
        let found = |first, last| all_found(&source, &after(first, last), &edits[0][0]);
        nothing_found(found(&new_digest, &new_digest), "stray bytes");
        assert!(!found(&new_digest, &digest).is_empty() && !found(&digest, &new_digest).is_empty());
    }

    /// A list of image resources that an edit of the IPTC block makes its block in is the first, and the
    /// last tag takes the block and the digest out of the lists that they are in; a list in which
    /// nothing is left goes, and where the packet between two lists goes too, they are one.
    #[test]
    fn a_block_comes_and_goes_among_lists_that_lie_apart() {
        let new: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, (2, 0, &[0, 4]), (2, 25, b"two")];
        let (block, digest) = block_and_digest(&new);
        let stale = resource(IPTC_DIGEST, &[7; 16]);
        let (one, two) = (resource(0x0bb7, b"one"), resource(0x0bb8, b"two"));
        let comment = synth::segment(0xfe, b"between").unwrap();
        let packet = synth::xmp_segment(&synth::xmp_packet(&["two"])).unwrap();
        let of = |resources: &[&Vec<u8>]| -> List { resources.iter().map(|r| r.to_vec()).collect() };
        let photo = |lists: [List; 2], between: &[Vec<u8>]| with(lists_apart(&lists, between));
        let made = footprint(&[("IPTC", "Keywords", &["two"])], true, true);
        let gone = footprint(&[("IPTC", "Keywords", &[])], true, false);
        let all_gone = footprint(&[("IPTC", "Keywords", &[]), ("XMP-dc", "Subject", &[])], true, false);
        let between = [comment];

        // Made in the first list, with a digest there or where one is.
        let source = photo([of(&[&one]), of(&[&two])], &between);
        let first = photo([of(&[&one, &block, &digest]), of(&[&two])], &between);
        nothing_found(all_found(&source, &first, &made), "in the first list");
        for lists in [
            [of(&[&one]), of(&[&two, &block, &digest])],
            [of(&[&one, &block]), of(&[&two, &digest])],
            [of(&[&one, &digest]), of(&[&two, &block])],
            [of(&[&one, &block, &digest]), of(&[&two, &block, &digest])],
            [of(&[&one, &block, &digest]), of(&[&two, &digest])],
        ] {
            assert!(
                !all_found(&source, &photo(lists.clone(), &between), &made).is_empty(),
                "{lists:?}"
            );
        }
        let orphan = photo([of(&[&one]), of(&[&two, &stale])], &between);
        let renewed = photo([of(&[&one, &block]), of(&[&two, &digest])], &between);
        nothing_found(all_found(&orphan, &renewed, &made), "the digest of the second list");
        finds(
            &all_found(
                &orphan,
                &photo([of(&[&one, &block, &digest]), of(&[&two, &stale])], &between),
                &made,
            ),
            "0x0425 of the Photoshop segment changed",
            "a second digest",
        );
        // Both lists may change there, and the block is made in the first of them.
        for lists in [
            [of(&[&one]), of(&[&two, &digest, &block])],
            [of(&[&one]), of(&[&two, &block, &digest])],
        ] {
            let prepared = photo(lists, &between);
            let moved = "0x0404 of the Photoshop segment changed, moved";
            finds(&all_found(&orphan, &prepared, &made), moved, "in the second list");
        }
        // The comparison of the resources sees by itself that a new one is in another list than it must be.
        let in_alone = |prepared: &[u8]| {
            let (s, p) = (inspect(&source), inspect(prepared));
            compare_inside((&s, &source), (&p, prepared), &made)
        };
        nothing_found(in_alone(&first), "in the first list");
        let moved = "of the Photoshop segment changed, moved";
        finds(
            &in_alone(&renewed),
            &format!("0x0425 {moved}"),
            "a new digest without its block",
        );
        let second = photo([of(&[&one]), of(&[&two, &block, &digest])], &between);
        finds(
            &in_alone(&second),
            &format!("0x0404 {moved}"),
            "a new block in the second list",
        );
        // A digest that the footprint does not renew is as every other resource.
        let left = footprint(&[("IPTC", "Keywords", &["two"])], false, true);
        let kept = photo([of(&[&one, &block]), of(&[&two, &stale])], &between);
        nothing_found(all_found(&orphan, &kept, &left), "a digest that is not renewed");
        finds(
            &all_found(&orphan, &renewed, &left),
            "0x0425 of the Photoshop segment changed",
            "renewed, and not planned",
        );

        // Taken out again, with the list or without it.
        for (lists, after) in [
            ([of(&[&one, &block, &digest]), of(&[&two])], [of(&[&one]), of(&[&two])]),
            ([of(&[&one, &block]), of(&[&two, &digest])], [of(&[&one]), of(&[&two])]),
            ([of(&[&block]), of(&[&two, &digest])], [of(&[]), of(&[&two])]),
            ([of(&[&digest]), of(&[&two, &block])], [of(&[]), of(&[&two])]),
            ([of(&[&digest, &one]), of(&[&block])], [of(&[&one]), of(&[])]),
            ([of(&[&digest]), of(&[&block])], [of(&[]), of(&[])]),
        ] {
            let source = photo(lists.clone(), &between);
            let prepared = photo(after.clone(), &between);
            nothing_found(all_found(&source, &prepared, &gone), &format!("{lists:?}"));
            // With the packet between them, which goes too.
            let source = photo(lists.clone(), std::slice::from_ref(&packet));
            let prepared = photo(after.clone(), &[]);
            nothing_found(all_found(&source, &prepared, &all_gone), &format!("{lists:?}"));
            // Another list that goes with them, or is changed, is found.
            for n in 0..2 {
                let mut other = after.clone();
                match other[n].is_empty() {
                    true => other[n] = of(&[&resource(0x0bb9, b"new")]),
                    false => other[n].clear(),
                }
                for between in [&between[..], &[]] {
                    let found = all_found(&source, &photo(other.clone(), between), &all_gone);
                    assert!(!found.is_empty(), "{lists:?} {n}");
                }
            }
        }
        // Where two lists have a digest, an edit may renew both; where it does not, the comparison of the
        // resources says so.
        let of_digests = |block: &Vec<u8>, first: &Vec<u8>, last: &Vec<u8>| {
            let lists = [of(&[&one, first]), of(&[&two, last]), of(&[block])];
            with(lists_apart(&lists, &[between[0].clone(), between[0].clone()]))
        };
        let (old_block, _) = block_and_digest(&[ENVELOPE, DECLARED, (2, 0, &[0, 4]), (2, 25, b"old")]);
        let source = of_digests(&old_block, &stale, &stale);
        let stayed = of_digests(&block, &stale, &stale);
        nothing_found(all_found(&source, &stayed, &left), "two digests");
        for renewed in [
            of_digests(&block, &digest, &stale),
            of_digests(&block, &stale, &digest),
            of_digests(&block, &digest, &digest),
        ] {
            let found = all_found(&source, &renewed, &left);
            finds(&found, "0x0425 of the Photoshop segment changed", "of two digests");
        }

        // Two lists that a packet lay between, the first without its padding: neither can be read when
        // it goes, also in an edit that is not about them.
        let short = one[..one.len() - 1].to_vec();
        let title = footprint(&[("XMP-dc", "Subject", &[])], false, false);
        let source = photo([of(&[&short]), of(&[&two, &block])], std::slice::from_ref(&packet));
        let prepared = photo([of(&[&short]), of(&[&two, &block])], &[]);
        finds(
            &all_found(&source, &prepared, &title),
            "came together do not hold one list",
            "without the packet between them",
        );
        let source = photo([of(&[&one]), of(&[&two, &block])], std::slice::from_ref(&packet));
        let prepared = photo([of(&[&one]), of(&[&two, &block])], &[]);
        nothing_found(all_found(&source, &prepared, &title), "with its padding");
    }

    /// An edit of the IPTC block of a list that does not fit one segment (SPEC.md §10.5): it is cut where
    /// a segment is full, and nowhere else, with its parts directly behind each other.
    #[test]
    fn a_list_that_does_not_fit_one_segment_is_cut_where_a_segment_is_full_and_nowhere_else() {
        let (block, digest) = block_and_digest(&BEFORE);
        let (new_block, new_digest) = block_and_digest(&AFTER);
        let keywords = footprint(KEYWORDS, true, false);
        let full = (FULL_SEGMENT - 18) as usize;
        let (exif, comment) = (
            synth::exif_segment(1, None).unwrap(),
            synth::segment(0xfe, b"a comment").unwrap(),
        );
        let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
        let photo = |list: Vec<Vec<u8>>| [vec![exif.clone()], list, vec![comment.clone()]].concat();
        let check = |source: Vec<Vec<u8>>, prepared: Vec<Vec<u8>>| {
            let (source, prepared) = (with(photo(source)), with(photo(prepared)));
            let (s, p) = (inspect(&source), inspect(&prepared));
            let mut all = compare(&s, &p, &keywords.containers);
            all.extend(compare_inside((&s, &source), (&p, &prepared), &keywords));
            all
        };
        let filler = |length: usize| (0..length).map(|n| (n % 251) as u8).collect::<Vec<u8>>();
        let last = resource(0x040a, &[1]);
        // A list whose last resource but one makes it as long as it must be.
        let around = |block: &[u8], digest: &[u8], first: &[u8]| [block, digest, first, &last].concat();
        let first_of = |length: usize| {
            let others = around(&new_block, &new_digest, &[]).len();
            resource(0x0bb7, &filler(length - others - 12))
        };
        let every = |list: &[u8], size: usize| (1..list.len()).filter(|at| at % size == 0).collect::<Vec<usize>>();
        let at_the_limits = [full - 1, full + 1, 2 * full, 2 * full + 2, 3 * full + 1];
        for length in at_the_limits {
            let first = first_of(length);
            let edited = around(&new_block, &new_digest, &first);
            assert_eq!(edited.len(), length.next_multiple_of(2));
            let source = around(&block, &digest, &first);
            let mut sources = vec![split_at(&source, &every(&source, 40_000))];
            if source.len() <= full {
                sources.push(split_at(&source, &[]));
            }
            for source in sources {
                let written = split_at(&edited, &every(&edited, full));
                assert_eq!(written.len(), edited.len().div_ceil(full));
                nothing_found(check(source.clone(), written.clone()), "cut where a segment is full");
                let not_full = "the Photoshop data is not in full segments directly behind each other";
                let finds_for = |prepared: Vec<Vec<u8>>, what: &str| {
                    finds(&check(source.clone(), prepared), not_full, &format!("{length}: {what}"));
                };
                for size in [full - 1, full - 2, 40_000, 20_000] {
                    if edited.len() > size {
                        finds_for(split_at(&edited, &every(&edited, size)), "cut elsewhere");
                    }
                }
                // A part that holds nothing: in front, behind, and between.
                let nothing = photoshop_segment(&[]);
                for at in 0..=written.len() {
                    let mut more = written.clone();
                    more.insert(at, nothing.clone());
                    finds_for(more, "a part with nothing in it");
                }
                if written.len() == 1 {
                    continue;
                }
                // Something between two of the parts, or bytes behind one of them.
                let between = [&comment[..], &packet, b"\xff\x01", b"\xff", b"\0", b"stray\xff\xff"];
                for (at, run) in (1..written.len()).flat_map(|at| between.map(|run| (at, run))) {
                    let mut apart = written.clone();
                    apart.insert(at, run.to_vec());
                    finds_for(apart, "not directly behind each other");
                }
                // The parts in another order, one of them lost, or there twice.
                let mut turned = written.clone();
                turned.rotate_left(1);
                if turned != written {
                    let found = check(source.clone(), turned);
                    assert!(!found.is_empty(), "{length}: the parts in another order");
                }
                for at in 0..written.len() {
                    let (mut lost, mut twice) = (written.clone(), written.clone());
                    lost.remove(at);
                    assert!(!check(source.clone(), lost).is_empty(), "{length}: part {at} is lost");
                    twice.insert(at, written[at].clone());
                    assert!(
                        !check(source.clone(), twice).is_empty(),
                        "{length}: part {at} is doubled"
                    );
                }
                // Another byte on each side of each cut, at the ends, and in the middle.
                let cuts = every(&edited, full);
                let mut places: Vec<usize> = cuts.iter().flat_map(|cut| [cut - 2, cut - 1, *cut]).collect();
                places.extend([0, edited.len() / 2, edited.len() - 2, edited.len() - 1]);
                for place in places.into_iter().filter(|place| *place < edited.len()) {
                    let mut changed = edited.clone();
                    changed[place] ^= 1;
                    let found = check(source.clone(), split_at(&changed, &cuts));
                    assert!(!found.is_empty(), "{length}: another byte at {place}");
                }
                // One byte less, and one more.
                let shorter = &edited[..edited.len() - 1];
                assert!(!check(source.clone(), split_at(shorter, &every(shorter, full))).is_empty());
                let longer = [&edited[..], &[0]].concat();
                assert!(!check(source.clone(), split_at(&longer, &every(&longer, full))).is_empty());
            }
        }
        // A list that is created, longer than one segment.
        let words: Vec<String> = (0..3000).map(|n| format!("{n:060}")).collect();
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let many = words.iter().map(|word| (2, 25, word.as_bytes()));
        let created = footprint(&[("IPTC", "Keywords", &words)], true, true);
        let new = [ENVELOPE, DECLARED, (2, 0, &[0, 4])].into_iter();
        let (block, digest) = block_and_digest(&new.chain(many).collect::<Vec<Dataset<'_>>>());
        let list = [block, digest].concat();
        let check = |prepared: Vec<Vec<u8>>| {
            let (source, prepared) = (with(photo(vec![])), with(photo(prepared)));
            let (s, p) = (inspect(&source), inspect(&prepared));
            let mut all = compare(&s, &p, &created.containers);
            all.extend(compare_inside((&s, &source), (&p, &prepared), &created));
            all
        };
        let written = split_at(&list, &every(&list, full));
        assert_eq!(written.len(), 3);
        nothing_found(check(written.clone()), "created");
        let other = split_at(&list, &every(&list, 60_000));
        finds(&check(other), "not in full segments", "created, and cut elsewhere");
        assert!(!check(written[..2].to_vec()).is_empty(), "without its last part");
    }

    #[test]
    fn what_a_writer_does_wrong_to_several_iptc_blocks_is_found() {
        // Two blocks in one list, each with a keyword, and what an edit of each makes of it (SPEC.md §10.5).
        let one: [Dataset<'_>; 2] = [APPLICATION, (2, 25, b"elv")];
        let two: [Dataset<'_>; 3] = [APPLICATION, (2, 25, b"two"), (2, 90, b"Bergen")];
        let one_after: [Dataset<'_>; 3] = [APPLICATION, (2, 25, b"elv"), (2, 25, b"delta")];
        let two_after: [Dataset<'_>; 4] = [APPLICATION, (2, 25, b"two"), (2, 25, b"delta"), (2, 90, b"Bergen")];
        let block = |datasets: &[Dataset<'_>]| resource(IPTC_BLOCK, &iim(datasets));
        let digest_of = |datasets: &[Dataset<'_>]| resource(IPTC_DIGEST, &Md5::digest(iim(datasets)));
        let other = resource(0x040a, &[1]);
        let source = vec![photoshop_segment(&[block(&one), other.clone(), block(&two)])];
        let both = footprint(
            &[
                ("IPTC", "Keywords", &["elv", "delta"]),
                ("IPTC2", "Keywords", &["two", "delta"]),
            ],
            true,
            false,
        );
        let prepared = |resources: &[Vec<u8>]| vec![photoshop_segment(resources)];
        let right = [
            block(&one_after),
            other.clone(),
            block(&two_after),
            digest_of(&two_after),
        ];
        nothing_found(
            inside(source.clone(), prepared(&right), &both),
            "each block with its edit",
        );
        let check = |resources: &[Vec<u8>], words: &str| {
            finds(&inside(source.clone(), prepared(resources), &both), words, words);
        };
        // The digest of the first block, and none.
        let wrong_digest = "the IPTC digest is not the digest of the IPTC block";
        check(
            &[
                block(&one_after),
                other.clone(),
                block(&two_after),
                digest_of(&one_after),
            ],
            wrong_digest,
        );
        check(&[block(&one_after), other.clone(), block(&two_after)], wrong_digest);
        // One block not edited, both with the values of the first, and the blocks the other way round.
        check(
            &[block(&one_after), other.clone(), block(&two), digest_of(&two)],
            "planned values of IPTC2:Keywords",
        );
        check(
            &[
                block(&one_after),
                other.clone(),
                block(&one_after),
                digest_of(&one_after),
            ],
            "planned values of IPTC2:Keywords",
        );
        check(
            &[
                block(&two_after),
                other.clone(),
                block(&one_after),
                digest_of(&one_after),
            ],
            "planned values of IPTC:Keywords",
        );
        // One gone, one more, and the other resource between them moved.
        check(
            &[block(&one_after), other.clone(), digest_of(&one_after)],
            "holds more than what the edit removes",
        );
        let more = [
            block(&one_after),
            other.clone(),
            block(&two_after),
            block(&two_after),
            digest_of(&two_after),
        ];
        check(&more, "image resource 0x0404");
        check(
            &[
                block(&one_after),
                block(&two_after),
                other.clone(),
                digest_of(&two_after),
            ],
            "of the Photoshop segment changed, moved, or was added or removed",
        );
        // A block that the edit empties goes, and one that it empties must not stay.
        let empty_first = footprint(&[("IPTC", "Keywords", &[])], true, false);
        let left = [other.clone(), block(&two), digest_of(&two)];
        nothing_found(inside(source.clone(), prepared(&left), &empty_first), "the first goes");
        let kept = [block(&[APPLICATION]), other.clone(), block(&two), digest_of(&two)];
        let found = inside(source.clone(), prepared(&kept), &empty_first);
        finds(&found, "image resource 0x0404", "an emptied block that stays");
        // Of several, one with an envelope stays, and must not go.
        let enveloped: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"elv")];
        let source = vec![photoshop_segment(&[block(&enveloped), other.clone(), block(&two)])];
        let envelope = [block(&enveloped[..3]), other.clone(), block(&two), digest_of(&two)];
        nothing_found(
            inside(source.clone(), prepared(&envelope), &empty_first),
            "the envelope stays",
        );
        let gone = [other.clone(), block(&two), digest_of(&two)];
        let found = inside(source.clone(), prepared(&gone), &empty_first);
        finds(&found, "holds more than what the edit removes", "an envelope that goes");
        // An effect of a block that the photo does not have.
        let third = footprint(&[("IPTC3", "Keywords", &["x"])], false, false);
        let found = inside(source.clone(), source.clone(), &third);
        finds(&found, "cannot be checked inside its container", "a third block");
        // Two lists: each block in its own, and a new digest in the list of the last.
        let comment = synth::segment(0xfe, b"between").unwrap();
        let apart = vec![
            photoshop_segment(&[block(&one)]),
            comment.clone(),
            photoshop_segment(&[other.clone(), block(&two)]),
        ];
        let written = vec![
            photoshop_segment(&[block(&one_after)]),
            comment.clone(),
            photoshop_segment(&[other.clone(), block(&two_after), digest_of(&two_after)]),
        ];
        nothing_found(inside(apart.clone(), written, &both), "two lists");
        let in_the_first = vec![
            photoshop_segment(&[block(&one_after), digest_of(&two_after)]),
            comment.clone(),
            photoshop_segment(&[other.clone(), block(&two_after)]),
        ];
        finds(
            &inside(apart, in_the_first, &both),
            "image resource 0x0425",
            "the digest in the first list",
        );
    }

    #[test]
    fn what_a_writer_does_besides_to_the_photoshop_segment_is_found() {
        let keywords = footprint(KEYWORDS, true, false);
        let check = |after: Vec<u8>, words: &str| {
            let found = inside(vec![around(&BEFORE)], vec![after], &keywords);
            finds(&found, words, words);
        };
        // The datasets, each time with the right digest of the block that is there.
        let datasets = |change: &dyn Fn(&mut Vec<Dataset<'static>>), words: &str| {
            let mut after = AFTER.to_vec();
            change(&mut after);
            check(around(&after), words);
        };
        let outside = "outside the edit changed, moved, or was added or removed";
        datasets(&|d| d.swap(6, 7), outside);
        datasets(&|d| d.swap(0, 1), "dataset 1:90 outside the edit");
        datasets(&|d| d[8].2 = b"43", "dataset 3:10 outside the edit");
        datasets(&|d| d[6].2 = b"secret Caption", "dataset 2:120 outside the edit");
        datasets(&|d| d[6].1 = 121, outside);
        datasets(&|d| d[2].2 = &[0, 4], "dataset 2:0 outside the edit");
        datasets(&|d| d[1].2 = b"\x1b-A", "dataset 1:90 outside the edit");
        let without = |at: usize, words: &str| {
            let mut after = AFTER.to_vec();
            after.remove(at);
            check(around(&after), words);
        };
        without(1, "dataset 1:90 outside the edit");
        without(8, "dataset 3:10 outside the edit");
        datasets(&|d| d.push((3, 20, b"1")), "dataset 3:20 outside the edit");
        datasets(&|d| d.insert(3, (2, 55, b"20240102")), "dataset 2:55 outside the edit");
        datasets(&|d| d.insert(2, DECLARED), outside);
        datasets(&|d| d.rotate_left(1), outside);
        // An edited dataset in the middle of another record.
        datasets(
            &|d| {
                let keyword = d.remove(3);
                d.insert(0, keyword);
            },
            "not in their order",
        );
        // The values.
        let values = "does not hold the planned values of IPTC:Keywords";
        datasets(&|d| d[5].2 = b"delts", values);
        datasets(&|d| d[3..6].reverse(), values);
        without(4, values);
        datasets(&|d| d.insert(6, (2, 25, b"more")), values);
        // Zeros behind the block, and bytes that are no dataset.
        let segment = |block: &[u8]| {
            let digest = resource(IPTC_DIGEST, &Md5::digest(block));
            let block = resource(IPTC_BLOCK, block);
            photoshop_segment(&[resource(0x03ed, &[1; 16]), block, digest, resource(0x040a, &[1])])
        };
        check(segment(&[iim(&AFTER), vec![0]].concat()), "zero bytes at the end");
        check(segment(&[iim(&AFTER), vec![7]].concat()), "not a list of datasets");
        check(segment(b"nothing"), "not a list of datasets");

        // The resources.
        let (block, digest) = block_and_digest(&AFTER);
        let (first, last) = (resource(0x03ed, &[1; 16]), resource(0x040a, &[1]));
        let resources = |list: &[&Vec<u8>], words: &str| {
            let list: Vec<Vec<u8>> = list.iter().map(|r| r.to_vec()).collect();
            check(photoshop_segment(&list), words);
        };
        resources(&[&first, &block, &digest], "image resource 0x040a");
        resources(&[&block, &digest, &last], "image resource 0x03ed");
        resources(&[&last, &block, &digest, &first], "changed, moved");
        resources(&[&block, &first, &digest, &last], "changed, moved");
        resources(&[&first, &digest, &block, &last], "changed, moved");
        let other = resource(0x0bb7, b"x");
        resources(&[&first, &block, &digest, &last, &other], "image resource 0x0bb7");
        resources(&[&first, &other, &block, &digest, &last], "image resource 0x0bb7");
        resources(&[&first, &first, &block, &digest, &last], "image resource 0x03ed");
        let changed = resource(0x03ed, &[2; 16]);
        resources(&[&changed, &block, &digest, &last], "image resource 0x03ed");
        // Its name, and its padding.
        let mut named = last.clone();
        named.splice(6..8, *b"\x01n");
        resources(&[&first, &block, &digest, &named], "image resource 0x040a");
        let mut padded = last.clone();
        padded[13] = 9;
        resources(&[&first, &block, &digest, &padded], "image resource 0x040a");
        // Those of the footprint.
        let digest_wrong = "the IPTC digest is not the digest of the IPTC block";
        let (_, old_digest) = block_and_digest(&BEFORE);
        resources(&[&first, &block, &old_digest, &last], digest_wrong);
        resources(&[&first, &block, &resource(IPTC_DIGEST, b""), &last], digest_wrong);
        resources(&[&first, &block, &last], digest_wrong);
        resources(&[&first, &block, &digest, &digest, &last], "image resource 0x0425");
        resources(&[&first, &block, &block, &digest, &last], "image resource 0x0404");
        resources(&[&first, &digest, &last], "does not hold the planned values");
        let mut named = block.clone();
        named.splice(6..8, *b"\x01n");
        resources(&[&first, &named, &digest, &last], "not made as it must be");
        check(
            photoshop_segment(&[b"8BIM damaged".to_vec()]),
            "not a list of image resources",
        );

        // What another footprint says.
        let check = |before: &[Dataset<'_>], after: Option<&[Dataset<'_>]>, footprint: &Footprint, words: &str| {
            let segment = |datasets: &[Dataset<'_>]| photoshop_segment(&[block_and_digest(datasets).0]);
            let found = inside(
                vec![segment(before)],
                after.map(segment).into_iter().collect(),
                footprint,
            );
            finds(&found, words, words);
        };
        let plain: [Dataset<'_>; 2] = [APPLICATION, (2, 25, b"elv")];
        let two = |declare| footprint(&[("IPTC", "Keywords", &["two"])], false, declare);
        let declared: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"two")];
        check(&plain, Some(&declared), &two(false), "dataset 1:0 outside the edit");
        check(
            &plain,
            Some(&[APPLICATION, (2, 25, b"two")]),
            &two(true),
            "1:90 that goes with the edit",
        );
        check(&plain, Some(&declared[1..]), &two(true), "1:0 that goes with the edit");
        check(&plain, None, &two(true), "does not hold the planned values");
        // Nothing to change, and the declaration all the same.
        let elv = footprint(&[("IPTC", "Keywords", &["elv"])], false, true);
        let found: [Dataset<'_>; 4] = [ENVELOPE, DECLARED, APPLICATION, (2, 25, b"elv")];
        check(&plain, Some(&found), &elv, "dataset 1:0 outside the edit");
        // The block goes although more is in it, or although nothing was taken out of it.
        let cleared = footprint(&[("IPTC", "Keywords", &[])], false, false);
        check(
            &[(2, 25, b"elv"), (2, 120, b"secret")],
            None,
            &cleared,
            "holds more than what the edit removes",
        );
        check(
            &[(2, 25, b"elv"), (3, 0, &[0, 4])],
            None,
            &cleared,
            "holds more than what the edit removes",
        );
        check(
            &[(1, 90, b"\x1b-A"), (2, 25, b"a")],
            None,
            &cleared,
            "holds more than what the edit removes",
        );
        check(&[APPLICATION], None, &cleared, "holds more than what the edit removes");
        // A new record without its version, and with another one.
        let found = inside(
            vec![],
            vec![photoshop_segment(&[block_and_digest(&[(2, 25, b"two")]).0])],
            &two(false),
        );
        finds(&found, "2:0 that goes with the edit", "no version");
        // A segment that no effect is in.
        let nothing = footprint(&[], false, false);
        let found = inside(vec![around(&BEFORE)], vec![around(&AFTER)], &nothing);
        finds(&found, "image resource 0x0404", "not in the footprint");
        // Two blocks in two segments, of which one is left: the second has no effect, and stays.
        let found = inside(vec![around(&BEFORE), around(&BEFORE)], vec![around(&AFTER)], &keywords);
        finds(&found, "image resource 0x0404", "two segments");
        finds(&found, "holds more than what the edit removes", "two segments");
    }

    /// Every byte of a written segment: whatever it becomes, it is found.
    #[test]
    fn no_byte_of_a_photoshop_segment_can_be_another() {
        let before = [
            (around(&BEFORE), around(&AFTER), footprint(KEYWORDS, true, false)),
            (around(&BEFORE), around(&AFTER), footprint(KEYWORDS, false, false)),
        ];
        for (n, (before, after, footprint)) in before.into_iter().enumerate() {
            // Without the marker, the length and the header.
            let content = |segment: &[u8]| segment[4 + PHOTOSHOP_HEADER.len()..].to_vec();
            let (before, after) = (content(&before), content(&after));
            let effects: Vec<&Effect> = footprint.effects.iter().collect();
            let found = |after: &[u8]| compare_photoshop(&[&before], &[after], &effects, &footprint);
            // The second footprint does not renew the digest, so its new bytes are found already.
            assert_eq!(found(&after).is_empty(), n == 0);
            for at in 0..after.len() {
                for bit in 0..8 {
                    let mut other = after.clone();
                    other[at] ^= 1 << bit;
                    assert!(!found(&other).is_empty(), "{at} {bit}");
                }
                let mut other = after.clone();
                other.remove(at);
                assert!(!found(&other).is_empty(), "{at} removed");
                let mut other = after.clone();
                other.insert(at, 0);
                assert!(!found(&other).is_empty(), "{at} added");
            }
        }
    }

    fn rdf(descriptions: &str) -> String {
        format!(
            "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
             <x:xmpmeta xmlns:x='adobe:ns:meta/' x:xmptk='Some toolkit'>\n \
             <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
             {descriptions}\n \
             </rdf:RDF>\n\
             </x:xmpmeta>\n    \n\
             <?xpacket end='w'?>"
        )
    }

    /// A packet with one description that holds these properties and attributes.
    fn packet(attributes: &str, properties: &str) -> String {
        rdf(&format!(
            "<rdf:Description rdf:about='' xmlns:dc='{DUBLIN_CORE}' xmlns:lr='{LIGHTROOM}' \
             xmlns:photoshop='{PHOTOSHOP}' xmlns:own='http://example.com/own/' \
             xmlns:unused='http://example.com/unused/'{attributes}>{properties}</rdf:Description>"
        ))
    }

    /// What the comparison says of two packets; an empty text stands for none.
    fn of_packets(before: &str, after: &str, planned: Planned<'_>) -> Vec<String> {
        let footprint = footprint(planned, false, false);
        let effects: Vec<&Effect> = footprint.effects.iter().collect();
        let packet = |text: &str| Some(text.as_bytes().to_vec()).filter(|p| !p.is_empty());
        compare_xmp(packet(before).as_deref(), packet(after).as_deref(), &effects)
    }

    /// `text` with `from`, which is in it once, replaced.
    fn changed(text: &str, from: &str, to: &str) -> String {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text.replacen(from, to, 1)
    }

    /// A packet with everything that an edit must keep, and the same one after an edit.
    fn rich() -> (String, String, Planned<'static>) {
        let before = packet(
            " own:rating='3' photoshop:City='Oslo'",
            "\n  <!-- kept -->\n  <own:note> two  words </own:note>\
             \n  <own:place rdf:parseType='Resource'><rdf:value>here</rdf:value><own:source>map</own:source></own:place>\
             \n  <dc:subject>\n   <rdf:Bag>\n    <rdf:li xml:lang='nb'>elv</rdf:li>\n    <!-- between -->\
             \n    <rdf:li>two</rdf:li>\n    <rdf:li>last</rdf:li>\n   </rdf:Bag>\n  </dc:subject>\
             \n  <dc:title><rdf:Alt><rdf:li xml:lang='x-default'>Title</rdf:li> <rdf:li xml:lang='fr'>Titre</rdf:li></rdf:Alt></dc:title>\
             \n  <photoshop:Country xml:lang='en'>Norway</photoshop:Country>\n ",
        );
        let after = [
            ("<rdf:li>two</rdf:li>\n    ", "<rdf:li>2 &amp; 3</rdf:li>\n    "),
            (
                "<rdf:li>last</rdf:li>",
                "<rdf:li>last</rdf:li>\n    <rdf:li>delta</rdf:li>",
            ),
            ("photoshop:City='Oslo'", "photoshop:City='Bergen'"),
            (">Title<", ">Name<"),
            (
                "\n  <photoshop:Country xml:lang='en'>Norway</photoshop:Country>",
                "\n  ",
            ),
            ("\n </rdf:Description>", ""),
        ];
        let after = after[..5]
            .iter()
            .fold(before.clone(), |text, (from, to)| changed(&text, from, to));
        let after = changed(
            &after,
            "</rdf:Description>",
            "<photoshop:Headline>News</photoshop:Headline></rdf:Description>",
        );
        let planned: Planned<'static> = &[
            ("XMP-dc", "Subject", &["elv", "2 & 3", "last", "delta"]),
            ("XMP-photoshop", "City", &["Bergen"]),
            ("XMP-dc", "Title", &["Name"]),
            ("XMP-photoshop", "Headline", &["News"]),
            ("XMP-photoshop", "Country", &[]),
        ];
        (before, after, planned)
    }

    #[test]
    fn what_a_writer_does_besides_to_the_packet_is_found() {
        let (before, after, planned) = rich();
        nothing_found(of_packets(&before, &after, planned), "the edit");
        let outside = "the XMP packet changed outside the edited properties: ";
        let cases = [
            // Outside of the edited properties.
            (
                "\n  <!-- kept -->",
                "",
                "outside the edited properties: a comment in rdf:Description",
            ),
            ("<!-- kept -->", "<!--kept -->", "a comment in rdf:Description"),
            ("> two  words <", ">two  words<", "the property own:note"),
            ("> two  words <", "> two words <", "the property own:note"),
            (
                "\n  <own:note>",
                "<own:note>",
                "the white space or the text in rdf:Description",
            ),
            (
                "\n  <own:note>",
                "\n <own:note>",
                "the white space or the text in rdf:Description",
            ),
            (
                "\n    \n<?xpacket end",
                "\n<?xpacket end",
                "the white space or the text in the packet",
            ),
            (
                " xmlns:unused='http://example.com/unused/'",
                "",
                "the namespace declaration xmlns:unused",
            ),
            (
                "http://example.com/own/",
                "http://example.com/other/",
                "the namespace declaration xmlns:own",
            ),
            (
                " own:rating='3'",
                " own:rating='4'",
                "the attribute own:rating of rdf:Description",
            ),
            (" own:rating='3'", "", "the attribute own:rating of rdf:Description"),
            (
                " own:rating='3'",
                " own:rating=\"3\"",
                "the attribute own:rating of rdf:Description",
            ),
            (" own:rating='3'", " own:rating='3' own:more='1'", outside),
            ("<own:note> two  words </own:note>", "", "the property own:note"),
            ("<own:source>map<", "<own:source>desk<", "the property own:place"),
            ("<own:source>map</own:source>", "", "the property own:place"),
            (
                "<rdf:value>here</rdf:value><own:source>map</own:source>",
                "<own:source>map</own:source><rdf:value>here</rdf:value>",
                "the property own:place",
            ),
            (
                "rdf:about=''",
                "rdf:about='urn:secret'",
                "the attribute rdf:about of rdf:Description",
            ),
            ("rdf:about='' ", "", "the attribute rdf:about of rdf:Description"),
            ("Some toolkit", "Another toolkit", "the attribute x:xmptk of x:xmpmeta"),
            (" x:xmptk='Some toolkit'", "", "x:xmpmeta"),
            (
                "W5M0MpCehiHzreSzNTczkc9d",
                "W5M0MpCehiHzreSzNTczkc9e",
                "an instruction in the packet",
            ),
            ("end='w'", "end='r'", "an instruction in the packet"),
            (
                "</x:xmpmeta>",
                "<own:more xmlns:own='urn:a'/></x:xmpmeta>",
                "the property own:more is there now",
            ),
            ("</x:xmpmeta>", "</x:xmpmeta >", "the end tag x:xmpmeta"),
            (
                "</rdf:RDF>",
                "<rdf:Description rdf:about=''/></rdf:RDF>",
                "the tag rdf:Description is there now",
            ),
            (
                "</rdf:RDF>",
                "<rdf:Description rdf:about=''><own:a xmlns:own='urn:b'/></rdf:Description></rdf:RDF>",
                outside,
            ),
            (
                "</rdf:RDF>",
                "secret</rdf:RDF>",
                "the white space or the text in rdf:RDF",
            ),
            ("</rdf:RDF>", "<![CDATA[secret]]></rdf:RDF>", "the text in rdf:RDF"),
            ("</rdf:RDF>", "<?secret?></rdf:RDF>", "an instruction in rdf:RDF"),
            // The same properties in another place of the packet.
            ("\n  <dc:subject>", "<own:x/>\n  <dc:subject>", outside),
            // Inside of the edited properties.
            (
                "xml:lang='nb'",
                "xml:lang='nn'",
                "XMP-dc:Subject in the XMP packet: a qualifier",
            ),
            (" xml:lang='nb'", "", "XMP-dc:Subject in the XMP packet: a qualifier"),
            (
                "<rdf:li xml:lang='nb'>elv",
                "<rdf:li xml:lang='nb' own:q='1'>elv",
                "XMP-dc:Subject in the XMP packet",
            ),
            (
                "<rdf:li>delta<",
                "<rdf:li xml:lang='nb'>delta<",
                "XMP-dc:Subject in the XMP packet: a qualifier",
            ),
            (
                "<rdf:li>2 &amp; 3<",
                "<rdf:li xml:lang='nb'>2 &amp; 3<",
                "XMP-dc:Subject in the XMP packet: a qualifier",
            ),
            (
                "<rdf:li>last</rdf:li>",
                "<rdf:li >last</rdf:li>",
                "XMP-dc:Subject in the XMP packet: a qualifier was changed or lost, or a value is written",
            ),
            (
                "<rdf:li>last</rdf:li>",
                "<rdf:li>l&#97;st</rdf:li>",
                "XMP-dc:Subject in the XMP packet: the form",
            ),
            (
                "<!-- between -->",
                "",
                "XMP-dc:Subject in the XMP packet: something between the items",
            ),
            (
                "<!-- between -->",
                "<!-- secret -->",
                "XMP-dc:Subject in the XMP packet: something between",
            ),
            (
                "\n    <rdf:li xml:lang='nb'>",
                "<rdf:li xml:lang='nb'>",
                "XMP-dc:Subject in the XMP packet: something between",
            ),
            (
                "</rdf:Bag>",
                "<!-- more --></rdf:Bag>",
                "XMP-dc:Subject in the XMP packet: something between",
            ),
            (
                "<rdf:Bag>",
                "<rdf:Bag xmlns:own='urn:a'>",
                "XMP-dc:Subject in the XMP packet: the form",
            ),
            (
                "<dc:subject>",
                "<dc:subject xml:lang='nb'>",
                "XMP-dc:Subject in the XMP packet: the form",
            ),
            (
                "<dc:subject>\n   ",
                "<dc:subject>",
                "XMP-dc:Subject in the XMP packet: the form",
            ),
            (
                "<rdf:li>delta</rdf:li>",
                "<rdf:li>delta</rdf:li><rdf:li>more</rdf:li>",
                "XMP-dc:Subject in the XMP packet: there are not exactly",
            ),
            (
                "<rdf:li>delta</rdf:li>",
                "",
                "XMP-dc:Subject in the XMP packet: there are not exactly",
            ),
            (
                "<rdf:li>delta</rdf:li>",
                "<rdf:li><own:a/></rdf:li>",
                "XMP-dc:Subject in the XMP packet: there are not exactly",
            ),
            (
                ">delta<",
                "> delta <",
                "XMP-dc:Subject in the XMP packet: there are not exactly",
            ),
            (">Titre<", ">Title<", "XMP-dc:Title in the XMP packet: another language"),
            (
                " <rdf:li xml:lang='fr'>Titre</rdf:li>",
                "",
                "XMP-dc:Title in the XMP packet: another language",
            ),
            ("xml:lang='fr'", "xml:lang='de'", "XMP-dc:Title in the XMP packet"),
            (
                "xml:lang='x-default'",
                "xml:lang='X-Default'",
                "XMP-dc:Title in the XMP packet: a qualifier",
            ),
            (
                ">Name<",
                ">Names<",
                "XMP-dc:Title in the XMP packet: there are not exactly",
            ),
            (
                "'Bergen'",
                "'Oslo'",
                "XMP-photoshop:City in the XMP packet: there are not exactly",
            ),
            (
                "photoshop:City='Bergen'",
                "photoshop:City=\"Bergen\"",
                "XMP-photoshop:City in the XMP packet: the form",
            ),
            (
                "photoshop:City='Bergen'",
                "",
                "XMP-photoshop:City in the XMP packet: there are not exactly",
            ),
            (
                "<photoshop:Headline>",
                "<photoshop:City>Bergen</photoshop:City><photoshop:Headline>",
                "holds XMP-photoshop:City more than once",
            ),
            (
                "<photoshop:Headline>",
                "<photoshop:Headline xml:lang='nb'>",
                "XMP-photoshop:Headline in the XMP packet: the form",
            ),
            (
                "<photoshop:Headline>",
                "<photoshop:Headline><!-- c -->",
                "XMP-photoshop:Headline in the XMP packet: the form",
            ),
            (
                "<photoshop:Headline>",
                "<photoshop:Country>Norway</photoshop:Country><photoshop:Headline>",
                "XMP-photoshop:Country in the XMP packet: there are not exactly",
            ),
            // Not a packet any more.
            ("</rdf:RDF>", "", "packet of the prepared file cannot be compared"),
            (
                "<own:note>",
                "<own:note",
                "packet of the prepared file cannot be compared",
            ),
            ("<rdf:RDF", "<rdf:Rdf", "packet of the prepared file cannot be compared"),
            (
                "xmlns:own=",
                "xmlns:oven=",
                "packet of the prepared file cannot be compared",
            ),
            (
                "<x:xmpmeta",
                "<!DOCTYPE x><x:xmpmeta",
                "packet of the prepared file cannot be compared",
            ),
        ];
        for (from, to, words) in cases {
            let mut tampered = after.replacen(from, to, 1);
            assert_ne!(tampered, after, "{from}");
            if from == "<rdf:RDF" {
                tampered = tampered.replace("</rdf:RDF>", "</rdf:Rdf>");
            }
            finds(
                &of_packets(&before, &tampered, planned),
                words,
                &format!("{from} -> {to}"),
            );
        }
        // The order of two properties, and of two items that stay.
        let (a, b) = (
            "<own:note> two  words </own:note>",
            "<own:place rdf:parseType='Resource'><rdf:value>here</rdf:value><own:source>map</own:source></own:place>",
        );
        let swapped = after.replace(a, "@").replace(b, a).replace('@', b);
        finds(
            &of_packets(&before, &swapped, planned),
            "the property own:note",
            "two properties",
        );
        let (a, b) = ("<rdf:li>last</rdf:li>", "<rdf:li>delta</rdf:li>");
        let swapped = after.replace(a, "@").replace(b, a).replace('@', b);
        finds(
            &of_packets(&before, &swapped, planned),
            "not exactly the planned values",
            "two items",
        );
        // The packet goes, or comes, with more in it than the edit is about.
        finds(
            &of_packets(&before, "", planned),
            "the XMP packet was removed, although it holds more",
            "removed",
        );
        let only: Planned<'_> = &[("XMP-photoshop", "City", &["Bergen"])];
        let new = packet(" own:rating='3'", "<photoshop:City>Bergen</photoshop:City>");
        finds(&of_packets("", &new, only), "the new XMP packet holds more", "new");
        let new = packet("", "<!-- c --><photoshop:City>Bergen</photoshop:City>");
        finds(&of_packets("", &new, only), "the new XMP packet holds more", "new");
        finds(
            &of_packets("", "", only),
            "not exactly the planned values",
            "nothing was made",
        );
        // The photo's own packet must be understood.
        finds(
            &of_packets("<a>", &after, planned),
            "packet of the photo cannot be compared",
            "the source",
        );
        let found = compare_xmp(Some(b"\xff\xfe<\0"), Some(after.as_bytes()), &[]);
        finds(&found, "packet of the photo cannot be compared", "UTF-16");
    }

    /// Each form of a property, as it is before and after an edit, and what is wrong with other
    /// results of the same edit. The forms are those of SPEC.md §10.6 (ISO 16684-1 §7).
    #[test]
    fn every_form_of_a_property_is_compared() {
        const SUBJECT: &str = "Subject";
        // The tag, the planned values, the property before, and after; and then wrong results.
        #[allow(clippy::type_complexity)]
        let cases: &[(&str, &[&str], &str, &str, &[(&str, &str)])] = &[
            (
                "City",
                &["B"],
                "<photoshop:City>A</photoshop:City>",
                "<photoshop:City>B</photoshop:City>",
                &[
                    ("<photoshop:City xml:lang='nb'>B</photoshop:City>", "a qualifier"),
                    (
                        "<photoshop:City><rdf:Bag><rdf:li>B</rdf:li></rdf:Bag></photoshop:City>",
                        "the form",
                    ),
                    (
                        "<photoshop:City>B</photoshop:City><photoshop:City>B</photoshop:City>",
                        "more than once",
                    ),
                    ("", "not exactly"),
                ],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City xml:lang='nb'>A<!-- c --></photoshop:City>",
                "<photoshop:City xml:lang='nb'>B</photoshop:City>",
                &[("<photoshop:City>B</photoshop:City>", "a qualifier")],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City/>",
                "<photoshop:City>B</photoshop:City>",
                &[("<photoshop:City rdf:resource='B'/>", "the form")],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City rdf:resource='A'/>",
                "<photoshop:City >B</photoshop:City>",
                &[],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City rdf:value='A' own:q='1'/>",
                "<photoshop:City rdf:value='B' own:q='1'/>",
                &[
                    ("<photoshop:City rdf:value='B'/>", "a qualifier"),
                    ("<photoshop:City rdf:value='B' own:q='2'/>", "a qualifier"),
                    ("<photoshop:City>B</photoshop:City>", "the form"),
                ],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City rdf:parseType='Resource'><rdf:value>A</rdf:value><own:q>1</own:q></photoshop:City>",
                "<photoshop:City rdf:parseType='Resource'><rdf:value>B</rdf:value><own:q>1</own:q></photoshop:City>",
                &[
                    (
                        "<photoshop:City rdf:parseType='Resource'><rdf:value>B</rdf:value><own:q>2</own:q></photoshop:City>",
                        "a qualifier",
                    ),
                    ("<photoshop:City>B</photoshop:City>", "a qualifier"),
                ],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City><rdf:Description own:q='1'><rdf:value>A</rdf:value></rdf:Description></photoshop:City>",
                "<photoshop:City><rdf:Description own:q='1'><rdf:value>B</rdf:value></rdf:Description></photoshop:City>",
                &[(
                    "<photoshop:City><rdf:Description><rdf:value>B</rdf:value></rdf:Description></photoshop:City>",
                    "a qualifier",
                )],
            ),
            (
                "City",
                &["B"],
                "<photoshop:City><rdf:Bag><rdf:li xml:lang='nb'>A</rdf:li></rdf:Bag></photoshop:City>",
                "<photoshop:City><rdf:Bag><rdf:li xml:lang='nb'>B</rdf:li></rdf:Bag></photoshop:City>",
                &[
                    (
                        "<photoshop:City><rdf:Bag><rdf:li>B</rdf:li></rdf:Bag></photoshop:City>",
                        "a qualifier",
                    ),
                    (
                        "<photoshop:City><rdf:Seq><rdf:li xml:lang='nb'>B</rdf:li></rdf:Seq></photoshop:City>",
                        "the form",
                    ),
                ],
            ),
            (
                "City",
                &[],
                "<photoshop:City xml:lang='nb'>A</photoshop:City>",
                "",
                &[
                    ("<photoshop:City/>", "not exactly"),
                    ("<photoshop:City><rdf:Bag/></photoshop:City>", "not exactly"),
                ],
            ),
            (
                SUBJECT,
                &["a", "b"],
                "<dc:subject><rdf:Seq> <rdf:li>a</rdf:li></rdf:Seq></dc:subject>",
                "<dc:subject><rdf:Seq> <rdf:li>a</rdf:li> <rdf:li>b</rdf:li></rdf:Seq></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag> <rdf:li>a</rdf:li> <rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "the form",
                    ),
                    (
                        "<dc:subject><rdf:Seq> <rdf:li>a</rdf:li> <rdf:li rdf:resource='b'/></rdf:Seq></dc:subject>",
                        "a qualifier",
                    ),
                ],
            ),
            (
                SUBJECT,
                &["b", "a"],
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                &[],
            ),
            // A value that gets another place takes along what it has, and no other value gets it.
            (
                SUBJECT,
                &["b", "a"],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>b</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nn'>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb' own:q='1'>a</rdf:li></rdf:Bag></dc:subject>",
                        "not exactly",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><!-- c --><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                ],
            ),
            // Nor is it lost where the value is written over another item.
            (
                SUBJECT,
                &["b", "a"],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            (
                SUBJECT,
                &["a", "b", "c"],
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>c</rdf:li><rdf:li rdf:datatype='urn:t'>a</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li rdf:datatype='urn:t'>a</rdf:li><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            // Each item moves once.
            (
                SUBJECT,
                &["b", "a", "a"],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><rdf:li xml:lang='nn'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li><rdf:li xml:lang='nn'>a</rdf:li></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                ],
            ),
            (
                SUBJECT,
                &["b", "a", "a"],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li xml:lang='nb'>a</rdf:li><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            // What is between the items stays, in its order, also where the items have another one.
            (
                SUBJECT,
                &["b", "a"],
                "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>a</rdf:li> <!-- 2 --> <rdf:li xml:lang='nb'>b</rdf:li>\n</rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><!-- 1 --> <!-- 2 --> <rdf:li xml:lang='nb'>b</rdf:li><rdf:li>a</rdf:li>\n</rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --> <rdf:li xml:lang='nb'>b</rdf:li><rdf:li>a</rdf:li>\n</rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><!-- 2 --> <!-- 1 --> <rdf:li xml:lang='nb'>b</rdf:li><rdf:li>a</rdf:li>\n</rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --> <!-- 2 --> <rdf:li xml:lang='nb'>b</rdf:li><rdf:li>a</rdf:li><!-- 3 -->\n</rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                ],
            ),
            // Of two items with a value, the first one stays, as it is written, with what is in front
            // of it and behind it.
            (
                SUBJECT,
                &["b"],
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><!-- 1 --><rdf:li>b</rdf:li><!-- 2 --><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>b</rdf:li><!-- 2 --></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --><!-- 2 --><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><!-- 1 --><!-- 2 --></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                ],
            ),
            (
                SUBJECT,
                &["a"],
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li><![CDATA[a]]></rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li><![CDATA[a]]></rdf:li></rdf:Bag></dc:subject>",
                    "the form",
                )],
            ),
            // Values with another order: the same of the ones that stay.
            (
                SUBJECT,
                &["d", "a", "b", "a", "a"],
                "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>b</rdf:li><!-- 2 --><rdf:li>a</rdf:li><!-- 3 --><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>d</rdf:li><!-- 2 --><rdf:li>a</rdf:li><!-- 3 --><rdf:li>b</rdf:li><rdf:li>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>d</rdf:li><rdf:li>a</rdf:li><!-- 2 --><rdf:li>b</rdf:li><!-- 3 --><rdf:li>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>d</rdf:li><!-- 2 --><!-- 3 --><rdf:li>a</rdf:li><rdf:li>b</rdf:li><rdf:li>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag><!-- 1 --><rdf:li>d</rdf:li><!-- 2 --><rdf:li>a</rdf:li><rdf:li>b</rdf:li><rdf:li>a</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                ],
            ),
            // The place of an item that moves takes another value, in the form that it has there.
            (
                SUBJECT,
                &["x", "b", "a"],
                "<dc:subject><rdf:Bag> <rdf:li rdf:value='a'/>  <rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag> <rdf:li rdf:value='x'/>  <rdf:li>b</rdf:li>  <rdf:li rdf:value='a'/></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Bag><rdf:li rdf:value='x'/>  <rdf:li>b</rdf:li>  <rdf:li rdf:value='a'/></rdf:Bag></dc:subject>",
                        "something between the items",
                    ),
                    (
                        "<dc:subject><rdf:Bag> <rdf:li rdf:value='x' rdf:datatype='urn:t'/>  <rdf:li>b</rdf:li>  <rdf:li rdf:value='a'/></rdf:Bag></dc:subject>",
                        "a qualifier",
                    ),
                ],
            ),
            // But not where it has a language or a type: those go with the item, or with its value.
            (
                SUBJECT,
                &["x"],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>x</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>x</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            (
                SUBJECT,
                &["x", "b", "a"],
                "<dc:subject><rdf:Bag><rdf:li rdf:datatype='urn:t'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>x</rdf:li><rdf:li>b</rdf:li><rdf:li rdf:datatype='urn:t'>a</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li rdf:datatype='urn:t'>x</rdf:li><rdf:li>b</rdf:li><rdf:li rdf:datatype='urn:t'>a</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            // Without another order, no white space changes where the items kept their place.
            (
                SUBJECT,
                &["a", "b", "c"],
                "<dc:subject><rdf:Bag> <rdf:li>a</rdf:li>  <rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag> <rdf:li>a</rdf:li>  <rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag> <rdf:li>a</rdf:li> <rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                    "something between the items",
                )],
            ),
            (
                SUBJECT,
                &["a"],
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li><rdf:li xml:lang='nb'>b</rdf:li></rdf:Bag></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li></rdf:Bag></dc:subject>",
                    "a qualifier",
                )],
            ),
            (
                SUBJECT,
                &["b"],
                "<dc:subject><rdf:Bag/></dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                &[(
                    "<dc:subject><rdf:Bag><rdf:li own:q='1'>b</rdf:li></rdf:Bag></dc:subject>",
                    "not exactly",
                )],
            ),
            (
                SUBJECT,
                &["b", "c"],
                "<dc:subject>a</dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Seq><rdf:li>b</rdf:li><rdf:li>c</rdf:li></rdf:Seq></dc:subject>",
                        "the form",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><!-- c --><rdf:li>c</rdf:li></rdf:Bag></dc:subject>",
                        "the form",
                    ),
                ],
            ),
            (
                SUBJECT,
                &["b"],
                "<dc:subject>a</dc:subject>",
                "<dc:subject><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                &[("<dc:subject>b</dc:subject>", "the form")],
            ),
            (
                SUBJECT,
                &["b"],
                "<dc:subject><rdf:Description own:q='1'><rdf:value><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></rdf:value></rdf:Description></dc:subject>",
                "<dc:subject><rdf:Description own:q='1'><rdf:value><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></rdf:value></rdf:Description></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Description><rdf:value><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></rdf:value></rdf:Description></dc:subject>",
                        "the form",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "the form",
                    ),
                ],
            ),
            (
                SUBJECT,
                &[],
                "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><!-- c --></rdf:Bag></dc:subject>",
                "",
                &[("<dc:subject><rdf:Bag></rdf:Bag></dc:subject>", "not exactly")],
            ),
            // New properties.
            (
                SUBJECT,
                &["<a>", "b"],
                "",
                "<dc:subject><rdf:Bag><rdf:li>&lt;a></rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                &[
                    (
                        "<dc:subject><rdf:Seq><rdf:li>&lt;a></rdf:li><rdf:li>b</rdf:li></rdf:Seq></dc:subject>",
                        "the form",
                    ),
                    (
                        "<dc:subject><rdf:Description><rdf:value><rdf:Bag><rdf:li>&lt;a></rdf:li><rdf:li>b</rdf:li></rdf:Bag></rdf:value></rdf:Description></dc:subject>",
                        "the form",
                    ),
                    (
                        "<dc:subject own:q='1'><rdf:Bag><rdf:li>&lt;a></rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "not exactly",
                    ),
                    (
                        "<dc:subject><rdf:Bag><rdf:li>&amp;lt;a></rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>",
                        "not exactly",
                    ),
                ],
            ),
            (
                "Creator",
                &["a"],
                "",
                "<dc:creator><rdf:Seq><rdf:li>a</rdf:li></rdf:Seq></dc:creator>",
                &[
                    (
                        "<dc:creator><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:creator>",
                        "the form",
                    ),
                    ("<dc:creator>a</dc:creator>", "the form"),
                    (
                        "<c:creator xmlns:c='http://purl.org/dc/elements/1.0/'><rdf:Seq><rdf:li>a</rdf:li></rdf:Seq></c:creator>",
                        "not exactly",
                    ),
                ],
            ),
            (
                "Title",
                &["a"],
                "",
                "<t:title xmlns:t='http://purl.org/dc/elements/1.1/'><rdf:Alt><rdf:li xml:lang=\"x-default\">a</rdf:li></rdf:Alt></t:title>",
                &[
                    ("<dc:title><rdf:Alt><rdf:li>a</rdf:li></rdf:Alt></dc:title>", "the form"),
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang='en'>a</rdf:li></rdf:Alt></dc:title>",
                        "not exactly",
                    ),
                    ("<dc:title>a</dc:title>", "the form"),
                ],
            ),
            // The texts with languages.
            (
                "Title",
                &["b"],
                "<dc:title>a</dc:title>",
                "<dc:title>b</dc:title>",
                &[("<dc:title xml:lang='en'>b</dc:title>", "not exactly")],
            ),
            (
                "Title",
                &["b"],
                "<dc:title xml:lang='fr'>a</dc:title>",
                "<dc:title ><rdf:Alt><rdf:li xml:lang=\"x-default\">b</rdf:li><rdf:li xml:lang='fr'>a</rdf:li></rdf:Alt></dc:title>",
                &[
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">b</rdf:li><rdf:li xml:lang='fr'>c</rdf:li></rdf:Alt></dc:title>",
                        "another language",
                    ),
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">b</rdf:li><rdf:li xml:lang='de'>a</rdf:li></rdf:Alt></dc:title>",
                        "another language",
                    ),
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">b</rdf:li></rdf:Alt></dc:title>",
                        "the form",
                    ),
                    ("<dc:title xml:lang='x-default'>b</dc:title>", "another language"),
                ],
            ),
            (
                "Title",
                &[],
                "<dc:title xml:lang='fr'>a</dc:title>",
                "<dc:title xml:lang='fr'>a</dc:title>",
                &[
                    ("", "another language"),
                    ("<dc:title xml:lang='fr'>b</dc:title>", "another language"),
                ],
            ),
            (
                "Title",
                &["b"],
                "<dc:title><rdf:Alt> <rdf:li xml:lang='fr'>a</rdf:li></rdf:Alt></dc:title>",
                "<dc:title><rdf:Alt> <rdf:li xml:lang=\"x-default\">b</rdf:li> <rdf:li xml:lang='fr'>a</rdf:li></rdf:Alt></dc:title>",
                &[
                    (
                        "<dc:title><rdf:Alt> <rdf:li xml:lang='fr'>a</rdf:li> <rdf:li xml:lang=\"x-default\">b</rdf:li></rdf:Alt></dc:title>",
                        "the form",
                    ),
                    (
                        "<dc:title><rdf:Alt> <rdf:li xml:lang=\"x-default\">b</rdf:li></rdf:Alt></dc:title>",
                        "another language",
                    ),
                ],
            ),
            (
                "Title",
                &["b"],
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>b</rdf:li><rdf:li xml:lang='fr'>b</rdf:li></rdf:Alt></dc:title>",
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>b</rdf:li><rdf:li xml:lang='fr'>b</rdf:li></rdf:Alt></dc:title>",
                &[
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>&#98;</rdf:li><rdf:li xml:lang='fr'>b</rdf:li></rdf:Alt></dc:title>",
                        "the form",
                    ),
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>b</rdf:li><rdf:li xml:lang='fr'>&#98;</rdf:li></rdf:Alt></dc:title>",
                        "another language",
                    ),
                    (
                        "<dc:title><rdf:Alt><rdf:li xml:lang='fr'>b</rdf:li><rdf:li xml:lang='x-default'>b</rdf:li></rdf:Alt></dc:title>",
                        "the form",
                    ),
                ],
            ),
            (
                "Title",
                &[],
                "<dc:title><rdf:Alt> <rdf:li xml:lang='x-default'>b</rdf:li> <rdf:li xml:lang='fr'>a</rdf:li></rdf:Alt></dc:title>",
                "<dc:title><rdf:Alt> <rdf:li xml:lang='fr'>a</rdf:li></rdf:Alt></dc:title>",
                &[
                    ("", "another language"),
                    ("<dc:title><rdf:Alt/></dc:title>", "not exactly"),
                ],
            ),
            (
                "Title",
                &[],
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>b</rdf:li></rdf:Alt></dc:title>",
                "",
                &[("<dc:title><rdf:Alt/></dc:title>", "not exactly")],
            ),
        ];
        for (name, values, before, after, wrong) in cases {
            let tag = crate::plan::PHYSICAL_TAGS
                .iter()
                .find(|t| t.name == *name && t.container == Container::Xmp);
            let planned: Planned<'_> = &[(tag.unwrap().group, name, values)];
            let both = |property: &str| packet("", &format!("<own:a/>{property} <own:b/>"));
            let what = format!("{before} -> {after}");
            nothing_found(of_packets(&both(before), &both(after), planned), &what);
            for (wrong, words) in *wrong {
                let found = of_packets(&both(before), &both(wrong), planned);
                finds(&found, words, &format!("{before} -> {wrong}"));
            }
            // What an edit takes out with qualifiers of its own.
        }
        // A list as an attribute becomes an element, wherever that is put.
        let planned: Planned<'_> = &[("XMP-dc", "Subject", &["b"])];
        let before = packet(" dc:subject='a' own:c='1'", "<own:a/>");
        let list = "<dc:subject><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></dc:subject>";
        let after = packet("  own:c='1'", &format!("<own:a/>{list}"));
        nothing_found(of_packets(&before, &after, planned), "an attribute");
        finds(
            &of_packets(&before, &packet(" dc:subject='b' own:c='1'", "<own:a/>"), planned),
            "the form",
            "still an attribute",
        );
        // The empty-element tag of a description becomes two tags for the edited properties. What
        // else is written there, or where, is found.
        let subject = format!("<d:subject xmlns:d='{DUBLIN_CORE}'><rdf:Bag><rdf:li>b</rdf:li></rdf:Bag></d:subject>");
        for about in ["rdf:about='urn:a'", "about='urn:a'", "rdf:about=''", "xmlns:q='urn:q'"] {
            let start = format!("<rdf:Description xmlns:own='urn:own' {about} own:a='1'");
            let second = format!("<rdf:Description {about} xmlns:own='urn:own' own:b='1'");
            let of = |first: &str, more: &str| rdf(&format!("{start}{first}{second}/>{more}"));
            let before = of("/>", "");
            let filled = of(&format!(">{subject}</rdf:Description>"), "");
            nothing_found(of_packets(&before, &filled, planned), about);
            let in_second = rdf(&format!("{start}/>{second}>{subject}</rdf:Description>"));
            nothing_found(of_packets(&before, &in_second, planned), about);
            let added = |tag: &str| of("/>", &format!("<rdf:Description{tag}>{subject}</rdf:Description>"));
            for (wrong, words) in [
                // A description of its own, whatever it is about.
                (added(&format!(" {about}")), "the tag rdf:Description is there now"),
                (added(" rdf:about=''"), "the tag rdf:Description is there now"),
                (added(" rdf:about='urn:secret'"), "the tag rdf:Description is there now"),
                (added(""), "the tag rdf:Description is there now"),
                // The tags of a description into which nothing was put.
                (
                    changed(&filled, "own:b='1'/>", "own:b='1'></rdf:Description>"),
                    "the tag rdf:Description",
                ),
                (
                    changed(&filled, "own:b='1'/>", "own:b='1'> </rdf:Description>"),
                    "the tag rdf:Description",
                ),
                // More than the edited property, or another end tag.
                (
                    changed(&filled, "</d:subject>", "</d:subject>\n"),
                    "the tag rdf:Description",
                ),
                (
                    changed(&filled, "</d:subject>", "</d:subject><!-- c -->"),
                    "the tag rdf:Description",
                ),
                (
                    changed(&filled, "</d:subject>", "</d:subject>secret"),
                    "the tag rdf:Description",
                ),
                (
                    changed(&filled, "</d:subject>", "</d:subject><own:c>1</own:c>"),
                    "the tag rdf:Description",
                ),
                (
                    changed(
                        &filled,
                        "</d:subject></rdf:Description>",
                        "</d:subject></rdf:Description >",
                    ),
                    "the tag rdf:Description",
                ),
                // The start tag.
                (changed(&filled, " own:a='1'>", " own:a='2'>"), "the attribute own:a"),
                (
                    changed(&filled, " own:a='1'>", " own:a='1' >"),
                    "the tag rdf:Description",
                ),
                (
                    changed(&filled, " own:a='1'>", ">"),
                    "the attribute own:a of rdf:Description",
                ),
                (
                    changed(&filled, " own:a='1'>", " own:a='1' xml:lang='nb'>"),
                    "xml:lang of rdf:Description is there now",
                ),
                (
                    changed(&filled, " own:a='1'>", " own:a='1' xmlns:more='urn:secret'>"),
                    "the namespace declaration xmlns:more is there now",
                ),
            ] {
                assert_ne!(wrong, filled);
                finds(&of_packets(&before, &wrong, planned), words, &wrong);
            }
            // What it is about: another value, gone, and there where nothing was said.
            let about_of = |what: &str| filled.replacen(about, what, 1);
            for other in ["rdf:about='urn:secret'", "about='urn:secret'", ""] {
                let found = of_packets(&before, &about_of(other), planned);
                finds(&found, "the XMP packet changed outside the edited properties", other);
            }
            // Without an edit nothing may become two tags.
            let opened = of("></rdf:Description>", "");
            finds(&of_packets(&before, &opened, &[]), "outside the edited", about);
            finds(&of_packets(&opened, &before, &[]), "outside the edited", about);
        }
        // A description that had two tags keeps them; a property may be put between them too.
        let two_tags = rdf("<rdf:Description rdf:about='urn:a'></rdf:Description>");
        let between = changed(&two_tags, "></rdf:Desc", &format!(">{subject}</rdf:Desc"));
        nothing_found(of_packets(&two_tags, &between, planned), "two tags");
        // Only where there is no description, one is added: about nothing but the photo.
        let before = rdf("");
        let added = |description: &str| changed(&before, "</rdf:RDF>", &format!("{description}</rdf:RDF>"));
        let with_tag = |tag: &str| added(&format!("<rdf:Description{tag}>{subject}</rdf:Description>"));
        for tag in [" rdf:about=''", " about=\"\"", ""] {
            nothing_found(of_packets(&before, &with_tag(tag), planned), tag);
        }
        for wrong in [
            with_tag(" rdf:about='urn:secret'"),
            with_tag(" rdf:about='' xml:lang='nb'"),
            with_tag(" rdf:about='' xmlns:own='urn:own'"),
            with_tag(" rdf:about='' xmlns:own='urn:own' own:a='1'"),
            changed(
                &with_tag(""),
                "</d:subject>",
                "</d:subject><own:b xmlns:own='urn:own'/>",
            ),
            changed(&with_tag(""), "</d:subject>", "</d:subject><!-- c -->"),
            format!("{}<!-- c -->", with_tag("")),
            added(&format!(
                "<rdf:Description>{subject}</rdf:Description><rdf:Description/>"
            )),
        ] {
            let found = of_packets(&before, &wrong, planned);
            finds(&found, "outside the edited properties", &wrong);
        }
        // Also where the RDF element is empty.
        let before = rdf("").replace("'>\n\n </rdf:RDF>", "'/>");
        assert!(before.contains("#'/>"), "{before}");
        let description = "<rdf:Description rdf:about=\"\"><d:title xmlns:d='http://purl.org/dc/elements/1.1/'><rdf:Alt><rdf:li xml:lang='x-default'>a</rdf:li></rdf:Alt></d:title></rdf:Description>";
        let after = before.replace("#'/>", &format!("#'>{description}</rdf:RDF>"));
        let planned: Planned<'_> = &[("XMP-dc", "Title", &["a"])];
        nothing_found(of_packets(&before, &after, planned), "an empty RDF element");
        // A new packet, and one that goes: nothing but a toolkit note and white space is in it.
        let alone = after.replace("Some toolkit", "FastTagger");
        nothing_found(of_packets("", &alone, planned), "a new packet");
        nothing_found(of_packets(&after, "", &[("XMP-dc", "Title", &[])]), "an emptied packet");
        let about = after.replace("rdf:about=\"\"", "rdf:about=\"urn:a\"");
        finds(
            &of_packets(&about, "", &[("XMP-dc", "Title", &[])]),
            "holds more than what the edit removes",
            "a packet about something",
        );
        // Qualifiers that are data are not lost with a value that is taken out.
        for property in [
            "<dc:subject><rdf:Bag><rdf:li rdf:value='a' own:q='1'/></rdf:Bag></dc:subject>",
            "<dc:subject><rdf:Description own:q='1'><rdf:value><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></rdf:value></rdf:Description></dc:subject>",
            "<dc:subject rdf:value='a' own:q='1'/>",
        ] {
            let planned: Planned<'_> = &[("XMP-dc", "Subject", &[])];
            let found = of_packets(&packet("", property), &packet("", ""), planned);
            finds(&found, "a qualifier", property);
        }
        let structure = packet("", "<dc:subject rdf:parseType='Resource'><own:a>1</own:a></dc:subject>");
        let found = of_packets(&structure, &packet("", ""), &[("XMP-dc", "Subject", &[])]);
        finds(&found, "something that is not a text", "a structure");
        let moved = "<dc:subject><rdf:Bag><rdf:li xml:lang='nb'>a</rdf:li><rdf:li>b</rdf:li></rdf:Bag></dc:subject>";
        let back = "<dc:subject><rdf:Bag><rdf:li>b</rdf:li><rdf:li>a</rdf:li></rdf:Bag></dc:subject>";
        let found = of_packets(
            &packet("", moved),
            &packet("", back),
            &[("XMP-dc", "Subject", &["b", "a"])],
        );
        finds(&found, "a qualifier", "a value that comes back without its language");
    }

    /// Changes every byte of an edited packet, puts another one in front of it, and takes it out:
    /// how often that was found, and how often it was white space in one of the `free` places, each
    /// from a text to the end of another.
    fn every_byte(before: &str, after: &str, planned: Planned<'_>, free: &[(&str, &str)]) -> (usize, usize) {
        let (mut found, mut allowed) = (0, 0);
        let place = |(from, to): &(&str, &str)| after.find(from).unwrap()..after.find(to).unwrap() + to.len();
        let free: Vec<Range<usize>> = free.iter().map(place).collect();
        let mut check = |other: Vec<u8>, at: usize, what: &str| {
            let Ok(text) = String::from_utf8(other) else { return };
            if !of_packets(before, &text, planned).is_empty() {
                found += 1;
                return;
            }
            let bare = |text: &str| text.chars().filter(|c| !is_xml_space(*c)).collect::<String>();
            assert!(
                bare(&text) == bare(after) && free.iter().any(|place| place.contains(&at)),
                "{what} at {at}: {text}"
            );
            allowed += 1;
        };
        for at in 0..after.len() {
            let byte = after.as_bytes()[at];
            for other in *b"<>&'\"/=: \n\taZ0-\0" {
                if other != byte {
                    let mut bytes = after.as_bytes().to_vec();
                    bytes[at] = other;
                    check(bytes, at, "changed");
                }
                let mut bytes = after.as_bytes().to_vec();
                bytes.insert(at, other);
                check(bytes, at, "added");
            }
            let mut bytes = after.as_bytes().to_vec();
            bytes.remove(at);
            check(bytes, at, "removed");
        }
        (found, allowed)
    }

    /// Every byte of a written packet: whatever it becomes, it is found, but for white space
    /// between the items of a list that the edit changed and between the parts of their tags.
    #[test]
    fn no_byte_of_a_packet_can_be_another() {
        // The list, between its own tags, and the property that the edit added.
        let (before, after, planned) = rich();
        let free = [
            ("<rdf:Bag>\n", "\n   </rdf:Bag>"),
            ("<photoshop:Headline>", "</photoshop:Headline>"),
        ];
        let (found, allowed) = every_byte(&before, &after, planned, &free);
        assert!(found > 30_000 && allowed < 600, "{found} {allowed}");
        // Descriptions that were empty-element tags, with what they are about: two properties come
        // into the first, and one of the second goes.
        let descriptions = |first: &str, city: &str| {
            rdf(&format!(
                "<rdf:Description rdf:about='urn:a' xmlns:own='urn:own' own:a='1' {first}\
                 <rdf:Description rdf:about='urn:a' xmlns:photoshop='{PHOTOSHOP}'{city} photoshop:Country='N'/>"
            ))
        };
        let added = format!(
            "<dc:subject xmlns:dc=\"{DUBLIN_CORE}\"><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject>\
             <photoshop:Headline xmlns:photoshop=\"{PHOTOSHOP}\">News</photoshop:Headline>"
        );
        let before = descriptions("/>", " photoshop:City='Oslo'");
        let after = descriptions(&format!(">{added}</rdf:Description>"), " ");
        let planned: Planned<'_> = &[
            ("XMP-dc", "Subject", &["a"]),
            ("XMP-photoshop", "Headline", &["News"]),
            ("XMP-photoshop", "City", &[]),
        ];
        nothing_found(of_packets(&before, &after, planned), "the edit");
        let free = [
            ("<dc:subject", "</dc:subject>"),
            ("<photoshop:Headline", "</photoshop:Headline>"),
        ];
        let (found, allowed) = every_byte(&before, &after, planned, &free);
        assert!(found > 20_000 && allowed < 300, "{found} {allowed}");
    }

    /// A file is understood up to each limit, and not over it.
    #[test]
    fn the_inspector_keeps_its_limits() {
        let plain = synth::jpeg(&JpegSpec::default()).unwrap();
        let own = inspect(&plain).segments.len();
        let comments = |count: usize| -> Vec<Vec<u8>> { vec![synth::segment(0xfe, b"").unwrap(); count] };
        let with = |count: usize, trailer: Vec<u8>| {
            synth::jpeg(&JpegSpec {
                segments: comments(count),
                trailer,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let at = inspect(&with(SEGMENTS - own, vec![]));
        assert_eq!((at.problems.len(), at.segments.len()), (0, SEGMENTS));
        let over = inspect(&with(SEGMENTS - own + 1, vec![]));
        assert_eq!(over.problems, ["it has more than 20000 segments"]);
        assert_eq!(over.segments.len(), SEGMENTS);
        assert!(over.refusal().unwrap().message.contains("more than 20000 segments"));
        // The images behind the first one count too.
        let kinds = |bytes: &[u8]| -> Vec<TrailerKind> { inspect(bytes).trailer.iter().map(|i| i.kind).collect() };
        let half = SEGMENTS / 2 - own;
        let both = |more: usize| with(half, with(half + more, vec![]));
        assert_eq!(kinds(&both(0)), [TrailerKind::Image]);
        assert_eq!(kinds(&both(1)), [TrailerKind::Unknown]);
        assert!(said(&inspect(&both(1))).contains("does not recognise"));
        // The number of the images: the last place is for a trailer behind them.
        let images = |count: usize| with(0, plain.repeat(count));
        assert_eq!(kinds(&images(TRAILER_ITEMS - 1)).len(), TRAILER_ITEMS - 1);
        assert!(!kinds(&images(TRAILER_ITEMS - 1)).contains(&TrailerKind::Unknown));
        let over = kinds(&images(TRAILER_ITEMS));
        assert_eq!((over.len(), over.last()), (TRAILER_ITEMS, Some(&TrailerKind::Unknown)));
        // The entries of a directory.
        let directory = |entries: usize| {
            let mut tiff = [&b"II*\0\x08\0\0\0"[..], &(entries as u16).to_le_bytes()].concat();
            tiff.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0].repeat(entries));
            tiff.extend([0; 4]);
            exif_facts(&tiff).orientation
        };
        assert_eq!(directory(IFD_ENTRIES), Some(6));
        assert_eq!(directory(IFD_ENTRIES + 1), None);
        // Entries inside entries.
        let nested = |depth: u8| {
            let mut data = b"VALSc\x01\0\x04text".to_vec();
            for _ in 0..depth {
                let length = u16::try_from(data.len()).unwrap().to_be_bytes();
                data = [&b"DEVC\0\x01"[..], &length, &data].concat();
            }
            data
        };
        assert!(is_gpmf(&nested(GPMF_DEPTH), GPMF_DEPTH));
        assert!(!is_gpmf(&nested(GPMF_DEPTH + 1), GPMF_DEPTH));
        // What the comparison reads of a packet.
        let is_read = |text: &str| Xml::parse(text).is_some();
        let deep = |depth: usize| format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
        assert!(is_read(&deep(XML_DEPTH)) && !is_read(&deep(XML_DEPTH + 1)));
        let attributes = |count: usize| {
            let all: String = (0..count).map(|n| format!(" a{n}=''")).collect();
            format!("<a{all}/>")
        };
        assert!(is_read(&attributes(XML_ATTRIBUTES)) && !is_read(&attributes(XML_ATTRIBUTES + 1)));
        let long = |length: usize| "n".repeat(length);
        for text in [
            &(|length| format!("<{}/>", long(length))) as &dyn Fn(usize) -> String,
            &|length| format!("<a {}='x'/>", long(length)),
            &|length| format!("<a xmlns='{}'/>", long(length)),
        ] {
            assert!(is_read(&text(XML_NAME)) && !is_read(&text(XML_NAME + 1)));
        }
    }

    /// The worst that the limits allow: the inspector ends in a moment.
    #[test]
    fn the_inspector_is_bounded() {
        let segment = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
        let file = |segments: Vec<Vec<u8>>, trailer: Vec<u8>| {
            synth::jpeg(&JpegSpec {
                width: 8,
                height: 8,
                segments,
                trailer,
                jfif: false,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        // A block in which every entry says that it is the maker note, or the interoperability
        // directory.
        let mut tiff = b"II*\0\x08\0\0\0\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
        tiff.extend((IFD_ENTRIES as u16).to_le_bytes());
        for entry in 0..IFD_ENTRIES {
            match entry % 2 {
                0 => tiff.extend(b"\x7c\x92\x07\0\x00\xe0\0\0\0\0\0\0"),
                _ => tiff.extend(b"\x05\xa0\x04\0\x01\0\0\0\x1a\0\0\0"),
            }
        }
        tiff.extend([0; 4]);
        tiff.resize(0xe000, 1);
        let exif = segment(0xe1, &[&b"Exif\0\0"[..], &tiff].concat());
        let small = file(vec![], vec![]);
        let images = |image: &[u8], count: usize| image.repeat(count);
        // Numbers that are none of the positions, and have the lower halves of all of them.
        let near: Vec<u8> = (0..16_000u32)
            .flat_map(|n| (0x7f00_0000 | (n * 5)).to_le_bytes())
            .collect();
        let digits = "2000001,".repeat(8_000);
        let index: Vec<(u32, u32, u32)> = (0..4_000).map(|n| (0, 100, n * 500)).collect();
        let cases = [
            (
                "images, and segments that may lead to them",
                file(vec![segment(0xe5, &near); 30], images(&small, 999)),
            ),
            (
                "images, and texts that may lead to them",
                file(vec![segment(0xfe, digits.as_bytes()); 30], images(&small, 999)),
            ),
            (
                "images, and many segments",
                file(vec![segment(0xe5, b"abcdef"); 9_000], images(&small, 999)),
            ),
            (
                "images and an index",
                file(vec![synth::mpf_segment(&index, true).unwrap()], images(&small, 999)),
            ),
            (
                "images with maker notes",
                file(vec![exif.clone()], images(&file(vec![exif], vec![]), 60)),
            ),
            (
                "images, and stray bytes that may lead to them",
                file(
                    vec![followed(&segment(0xfe, b"a"), &digits.as_bytes().repeat(120))],
                    images(&small, 999),
                ),
            ),
            (
                "images, and many stretches of stray bytes",
                file(
                    vec![followed(&segment(0xfe, b"a"), b"abcdef"); 9_000],
                    images(&small, 999),
                ),
            ),
            ("many images", file(vec![], images(&small, 30_000))),
            (
                "scans",
                file(vec![], vec![])[..small.len() - 2]
                    .iter()
                    .copied()
                    .chain(b"\xff\xda\x00\x02a".repeat(19_000))
                    .chain(*b"\xff\xd9")
                    .collect(),
            ),
        ];
        for (what, bytes) in cases {
            let start = std::time::Instant::now();
            let structure = inspect(&bytes);
            let refusal = structure.refusal();
            let violations = compare(&structure, &structure, &[Container::Xmp, Container::Iptc]);
            let taken = start.elapsed();
            println!(
                "{what}: {} bytes, {} segments, {} parts behind the image, read-only: {}, {} violations, {taken:?}",
                bytes.len(),
                structure.segments.len(),
                structure.trailer.len(),
                refusal.is_some(),
                violations.len(),
            );
            assert!(taken < std::time::Duration::from_secs(20), "{what}: {taken:?}");
        }
    }

    /// The largest containers: the comparison ends in a moment, and what is nested too deeply or
    /// has too many attributes is not accepted.
    #[test]
    fn the_comparison_is_bounded() {
        let started = std::time::Instant::now();
        let limit = 65_000;
        let list = |range: std::ops::Range<usize>| -> String {
            let items: String = range.map(|n| format!("<r:li>{n}</r:li>")).collect();
            packet(
                "",
                &format!("<dc:subject xmlns:r='{RDF}'><r:Bag>{items}</r:Bag></dc:subject>"),
            )
        };
        let (before, after) = (list(1000..4700), list(5000..8700));
        assert!(before.len() < limit && after.len() < limit, "{}", before.len());
        let values: Vec<String> = (5000..8700).map(|n| n.to_string()).collect();
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        nothing_found(
            of_packets(&before, &after, &[("XMP-dc", "Subject", &values)]),
            "other items",
        );
        let many = "<own:a/>".repeat(7_000);
        let (before, after) = (packet("", &many), packet("", &format!("{many}<own:b/>")));
        finds(
            &of_packets(&before, &after, &[]),
            "outside the edited properties",
            "many",
        );
        let nested = |depth: usize| packet("", &format!("{}{}", "<own:a>".repeat(depth), "</own:a>".repeat(depth)));
        let deep = nested(4_000);
        finds(&of_packets(&deep, &nested(1), &[]), "cannot be compared", "deep");
        // As deep as the reader goes, the packet's own elements included.
        nothing_found(of_packets(&nested(97), &nested(97), &[]), "100 levels");
        // Many prefixes in scope of many elements, and a namespace as long as a packet.
        let declared = |from: usize| -> String { (from..from + 450).map(|n| format!(" xmlns:p{n}=''")).collect() };
        let open: String = (0..4).map(|n| format!("<own:a{}>", declared(n * 450))).collect();
        let scoped = packet("", &format!("{open}{}{}", "<b/>".repeat(6_000), "</own:a>".repeat(4)));
        assert!(scoped.len() < limit, "{}", scoped.len());
        nothing_found(of_packets(&scoped, &scoped, &[]), "many prefixes");
        let long = packet(&format!(" xmlns:long='{}'", "x".repeat(600)), "");
        finds(
            &of_packets(&long, &nested(1), &[]),
            "cannot be compared",
            "a long namespace",
        );
        let attributes = |count: usize| -> String { (0..count).map(|n| format!(" own:a{n}=''")).collect() };
        nothing_found(
            of_packets(&packet(&attributes(490), ""), &packet(&attributes(490), ""), &[]),
            "490 attributes",
        );
        let crowded = packet(&attributes(4_000), "");
        finds(
            &of_packets(&crowded, &nested(1), &[]),
            "cannot be compared",
            "4,000 attributes",
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }
}
