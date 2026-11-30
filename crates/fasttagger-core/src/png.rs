//! The PngInspector (SPEC.md §6.4): a read-only walk over the chunks of a PNG file, which answers for
//! a PNG what the JpegInspector ([`crate::jpeg`]) answers for a JPEG. It shares no code with the
//! reader and the writer ([`crate::native_png`]), so it can judge what they produced. It uses the
//! JpegInspector's own readings of the two containers that the formats have in common: the list of
//! image resources with the IPTC block, and the XMP packet.
//!
//! **What a PNG is made of.** A signature, and chunks: a length, a type, the data and a checksum.
//! Nothing in the format holds a position in the file, so chunks keep their meaning wherever they
//! are, and the specification lets an editor add the kinds that FastTagger writes anywhere between the
//! first chunk and the last. Every chunk that is not edited keeps its bytes and its order, also one of
//! an unknown kind, of an animation (APNG), or behind the image data. A file with a wrong checksum, or
//! that ends inside a chunk, is read-only (ExifTool refuses it too).
//!
//! **Where the metadata is:**
//!
//! - **XMP**: an `iTXt` chunk with the keyword `XML:com.adobe.xmp` and no language, which is where the
//!   XMP specification and ExifTool put it. Others have left it in a `tEXt` or `zTXt` chunk of that
//!   name, or as a *raw profile*: ImageMagick's form, the data in hexadecimal digits in a text chunk
//!   named `Raw profile type …`. A packet that is edited is in the standard chunk afterwards, not
//!   compressed, where the old one was.
//! - **IPTC**: the raw profiles `iptc` and `8bim`, which ExifTool and FPT write (there is no standard
//!   place). The first holds a list of image resources or a bare IPTC block, and the second a list.
//!   ImageMagick leaves the same block in both, and then both are edited.
//! - **EXIF**: an `eXIf` chunk. It is never written.
//!
//! **A new chunk** goes where ExifTool puts it: in front of the image data, the IPTC profile in front of
//! the XMP packet. Only Apple's `iDOT` chunk stays directly in front of that data: it holds the distance
//! between the two.
//!
//! What an edit may make wrong is announced ([`Risk`]): content credentials (`caBX`) and other signatures
//! (`dSIG`, SEAL), which are made over the file's bytes; an `iDOT` whose distance changes; a maker note
//! that moves; and data after the end of the image.

use crate::jpeg::{self, Container, ExifInfo, IptcText, PhotoshopInfo, Risk};
use crate::model::{Refusal, RefusalCode};
use crate::plan::{Effect, Footprint};
use flate2::read::ZlibDecoder;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;

pub const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The keyword of the chunk with the XMP packet.
const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
/// What the keyword of a raw profile starts with.
const RAW_PROFILE: &[u8] = b"Raw profile type ";
/// The raw profile that FastTagger makes: its keyword, and the name in front of its data.
const NEW_PROFILE: (&[u8], &[u8]) = (b"Raw profile type iptc", b"IPTC profile");

// The bounds of SPEC.md §10.7.
/// The chunks of a file. The image data of the largest photo in chunks of 8 KiB are some 65,000.
const CHUNKS: usize = 200_000;
/// The bytes of a packet, and of a profile: no less than what is read and edited.
const PACKET: usize = 16 * 1024 * 1024;
const PROFILE: usize = 2 * 1024 * 1024;
/// The bytes of a profile that may hold a packet or an EXIF block: what a segment of a JPEG held, at most
/// 64 KiB.
const MIXED: usize = 1024 * 1024;
/// The chunks that are decoded to see what they hold. A sound file has a few.
const DECODED: usize = 64;

/// What a chunk is for the inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkClass {
    /// An XMP packet, in any of its forms.
    Xmp,
    /// A raw profile with image resources or an IPTC block.
    Iptc,
    Exif,
    /// Everything else, the image data among it.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Chunk {
    pub kind: [u8; 4],
    pub class: ChunkClass,
    /// Where its length is in the file.
    pub offset: u64,
    /// All of its bytes: the length, the type, the data and the checksum.
    pub length: u64,
    /// SHA-256 over all of them.
    pub sha256: [u8; 32],
}

impl Chunk {
    fn is(&self, kind: &[u8; 4]) -> bool {
        self.kind == *kind
    }
}

/// The structure of one PNG file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PngStructure {
    pub file_length: u64,
    pub chunks: Vec<Chunk>,
    /// Bytes after the last chunk.
    pub trailer_length: u64,
    pub trailer_sha256: String,
    /// The profiles with image resources, in file order; a bare IPTC block is a list with one.
    pub profiles: Vec<PhotoshopInfo>,
    /// Why an edit of the IPTC block cannot be verified, if so.
    pub iptc_problem: Option<&'static str>,
    /// An XMP packet is in another chunk than the standard one, or is compressed there.
    pub has_old_form_of_xmp: bool,
    pub exif: Option<ExifInfo>,
    /// Why the layout is not fully understood. Not empty means: fail closed.
    pub problems: Vec<String>,
}

