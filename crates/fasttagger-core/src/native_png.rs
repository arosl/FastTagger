//! The PNG container of the native metadata backend ([`crate::native`], SPEC.md §10.7): its reader and its
//! writer. Pure functions, bytes in and bytes out; [`crate::xmp`] and [`crate::iptc`] read and edit what is
//! inside, as they do for a JPEG. The PngInspector ([`crate::png`]) shares no code with this.
//!
//! - [`read`] gives every tag of the EXIF, IPTC and XMP of a PNG, its texts, and one entry with kind and size
//!   for each other chunk that is no part of the picture.
//! - [`edited`] makes the edited file: the chunk of the XMP packet and those of the IPTC profiles are
//!   replaced where they are, removed, or made in front of the image data, and every other byte of the
//!   file stays as it is, in its order.
//!
//! What is written is what FPT 4.3 and the pinned ExifTool write for the same tags (measured;
//! `docs/COMPATIBILITY.md`): the XMP packet in an `iTXt` chunk with the keyword `XML:com.adobe.xmp`, not
//! compressed, as the XMP specification has it; and the IPTC block in a list of image resources, as the raw
//! profile `iptc` (hexadecimal digits) in a `zTXt` chunk. No digest of the block: neither of the two
//! programs writes one in a PNG, and none reads it.
//!
//! A packet in an older form (compressed; in a `tEXt` or `zTXt` chunk; as a raw profile of ImageMagick) goes
//! into the standard chunk when it is edited. An IPTC profile keeps its form. Where the same block is in
//! both of ImageMagick's profiles (`iptc` and `8bim`), both are edited.

use crate::commit::LARGEST_PHOTO;
use crate::iptc;
use crate::jpeg;
use crate::model::{MetadataValue, Refusal, Snapshot, TagId, TagOccurrence};
use crate::native::{self, Edited, Findings, not_for_this_edit, unsupported};
use crate::plan::Footprint;
use crate::xmp;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::borrow::Cow;
use std::io::{BufReader, Read, Seek, Write};

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const XMP_KEYWORD: &str = "XML:com.adobe.xmp";
/// The raw profile that a new IPTC block goes into, and the name that ExifTool gives its data.
const IPTC_KEYWORD: &str = "Raw profile type iptc";
const IPTC_NAME: &[u8] = b"IPTC profile";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF_HEADER: &[u8] = b"Exif\0\0";

/// The most chunks of a photo.
const CHUNKS: usize = 200_000;
/// The most bytes of an EXIF block that is read. A JPEG's is at most 64 KiB.
const EXIF_BYTES: usize = 16 * 1024 * 1024;
/// The same in a raw profile, which holds what a segment of a JPEG held: such a block, or an XMP packet.
const EXIF_PROFILE: usize = 1024 * 1024;
/// The most bytes of a text that is shown, and how many texts are read.
const TEXT_BYTES: usize = 64 * 1024;
const TEXTS: usize = 1000;
/// The most containers of each kind that are read. A sound photo has one or two.
const CONTAINERS: usize = 8;
/// The most values of a tag that is edited, before and after. A packet here has no limit as small as that
/// of a JPEG (which holds some 3,000), and the time that a new list takes grows with the product of the two.
const ITEMS: usize = 5000;

/// Where the tags of the containers are, in the words of the paths of tags.
const XMP_PLACE: &str = "PNG-InternationalText-XMP";
const EXIF_PLACE: &str = "PNG-EXIF";
const IPTC_PLACE: &str = "PNG-IPTC_Profile";

type Refused<T> = std::result::Result<T, Refusal>;

/// Whether these are the bytes of a PNG, as far as their start says so.
pub(crate) fn is_png(source: &[u8]) -> bool {
    source.starts_with(SIGNATURE)
}

/// What [`read`] needs of a PNG to find its tags: the file without the data of its picture, which is most of it,
/// and without what lies behind its end. For the search index, which reads many photos (SPEC.md §15); a
/// view or an edit reads the whole file. `None` when the file is no PNG: it is at its start again.
pub(crate) fn without_picture(file: impl Read + Seek) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = BufReader::new(file);
    let mut kept = Vec::new();
    file.by_ref().take(SIGNATURE.len() as u64).read_to_end(&mut kept)?;
    if !is_png(&kept) {
        file.rewind()?;
        return Ok(None);
    }
    for _ in 0..CHUNKS {
        let start = kept.len();
        file.by_ref().take(8).read_to_end(&mut kept)?;
        let head = kept.get(start..).and_then(|head| head.first_chunk::<8>());
        let Some([l0, l1, l2, l3, kind @ ..]) = head.copied() else {
            return Ok(Some(kept));
        };
        // With the checksum.
        let rest = i64::from(u32::from_be_bytes([l0, l1, l2, l3])) + 4;
        if matches!(&kind, b"IDAT" | b"fdAT") {
            kept.truncate(start);
            file.seek_relative(rest)?;
            continue;
        }
        // One byte more than a photo may have is enough for the reader to say so.
        let room = (LARGEST_PHOTO + 1).saturating_sub(kept.len() as u64);
        file.by_ref()
            .take(room.min(rest.unsigned_abs()))
            .read_to_end(&mut kept)?;
        if kind == *b"IEND" || kept.len() as u64 > LARGEST_PHOTO {
            return Ok(Some(kept));
        }
    }
    Err(std::io::Error::other("it has more chunks than FastTagger reads"))
}

