//! Synthetic JPEGs, PNGs and HEICs made by code (SPEC.md §17.8). No image file is ever committed:
//! the tests, the demo and the self-test generate what they need at run time.
//!
//! This is a *minimal* generator, not an encoder: every 8×8 block is one flat colour, so only DC
//! coefficients are coded. That is enough for valid baseline, multi-scan and progressive files
//! whose compressed data, tables and markers the JpegInspector can fingerprint and a decoder can
//! decode. Special structures (metadata segments, trailers, unknown APP segments) are added as
//! ready-made byte strings.

use crate::model::{Error, Result};
use md5::{Digest, Md5};

/// How the image data is coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    /// SOF0, one interleaved scan.
    Baseline,
    /// SOF0, one scan per component.
    BaselineMultiScan,
    /// SOF2: one DC scan, then one AC scan per component.
    Progressive,
}

/// What to generate.
#[derive(Debug, Clone)]
pub struct JpegSpec {
    pub width: u16,
    pub height: u16,
    /// Different seeds give visibly different pictures.
    pub seed: u32,
    pub coding: Coding,
    /// Restart interval in MCUs; 0 for none. Ignored for [`Coding::Progressive`].
    pub restart_interval: u16,
    /// Write a JFIF APP0 segment first.
    pub jfif: bool,
    /// Complete segments (from [`segment`]) placed after the JFIF segment, in this order.
    pub segments: Vec<Vec<u8>>,
    /// Bytes after the EOI marker.
    pub trailer: Vec<u8>,
}

impl Default for JpegSpec {
    fn default() -> JpegSpec {
        JpegSpec {
            width: 64,
            height: 48,
            seed: 1,
            coding: Coding::Baseline,
            restart_interval: 0,
            jfif: true,
            segments: Vec::new(),
            trailer: Vec::new(),
        }
    }
}

/// One marker segment: `FF marker`, the two-byte length, the payload.
pub fn segment(marker: u8, payload: &[u8]) -> Result<Vec<u8>> {
    let length = u16::try_from(payload.len() + 2)
        .map_err(|_| Error::invalid("a JPEG segment payload must be at most 65533 bytes"))?;
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// An APP1 segment holding the given XMP packet text.
pub fn xmp_segment(packet: &str) -> Result<Vec<u8>> {
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(packet.as_bytes());
    segment(0xe1, &payload)
}

/// A minimal XMP packet with the given flat keywords in `dc:subject`.
pub fn xmp_packet(keywords: &[&str]) -> String {
    let mut items = String::new();
    for keyword in keywords {
        items.push_str("<rdf:li>");
        for c in keyword.chars() {
            match c {
                '&' => items.push_str("&amp;"),
                '<' => items.push_str("&lt;"),
                '>' => items.push_str("&gt;"),
                c => items.push(c),
            }
        }
        items.push_str("</rdf:li>");
    }
    format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         <rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/'>\n\
         <dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>\n\
         </rdf:Description>\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end='w'?>"
    )
}

/// One APP1 segment of extended XMP: the name of the whole, its length, where this part of it
/// starts, and the part.
pub fn extended_xmp_segment(name: &str, length: u32, at: u32, part: &[u8]) -> Result<Vec<u8>> {
    let mut payload = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
    payload.extend_from_slice(name.as_bytes());
    payload.extend_from_slice(&length.to_be_bytes());
    payload.extend_from_slice(&at.to_be_bytes());
    payload.extend_from_slice(part);
    segment(0xe1, &payload)
}

/// Extended XMP in as many segments as parts of `size` bytes make, and the name that the standard
/// packet must give it (`xmpNote:HasExtendedXMP`): its MD5.
pub fn extended_xmp(packet: &str, size: usize) -> Result<(String, Vec<Vec<u8>>)> {
    let name = crate::model::hex(&Md5::digest(packet.as_bytes())).to_ascii_uppercase();
    let too_large = |_| Error::invalid("extended XMP is at most 4 GiB");
    let length = u32::try_from(packet.len()).map_err(too_large)?;
    let mut at = 0;
    let mut segments = Vec::new();
    for part in packet.as_bytes().chunks(size.max(1)) {
        segments.push(extended_xmp_segment(&name, length, at, part)?);
        at += u32::try_from(part.len()).map_err(too_large)?;
    }
    Ok((name, segments))
}

/// An APP13 Photoshop segment whose IPTC resource holds the given keywords (IIM 2:25), with no
/// IPTC digest resource.
pub fn iptc_segment(keywords: &[&str]) -> Result<Vec<u8>> {
    let mut iim = vec![0x1c, 0x02, 0x00, 0x00, 0x02, 0x00, 0x04];
    for keyword in keywords {
        let length = u16::try_from(keyword.len())
            .map_err(|_| Error::invalid("an IPTC keyword must be shorter than 65536 bytes"))?;
        iim.extend_from_slice(&[0x1c, 0x02, 0x19]);
        iim.extend_from_slice(&length.to_be_bytes());
        iim.extend_from_slice(keyword.as_bytes());
    }
    let mut payload = b"Photoshop 3.0\0".to_vec();
    payload.extend_from_slice(&photoshop_resource(0x0404, &iim)?);
    segment(0xed, &payload)
}

/// An APP1 EXIF segment with an orientation (1 to 8) and, if given, an embedded thumbnail, as a
/// camera writes it: a little-endian TIFF block whose second directory points at the thumbnail.
pub fn exif_segment(orientation: u16, thumbnail: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0]);
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&(if thumbnail.is_some() { 26u32 } else { 0 }).to_le_bytes());
    if let Some(thumbnail) = thumbnail {
        let length = u32::try_from(thumbnail.len()).map_err(|_| Error::invalid("the thumbnail is too large"))?;
        tiff.extend_from_slice(&2u16.to_le_bytes());
        // Where the thumbnail starts in this block (right after this directory), and its length.
        for (tag, value) in [(0x0201u16, 56u32), (0x0202, length)] {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
            tiff.extend_from_slice(&value.to_le_bytes());
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(thumbnail);
    }
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    segment(0xe1, &payload)
}

/// The TIFF block of EXIF whose EXIF directory holds these texts (by their tag numbers, as dates and
/// their fractions are written), as a camera writes it: little-endian, with no other tag.
pub fn exif_texts(texts: &[(u16, &str)]) -> Result<Vec<u8>> {
    let mut texts = texts.to_vec();
    texts.sort_by_key(|(tag, _)| *tag);
    let count = u16::try_from(texts.len()).map_err(|_| Error::invalid("too many EXIF texts"))?;
    // The first directory has one entry, the place of the EXIF directory, which follows it.
    let exif_at = 8u32 + 2 + 12 + 4;
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0]);
    tiff.extend_from_slice(&exif_at.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut values_at = exif_at + 2 + 12 * u32::from(count) + 4;
    let mut values = Vec::new();
    tiff.extend_from_slice(&count.to_le_bytes());
    for (tag, text) in &texts {
        let mut value = text.as_bytes().to_vec();
        value.push(0);
        let length = u32::try_from(value.len()).map_err(|_| Error::invalid("an EXIF text is too long"))?;
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&length.to_le_bytes());
        if value.len() <= 4 {
            value.resize(4, 0);
            tiff.extend_from_slice(&value);
        } else {
            tiff.extend_from_slice(&values_at.to_le_bytes());
            value.resize(value.len().next_multiple_of(2), 0);
            values_at += u32::try_from(value.len()).unwrap_or(0);
            values.extend(value);
        }
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend(values);
    Ok(tiff)
}