/// Whether these are the bytes of a PNG, as far as their start says so.
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(SIGNATURE)
}

/// The CRC-32 of a chunk, over its type and its data.
fn crc_32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut n = 0;
        while n < 256 {
            let mut value = n as u32;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 1 == 1 {
                    0xedb8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
                bit += 1;
            }
            table[n] = value;
            n += 1;
        }
        table
    };
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        TABLE[usize::from((crc as u8) ^ byte)] ^ (crc >> 8)
    })
}

/// A text chunk, as it is in the file.
struct Text<'a> {
    keyword: &'a [u8],
    language: &'a [u8],
    translated: &'a [u8],
    compressed: bool,
    /// How it would be compressed, of a text that is not.
    method: u8,
    body: &'a [u8],
}

/// The text chunk with this type and data. `None` when it is none, or not made as its kind is.
fn text<'a>(kind: &[u8; 4], data: &'a [u8]) -> Option<Text<'a>> {
    fn until_nul(data: &[u8]) -> Option<(&[u8], &[u8])> {
        let end = data.iter().position(|b| *b == 0)?;
        Some((data.get(..end)?, data.get(end + 1..)?))
    }
    let (keyword, rest) = until_nul(data)?;
    let plain = |compressed, body| Text {
        keyword,
        language: b"",
        translated: b"",
        compressed,
        method: 0,
        body,
    };
    match kind {
        b"tEXt" => Some(plain(false, rest)),
        b"zTXt" => match rest {
            [0, body @ ..] => Some(plain(true, body)),
            _ => None,
        },
        b"iTXt" => {
            let (compressed, method, rest) = match rest {
                [0, method, rest @ ..] => (false, *method, rest),
                [1, 0, rest @ ..] => (true, 0, rest),
                _ => return None,
            };
            let (language, rest) = until_nul(rest)?;
            let (translated, body) = until_nul(rest)?;
            Some(Text {
                keyword,
                language,
                translated,
                compressed,
                method,
                body,
            })
        }
        _ => None,
    }
}

impl Text<'_> {
    /// The text, of at most this many bytes.
    fn content(&self, most: usize) -> Result<Vec<u8>, &'static str> {
        if !self.compressed {
            return match self.body.len() <= most {
                true => Ok(self.body.to_vec()),
                false => Err("it is too large"),
            };
        }
        let mut content = Vec::new();
        let mut decoder = ZlibDecoder::new(self.body).take(most as u64 + 1);
        if decoder.read_to_end(&mut content).is_err() {
            return Err("its compressed data cannot be read");
        }
        match content.len() <= most {
            true => Ok(content),
            false => Err("it is too large"),
        }
    }

    /// Whether nothing is behind the compressed data, which no reader looks at.
    fn is_exact(&self) -> bool {
        let mut decoder = ZlibDecoder::new(self.body);
        let inflated = std::io::copy(&mut decoder.by_ref().take(PROFILE as u64 * 8), &mut std::io::sink());
        !self.compressed || (inflated.is_ok() && decoder.total_in() == self.body.len() as u64)
    }

    /// The name and the data of a raw profile with at most this many bytes of data.
    fn raw_profile(&self, most: usize) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
        const NOT_MADE_SO: &str = "it is not made as a raw profile is";
        // Two digits for each byte, and a line break behind at most each of them.
        let content = self.content(most * 4 + 1024)?;
        let mut lines = content.split(|b| *b == b'\n');
        let (Some(b""), Some(name), Some(length)) = (lines.next(), lines.next(), lines.next()) else {
            return Err(NOT_MADE_SO);
        };
        let length = std::str::from_utf8(length)
            .ok()
            .and_then(|text| text.trim().parse().ok());
        let digit = |byte: &u8| {
            char::from(*byte)
                .to_digit(16)
                .and_then(|digit| u8::try_from(digit).ok())
        };
        let digits: Option<Vec<u8>> = lines.flatten().map(digit).collect();
        let digits = digits.ok_or(NOT_MADE_SO)?;
        let (pairs, rest) = digits.as_chunks::<2>();
        let data: Vec<u8> = pairs.iter().map(|[high, low]| high << 4 | low).collect();
        match rest.is_empty() && length == Some(data.len()) && data.len() <= most {
            true => Ok((name.to_vec(), data)),
            false => Err(NOT_MADE_SO),
        }
    }
}

/// The header that other containers put in front of an XMP packet and an EXIF block.
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF_HEADER: &[u8] = b"Exif\0\0";