// ---------------------------------------------------------------------------------------------
// Chunks

#[derive(Clone, Copy)]
struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    /// All of its bytes, with the length and the checksum.
    whole: &'a [u8],
    /// The file ends before the chunk does: `data` is what there is of it.
    cut: bool,
}

/// The chunks of a PNG up to its end (IEND), or as far as they can be read, and the bytes behind them.
fn chunks(source: &[u8]) -> (Vec<Chunk<'_>>, &[u8]) {
    let mut found: Vec<Chunk<'_>> = Vec::new();
    let mut rest = source.get(SIGNATURE.len()..).unwrap_or(&[]);
    while let Some((head, behind)) = rest.split_first_chunk::<8>()
        && found.len() < CHUNKS
    {
        let [l0, l1, l2, l3, kind @ ..] = *head;
        let length = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
        let whole = length.checked_add(12).and_then(|whole| rest.get(..whole));
        let Some(whole) = whole else {
            found.push(Chunk {
                kind,
                data: behind.get(..length.min(behind.len())).unwrap_or(behind),
                whole: rest,
                cut: true,
            });
            return (found, &[]);
        };
        found.push(Chunk {
            kind,
            data: behind.get(..length).unwrap_or(&[]),
            whole,
            cut: false,
        });
        rest = rest.get(whole.len()..).unwrap_or(&[]);
        if kind == *b"IEND" {
            break;
        }
    }
    (found, rest)
}

/// The checksum of a chunk.
fn checksum(kind: &[u8; 4], data: &[u8]) -> [u8; 4] {
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    crc.sum().to_be_bytes()
}

/// The bytes of a chunk.
fn encoded(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    // What FastTagger makes is bounded far below the 2 GiB of a chunk.
    let length = u32::try_from(data.len()).unwrap_or(u32::MAX);
    [&length.to_be_bytes(), &kind[..], data, &checksum(kind, data)].concat()
}

/// A text chunk, taken apart.
struct Text<'a> {
    keyword: &'a [u8],
    language: &'a [u8],
    translated: &'a [u8],
    compressed: bool,
    body: &'a [u8],
}

fn split_at_nul(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = data.iter().position(|byte| *byte == 0)?;
    Some((&data[..at], &data[at + 1..]))
}

/// The keyword of a text chunk, whatever else is wrong with it: also one with nothing behind it. A container
/// that cannot be read is none that is not there.
fn keyword<'a>(chunk: &Chunk<'a>) -> Option<&'a [u8]> {
    let is_text = matches!(&chunk.kind, b"tEXt" | b"zTXt" | b"iTXt");
    is_text.then(|| split_at_nul(chunk.data).map_or(chunk.data, |(keyword, _)| keyword))
}

impl<'a> Text<'a> {
    fn of(chunk: &Chunk<'a>) -> Option<Text<'a>> {
        let (keyword, rest) = split_at_nul(chunk.data)?;
        let mut text = Text {
            keyword,
            language: &[],
            translated: &[],
            compressed: false,
            body: rest,
        };
        match &chunk.kind {
            b"tEXt" => {}
            b"zTXt" => {
                let (method, body) = rest.split_first()?;
                text.compressed = true;
                text.body = body;
                if *method != 0 {
                    return None;
                }
            }
            b"iTXt" => {
                let ([flag, method], rest) = rest.split_first_chunk::<2>()?;
                let (language, rest) = split_at_nul(rest)?;
                let (translated, body) = split_at_nul(rest)?;
                text = Text {
                    keyword,
                    language,
                    translated,
                    compressed: *flag == 1,
                    body,
                };
                // The method is said of compressed text only.
                if *flag > 1 || (text.compressed && *method != 0) {
                    return None;
                }
            }
            _ => return None,
        }
        Some(text)
    }

    /// What the chunk holds, up to `most` bytes of it.
    fn content(&self, most: usize) -> std::result::Result<Cow<'a, [u8]>, String> {
        let content = match self.compressed {
            false => Cow::Borrowed(self.body),
            true => {
                let mut inflated = Vec::new();
                let mut decoder = ZlibDecoder::new(self.body).take(most as u64 + 1);
                decoder
                    .read_to_end(&mut inflated)
                    .map_err(|_| "its compressed data cannot be read".to_string())?;
                Cow::Owned(inflated)
            }
        };
        match content.len() <= most {
            true => Ok(content),
            false => Err(format!("it has more than {most} bytes")),
        }
    }