/// A value of an entry of [`exif_directories`].
#[derive(Debug, Clone, Copy)]
pub enum ExifValue<'a> {
    Text(&'a str),
    Short(u16),
    /// Numerators and denominators.
    Ratios(&'a [(u32, u32)]),
}

/// One directory of a little-endian TIFF block that starts `at` bytes into it, with the values that do not
/// fit into their entries behind it.
fn tiff_directory(at: u32, entries: &[(u16, ExifValue)]) -> Result<Vec<u8>> {
    let mut entries = entries.to_vec();
    entries.sort_by_key(|(tag, _)| *tag);
    let count = u16::try_from(entries.len()).map_err(|_| Error::invalid("too many EXIF entries"))?;
    let mut values_at = at + 2 + 12 * u32::from(count) + 4;
    let (mut directory, mut values) = (count.to_le_bytes().to_vec(), Vec::new());
    for (tag, value) in &entries {
        let (kind, number, mut bytes): (u16, usize, Vec<u8>) = match value {
            ExifValue::Text(text) => (2, text.len() + 1, [text.as_bytes(), &[0]].concat()),
            ExifValue::Short(number) => (3, 1, number.to_le_bytes().to_vec()),
            ExifValue::Ratios(ratios) => (
                5,
                ratios.len(),
                ratios
                    .iter()
                    .flat_map(|(above, below)| [above.to_le_bytes(), below.to_le_bytes()].concat())
                    .collect(),
            ),
        };
        let number = u32::try_from(number).map_err(|_| Error::invalid("an EXIF value is too long"))?;
        directory.extend_from_slice(&tag.to_le_bytes());
        directory.extend_from_slice(&kind.to_le_bytes());
        directory.extend_from_slice(&number.to_le_bytes());
        if bytes.len() <= 4 {
            bytes.resize(4, 0);
            directory.extend_from_slice(&bytes);
        } else {
            directory.extend_from_slice(&values_at.to_le_bytes());
            bytes.resize(bytes.len().next_multiple_of(2), 0);
            values_at += u32::try_from(bytes.len()).map_err(|_| Error::invalid("an EXIF value is too long"))?;
            values.extend(bytes);
        }
    }
    directory.extend_from_slice(&0u32.to_le_bytes());
    directory.extend(values);
    Ok(directory)
}

/// The TIFF block of EXIF with these entries (tag number and value each) in its first directory, in its
/// EXIF directory and in its GPS directory, as a camera writes it: little-endian. A directory without
/// entries is not there.
pub fn exif_directories(
    first: &[(u16, ExifValue)],
    exif: &[(u16, ExifValue)],
    gps: &[(u16, ExifValue)],
) -> Result<Vec<u8>> {
    // The first directory points at the others, which follow it in this order. Its entries for them are
    // empty at first, and become a LONG with the place once the place is known.
    let mut entries = first.to_vec();
    for (tag, entries_there) in [(0x8769, exif), (0x8825, gps)] {
        if !entries_there.is_empty() {
            entries.push((tag, ExifValue::Ratios(&[])));
        }
    }
    let long = |directory: &mut Vec<u8>, tag: u16, place: u32| {
        // The entry of the tag: 2 bytes of count, then 12 per entry in the order of the tags.
        let entries = usize::from(u16::from_le_bytes([directory[0], directory[1]]));
        for at in (2..2 + 12 * entries).step_by(12) {
            if directory[at..at + 2] == tag.to_le_bytes() {
                directory[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
                directory[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
                directory[at + 8..at + 12].copy_from_slice(&place.to_le_bytes());
            }
        }
    };
    let mut block = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    let mut directory = tiff_directory(8, &entries)?;
    let exif_at = 8 + u32::try_from(directory.len()).map_err(|_| Error::invalid("too much EXIF"))?;
    let exif_directory = tiff_directory(exif_at, exif)?;
    let gps_at = exif_at
        + match exif.is_empty() {
            true => 0,
            false => u32::try_from(exif_directory.len()).map_err(|_| Error::invalid("too much EXIF"))?,
        };
    long(&mut directory, 0x8769, exif_at);
    long(&mut directory, 0x8825, gps_at);
    block.extend(directory);
    if !exif.is_empty() {
        block.extend(exif_directory);
    }
    if !gps.is_empty() {
        block.extend(tiff_directory(gps_at, gps)?);
    }
    Ok(block)
}

/// An APP1 EXIF segment with [`exif_texts`].
pub fn exif_texts_segment(texts: &[(u16, &str)]) -> Result<Vec<u8>> {
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(exif_texts(texts)?);
    segment(0xe1, &payload)
}

/// The tag numbers of EXIF's dates: when the photo was taken, when it was digitized, and the
/// fractions of a second of the two.
pub const DATE_TIME_ORIGINAL: u16 = 0x9003;
pub const CREATE_DATE: u16 = 0x9004;
pub const SUB_SEC_TIME_ORIGINAL: u16 = 0x9291;
pub const SUB_SEC_TIME_DIGITIZED: u16 = 0x9292;

/// An APP1 EXIF segment whose EXIF directory holds a maker note with the given bytes (more than
/// four), as a camera writes it: a little-endian TIFF block; the note starts 44 bytes into it.
pub fn exif_maker_note_segment(note: &[u8]) -> Result<Vec<u8>> {
    let length = u32::try_from(note.len())
        .ok()
        .filter(|length| *length > 4)
        .ok_or_else(|| Error::invalid("a maker note here has more than four bytes"))?;
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    // The first directory points at the EXIF directory (at 26), which holds the note (at 44).
    for (tag, kind, count, value) in [(0x8769u16, 4u16, 1u32, 26u32), (0x927c, 7, length, 44)] {
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&count.to_le_bytes());
        tiff.extend_from_slice(&value.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
    }
    tiff.extend_from_slice(note);
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    segment(0xe1, &payload)
}

/// An APP2 segment with a multi-picture index (MPF, CIPA DC-007) of the given images, the first
/// image first: per image its attributes, its length, and its place counted from the index's
/// own header (the byte after "MPF\0"; 0 for the first image). `little` chooses the byte order.
pub fn mpf_segment(images: &[(u32, u32, u32)], little: bool) -> Result<Vec<u8>> {
    let count = u32::try_from(images.len()).map_err(|_| Error::invalid("too many images for an index"))?;
    let u16_bytes = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let u32_bytes = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let mut payload = b"MPF\0".to_vec();
    payload.extend_from_slice(if little { b"II\x2a\x00" } else { b"MM\x00\x2a" });
    payload.extend_from_slice(&u32_bytes(8));
    // The index directory: the version, the number of images, and where the entries are (after
    // the directory: 8 + 2 + 3 × 12 + 4).
    payload.extend_from_slice(&u16_bytes(3));
    for (tag, kind, n, value) in [
        (0xb000u16, 7u16, 4u32, *b"0100"),
        (0xb001, 4, 1, u32_bytes(count)),
        (0xb002, 7, 16 * count, u32_bytes(50)),
    ] {
        payload.extend_from_slice(&u16_bytes(tag));
        payload.extend_from_slice(&u16_bytes(kind));
        payload.extend_from_slice(&u32_bytes(n));
        payload.extend_from_slice(&value);
    }
    payload.extend_from_slice(&u32_bytes(0));
    for (attributes, length, place) in images {
        payload.extend_from_slice(&u32_bytes(*attributes));
        payload.extend_from_slice(&u32_bytes(*length));
        payload.extend_from_slice(&u32_bytes(*place));
        payload.extend_from_slice(&[0; 4]);
    }
    segment(0xe2, &payload)
}

/// A file of several pictures as a camera writes it: the image of `spec`, whose extra segments
/// get a multi-picture index as number `index_at`, then the `further` images back to back, then
/// `spec.trailer`. The index leads to every further image.
pub fn multi_picture(spec: &JpegSpec, index_at: usize, further: &[Vec<u8>], little: bool) -> Result<Vec<u8>> {
    let too_large = |_| Error::invalid("the file is too large for an index");
    if index_at > spec.segments.len() {
        return Err(Error::invalid("the index's place is behind the last extra segment"));
    }
    let lengths: Vec<u32> = further
        .iter()
        .map(|image| u32::try_from(image.len()).map_err(too_large))
        .collect::<Result<_>>()?;
    // The first image is a "baseline primary image", each further one a large preview.
    let build = |first_length: u32, places: &[u32]| -> Result<Vec<u8>> {
        let mut images = vec![(0x0003_0000, first_length, 0)];
        let previews = lengths.iter().zip(places);
        images.extend(previews.map(|(length, place)| (0x0001_0001, *length, *place)));
        let mut first = JpegSpec {
            trailer: Vec::new(),
            ..spec.clone()
        };
        first.segments.insert(index_at, mpf_segment(&images, little)?);
        jpeg(&first)
    };
    // The index's length does not depend on what it records, so the first image's length is
    // known from a first pass.
    let first_length = build(0, &vec![0; further.len()])?.len();
    let before: usize = spec.segments.iter().take(index_at).map(Vec::len).sum();
    let header = 2 + if spec.jfif { 18 } else { 0 } + before + 8;
    let mut places = Vec::new();
    let mut at = first_length - header;
    for image in further {
        places.push(u32::try_from(at).map_err(too_large)?);
        at += image.len();
    }
    let mut out = build(u32::try_from(first_length).map_err(too_large)?, &places)?;
    for image in further {
        out.extend_from_slice(image);
    }
    out.extend_from_slice(&spec.trailer);
    Ok(out)
}

/// A Samsung trailer with the given blocks (a type, a name, the data), as Samsung's phones
/// write it at the very end of a photo: the blocks, then the directory that finds each block by
/// its distance from the directory, the directory's length, and `SEFT`.
pub fn samsung_trailer(blocks: &[(u16, &str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut placed = Vec::new();
    for (kind, name, data) in blocks {
        let start = out.len();
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        placed.push((*kind, start, out.len() - start));
    }
    let directory = out.len();
    out.extend_from_slice(b"SEFH");
    out.extend_from_slice(&107u32.to_le_bytes());
    out.extend_from_slice(&(placed.len() as u32).to_le_bytes());
    for (kind, start, length) in placed {
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&((directory - start) as u32).to_le_bytes());
        out.extend_from_slice(&(length as u32).to_le_bytes());
    }
    out.extend_from_slice(&((out.len() - directory) as u32).to_le_bytes());
    out.extend_from_slice(b"SEFT");
    out
}

/// An APP6 "GoPro" segment as a GoPro camera writes it: its settings as a GPMF stream, here one
/// device container with an ID and a name.
pub fn gopro_segment(name: &str) -> Result<Vec<u8>> {
    let length = u16::try_from(name.len()).map_err(|_| Error::invalid("the name is too long"))?;
    let mut device = b"DVIDL\x04\x00\x01\x00\x00\x00\x01DVNMc\x01".to_vec();
    device.extend_from_slice(&length.to_be_bytes());
    device.extend_from_slice(name.as_bytes());
    device.resize(device.len().next_multiple_of(4), 0);
    let mut payload = b"GoPro\0DEVC\x00\x01".to_vec();
    payload.extend_from_slice(&(device.len() as u16).to_be_bytes());
    payload.extend(device);
    segment(0xe6, &payload)
}

/// The content of an APP4 segment as Samsung's phones write it: the image processor's data about the
/// shot, with a block for the exposure and a large one, and then blocks that Samsung's software
/// names. Every number in the blocks is `filler`.
pub fn samsung_camera_block(filler: u32) -> Vec<u8> {
    let words = |count: usize| filler.to_le_bytes().repeat(count);
    let block = |mark: u32, count: usize| {
        let length = (count as u32 + 1) * 4;
        [&length.to_le_bytes()[..], &mark.to_le_bytes(), &words(count)].concat()
    };
    let mut out = words(42);
    out.extend(block(0xae00_0107, 99));
    out.extend(words(17));
    out.extend(block(0xfcfc_fcfc, 300));
    out.extend(words(1));
    out.extend_from_slice(b"ssois\0\0\0\x10\0\0\0optics of a shotssuniqueid\0\0\0\0");
    out
}

/// One Photoshop image resource block (`8BIM`, the ID, an empty name, the data padded to even).
pub fn photoshop_resource(id: u16, data: &[u8]) -> Result<Vec<u8>> {
    let length = u32::try_from(data.len()).map_err(|_| Error::invalid("a Photoshop resource is too large"))?;
    let mut out = b"8BIM".to_vec();
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    Ok(out)
}

// Annex K of the JPEG standard: the usual luminance tables.
const DC_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14,
    0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09,
    0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a,
    0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65,
    0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
    0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
    0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
    0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
    0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];
// For progressive AC scans of all-zero blocks: the fifteen end-of-band run symbols, four bits each.
const EOB_BITS: [u8; 16] = [0, 0, 0, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const EOB_VALS: [u8; 15] = [
    0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0,
];

/// Canonical Huffman codes of a table: `(code, length)` per symbol value.
struct Codes([(u16, u8); 256]);

impl Codes {
    fn new(bits: &[u8; 16], vals: &[u8]) -> Codes {
        let mut codes = [(0u16, 0u8); 256];
        let mut code = 0u16;
        let mut symbols = vals.iter();
        for (length, count) in (1u8..).zip(bits.iter()) {
            for _ in 0..*count {
                if let Some(symbol) = symbols.next() {
                    if let Some(slot) = codes.get_mut(usize::from(*symbol)) {
                        *slot = (code, length);
                    }
                    code = code.wrapping_add(1);
                }
            }
            code <<= 1;
        }
        Codes(codes)
    }

    fn of(&self, symbol: u8) -> (u16, u8) {
        self.0.get(usize::from(symbol)).copied().unwrap_or((0, 0))
    }
}

/// Writes entropy-coded bits, most significant first, with the `FF 00` byte stuffing.
#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    used: u8,
}

impl BitWriter {
    fn put(&mut self, value: u16, length: u8) {
        for i in (0..length).rev() {
            self.acc = (self.acc << 1) | u32::from((value >> i) & 1);
            self.used += 1;
            if self.used == 8 {
                self.push_byte();
            }
        }
    }

    fn push_byte(&mut self) {
        let byte = (self.acc & 0xff) as u8;
        self.out.push(byte);
        if byte == 0xff {
            self.out.push(0);
        }
        self.acc = 0;
        self.used = 0;
    }

    /// Pads the last byte with one-bits, as the standard requires before a marker.
    fn align(&mut self) {
        while self.used != 0 {
            self.put(1, 1);
        }
    }

    fn dc(&mut self, codes: &Codes, diff: i32) {
        let category = (32 - diff.unsigned_abs().leading_zeros()) as u8;
        let (code, length) = codes.of(category);
        self.put(code, length);
        if category > 0 {
            let mask = (1i32 << category) - 1;
            let bits = if diff < 0 { (diff - 1) & mask } else { diff & mask };
            self.put(bits as u16, category);
        }
    }

    fn restart(&mut self, number: &mut u8) {
        self.align();
        self.out.extend_from_slice(&[0xff, 0xd0 + (*number & 7)]);
        *number = number.wrapping_add(1);
    }
}

struct Picture {
    blocks_wide: u32,
    blocks_high: u32,
    seed: u32,
}

impl Picture {
    fn blocks(&self) -> u32 {
        self.blocks_wide * self.blocks_high
    }

    /// The quantised DC value (level minus 128) of component `c` in block `index`: a diagonal
    /// brightness ramp, tinted by the seed, with one darker square whose place depends on the seed.
    fn dc(&self, c: usize, index: u32) -> i32 {
        let bx = index % self.blocks_wide;
        let by = index / self.blocks_wide;
        let level = match c {
            0 => {
                let ramp = (bx * 255 / self.blocks_wide.max(2).saturating_sub(1)
                    + by * 255 / self.blocks_high.max(2).saturating_sub(1))
                    * 150
                    / 510;
                let spot_x = self.seed.wrapping_mul(7) % self.blocks_wide;
                let spot_y = self.seed.wrapping_mul(13) % self.blocks_high;
                if bx.abs_diff(spot_x) <= 1 && by.abs_diff(spot_y) <= 1 {
                    30
                } else {
                    70 + ramp
                }
            }
            1 => 28 + self.seed.wrapping_mul(37) % 200,
            _ => 28 + self.seed.wrapping_mul(91) % 200,
        };
        level.min(255) as i32 - 128
    }
}

fn start_of_scan(out: &mut Vec<u8>, components: &[u8], spectral: (u8, u8)) {
    out.extend_from_slice(&[0xff, 0xda, 0, (6 + 2 * components.len()) as u8, components.len() as u8]);
    for id in components {
        out.extend_from_slice(&[*id, 0x00]);
    }
    out.extend_from_slice(&[spectral.0, spectral.1, 0x00]);
}

fn huffman_table(out: &mut Vec<u8>, class_and_id: u8, bits: &[u8; 16], vals: &[u8]) {
    out.extend_from_slice(&[0xff, 0xc4]);
    out.extend_from_slice(&((19 + vals.len()) as u16).to_be_bytes());
    out.push(class_and_id);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

/// A complete JPEG file for `spec`. Width and height must be at least 1.
pub fn jpeg(spec: &JpegSpec) -> Result<Vec<u8>> {
    if spec.width == 0 || spec.height == 0 {
        return Err(Error::invalid(
            "a synthetic JPEG needs a width and a height of at least 1",
        ));
    }
    let picture = Picture {
        blocks_wide: u32::from(spec.width).div_ceil(8),
        blocks_high: u32::from(spec.height).div_ceil(8),
        seed: spec.seed,
    };
    let progressive = spec.coding == Coding::Progressive;
    let restart_interval = if progressive {
        0
    } else {
        u32::from(spec.restart_interval)
    };

    let mut out = vec![0xff, 0xd8];
    if spec.jfif {
        out.extend_from_slice(&segment(0xe0, b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00")?);
    }
    for extra in &spec.segments {
        out.extend_from_slice(extra);
    }
    // One quantisation table for all components: 8 for DC (so a level step is one DC unit).
    let mut dqt = vec![0u8; 65];
    dqt[1] = 8;
    for q in dqt.iter_mut().skip(2) {
        *q = 16;
    }
    out.extend_from_slice(&segment(0xdb, &dqt)?);
    let mut frame = vec![8];
    frame.extend_from_slice(&spec.height.to_be_bytes());
    frame.extend_from_slice(&spec.width.to_be_bytes());
    frame.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    out.extend_from_slice(&segment(if progressive { 0xc2 } else { 0xc0 }, &frame)?);
    huffman_table(&mut out, 0x00, &DC_BITS, &DC_VALS);
    if progressive {
        huffman_table(&mut out, 0x10, &EOB_BITS, &EOB_VALS);
    } else {
        huffman_table(&mut out, 0x10, &AC_BITS, &AC_VALS);
    }
    if restart_interval > 0 {
        out.extend_from_slice(&segment(0xdd, &spec.restart_interval.to_be_bytes())?);
    }

    let dc_codes = Codes::new(&DC_BITS, &DC_VALS);
    let ac_codes = Codes::new(&AC_BITS, &AC_VALS);
    let (end_of_block, end_of_block_bits) = ac_codes.of(0x00);
    let total = picture.blocks();
    // The scans: each is a list of the components coded together.
    let scans: Vec<Vec<usize>> = match spec.coding {
        Coding::Baseline | Coding::Progressive => vec![vec![0, 1, 2]],
        Coding::BaselineMultiScan => vec![vec![0], vec![1], vec![2]],
    };
    for scan in &scans {
        let ids: Vec<u8> = scan.iter().map(|c| *c as u8 + 1).collect();
        start_of_scan(&mut out, &ids, if progressive { (0, 0) } else { (0, 63) });
        let mut bits = BitWriter::default();
        let mut predicted = [0i32; 3];
        let mut restart_number = 0u8;
        for index in 0..total {
            for c in scan {
                let dc = picture.dc(*c, index);
                bits.dc(&dc_codes, dc - predicted[*c]);
                predicted[*c] = dc;
                if !progressive {
                    bits.put(end_of_block, end_of_block_bits);
                }
            }
            if restart_interval > 0 && (index + 1) % restart_interval == 0 && index + 1 < total {
                bits.restart(&mut restart_number);
                predicted = [0; 3];
            }
        }
        bits.align();
        out.extend_from_slice(&bits.out);
    }
    if progressive {
        // The AC coefficients of every block are zero: one end-of-band run per scan says so.
        let run_codes = Codes::new(&EOB_BITS, &EOB_VALS);
        for id in 1u8..=3 {
            start_of_scan(&mut out, &[id], (1, 63));
            let mut bits = BitWriter::default();
            let mut left = total;
            while left > 0 {
                let run = left.min(32767);
                let exponent = (31 - run.leading_zeros()) as u8;
                let (code, length) = run_codes.of(exponent << 4);
                bits.put(code, length);
                bits.put((run - (1 << exponent)) as u16, exponent);
                left -= run;
            }
            bits.align();
            out.extend_from_slice(&bits.out);
        }
    }
    out.extend_from_slice(&[0xff, 0xd9]);
    out.extend_from_slice(&spec.trailer);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// PNG

/// What to generate as a PNG: a picture in eight bits of red, green and blue.
#[derive(Debug, Clone)]
pub struct PngSpec {
    pub width: u32,
    pub height: u32,
    /// Different seeds give visibly different pictures.
    pub seed: u32,
    /// In how many chunks the image data is.
    pub data_chunks: usize,
    /// Complete chunks (from [`png_chunk`]) between the header and the image data, in this order.
    pub chunks: Vec<Vec<u8>>,
    /// Complete chunks behind the image data.
    pub behind: Vec<Vec<u8>>,
    /// Bytes after the last chunk.
    pub trailer: Vec<u8>,
}

impl Default for PngSpec {
    fn default() -> PngSpec {
        PngSpec {
            width: 64,
            height: 48,
            seed: 1,
            data_chunks: 1,
            chunks: Vec::new(),
            behind: Vec::new(),
            trailer: Vec::new(),
        }
    }
}

/// One chunk: the length, the type, the data and the checksum.
pub fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Result<Vec<u8>> {
    let length = u32::try_from(data.len()).map_err(|_| Error::invalid("a PNG chunk is too large"))?;
    let mut crc = flate2::Crc::new();
    crc.update(kind);
    crc.update(data);
    Ok([&length.to_be_bytes(), &kind[..], data, &crc.sum().to_be_bytes()].concat())
}

fn deflated(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let finished = encoder.write_all(data).and_then(|()| encoder.finish());
    finished.map_err(|e| Error::internal(format!("compressing in memory failed: {e}")))
}

/// A text chunk with a plain text (`tEXt`).
pub fn png_text_chunk(keyword: &str, text: &[u8]) -> Result<Vec<u8>> {
    png_chunk(b"tEXt", &[keyword.as_bytes(), &[0], text].concat())
}

/// A text chunk with a compressed text (`zTXt`).
pub fn png_compressed_text_chunk(keyword: &str, text: &[u8]) -> Result<Vec<u8>> {
    png_chunk(b"zTXt", &[keyword.as_bytes(), &[0, 0], &deflated(text)?].concat())
}

/// A text chunk with a text in UTF-8 (`iTXt`), compressed or not.
pub fn png_international_text_chunk(
    keyword: &str,
    (language, translated): (&str, &str),
    text: &[u8],
    compressed: bool,
) -> Result<Vec<u8>> {
    let text = if compressed { deflated(text)? } else { text.to_vec() };
    let head = [keyword.as_bytes(), &[0, u8::from(compressed), 0]].concat();
    let fields = [language.as_bytes(), &[0], translated.as_bytes(), &[0]].concat();
    png_chunk(b"iTXt", &[head, fields, text].concat())
}

/// The chunk with an XMP packet, as the XMP specification has it.
pub fn png_xmp_chunk(packet: &str) -> Result<Vec<u8>> {
    png_international_text_chunk("XML:com.adobe.xmp", ("", ""), packet.as_bytes(), false)
}

/// The text of a raw profile, as ImageMagick and ExifTool write it.
pub fn png_raw_profile(name: &str, data: &[u8]) -> Vec<u8> {
    let digits = crate::model::hex(data).into_bytes();
    let mut text = format!("\n{name}\n{:8}", data.len()).into_bytes();
    for line in digits.chunks(72) {
        text.push(b'\n');
        text.extend_from_slice(line);
    }
    text.push(b'\n');
    text
}

/// The chunk with these IPTC keywords, as ExifTool and FPT write them: a list of image resources in a
/// compressed raw profile.
pub fn png_iptc_chunk(keywords: &[&str]) -> Result<Vec<u8>> {
    let segment = iptc_segment(keywords)?;
    let list = segment.get(4 + b"Photoshop 3.0\0".len()..).unwrap_or(&[]);
    png_compressed_text_chunk("Raw profile type iptc", &png_raw_profile("IPTC profile", list))
}

/// Makes the PNG.
pub fn png(spec: &PngSpec) -> Result<Vec<u8>> {
    let mut header = [spec.width.to_be_bytes(), spec.height.to_be_bytes()].concat();
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut rows = Vec::new();
    for y in 0..spec.height {
        rows.push(0);
        for x in 0..spec.width {
            // Blocks of 8 by 8 pixels of one colour, as in the JPEGs.
            let (column, row) = (x / 8, y / 8);
            let value = |channel: u32| (column * 37 + row * 59 + channel * 83 + spec.seed * 101) % 256;
            rows.extend([0, 1, 2].map(|channel| u8::try_from(value(channel)).unwrap_or(0)));
        }
    }
    let data = deflated(&rows)?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend(png_chunk(b"IHDR", &header)?);
    out.extend(spec.chunks.iter().flatten());
    for part in data.chunks(data.len().div_ceil(spec.data_chunks.max(1))) {
        out.extend(png_chunk(b"IDAT", part)?);
    }
    out.extend(spec.behind.iter().flatten());
    out.extend(png_chunk(b"IEND", &[])?);
    out.extend_from_slice(&spec.trailer);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// HEIC

/// A box of a HEIC.
fn heic_box(kind: &[u8; 4], content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    // What is made here has some hundred bytes.
    let length = u32::try_from(content.len() + 8).unwrap_or(u32::MAX);
    [&length.to_be_bytes(), &kind[..], &content].concat()
}

/// A HEIC with one picture and, if there is one, its XMP packet. The picture is said to be coded with HEVC and is a
/// few bytes that are not: no decoder shows it, and everything else is about the file around the picture.
pub fn heic(packet: Option<&str>) -> Vec<u8> {
    heic_of(&HeicSpec {
        packet,
        ..HeicSpec::default()
    })
}

/// A picture coded with HEVC (Main profile, 8 bits, 4:2:0), as a decoder of the system takes it: the content of its
/// `hvcC` box and the picture's units, each behind its length.
#[derive(Debug)]
pub struct Hevc {
    pub width: u32,
    pub height: u32,
    pub configuration: &'static [u8],
    pub data: &'static [u8],
}

/// 128 × 96 pixels in four quarters: red and green above, blue and white below, so that a turn or a mirror shows.
/// Made by x265 (through ffmpeg 8.0.1, quantiser 4) from those colours: (230, 30, 30), (30, 200, 30),
/// (30, 30, 230) and (240, 240, 240); libheif decodes them within 2 of each.
pub const HEVC_QUARTERS: Hevc = Hevc {
    width: 128,
    height: 96,
    configuration: &[
        0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1e, 0xf0, 0x00, 0xfc, 0xfd, 0xf8,
        0xf8, 0x00, 0x00, 0x0f, 0x03, 0xa0, 0x00, 0x01, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60,
        0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0xa1, 0x00,
        0x01, 0x00, 0x28, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x10, 0x20, 0x61, 0x65, 0x95, 0x9a, 0x49, 0x32, 0xb9, 0xa0, 0x20, 0x00, 0x00, 0x03,
        0x00, 0x20, 0x00, 0x00, 0x03, 0x03, 0x21, 0xa2, 0x00, 0x01, 0x00, 0x06, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12,
    ],
    data: &[
        0x00, 0x00, 0x01, 0x9d, 0x28, 0x01, 0xaf, 0x06, 0x78, 0x61, 0x66, 0xd5, 0x7f, 0x46, 0x9f, 0xff, 0xff, 0xe4,
        0x61, 0xbe, 0x87, 0xf9, 0xd6, 0x6e, 0x02, 0x84, 0xdd, 0xc0, 0x73, 0x3d, 0xd7, 0x1a, 0x67, 0x85, 0x5a, 0x9b,
        0x07, 0x5d, 0xcf, 0x2f, 0x26, 0xa4, 0x35, 0x2b, 0xa5, 0x61, 0xf8, 0x6a, 0x26, 0x43, 0x71, 0x7b, 0x5a, 0xe5,
        0x66, 0xee, 0x76, 0x8e, 0x7f, 0x6f, 0xad, 0x42, 0x74, 0x83, 0x5d, 0x63, 0xd5, 0x99, 0x9f, 0x4f, 0x26, 0x81,
        0xd9, 0xea, 0xbb, 0xd7, 0xd1, 0x49, 0x91, 0xbe, 0x32, 0x57, 0x12, 0xc9, 0xc1, 0x81, 0xb1, 0x13, 0x20, 0x4a,
        0x2c, 0xaf, 0x6f, 0x2a, 0xff, 0x0f, 0xc7, 0xa8, 0x71, 0x4c, 0xe6, 0xac, 0xbb, 0x28, 0xcb, 0xa8, 0xae, 0xc8,
        0x07, 0xa7, 0x3b, 0xbf, 0xf5, 0xc0, 0xa6, 0xe9, 0x87, 0x2f, 0x3e, 0x67, 0xd2, 0x9b, 0x5e, 0xa7, 0x95, 0x0c,
        0x50, 0xf1, 0x0b, 0x88, 0x84, 0x19, 0xe2, 0x85, 0x1e, 0x52, 0x5f, 0x49, 0x2b, 0x80, 0x4c, 0xbe, 0x86, 0x8e,
        0x17, 0xfe, 0xf4, 0x72, 0xab, 0xe2, 0x4a, 0xfb, 0x23, 0x77, 0x6e, 0x86, 0xac, 0x38, 0xef, 0xa6, 0xc8, 0x8f,
        0xfe, 0x0e, 0xa1, 0x66, 0xd3, 0xd9, 0xc1, 0x39, 0x99, 0xfe, 0x68, 0x18, 0x84, 0x14, 0xb7, 0x65, 0x33, 0xbf,
        0x99, 0xec, 0x1c, 0x62, 0xf4, 0x3e, 0x43, 0xc6, 0xce, 0xe5, 0x4a, 0x35, 0x1f, 0x5f, 0x1b, 0xef, 0x3f, 0x69,
        0x4a, 0x5a, 0xab, 0x2f, 0x67, 0x80, 0x84, 0xb0, 0x8f, 0x1f, 0x7d, 0xfd, 0xa4, 0x61, 0xa0, 0x13, 0x37, 0x6c,
        0x0c, 0x77, 0x9a, 0x2e, 0xef, 0xf5, 0x0c, 0xc3, 0x8b, 0xc3, 0xcf, 0x9b, 0x7d, 0x3c, 0xb9, 0xcd, 0x4f, 0x68,
        0x07, 0x8c, 0x78, 0xd5, 0x3b, 0x6d, 0xa8, 0x2a, 0xef, 0xe4, 0xfd, 0xce, 0x0f, 0x2a, 0x64, 0x9f, 0x88, 0xc3,
        0x58, 0x06, 0xfd, 0x94, 0xfb, 0x8a, 0x1f, 0xce, 0xbe, 0x08, 0x54, 0x9f, 0x30, 0x71, 0x3a, 0x9f, 0x43, 0xae,
        0xd1, 0x46, 0x93, 0x0d, 0xe3, 0x6c, 0x06, 0xcb, 0x70, 0x15, 0x78, 0x00, 0x7e, 0x0a, 0x66, 0xec, 0xd9, 0x77,
        0xab, 0xc2, 0xb1, 0x93, 0x0e, 0xd3, 0x11, 0x06, 0x64, 0x40, 0x0a, 0x67, 0x03, 0x29, 0x4a, 0x90, 0x3c, 0x54,
        0x60, 0x4b, 0xee, 0x8e, 0x8c, 0x46, 0x3a, 0xf0, 0xba, 0x60, 0x0e, 0x7e, 0x1e, 0x80, 0x5c, 0xb2, 0x94, 0xac,
        0x3b, 0x99, 0x03, 0x09, 0xb4, 0x84, 0x68, 0x20, 0x06, 0x22, 0xa9, 0x02, 0x9b, 0x33, 0x84, 0x83, 0xc8, 0xf3,
        0x9e, 0xb8, 0xbc, 0x5d, 0x4a, 0x15, 0xe2, 0xe8, 0x00, 0x65, 0x65, 0xe8, 0x22, 0xa5, 0x1a, 0x87, 0xb7, 0xb4,
        0x99, 0x96, 0x97, 0xbf, 0xb2, 0xe5, 0x00, 0x93, 0xda, 0xf8, 0xbd, 0x3a, 0x2e, 0xd8, 0x41, 0xed, 0xd8, 0xd1,
        0x63, 0xe7, 0x91, 0xfd, 0x31, 0x80, 0x0e, 0xbe, 0xc1, 0x5f, 0xcf, 0x98, 0x41, 0xa1, 0xda, 0x84, 0x7c, 0x66,
        0xa4, 0x08, 0x75, 0x00, 0x33, 0x1a, 0x5f, 0x10, 0x70, 0xc9, 0x8b, 0xcb, 0x3e, 0xf8, 0xc0, 0xad, 0x5f, 0x11,
        0xad, 0x83, 0xb8,
    ],
};

/// The thumbnail of [`HEVC_QUARTERS`], 64 × 48, made in the same way, with yellow (240, 220, 20) where that has white:
/// what is shown says which of the two it is.
pub const HEVC_QUARTERS_THUMBNAIL: Hevc = Hevc {
    width: 64,
    height: 48,
    configuration: &[
        0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1e, 0xf0, 0x00, 0xfc, 0xfd, 0xf8,
        0xf8, 0x00, 0x00, 0x0f, 0x03, 0xa0, 0x00, 0x01, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60,
        0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0xa1, 0x00,
        0x01, 0x00, 0x28, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x20, 0x83, 0x16, 0x59, 0x59, 0xae, 0x4c, 0xae, 0x68, 0x08, 0x00, 0x00, 0x03, 0x00,
        0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0xa2, 0x00, 0x01, 0x00, 0x06, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12,
    ],
    data: &[
        0x00, 0x00, 0x01, 0x04, 0x28, 0x01, 0xaf, 0x06, 0x78, 0x61, 0x66, 0x17, 0xf6, 0x8d, 0xff, 0xff, 0xfb, 0xca,
        0x7f, 0x90, 0xfc, 0x59, 0x0a, 0x02, 0xfe, 0x8e, 0x51, 0xf8, 0x07, 0x79, 0x06, 0xb3, 0x3a, 0xee, 0x79, 0x79,
        0x51, 0x65, 0x9e, 0x17, 0xfc, 0x9c, 0x6a, 0x4a, 0x91, 0x2a, 0xa9, 0xd8, 0x46, 0xec, 0x64, 0x8b, 0xa2, 0x1f,
        0x73, 0xed, 0x8e, 0xb0, 0xdd, 0x6b, 0xe8, 0xa4, 0xc8, 0xdf, 0x19, 0x2b, 0x89, 0x64, 0xe0, 0xc0, 0xd8, 0x89,
        0x90, 0x28, 0xb4, 0x80, 0xf5, 0x84, 0x3d, 0xbc, 0xab, 0xfc, 0x3f, 0x1e, 0xa1, 0xc5, 0x33, 0x9a, 0xb2, 0xec,
        0xa3, 0x2e, 0xa3, 0x02, 0x3c, 0xc0, 0x43, 0x50, 0xda, 0x76, 0xe2, 0x54, 0xfc, 0xd6, 0xf2, 0x5c, 0x69, 0xa8,
        0x8c, 0x57, 0xd2, 0xc3, 0xde, 0xe6, 0x1f, 0xfc, 0xac, 0xe7, 0x78, 0xe0, 0xab, 0xfc, 0x6f, 0x5d, 0xf9, 0xe8,
        0x75, 0x13, 0xc3, 0x76, 0xd1, 0x03, 0x58, 0x63, 0x6c, 0x8e, 0x5f, 0x91, 0xaa, 0x51, 0x40, 0x7d, 0x21, 0x1f,
        0x81, 0x4a, 0x10, 0x19, 0xbf, 0xb1, 0xd1, 0xaf, 0x3e, 0xba, 0xed, 0xea, 0x0d, 0xff, 0xaa, 0x86, 0xb2, 0x5e,
        0x31, 0xff, 0x5b, 0x0b, 0x51, 0x37, 0xdc, 0x32, 0x01, 0xa8, 0xbe, 0x78, 0xf6, 0x17, 0xfa, 0x7e, 0x7a, 0xf2,
        0xa8, 0x99, 0xdc, 0xd7, 0x56, 0xfa, 0x65, 0xef, 0xa3, 0xc3, 0xce, 0x6e, 0xe9, 0xeb, 0xe5, 0x47, 0x73, 0x21,
        0x38, 0x00, 0xc5, 0x90, 0x52, 0xa0, 0x46, 0xa5, 0xb0, 0xe5, 0x07, 0xe9, 0xd2, 0xeb, 0xfe, 0xae, 0x56, 0xd8,
        0x91, 0x64, 0xff, 0x2e, 0xe3, 0xa5, 0xb9, 0xd9, 0xc3, 0xa1, 0xce, 0x3a, 0x2e, 0x45, 0xf9, 0x92, 0xcd, 0xfc,
        0x69, 0xaf, 0x3a, 0xbe, 0x1c, 0xbe, 0x30, 0x36, 0x84, 0x81, 0xd1, 0x52, 0x23, 0x05, 0x95, 0xd9, 0xf4, 0x3f,
        0x69, 0xb8, 0x54, 0x3b, 0x7c, 0xea, 0x42, 0xea, 0xd3, 0xb9, 0x83, 0x60,
    ],
};

/// A smaller thumbnail of [`HEVC_QUARTERS`], 32 × 24, made in the same way, with yellow where that has white. WIC gives
/// it as the thumbnail of a file, and then refuses to decode it (`80070057`; 24 is no multiple of 16), so it is the
/// picture that is shown then.
pub const HEVC_QUARTERS_SMALL: Hevc = Hevc {
    width: 32,
    height: 24,
    configuration: &[
        0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1e, 0xf0, 0x00, 0xfc, 0xfd, 0xf8,
        0xf8, 0x00, 0x00, 0x0f, 0x03, 0xa0, 0x00, 0x01, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60,
        0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0xa1, 0x00,
        0x01, 0x00, 0x27, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x42, 0x19, 0x65, 0x95, 0x9a, 0xaf, 0x2b, 0x9a, 0x02, 0x00, 0x00, 0x03, 0x00, 0x02,
        0x00, 0x00, 0x03, 0x00, 0x32, 0x10, 0xa2, 0x00, 0x01, 0x00, 0x06, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12,
    ],
    data: &[
        0x00, 0x00, 0x00, 0xc3, 0x28, 0x01, 0xaf, 0x06, 0x78, 0x8f, 0xfd, 0x09, 0xfd, 0x2a, 0x8c, 0x8f, 0x52, 0x23,
        0x44, 0x36, 0xed, 0x59, 0x4d, 0x92, 0x88, 0x6a, 0xef, 0x93, 0x1f, 0x23, 0xf9, 0xde, 0x0d, 0x8d, 0x9b, 0xdd,
        0xba, 0xfe, 0x5e, 0x67, 0x45, 0x83, 0xea, 0x7e, 0xe4, 0xc0, 0x2a, 0xc5, 0x4a, 0xa2, 0x14, 0xff, 0x3f, 0xb2,
        0x7f, 0xed, 0xb7, 0xfc, 0x93, 0x67, 0x33, 0xf9, 0x8f, 0x9f, 0xfe, 0x2b, 0xf7, 0xc1, 0x22, 0x8c, 0xdf, 0xe9,
        0xe4, 0x77, 0x7a, 0x86, 0x9e, 0x91, 0x48, 0x68, 0xc1, 0xfb, 0xdd, 0x3f, 0xff, 0xc1, 0xf8, 0xb9, 0x6f, 0x3e,
        0x08, 0x75, 0x19, 0xed, 0xcb, 0xc6, 0x98, 0x5b, 0xb5, 0xe2, 0xed, 0xf7, 0xa3, 0x89, 0xde, 0x6a, 0xfe, 0xe7,
        0xff, 0xbe, 0x7d, 0x75, 0x75, 0x6d, 0x31, 0xd7, 0xab, 0xce, 0xcd, 0x4d, 0x7b, 0x90, 0x6e, 0xec, 0x58, 0xff,
        0x54, 0xc2, 0x2a, 0xed, 0x26, 0xec, 0x8c, 0xc4, 0x80, 0xd7, 0x2a, 0x1b, 0x6c, 0x1f, 0xdd, 0x5f, 0xce, 0x3f,
        0xb8, 0x7d, 0x42, 0xe5, 0x01, 0x97, 0xa9, 0x4e, 0x75, 0x51, 0xa2, 0xee, 0xd9, 0x29, 0x3e, 0xdb, 0x7c, 0x79,
        0xc3, 0x3c, 0xfa, 0xe1, 0x9a, 0x34, 0x28, 0xe0, 0x10, 0xc4, 0x46, 0xca, 0x78, 0xd3, 0xee, 0x15, 0x79, 0xfb,
        0x49, 0x6d, 0x6a, 0x48, 0xe1, 0x4b, 0x82, 0x6f, 0x26, 0xbb, 0xe9, 0x3c, 0x05, 0xa1, 0x24, 0x35, 0xfd, 0x9f,
        0x80,
    ],
};

/// What a generated HEIC holds besides its picture ([`heic_of`]).
#[derive(Debug, Clone, Copy)]
pub struct HeicSpec<'a> {
    /// The XMP packet of the picture.
    pub packet: Option<&'a str>,
    /// The picture, really coded: a decoder of the system shows it. Without it the picture is a few bytes that are no
    /// picture, of the size that `size` says.
    pub coded: Option<&'a Hevc>,
    /// The size of the picture as its tables say (`ispe`).
    pub size: (u32, u32),
    /// The EXIF block of the picture: an APP1 segment of [`exif_segment`], from its marker on. Its JPEG thumbnail
    /// is what FastTagger shows of the HEIC where no decoder of the system shows its picture.
    pub exif: Option<&'a [u8]>,
}

impl Default for HeicSpec<'_> {
    fn default() -> Self {
        HeicSpec {
            packet: None,
            coded: None,
            size: (64, 64),
            exif: None,
        }
    }
}

/// A HEIC as [`heic`] makes it, with what `spec` says.
pub fn heic_of(spec: &HeicSpec<'_>) -> Vec<u8> {
    let picture = match spec.coded {
        Some(coded) => coded.data.to_vec(),
        None => (0..96u8).map(|n| n.wrapping_mul(37) | 1).collect(),
    };
    let mut items = vec![(1u16, picture)];
    items.extend(spec.packet.map(|text| (2, text.as_bytes().to_vec())));
    // An EXIF item starts with the place of the TIFF header behind the number that says it.
    let exif = spec
        .exif
        .map(|segment| [&6u32.to_be_bytes(), segment.get(4..).unwrap_or_default()].concat());
    items.extend(exif.map(|data| (3, data)));
    let count = u16::try_from(items.len()).unwrap_or(0).to_be_bytes();
    let entries = items.iter().map(|(id, _)| match id {
        1 => heic_box(b"infe", &[&[2, 0, 0, 0], &id.to_be_bytes(), b"\0\0hvc1\0"]),
        3 => heic_box(b"infe", &[&[2, 0, 0, 1], &id.to_be_bytes(), b"\0\0Exif\0"]),
        _ => heic_box(
            b"infe",
            &[&[2, 0, 0, 1], &id.to_be_bytes(), b"\0\0mime\0application/rdf+xml\0"],
        ),
    });
    let entries: Vec<u8> = entries.flatten().collect();
    // Each of the other items describes the picture.
    let describes: Vec<u8> = items
        .iter()
        .filter(|(id, _)| *id != 1)
        .flat_map(|(id, _)| heic_box(b"cdsc", &[&id.to_be_bytes(), &[0, 1, 0, 1]]))
        .collect();
    let size = [spec.size.0.to_be_bytes(), spec.size.1.to_be_bytes()].concat();
    let extent = heic_box(b"ispe", &[&[0; 4], &size]);
    // The picture has its size, and the configuration of its decoder where it is coded (which is essential).
    let (properties, uses) = match spec.coded {
        Some(coded) => (
            heic_box(b"ipco", &[&extent, &heic_box(b"hvcC", &[coded.configuration])]),
            heic_box(b"ipma", &[&[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 2, 1, 0x82]]),
        ),
        None => (
            heic_box(b"ipco", &[&extent]),
            heic_box(b"ipma", &[&[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1]]),
        ),
    };
    // The places are those of a file whose tables are as long as these.
    let tables = |start: usize| {
        let mut at = start;
        let mut places = Vec::new();
        for (id, data) in &items {
            let place = u32::try_from(at).unwrap_or(u32::MAX).to_be_bytes();
            let length = u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes();
            places.extend([&id.to_be_bytes()[..], &[0, 0, 0, 1], &place, &length].concat());
            at += data.len();
        }
        let parts = [
            heic_box(b"hdlr", &[&[0; 8], b"pict", &[0; 13]]),
            heic_box(b"pitm", &[&[0, 0, 0, 0, 0, 1]]),
            heic_box(b"iinf", &[&[0; 4], &count, &entries]),
            match describes.is_empty() {
                false => heic_box(b"iref", &[&[0; 4], &describes]),
                true => Vec::new(),
            },
            heic_box(b"iprp", &[&properties, &uses]),
            heic_box(b"iloc", &[&[0, 0, 0, 0, 0x44, 0], &count, &places]),
        ];
        heic_box(b"meta", &[&[0; 4], &parts.concat()])
    };
    let start = heic_box(b"ftyp", &[b"heic\0\0\0\0mif1heic"]);
    let tables = tables(start.len() + tables(0).len() + 8);
    let data: Vec<u8> = items.into_iter().flat_map(|(_, data)| data).collect();
    [start, tables, heic_box(b"mdat", &[&data])].concat()
}

/// Writes `count` small JPEGs named `IMG_00001.jpg`, `IMG_00002.jpg`, … into `dir` and returns
/// their paths in that order. Every `with_keywords_every`-th file (0 for none) gets an XMP
/// packet with two flat keywords.
pub fn write_folder(dir: &std::path::Path, count: u32, with_keywords_every: u32) -> Result<Vec<std::path::PathBuf>> {
    let mut paths = Vec::with_capacity(count as usize);
    for i in 1..=count {
        let mut spec = JpegSpec {
            seed: i,
            ..JpegSpec::default()
        };
        if with_keywords_every > 0 && i % with_keywords_every == 0 {
            let serial = format!("serial {i}");
            spec.segments.push(xmp_segment(&xmp_packet(&["synthetic", &serial]))?);
        }
        let path = dir.join(format!("IMG_{i:05}.jpg"));
        std::fs::write(&path, jpeg(&spec)?).map_err(|e| Error::io("writing a synthetic JPEG", &path, &e))?;
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_codes_match_the_standard_tables() {
        let dc = Codes::new(&DC_BITS, &DC_VALS);
        assert_eq!(dc.of(0), (0b00, 2));
        assert_eq!(dc.of(1), (0b010, 3));
        assert_eq!(dc.of(6), (0b1110, 4));
        assert_eq!(dc.of(11), (0b1_1111_1110, 9));
        let ac = Codes::new(&AC_BITS, &AC_VALS);
        assert_eq!(ac.of(0x00), (0b1010, 4));
        assert_eq!(ac.of(0xf0), (0b111_1111_1001, 11));
        assert_eq!(ac.of(0xfa), (0xfffe, 16));
    }

    #[test]
    fn a_file_starts_with_soi_and_ends_with_eoi_then_the_trailer() {
        for coding in [Coding::Baseline, Coding::BaselineMultiScan, Coding::Progressive] {
            let bytes = jpeg(&JpegSpec {
                coding,
                restart_interval: 5,
                trailer: b"TRAIL".to_vec(),
                ..JpegSpec::default()
            })
            .unwrap();
            assert_eq!(&bytes[..2], &[0xff, 0xd8]);
            assert_eq!(&bytes[bytes.len() - 7..], b"\xff\xd9TRAIL");
        }
    }

    #[test]
    fn entropy_data_never_holds_an_unstuffed_marker() {
        let bytes = jpeg(&JpegSpec {
            width: 200,
            height: 120,
            seed: 77,
            ..JpegSpec::default()
        })
        .unwrap();
        let sos = bytes.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
        let scan = &bytes[sos + 14..bytes.len() - 2];
        for pair in scan.windows(2) {
            if pair[0] == 0xff {
                assert_eq!(pair[1], 0x00, "an FF in entropy data must be followed by 00");
            }
        }
    }

    #[test]
    fn oversized_segments_and_empty_pictures_are_refused() {
        assert!(segment(0xe1, &vec![0u8; 65534]).is_err());
        assert!(segment(0xe1, &vec![0u8; 65533]).is_ok());
        assert!(
            jpeg(&JpegSpec {
                width: 0,
                ..JpegSpec::default()
            })
            .is_err()
        );
    }
}