/// The raw profile of these names may hold either of the two.
fn is_mixed_profile(keyword: &[u8]) -> bool {
    matches!(keyword.strip_prefix(RAW_PROFILE), Some(b"APP1" | b"exif"))
}

/// What a text chunk is, by its keyword, and where that does not say it by its content.
fn class_of(kind: &[u8; 4], data: &[u8], decoded: &mut usize) -> ChunkClass {
    if kind == b"eXIf" {
        return ChunkClass::Exif;
    }
    if !matches!(kind, b"tEXt" | b"zTXt" | b"iTXt") {
        return ChunkClass::Other;
    }
    let keyword = data.split(|b| *b == 0).next().unwrap_or(&[]);
    let text = text(kind, data);
    match keyword.strip_prefix(RAW_PROFILE) {
        _ if keyword == XMP_KEYWORD => match text {
            // A translation of it: no reader takes it for a packet.
            Some(text) if !text.language.is_empty() => ChunkClass::Other,
            _ => ChunkClass::Xmp,
        },
        Some(b"xmp") => ChunkClass::Xmp,
        Some(b"iptc" | b"8bim") => ChunkClass::Iptc,
        _ if is_mixed_profile(keyword) && *decoded < DECODED => {
            *decoded += 1;
            match text.map(|text| text.raw_profile(MIXED)) {
                Some(Ok((_, data))) if data.starts_with(XMP_HEADER) => ChunkClass::Xmp,
                _ => ChunkClass::Other,
            }
        }
        _ => ChunkClass::Other,
    }
}

/// The content of a profile with image resources: a bare IPTC block as the list with it alone. The second
/// value says whether it is bare.
fn resource_list(data: Vec<u8>) -> (Vec<u8>, bool) {
    if !data.starts_with(&[0x1c]) {
        return (data, false);
    }
    let mut list = b"8BIM\x04\x04\0\0".to_vec();
    list.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    list.extend_from_slice(&data);
    list.extend(std::iter::repeat_n(0, data.len() % 2));
    (list, true)
}

/// The data of a chunk.
fn data_of<'a>(bytes: &'a [u8], chunk: &Chunk) -> &'a [u8] {
    let start = usize::try_from(chunk.offset).unwrap_or(usize::MAX);
    let end = start.saturating_add(usize::try_from(chunk.length).unwrap_or(usize::MAX));
    bytes.get(start.saturating_add(8)..end.saturating_sub(4)).unwrap_or(&[])
}

/// Walks the chunks of `bytes`. It never fails: what it does not understand is in `problems`.
pub fn inspect(bytes: &[u8]) -> PngStructure {
    let mut structure = PngStructure {
        file_length: bytes.len() as u64,
        chunks: Vec::new(),
        trailer_length: 0,
        trailer_sha256: String::new(),
        profiles: Vec::new(),
        iptc_problem: None,
        has_old_form_of_xmp: false,
        exif: None,
        problems: Vec::new(),
    };
    let problem = walk(bytes, &mut structure.chunks);
    let end = structure
        .chunks
        .last()
        .map_or(SIGNATURE.len() as u64, |last| last.offset + last.length);
    let trailer = usize::try_from(end)
        .ok()
        .and_then(|end| bytes.get(end..))
        .unwrap_or(&[]);
    structure.trailer_length = trailer.len() as u64;
    structure.trailer_sha256 = jpeg::sha256_hex(trailer);
    if let Err(problem) = problem {
        structure.problems.push(problem.to_string());
        return structure;
    }
    match profiles(bytes, &structure.chunks) {
        Ok(profiles) => {
            structure.profiles = profiles;
            structure.iptc_problem = iptc_problem(&structure.profiles);
        }
        Err(problem) => structure.iptc_problem = Some(problem),
    }
    let is_standard = |chunk: &Chunk| {
        let text = text(&chunk.kind, data_of(bytes, chunk));
        text.is_some_and(|text| chunk.is(b"iTXt") && text.keyword == XMP_KEYWORD && !text.compressed)
    };
    let mut packets = structure.chunks.iter().filter(|chunk| chunk.class == ChunkClass::Xmp);
    structure.has_old_form_of_xmp = !packets.all(is_standard);
    let exif = structure.chunks.iter().find(|chunk| chunk.class == ChunkClass::Exif);
    structure.exif = exif.map(|chunk| {
        let block = data_of(bytes, chunk);
        jpeg::exif_facts(block.strip_prefix(EXIF_HEADER).unwrap_or(block))
    });
    structure
}