    /// The name and the data of a raw profile, of at most `most` bytes.
    fn profile(&self, most: usize) -> std::result::Result<(Vec<u8>, Vec<u8>), String> {
        let content = self.content(most.saturating_mul(4) + 1024)?;
        let read = || {
            let rest = content.strip_prefix(b"\n")?;
            let name_end = rest.iter().position(|byte| *byte == b'\n')?;
            let (name, rest) = rest.split_at(name_end);
            let rest = &rest[1..];
            let length_end = rest.iter().position(|byte| *byte == b'\n')?;
            let length: usize = std::str::from_utf8(&rest[..length_end]).ok()?.trim().parse().ok()?;
            let digits: Vec<u8> = rest[length_end..].iter().copied().filter(|b| *b != b'\n').collect();
            if length > most || digits.len() != length.checked_mul(2)? {
                return None;
            }
            let value = |digit: u8| char::from(digit).to_digit(16);
            let mut data = Vec::with_capacity(length);
            for [high, low] in digits.as_chunks::<2>().0 {
                data.push(u8::try_from(value(*high)? * 16 + value(*low)?).ok()?);
            }
            Some((name.to_vec(), data))
        };
        read().ok_or_else(|| "it is not made as a raw profile is".to_string())
    }
}

/// A raw profile, as ImageMagick and ExifTool write it.
fn raw_profile(name: &[u8], data: &[u8]) -> Vec<u8> {
    let digits = crate::model::hex(data).into_bytes();
    let mut text = Vec::with_capacity(digits.len() + digits.len() / 72 + name.len() + 16);
    text.push(b'\n');
    text.extend_from_slice(name);
    text.extend_from_slice(format!("\n{:8}", data.len()).as_bytes());
    for line in digits.chunks(72) {
        text.push(b'\n');
        text.extend_from_slice(line);
    }
    text.push(b'\n');
    text
}

/// The data of a `zTXt` chunk, or of a `tEXt` chunk.
fn text_data(kind: &[u8; 4], keyword: &[u8], text: &[u8]) -> Vec<u8> {
    let mut data = [keyword, &[0]].concat();
    if kind == b"zTXt" {
        data.push(0);
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        // Writing to memory does not fail.
        let _ = encoder.write_all(text);
        data.extend(encoder.finish().unwrap_or_default());
    } else {
        data.extend_from_slice(text);
    }
    data
}

/// What a chunk is for the reader and the writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Xmp,
    Iptc,
    Exif,
    Text,
    Other,
    /// A part of the picture, which no list names.
    Picture,
}

fn class_of(chunk: &Chunk<'_>) -> Class {
    match &chunk.kind {
        b"eXIf" => return Class::Exif,
        b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT" | b"IEND" | b"fcTL" | b"fdAT" => return Class::Picture,
        _ => {}
    }
    let Some(keyword) = keyword(chunk) else {
        return Class::Other;
    };
    if keyword == XMP_KEYWORD.as_bytes() {
        // A translation is a text of its own.
        let is_translation = Text::of(chunk).is_some_and(|text| !text.language.is_empty());
        return if is_translation { Class::Text } else { Class::Xmp };
    }
    match keyword.strip_prefix(b"Raw profile type ") {
        Some(b"xmp") => Class::Xmp,
        Some(b"iptc" | b"8bim") => Class::Iptc,
        // Either of the two, as a JPEG holds it.
        Some(b"APP1" | b"exif") => {
            let profile = Text::of(chunk).and_then(|text| text.profile(EXIF_PROFILE).ok());
            match profile {
                Some((_, data)) if data.starts_with(XMP_HEADER) => Class::Xmp,
                _ => Class::Exif,
            }
        }
        _ => Class::Text,
    }
}

/// The chunks with what they are. Only so many raw profiles are decoded to see it.
fn classified<'a>(found: &[Chunk<'a>]) -> Vec<(Class, Chunk<'a>)> {
    let mut mixed = 0;
    let class = |chunk: &Chunk<'a>| {
        let is_mixed = keyword(chunk).is_some_and(|k| matches!(k, b"Raw profile type APP1" | b"Raw profile type exif"));
        mixed += usize::from(is_mixed);
        match is_mixed && mixed > 64 {
            true => Class::Text,
            false => class_of(chunk),
        }
    };
    let classes: Vec<Class> = found.iter().map(class).collect();
    classes.into_iter().zip(found.iter().copied()).collect()
}