fn walk(bytes: &[u8], chunks: &mut Vec<Chunk>) -> Result<(), &'static str> {
    if !is_png(bytes) {
        return Err("it does not start as a PNG file does");
    }
    let mut at = SIGNATURE.len();
    let mut decoded = 0;
    loop {
        let Some(([l0, l1, l2, l3, kind @ ..], _)) = bytes.get(at..).and_then(<[u8]>::split_first_chunk::<8>) else {
            return Err(match bytes.len() == at {
                true => "it has no end of the picture data (IEND)",
                false => "it ends inside a chunk",
            });
        };
        let length = u32::from_be_bytes([*l0, *l1, *l2, *l3]) as usize;
        let Some((data, crc)) = bytes.get(at + 8..).and_then(|rest| {
            let (data, rest) = rest.split_at_checked(length)?;
            Some((data, rest.first_chunk::<4>()?))
        }) else {
            return Err("it ends inside a chunk");
        };
        if chunks.is_empty() && (kind != b"IHDR" || length != 13) {
            return Err("it does not start with the header of a picture (IHDR)");
        }
        let checked = bytes.get(at + 4..at + 8 + length).unwrap_or(&[]);
        let (found, stored) = (crc_32(checked), u32::from_be_bytes(*crc));
        if found != stored {
            return Err("the checksum of a chunk is wrong");
        }
        if chunks.len() == CHUNKS {
            return Err("it has too many chunks");
        }
        let whole = bytes.get(at..at + 12 + length).unwrap_or(&[]);
        chunks.push(Chunk {
            kind: *kind,
            class: class_of(kind, data, &mut decoded),
            offset: at as u64,
            length: whole.len() as u64,
            sha256: Sha256::digest(whole).into(),
        });
        at += whole.len();
        if kind == b"IEND" {
            break;
        }
    }
    match chunks.iter().any(|chunk| chunk.is(b"IDAT")) {
        true => Ok(()),
        false => Err("it has no picture data (IDAT)"),
    }
}

/// The profiles with image resources among the chunks.
fn profiles(bytes: &[u8], chunks: &[Chunk]) -> Result<Vec<PhotoshopInfo>, &'static str> {
    let found = chunks
        .iter()
        .enumerate()
        .filter(|(_, chunk)| chunk.class == ChunkClass::Iptc);
    let found: Vec<(usize, &Chunk)> = found.collect();
    if found.len() > 2 {
        return Err("it has more than two profiles with IPTC data");
    }
    let mut keywords: Vec<&[u8]> = Vec::new();
    let mut lists = Vec::new();
    for (place, chunk) in found {
        let text = text(&chunk.kind, data_of(bytes, chunk)).ok_or("a profile with IPTC data cannot be read")?;
        if keywords.contains(&text.keyword) {
            return Err("it has two profiles with IPTC data under one name");
        }
        keywords.push(text.keyword);
        let (_, data) = text
            .raw_profile(PROFILE)
            .map_err(|_| "a profile with IPTC data cannot be read")?;
        let (list, _) = resource_list(data);
        let info =
            jpeg::photoshop_info(&list, &[place]).ok_or("a profile with IPTC data is not a list of image resources")?;
        lists.push(info);
    }
    Ok(lists)
}

const IPTC_BLOCK: u16 = 0x0404;

/// Why the IPTC block of these profiles cannot be edited, whatever the edit is.
fn iptc_problem(profiles: &[PhotoshopInfo]) -> Option<&'static str> {
    let blocks = |info: &PhotoshopInfo| -> Vec<String> {
        let blocks = info.resources.iter().filter(|r| r.id == IPTC_BLOCK);
        blocks.map(|r| r.sha256.clone()).collect()
    };
    let mut first: Option<String> = None;
    for block in profiles.iter().flat_map(|info| match blocks(info).as_slice() {
        [] => None,
        [one] => Some(Some(one.clone())),
        _ => Some(None),
    }) {
        // Of two profiles, each may hold the block, if it is the same one.
        match (&first, block) {
            (None, Some(block)) => first = Some(block),
            (Some(first), Some(block)) if *first == block => {}
            _ => return Some("it has more than one IPTC block"),
        }
    }
    None
}

impl PngStructure {
    fn of_class(&self, class: ChunkClass) -> impl Iterator<Item = (usize, &Chunk)> {
        let chunks = self.chunks.iter().enumerate();
        chunks.filter(move |(_, chunk)| chunk.class == class)
    }

    pub fn has(&self, class: ChunkClass) -> bool {
        self.of_class(class).next().is_some()
    }

    fn find(&self, kind: &[u8; 4]) -> Option<usize> {
        self.chunks.iter().position(|chunk| chunk.is(kind))
    }

    pub fn has_iptc(&self) -> bool {
        self.profiles.iter().any(|profile| profile.has_iptc)
    }

    /// How the text of the IPTC block is coded, where there is one.
    pub fn iptc_text(&self) -> Option<IptcText> {
        self.profiles
            .iter()
            .find_map(|profile| profile.iptc_text.first().copied())
    }

    /// Whether the IPTC block holds text beyond ASCII in a tag that these effects do not write.
    pub fn keeps_iptc_text_beyond_ascii(&self, effects: &[Effect]) -> bool {
        jpeg::keeps_text_beyond_ascii(&self.profiles, effects)
    }

    /// Why no edit of this file can be verified, whatever the edit is. `None` when the structure itself
    /// allows an edit.
    pub fn refusal(&self) -> Option<Refusal> {
        let reason = if let Some(problem) = self.problems.first() {
            format!("the file's structure is not fully understood ({problem})")
        } else if self.of_class(ChunkClass::Xmp).count() > 1 {
            "the file has more than one XMP packet".to_string()
        } else {
            return None;
        };
        Some(Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only: {reason}."),
        ))
    }

    /// Why a write that changes `containers` cannot be verified for this file: [`PngStructure::refusal`],
    /// and the rules of the operation.
    pub fn refusal_for(&self, containers: &[Container]) -> Option<Refusal> {
        if let Some(refusal) = self.refusal() {
            return Some(refusal);
        }
        let mut exif = self.of_class(ChunkClass::Exif);
        let data = self.find(b"IDAT").unwrap_or(self.chunks.len());
        let exif = match (exif.next(), exif.next()) {
            (Some(_), Some(_)) => Some("it has more than one EXIF block"),
            (Some((_, chunk)), None) if !chunk.is(b"eXIf") => {
                Some("its EXIF block is in a text chunk, which FastTagger does not write")
            }
            (Some((place, _)), None) if place > data => {
                Some("its EXIF block is behind the picture data, where readers do not take the orientation from")
            }
            _ => None,
        };
        let reason = if containers.contains(&Container::ItemProperties) {
            jpeg::NO_ITEM_PROPERTIES
        } else if let Some(problem) = exif.filter(|_| containers.contains(&Container::Exif)) {
            problem
        } else if !containers.contains(&Container::Iptc) {
            return None;
        } else if let Some(problem) = self.iptc_problem {
            problem
        } else if self.iptc_text() == Some(IptcText::DeclaredUnknown) {
            "its IPTC block declares a character set in which a plain letter may be another character"
        } else {
            return None;
        };
        Some(Refusal::new(
            RefusalCode::UnsupportedProfile,
            format!("This photo is read-only for this edit: {reason}."),
        ))
    }

    /// Where a new chunk goes, as a place in the list of chunks: in front of the image data, and of the
    /// `iDOT` in front of it. The inspector's own copy of the rule.
    fn new_place(&self) -> usize {
        let data = self.find(b"IDAT").unwrap_or(self.chunks.len());
        self.find(b"iDOT").filter(|index| *index < data).unwrap_or(data)
    }

    /// The chunks of these containers, or for one that is not there the place that it gets.
    fn edits(&self, containers: &[Container]) -> Vec<Edit> {
        let mut edits = Vec::new();
        for class in containers.iter().filter_map(class_of_container) {
            let there: Vec<Edit> = self.of_class(class).map(|(place, _)| Edit::Chunk(place)).collect();
            match there.is_empty() {
                true => edits.push(Edit::New(self.new_place())),
                false => edits.extend(there),
            }
        }
        edits
    }

    /// What an edit of `containers` may make wrong although it changes no byte of it (SPEC.md §6.4): said
    /// in the review, before the write.
    pub fn risks_for(&self, containers: &[Container]) -> Vec<Risk> {
        let edits = self.edits(containers);
        if edits.is_empty() {
            return Vec::new();
        }
        let mut risks = Vec::new();
        if self.find(b"caBX").is_some() {
            risks.push(Risk::ContentCredentials);
        }
        if self.find(b"dSIG").or(self.find(b"seAl")).is_some() {
            risks.push(Risk::SignedPng);
        }
        let moves = |chunk: usize| edits.iter().any(|edit| edit.moves(chunk));
        let note = self.exif.as_ref().is_some_and(ExifInfo::may_have_a_maker_note);
        if note && self.of_class(ChunkClass::Exif).any(|(place, _)| moves(place)) {
            risks.push(Risk::MakerNote);
        }
        let index = self.find(b"iDOT");
        let last = self.chunks.iter().rposition(|chunk| chunk.is(b"IDAT"));
        // What is in front of both moves both, whichever is the first.
        let between = |edit: &Edit| {
            index
                .zip(last)
                .is_some_and(|(index, last)| edit.moves(last) != edit.moves(index))
        };
        if edits.iter().any(between) {
            risks.push(Risk::ImageDataIndexMoves);
        }
        if self.trailer_length > 0 {
            risks.push(Risk::DataBehind(self.trailer_length));
        }
        risks
    }
}

/// Where an edit changes the length of what is there.
enum Edit {
    Chunk(usize),
    New(usize),
}