/// The XMP packet in a chunk of any of its forms.
fn packet<'a>(chunk: &Chunk<'a>) -> std::result::Result<Cow<'a, [u8]>, String> {
    let text = Text::of(chunk).ok_or("its chunk is not made as its kind is")?;
    if text.keyword == XMP_KEYWORD.as_bytes() {
        return text.content(xmp::MAX_BYTES);
    }
    let (_, data) = text.profile(xmp::MAX_BYTES)?;
    let packet = data.strip_prefix(XMP_HEADER).map(<[u8]>::to_vec);
    Ok(Cow::Owned(packet.unwrap_or(data)))
}

/// An IPTC profile: its name, and its list of image resources, or its bare IPTC block as such a list.
struct Profile {
    name: Vec<u8>,
    list: Vec<u8>,
    is_bare: bool,
}

/// What is in front of a bare IPTC block that is made a list: the resource with the block.
const BLOCK_HEAD: &[u8] = b"8BIM\x04\x04\0\0";

impl Profile {
    fn of(chunk: &Chunk<'_>) -> std::result::Result<Profile, String> {
        let text = Text::of(chunk).ok_or("its chunk is not made as its kind is")?;
        let (name, data) = text.profile(native::PHOTOSHOP_JOINED)?;
        let is_bare = data.first() == Some(&0x1c);
        let list = match is_bare {
            false => data,
            true => {
                let length = u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes();
                let padding = vec![0; data.len() % 2];
                [BLOCK_HEAD, &length, &data, &padding].concat()
            }
        };
        Ok(Profile { name, list, is_bare })
    }

    /// The content of the profile with this list in its place.
    fn with(&self, list: &[u8]) -> Refused<Vec<u8>> {
        if !self.is_bare {
            return Ok(list.to_vec());
        }
        let block = list.strip_prefix(BLOCK_HEAD).and_then(|rest| {
            let (length, rest) = rest.split_first_chunk::<4>()?;
            let length = u32::from_be_bytes(*length) as usize;
            // Nothing but the block and its padding.
            rest.get(..length).filter(|_| rest.len() == length + length % 2)
        });
        let unwritable = || not_for_this_edit("its IPTC profile holds a bare IPTC block that cannot be changed safely");
        block.map(<[u8]>::to_vec).ok_or_else(unwritable)
    }

    fn has_block(&self) -> bool {
        iptc::has_block(&self.list)
    }
}

// ---------------------------------------------------------------------------------------------
// Reading

/// The names of the texts that the pinned ExifTool documents (`-listx`), by their keywords.
const TEXT_NAMES: [(&str, &str); 22] = [
    ("Artist", "Artist"),
    ("Author", "Author"),
    ("Collection", "Collection"),
    ("Comment", "Comment"),
    ("Copyright", "Copyright"),
    ("Creation Time", "CreationTime"),
    ("Description", "Description"),
    ("Disclaimer", "Disclaimer"),
    ("Document", "Document"),
    ("Label", "Label"),
    ("Make", "Make"),
    ("Model", "Model"),
    ("Software", "Software"),
    ("Source", "Source"),
    ("TimeStamp", "TimeStamp"),
    ("Title", "Title"),
    ("URL", "URL"),
    ("Warning", "PNGWarning"),
    ("aesthetic_score", "AestheticScore"),
    ("create-date", "CreateDate"),
    ("modify-date", "ModDate"),
    ("parameters", "Parameters"),
];