impl Edit {
    /// Whether the chunk at this place moves.
    fn moves(&self, chunk: usize) -> bool {
        match self {
            Edit::Chunk(place) => chunk > *place,
            Edit::New(place) => chunk >= *place,
        }
    }
}

fn class_of_container(container: &Container) -> Option<ChunkClass> {
    match container {
        Container::Xmp => Some(ChunkClass::Xmp),
        Container::Iptc => Some(ChunkClass::Iptc),
        Container::Exif => Some(ChunkClass::Exif),
        Container::ItemProperties => None,
    }
}

/// The type of a chunk, for a message.
fn name(kind: [u8; 4]) -> String {
    kind.escape_ascii().to_string()
}

/// Compares a prepared file with its source (SPEC.md §9.3), as [`jpeg::compare`] does for a
/// JPEG: everything but the containers that may change is the same, chunk by chunk and in its order, and
/// so is the data after the last chunk; a container that is edited is where it was, and a new one where
/// it goes. Returns what was violated.
pub fn compare(source: &PngStructure, prepared: &PngStructure, changed: &[Container]) -> Vec<String> {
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
    let classes: Vec<ChunkClass> = changed.iter().filter_map(class_of_container).collect();
    let others = |s: &PngStructure| -> Vec<([u8; 4], [u8; 32])> {
        let others = s.chunks.iter().filter(|chunk| !classes.contains(&chunk.class));
        others.map(|chunk| (chunk.kind, chunk.sha256)).collect()
    };
    let (before, after) = (others(source), others(prepared));
    if before != after {
        let same = before.iter().zip(&after).take_while(|(a, b)| a == b).count();
        let kind = before.get(same).or(after.get(same)).map(|(kind, _)| name(*kind));
        violations.push(format!(
            "a {} chunk outside the edit changed, moved, or was added or removed",
            kind.unwrap_or_default()
        ));
    }
    if prepared.trailer_length != source.trailer_length || prepared.trailer_sha256 != source.trailer_sha256 {
        violations.push("the data after the picture data changed".to_string());
    }
    // Where the edited containers are: so many of the chunks that stay are in front of each.
    let in_front = |s: &PngStructure, place: usize| {
        let front = s.chunks.iter().take(place);
        front.filter(|chunk| !classes.contains(&chunk.class)).count()
    };
    let places = |s: &PngStructure, class: ChunkClass| -> Vec<usize> {
        let places = s.of_class(class).map(|(place, _)| place);
        places.map(|place| in_front(s, place)).collect()
    };
    let mut are_in_their_places = true;
    for class in &classes {
        let (was, is) = (places(source, *class), places(prepared, *class));
        let expected = match was.is_empty() {
            true => vec![in_front(source, source.new_place())],
            false => was,
        };
        // One that goes leaves the others where they were.
        let mut left = expected.iter();
        if !is.iter().all(|place| left.any(|there| there == place)) {
            are_in_their_places = false;
            violations.push(match class {
                ChunkClass::Xmp => "the XMP packet is not where it must be".to_string(),
                ChunkClass::Exif => "the EXIF block is not where it must be".to_string(),
                _ => "the IPTC profile is not where it must be".to_string(),
            });
        }
    }
    // And in which order: a new EXIF block is in front of a new profile, and that in front of a new packet.
    let mut expected: Vec<ChunkClass> = Vec::new();
    let place_of_new = source.new_place();
    for (place, chunk) in source.chunks.iter().enumerate() {
        if place == place_of_new {
            let new = [ChunkClass::Exif, ChunkClass::Iptc, ChunkClass::Xmp].into_iter();
            expected.extend(new.filter(|class| classes.contains(class) && !source.has(*class)));
        }
        expected.extend(Some(chunk.class).filter(|class| classes.contains(class)));
    }
    let mut left = expected.iter();
    let containers = prepared.chunks.iter().map(|chunk| chunk.class);
    let mut containers = containers.filter(|class| classes.contains(class));
    if are_in_their_places && !containers.all(|class| left.any(|there| *there == class)) {
        violations.push("the EXIF block, the XMP packet and the IPTC profile are not in their order".to_string());
    }
    // What was announced, against what really moved.
    let announced = source.risks_for(changed);
    let place =
        |s: &PngStructure, kind: &[u8; 4]| s.find(kind).and_then(|at| s.chunks.get(at)).map(|chunk| chunk.offset);
    let last = |s: &PngStructure| {
        s.chunks
            .iter()
            .rfind(|chunk| chunk.is(b"IDAT"))
            .map(|chunk| chunk.offset)
    };
    let distance = |s: &PngStructure| {
        place(s, b"iDOT")
            .zip(last(s))
            .map(|(index, data)| data.wrapping_sub(index))
    };
    if distance(source) != distance(prepared) && !announced.contains(&Risk::ImageDataIndexMoves) {
        violations.push("the index of the picture data (iDOT) no longer leads to it".to_string());
    }
    let note = source.exif.as_ref().is_some_and(ExifInfo::may_have_a_maker_note);
    let moved = place(source, b"eXIf") != place(prepared, b"eXIf");
    if note && moved && !announced.contains(&Risk::MakerNote) {
        violations.push("the EXIF block moved, and its maker note with it".to_string());
    }
    violations
}