/// Reads a PNG: every tag of its EXIF, IPTC and XMP, every text, and one entry with kind and size for each
/// other chunk that is no part of the picture (SPEC.md §3.3). A container that cannot be read to its last
/// byte is one entry that says so; it is never read as an empty one. Reads no file.
pub(crate) fn read(source: &[u8]) -> Refused<Snapshot> {
    let (all, behind) = chunks(source);
    if all.len() == CHUNKS && !behind.is_empty() {
        return Err(native::too_large());
    }
    let all = classified(&all);
    let of = |class: Class| all.iter().filter(move |(c, _)| *c == class).map(|(_, chunk)| chunk);

    let mut found = Findings::new(("PNG", "chunks"), Vec::new());
    read_exif(&of(Class::Exif).copied().collect::<Vec<_>>(), &mut found);
    read_iptc(&of(Class::Iptc).copied().collect::<Vec<_>>(), &mut found);
    for (n, chunk) in of(Class::Xmp).enumerate() {
        let read = match chunk.cut {
            true => Err("it is cut off".to_string()),
            false if n >= CONTAINERS => Err(format!("it has more than {CONTAINERS} XMP packets")),
            false => packet(chunk)
                .and_then(|packet| xmp::Packet::parse(&packet).map_err(|why| why.to_string()))
                .map(|packet| packet.snapshot(XMP_PLACE).occurrences),
        };
        match read {
            Ok(tags) => found.occurrences.extend(tags),
            Err(why) => found.not_decoded("XMP", XMP_PLACE, chunk.data.len(), &why),
        }
    }
    let mut texts = 0;
    for (class, chunk) in &all {
        match class {
            Class::Text => {
                texts += 1;
                match (texts <= TEXTS && !chunk.cut).then(|| Text::of(chunk)).flatten() {
                    Some(text) => found.occurrences.push(occurrence_of(chunk, &text)),
                    None => found.structure(&name(chunk), "PNG".to_string(), chunk.data.len()),
                }
            }
            Class::Other => found.structure(&name(chunk), "PNG".to_string(), chunk.data.len()),
            Class::Xmp | Class::Iptc | Class::Exif | Class::Picture => {}
        }
    }
    if !behind.is_empty() {
        found.structure("DataAfterTheImage", "Trailer".to_string(), behind.len());
    }
    found.finish()
}

/// What a chunk is called in the list: its type.
fn name(chunk: &Chunk<'_>) -> String {
    match &chunk.kind {
        b"iCCP" => "ICC_Profile".to_string(),
        b"caBX" => "JUMBF".to_string(),
        kind => kind.escape_ascii().to_string(),
    }
}

/// A text as a tag. One in an unknown place, or of another length than anybody reads, is named with its size.
fn occurrence_of(chunk: &Chunk<'_>, text: &Text<'_>) -> TagOccurrence {
    let keyword = latin_1(text.keyword);
    let named = TEXT_NAMES.iter().find(|(known, _)| *known == keyword);
    let mut name = named.map_or(keyword, |(_, name)| (*name).to_string());
    if !text.language.is_empty() {
        name = format!("{name}-{}", latin_1(text.language));
    }
    let (path, is_utf8) = match &chunk.kind {
        b"iTXt" => ("PNG-InternationalText", true),
        b"zTXt" => ("PNG-CompressedText", false),
        _ => ("PNG-TextualData", false),
    };
    let value = match text.content(TEXT_BYTES) {
        Ok(content) if !is_utf8 => MetadataValue::Scalar(latin_1(&content)),
        Ok(content) => match std::str::from_utf8(&content) {
            Ok(content) => MetadataValue::Scalar(content.to_string()),
            Err(_) => MetadataValue::Unsupported(format!("text that is not UTF-8, {} bytes", content.len())),
        },
        Err(_) => MetadataValue::Unsupported(format!("text, not decoded, {} bytes", text.body.len())),
    };
    TagOccurrence {
        family0: "PNG".to_string(),
        tag: TagId::new("PNG", &name),
        copy: 0,
        path: path.to_string(),
        value,
        note_of: None,
    }
}