/// A container of a photo as it was read for the comparison.
struct Held<'a> {
    kind: [u8; 4],
    text: Text<'a>,
    /// The name of a raw profile; empty where it is none.
    name: Vec<u8>,
    /// A bare IPTC block.
    bare: bool,
    content: Vec<u8>,
}

fn held<'a>((structure, bytes): (&PngStructure, &'a [u8]), class: ChunkClass) -> Result<Vec<Held<'a>>, &'static str> {
    let chunks = structure.of_class(class).map(|(_, chunk)| chunk);
    let chunks = chunks.map(|chunk| {
        let text = text(&chunk.kind, data_of(bytes, chunk)).ok_or("its chunk is not made as its kind is")?;
        let held = |text, name, bare, content| Held {
            kind: chunk.kind,
            text,
            name,
            bare,
            content,
        };
        if class == ChunkClass::Iptc {
            let (name, data) = text.raw_profile(PROFILE)?;
            let (list, bare) = resource_list(data);
            return Ok(held(text, name, bare, list));
        }
        if !text.keyword.starts_with(RAW_PROFILE) {
            let content = text.content(PACKET)?;
            return Ok(held(text, Vec::new(), false, content));
        }
        let (name, data) = text.raw_profile(PACKET)?;
        let packet = data.strip_prefix(XMP_HEADER).map(<[u8]>::to_vec);
        Ok(held(text, name, false, packet.unwrap_or(data)))
    });
    chunks.collect()
}

/// Compares the inside of the metadata containers of a prepared file with the source (SPEC.md §9.3), as
/// [`jpeg::compare_inside`] does for a JPEG, and with its readings of the two containers. It adds to
/// [`compare`], which leaves the containers of the footprint out, and it holds the form of their chunks:
///
/// - the **XMP packet** is in the standard chunk, not compressed. Where it was in one before, that chunk's
///   other fields are the same;
/// - an **IPTC profile** has the chunk, the keyword, the name and the kind of content (a list, or a bare
///   block) that it had, and a new one those that ExifTool gives it. Each of two is edited. The profiles
///   of PNG have no digest that readers look at, so none is renewed.
pub fn compare_inside(
    source: (&PngStructure, &[u8]),
    prepared: (&PngStructure, &[u8]),
    footprint: &Footprint,
) -> Vec<String> {
    let mut violations = Vec::new();
    let effects_in = |container| -> Vec<&Effect> {
        let effects = footprint.effects.iter();
        effects.filter(|effect| effect.container == container).collect()
    };
    let hashes =
        |s: &PngStructure, class| -> Vec<[u8; 32]> { s.of_class(class).map(|(_, chunk)| chunk.sha256).collect() };
    let is_same = |class| hashes(source.0, class) == hashes(prepared.0, class);
    // The EXIF block in its own chunk, behind the identifier that it had, if any.
    let exif = effects_in(Container::Exif);
    if !exif.is_empty() || !is_same(ChunkClass::Exif) {
        let block = |(structure, bytes): (&PngStructure, &'_ [u8])| -> Result<Option<(bool, Vec<u8>)>, &'static str> {
            let mut chunks = structure.of_class(ChunkClass::Exif).map(|(_, chunk)| chunk);
            match (chunks.next(), chunks.next()) {
                (None, _) => Ok(None),
                (Some(chunk), None) if chunk.is(b"eXIf") => {
                    let data = data_of(bytes, chunk);
                    let tiff = data.strip_prefix(EXIF_HEADER);
                    Ok(Some((tiff.is_some(), tiff.unwrap_or(data).to_vec())))
                }
                (Some(_), None) => Err("it is in a text"),
                (Some(_), Some(_)) => Err("there is more than one"),
            }
        };
        match (block(source), block(prepared)) {
            (Ok(before), Ok(after)) => {
                let identified = |block: &Option<(bool, Vec<u8>)>| block.as_ref().map(|(identified, _)| *identified);
                if before.is_some() && identified(&before) != identified(&after) {
                    violations.push("the EXIF block lost or gained an identifier".to_string());
                }
                let tiff = |block: &Option<(bool, Vec<u8>)>| block.as_ref().map(|(_, tiff)| tiff.clone());
                violations.extend(jpeg::compare_exif(
                    tiff(&before).as_deref(),
                    tiff(&after).as_deref(),
                    &exif,
                ));
            }
            (Err(why), _) | (_, Err(why)) => violations.push(format!("the EXIF block cannot be compared: {why}")),
        }
    }
    // A PNG has no item properties to turn.
    violations.extend(
        effects_in(Container::ItemProperties)
            .into_iter()
            .map(jpeg::not_checkable),
    );
    let iptc = effects_in(Container::Iptc);
    if !iptc.is_empty() || footprint.renew_digest || !is_same(ChunkClass::Iptc) {
        match (held(source, ChunkClass::Iptc), held(prepared, ChunkClass::Iptc)) {
            (Ok(before), Ok(after)) => violations.extend(compare_profiles(&before, &after, &iptc, footprint)),
            (Err(why), _) | (_, Err(why)) => {
                violations.push(format!("the IPTC profile cannot be compared: {why}"));
            }
        }
    }
    let xmp = effects_in(Container::Xmp);
    if xmp.is_empty() && is_same(ChunkClass::Xmp) {
        return violations;
    }
    match (held(source, ChunkClass::Xmp), held(prepared, ChunkClass::Xmp)) {
        (Ok(before), Ok(after)) if before.len() <= 1 && after.len() <= 1 => {
            let (before, after) = (before.first(), after.first());
            let content = |held: Option<&Held<'_>>| held.map(|held| held.content.clone());
            violations.extend(jpeg::compare_xmp(
                content(before).as_deref(),
                content(after).as_deref(),
                &xmp,
            ));
            // One in which the edit changes nothing stays in the form that it is in.
            if !is_same(ChunkClass::Xmp) && after.is_some_and(|after| !is_standard(before, after)) {
                violations.push("the chunk of the XMP packet is not made as it must be".to_string());
            }
        }
        (Ok(_), Ok(_)) => violations.push("the XMP packet cannot be compared: there is more than one".to_string()),
        (Err(why), _) | (_, Err(why)) => violations.push(format!("the XMP packet cannot be compared: {why}")),
    }
    violations
}

/// Whether the packet is in the chunk that the XMP specification gives it, with the translated keyword that
/// such a chunk had before.
fn is_standard(before: Option<&Held<'_>>, after: &Held<'_>) -> bool {
    let translated = before.filter(|held| held.kind == *b"iTXt" && held.text.keyword == XMP_KEYWORD);
    after.kind == *b"iTXt"
        && after.text.keyword == XMP_KEYWORD
        && !after.text.compressed
        && after.text.method == 0
        && after.text.language.is_empty()
        && after.text.translated == translated.map_or(&b""[..], |held| held.text.translated)
}

fn compare_profiles(
    before: &[Held<'_>],
    after: &[Held<'_>],
    effects: &[&Effect],
    footprint: &Footprint,
) -> Vec<String> {
    let is_framed = |old: &Held<'_>, new: &Held<'_>| {
        let of = |held: &Held<'_>| (held.kind, held.text.keyword.to_vec(), held.name.clone(), held.bare);
        of(old) == of(new) && (old.text.body == new.text.body || new.text.is_exact())
    };
    if before.is_empty() {
        return match after {
            [] => jpeg::compare_photoshop(&[&[]], &[&[]], effects, footprint),
            [new] => {
                let mut violations = jpeg::compare_photoshop(&[&[]], &[&new.content], effects, footprint);
                let is_made = new.kind == *b"zTXt" && (new.text.keyword, &new.name[..]) == NEW_PROFILE && !new.bare;
                if !is_made || !new.text.is_exact() {
                    violations.push("the new IPTC profile is not made as it must be".to_string());
                }
                violations
            }
            _ => vec!["more than one IPTC profile was made".to_string()],
        };
    }
    // The block is in each profile that held it, and a new one in the first.
    let block = |held: &Held<'_>| jpeg::photoshop_info(&held.content, &[]).is_some_and(|info| info.has_iptc);
    let has_block = before.iter().any(block);
    let mut rest = after.iter();
    let mut violations = Vec::new();
    for (place, old) in before.iter().enumerate() {
        let is_edited = if has_block { block(old) } else { place == 0 };
        let new = rest.clone().next().filter(|new| new.text.keyword == old.text.keyword);
        if new.is_some() {
            rest.next();
        }
        if new.is_some_and(|new| !is_framed(old, new)) {
            violations.push("the chunk of the IPTC profile is not made as it must be".to_string());
        }
        let content = new.map_or(&[][..], |new| &new.content);
        if is_edited {
            violations.extend(jpeg::compare_photoshop(&[&old.content], &[content], effects, footprint));
        } else if content != old.content {
            violations.push("an IPTC profile outside the edit changed, or was removed".to_string());
        }
    }
    if rest.next().is_some() {
        violations.push("an IPTC profile was added".to_string());
    }
    violations
}