/// The text of a `tEXt` and a `zTXt` chunk is Latin-1 by the specification; many programs write UTF-8, which
/// is hardly ever anything else by chance.
fn latin_1(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

fn read_exif(blocks: &[Chunk<'_>], found: &mut Findings) {
    let mut read: Vec<Cow<'_, [u8]>> = Vec::new();
    for (n, chunk) in blocks.iter().enumerate() {
        let block = match &chunk.kind {
            _ if chunk.cut => Err("it is cut off".to_string()),
            _ if n >= CONTAINERS => Err(format!("it has more than {CONTAINERS} EXIF blocks")),
            b"eXIf" if chunk.data.len() > EXIF_BYTES => Err(format!("it has more than {EXIF_BYTES} bytes")),
            b"eXIf" => Ok(Cow::Borrowed(chunk.data)),
            _ => Text::of(chunk)
                .ok_or_else(|| "its chunk is not made as its kind is".to_string())
                .and_then(|text| text.profile(EXIF_PROFILE))
                .map(|(_, data)| Cow::Owned(data)),
        };
        match block {
            Ok(block) => read.push(match block.strip_prefix(EXIF_HEADER) {
                Some(tiff) => Cow::Owned(tiff.to_vec()),
                None => block,
            }),
            Err(why) => found.not_decoded("EXIF", EXIF_PLACE, chunk.data.len(), &why),
        }
    }
    // The oracle shows the places that such a block gives as they are stored (observed).
    let blocks: Vec<(&[u8], usize)> = read.iter().map(|block| (&**block, 0)).collect();
    let tags = native::read_exif_blocks(&blocks, EXIF_PLACE);
    let noted = tags.iter().find_map(|o| match &o.value {
        MetadataValue::Scalar(text) if o.family0 == crate::model::NOTES => Some(text.trim_end_matches('.').to_string()),
        _ => None,
    });
    found.occurrences.extend(tags);
    if let Some(note) = noted {
        let size = blocks.iter().map(|(block, _)| block.len()).sum();
        found.not_decoded("EXIF", EXIF_PLACE, size, &note);
    }
}

fn read_iptc(chunks: &[Chunk<'_>], found: &mut Findings) {
    let mut first: Option<Vec<TagOccurrence>> = None;
    for (n, chunk) in chunks.iter().enumerate() {
        let read = match chunk.cut {
            true => Err("it is cut off".to_string()),
            false if n >= CONTAINERS => Err(format!("it has more than {CONTAINERS} IPTC profiles")),
            // Two blocks in a PNG are one too many (the PngInspector refuses them too); a JPEG's are read.
            false => Profile::of(chunk).and_then(|profile| match iptc::blocks(&profile.list) > 1 {
                true => Err("it has more than one IPTC block".to_string()),
                false => iptc::read(&[&profile.list]).map_err(|refusal| native::reason(&refusal).to_string()),
            }),
        };
        let tags = match read {
            Ok(tags) => tags,
            Err(why) => {
                found.not_decoded("Photoshop", IPTC_PLACE, chunk.data.len(), &why);
                continue;
            }
        };
        // The digest of the block that is there says nothing here: no reader compares it (observed).
        let tags = tags.into_iter().filter(|o| o.tag.name != "CurrentIPTCDigest");
        let tags: Vec<TagOccurrence> = tags
            .map(|mut o| {
                o.path = o.path.replacen("JPEG-APP13", IPTC_PLACE, 1);
                o
            })
            .collect();
        let of_block = |tags: &[TagOccurrence]| -> Vec<TagOccurrence> {
            tags.iter().filter(|o| o.family0 == "IPTC").cloned().collect()
        };
        match (&first, of_block(&tags)) {
            (_, block) if block.is_empty() => found.occurrences.extend(tags),
            (None, block) => {
                first = Some(block);
                found.occurrences.extend(tags);
            }
            // The same block once more is one block; only what else this profile holds is added.
            (Some(one), block) if *one == block => {
                found
                    .occurrences
                    .extend(tags.into_iter().filter(|o| o.family0 != "IPTC"));
            }
            (Some(_), _) => {
                found.not_decoded(
                    "Photoshop",
                    IPTC_PLACE,
                    chunk.data.len(),
                    "it has more than one IPTC block",
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Writing

/// A new file part: what takes the place of a chunk, or is put in front of it.
enum Change {
    Replace(Vec<u8>),
    Remove,
}

/// The PNG with the effects of a footprint. Only the chunks of the edited containers differ from the source.
pub(crate) fn edited(source: &[u8], footprint: &Footprint) -> Refused<Vec<u8>> {
    let (all, behind) = chunks(source);
    if source.len() as u64 > LARGEST_PHOTO || (all.len() == CHUNKS && !behind.is_empty()) {
        return Err(native::too_large());
    }
    let is_whole = all.last().is_some_and(|last| last.kind == *b"IEND" && !last.cut);
    if !is_whole || all.first().is_none_or(|first| first.kind != *b"IHDR") {
        return Err(unsupported(
            "its PNG chunks cannot be read to the end of the picture data",
        ));
    }
    // The identity check (SPEC.md §10.7): the chunks and what is behind them are the file, byte for byte.
    let mut rest = source;
    let parts = [SIGNATURE].into_iter().chain(all.iter().map(|chunk| chunk.whole));
    let comes_out = parts.chain([behind]).all(|part| match rest.strip_prefix(part) {
        Some(left) => {
            rest = left;
            true
        }
        None => false,
    });
    if !comes_out || !rest.is_empty() {
        return Err(unsupported(
            "its PNG chunks, joined again, are not the same as the file",
        ));
    }
    let is_sound = |chunk: &Chunk<'_>| chunk.whole.ends_with(&checksum(&chunk.kind, chunk.data));
    if !all.iter().all(is_sound) {
        return Err(unsupported("the checksum of a chunk is wrong"));
    }
    let classes: Vec<Class> = classified(&all).into_iter().map(|(class, _)| class).collect();
    let places = |class: Class| -> Vec<usize> {
        let places = classes.iter().enumerate().filter(|(_, c)| **c == class);
        places.map(|(place, _)| place).collect()
    };
    let is_about = |container| footprint.effects.iter().any(|e| e.container == container);
    let too_many = footprint.effects.iter().find(|effect| {
        let mut lists = [&effect.before, &effect.value].into_iter().flatten();
        lists.any(|items| items.len() > ITEMS)
    });
    if let Some(effect) = too_many {
        return Err(not_for_this_edit(&format!(
            "the tag {} holds more than {ITEMS} values, or would hold them",
            effect.tag
        )));
    }

    let mut changes: Vec<(usize, Change)> = Vec::new();
    let mut new: Vec<Vec<u8>> = Vec::new();
    // The EXIF block in its chunk, with the identifier in front of it that some writers give
    // it. One in a text, as ImageMagick stores it, is not written.
    if is_about(jpeg::Container::Exif) {
        let blocks = places(Class::Exif);
        let place = match blocks.as_slice() {
            [] => None,
            [one] if all[*one].kind == *b"eXIf" => Some(*one),
            [_] => {
                return Err(not_for_this_edit(
                    "its EXIF block is in a text chunk, which FastTagger does not write",
                ));
            }
            _ => return Err(not_for_this_edit("it has more than one EXIF block")),
        };
        let behind = |place: &usize| all[..*place].iter().any(|chunk| chunk.kind == *b"IDAT");
        if place.as_ref().is_some_and(behind) {
            return Err(not_for_this_edit(
                "its EXIF block is behind the picture data, where readers do not take the orientation from",
            ));
        }
        let data = place.map(|place| all[place].data);
        let identifier = data
            .filter(|data| data.starts_with(EXIF_HEADER))
            .map_or(&[][..], |_| EXIF_HEADER);
        let tiff = data.map(|data| &data[identifier.len()..]);
        if let Edited::Content(block) = native::edit_exif(tiff, footprint)? {
            let chunk = encoded(b"eXIf", &[identifier, &block].concat());
            match place {
                Some(place) => changes.push((place, Change::Replace(chunk))),
                None => new.push(chunk),
            }
        }
    }
    if is_about(jpeg::Container::Iptc) {
        edit_iptc(&all, &places(Class::Iptc), footprint, &mut changes, &mut new)?;
    }
    let packets = places(Class::Xmp);
    if packets.len() > 1 {
        return Err(unsupported("it has more than one XMP packet"));
    }
    if is_about(jpeg::Container::Xmp) {
        let place = packets.first().copied();
        let chunk = place.and_then(|place| all.get(place));
        let old = chunk.map(packet).transpose();
        let old = old.map_err(|why| not_for_this_edit(&format!("its XMP packet cannot be read: {why}")))?;
        match (xmp::edit(old.as_deref(), footprint)?, place) {
            (Edited::Unchanged, _) | (Edited::Removed, None) => {}
            (Edited::Removed, Some(place)) => changes.push((place, Change::Remove)),
            (Edited::Content(packet), Some(place)) => {
                // The other fields of a standard chunk stay as they are.
                let text = chunk.filter(|chunk| chunk.kind == *b"iTXt").and_then(Text::of);
                let translated = text.filter(|text| text.keyword == XMP_KEYWORD.as_bytes());
                let data = xmp_data(translated.map_or(&[][..], |text| text.translated), &packet);
                changes.push((place, Change::Replace(encoded(b"iTXt", &data))));
            }
            (Edited::Content(packet), None) => new.push(encoded(b"iTXt", &xmp_data(&[], &packet))),
        }
    }
    let first = all.iter().position(|chunk| chunk.kind == *b"IDAT");
    let Some(first) = first else {
        return Err(unsupported("it has no picture data"));
    };
    let index = all.iter().position(|chunk| chunk.kind == *b"iDOT");
    let place_of_new = index.filter(|index| *index < first).unwrap_or(first);

    let mut result = Vec::with_capacity(source.len() + new.iter().map(Vec::len).sum::<usize>());
    result.extend_from_slice(SIGNATURE);
    for (place, chunk) in all.iter().enumerate() {
        if place == place_of_new {
            new.iter().for_each(|chunk| result.extend_from_slice(chunk));
        }
        match changes.iter().find(|(changed, _)| *changed == place) {
            Some((_, Change::Replace(chunk))) => result.extend_from_slice(chunk),
            Some((_, Change::Remove)) => {}
            None => result.extend_from_slice(chunk.whole),
        }
    }
    result.extend_from_slice(behind);
    Ok(result)
}

/// The data of the standard chunk of an XMP packet.
fn xmp_data(translated: &[u8], packet: &[u8]) -> Vec<u8> {
    // Not compressed, no method, no language.
    [XMP_KEYWORD.as_bytes(), &[0, 0, 0, 0], translated, &[0], packet].concat()
}

fn edit_iptc(
    all: &[Chunk<'_>],
    places: &[usize],
    footprint: &Footprint,
    changes: &mut Vec<(usize, Change)>,
    new: &mut Vec<Vec<u8>>,
) -> Refused<()> {
    if places.len() > 2 {
        return Err(not_for_this_edit("it has more than two profiles with IPTC data"));
    }
    let mut profiles = Vec::new();
    for (place, chunk) in places.iter().filter_map(|place| Some((*place, all.get(*place)?))) {
        let unreadable = |why| not_for_this_edit(&format!("a profile with IPTC data cannot be read: {why}"));
        let profile = Profile::of(chunk).map_err(unreadable)?;
        profiles.push((place, chunk, profile));
    }
    if profiles.is_empty() {
        let lists = iptc::edit(&[], footprint)?;
        if let Some(Edited::Content(list)) = lists.first() {
            let text = raw_profile(IPTC_NAME, list);
            new.push(encoded(b"zTXt", &text_data(b"zTXt", IPTC_KEYWORD.as_bytes(), &text)));
        }
        return Ok(());
    }
    // Two blocks in one profile are refused, as the PngInspector refuses them (a JPEG's are written).
    if profiles.iter().any(|(_, _, profile)| iptc::blocks(&profile.list) > 1) {
        return Err(not_for_this_edit("it has more than one IPTC block"));
    }
    // Each profile with the block, which is the same in both (the PngInspector holds it), or the first.
    let has_block = profiles.iter().any(|(_, _, profile)| profile.has_block());
    for (n, (place, chunk, profile)) in profiles.iter().enumerate() {
        let is_edited = if has_block { profile.has_block() } else { n == 0 };
        if !is_edited {
            continue;
        }
        match iptc::edit(&[&profile.list], footprint)?.first() {
            Some(Edited::Content(list)) => {
                if list.len() > native::PHOTOSHOP_JOINED {
                    return Err(not_for_this_edit("its IPTC profile would be too large"));
                }
                let text = raw_profile(&profile.name, &profile.with(list)?);
                let keyword = keyword(chunk).unwrap_or(IPTC_KEYWORD.as_bytes());
                let data = text_data(&chunk.kind, keyword, &text);
                changes.push((*place, Change::Replace(encoded(&chunk.kind, &data))));
            }
            Some(Edited::Removed) => changes.push((*place, Change::Remove)),
            Some(Edited::Unchanged) | None => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{self, PngSpec};
    use std::io::Cursor;

    /// What the search index reads of a PNG gives the tags that the whole file gives: of every beginning of
    /// the file, and with any byte of it changed.
    #[test]
    fn the_tags_are_those_of_the_whole_file_without_the_data_of_its_picture() {
        let text = |keyword: &str, text: &[u8]| synth::png_text_chunk(keyword, text).unwrap();
        let spec = PngSpec {
            data_chunks: 3,
            chunks: vec![synth::png_iptc_chunk(&["front"]).unwrap(), text("Title", b"front")],
            behind: vec![
                synth::png_xmp_chunk(&synth::xmp_packet(&["behind"])).unwrap(),
                text("Comment", b"behind"),
            ],
            trailer: b"and more".to_vec(),
            ..PngSpec::default()
        };
        let whole = synth::png(&spec).unwrap();
        let tags = |bytes: &[u8]| -> Vec<TagOccurrence> {
            let found = read(bytes).unwrap().occurrences;
            // Without the kinds and sizes of what holds no tag, as what lies behind the end.
            found.into_iter().filter(|o| o.family0 != "File").collect()
        };
        let kept_of = |bytes: &[u8]| without_picture(Cursor::new(bytes)).unwrap();
        let same = |bytes: &[u8], what: &str| match kept_of(bytes) {
            Some(kept) => {
                assert!(kept.len() <= bytes.len() && tags(&kept) == tags(bytes), "{what}");
            }
            None => assert!(!is_png(bytes), "{what}"),
        };
        let kept = kept_of(&whole).unwrap();
        assert!(!kept.windows(4).any(|kind| kind == b"IDAT") && kept.ends_with(&encoded(b"IEND", b"")));
        assert_eq!(tags(&kept).len(), tags(&whole).len());
        assert!(tags(&whole).len() >= 4);
        for length in 0..whole.len() {
            same(&whole[..length], &format!("the first {length} bytes"));
        }
        for at in 0..whole.len() {
            for flip in [0x01, 0x20, 0x80] {
                let mut changed = whole.clone();
                changed[at] ^= flip;
                same(&changed, &format!("byte {at} changed by {flip:#x}"));
            }
        }
        // Another format is read by its own reader, from its start.
        let mut other = Cursor::new(b"another format".to_vec());
        assert!(without_picture(&mut other).unwrap().is_none());
        assert_eq!(other.position(), 0);
    }
}
