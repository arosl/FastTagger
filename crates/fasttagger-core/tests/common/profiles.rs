//! The synthetic file profiles of the tests, in one list: every kind of JPEG that a backend may
//! meet, made by code (SPEC.md §17.8). The shadow comparison (`shadow.rs`) runs
//! over all of them; the pipeline tests take their special files from here too. A profile's name
//! is the fixture that a rule of the comparison and `docs/CAPABILITIES.md` cite.

use super::{iptc, xmp};
use fasttagger_core::jpeg;
use fasttagger_core::model::RefusalCode;
use fasttagger_core::synth::{self, Coding, JpegSpec};

/// A file profile: its name and the bytes of a photo that has it.
pub struct Profile {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

/// A photo with data after the end of its image: the name, the file, and the further images
/// that its index lists.
pub type PhotoWithMore = (&'static str, Vec<u8>, Vec<Vec<u8>>);

/// A photo that no edit may change: the name, the file, why, and words of the reason.
pub type Unverifiable = (&'static str, Vec<u8>, RefusalCode, &'static str);

/// A small complete picture, as a camera stores a preview after the first image.
pub fn preview(seed: u32) -> Vec<u8> {
    synth::jpeg(&JpegSpec {
        width: 32,
        height: 24,
        seed,
        jfif: false,
        ..Default::default()
    })
    .unwrap()
}

pub fn spec_with(segments: Vec<Vec<u8>>, trailer: Vec<u8>) -> JpegSpec {
    JpegSpec {
        width: 96,
        height: 64,
        segments,
        trailer,
        ..Default::default()
    }
}

pub fn samsung_trailer() -> Vec<u8> {
    synth::samsung_trailer(&[
        (0x0a01, "Image_UTC_Data", b"1700000000000"),
        (0x0aa1, "MCC_Data", b"242"),
    ])
}

pub fn photo(segments: Vec<Vec<u8>>) -> Vec<u8> {
    synth::jpeg(&spec_with(segments, vec![])).unwrap()
}

fn coded(coding: Coding, restart_interval: u16) -> Vec<u8> {
    synth::jpeg(&JpegSpec {
        coding,
        restart_interval,
        ..spec_with(vec![xmp(&["old"])], vec![])
    })
    .unwrap()
}

/// An XMP segment with these descriptions (complete `rdf:Description` elements).
fn rdf(descriptions: &str) -> Vec<u8> {
    let text = format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         {descriptions}\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end='w'?>"
    );
    synth::xmp_segment(&text).unwrap()
}

/// An XMP segment with one description that holds these properties.
fn packet(properties: &str) -> Vec<u8> {
    rdf(&description(properties))
}

fn description(properties: &str) -> String {
    format!(
        "<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' \
         xmlns:lr='http://ns.adobe.com/lightroom/1.0/' xmlns:xmp='http://ns.adobe.com/xap/1.0/' \
         xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' \
         xmlns:mwg-rs='http://www.metadataworkinggroup.com/schemas/regions/' \
         xmlns:own='http://example.com/own/'>{properties}</rdf:Description>"
    )
}

/// The datasets of an IPTC block: record, number, value.
pub fn iim(datasets: &[(u8, u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (record, number, value) in datasets {
        out.extend_from_slice(&[0x1c, *record, *number]);
        out.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
        out.extend_from_slice(value);
    }
    out
}

/// A Photoshop segment with these image resources.
fn photoshop(resources: &[(u16, &[u8])]) -> Vec<u8> {
    let mut payload = b"Photoshop 3.0\0".to_vec();
    for (id, data) in resources {
        payload.extend(synth::photoshop_resource(*id, data).unwrap());
    }
    synth::segment(0xed, &payload).unwrap()
}

/// The segments of one list of image resources that is cut at these offsets of the list: the
/// way that a list longer than one segment is stored, and what a cut inside a resource or inside
/// the IPTC block looks like.
pub fn photoshop_split(resources: &[(u16, &[u8])], cuts: &[usize]) -> Vec<Vec<u8>> {
    let list: Vec<u8> = resources
        .iter()
        .flat_map(|(id, data)| synth::photoshop_resource(*id, data).unwrap())
        .collect();
    let mut bounds = vec![0];
    bounds.extend_from_slice(cuts);
    bounds.push(list.len());
    bounds
        .windows(2)
        .map(|w| synth::segment(0xed, &[&b"Photoshop 3.0\0"[..], &list[w[0]..w[1]]].concat()).unwrap())
        .collect()
}

/// The two Photoshop segments of parts that do not make one list: the first is cut inside the IPTC
/// block, and the next is another list from its start.
pub fn photoshop_misfit() -> Vec<Vec<u8>> {
    let block = iim(&[VERSION, (2, 25, b"river")]);
    let other: &[u8] = b"0123456789abcdef";
    let first = photoshop_split(&[(0x0404, &block), (0x03ed, other)], &[RESOURCE_HEAD + 9]).remove(0);
    vec![first, photoshop(&[(0x03ed, other)])]
}

/// Two Photoshop segments directly behind each other, each with a list, the first of which ends without
/// the padding that its length asks for, so that they are no list together.
pub fn photoshop_unpadded() -> Vec<Vec<u8>> {
    let odd = synth::photoshop_resource(0x0bb7, b"odd").unwrap();
    let unpadded = [&b"Photoshop 3.0\0"[..], &odd[..odd.len() - 1]].concat();
    vec![synth::segment(0xed, &unpadded).unwrap(), iptc_of(&[(2, 25, b"river")])]
}

/// A resource that is cut across another segment: the oracle takes the parts for two lists, of which
/// neither is one.
pub fn photoshop_cut_apart() -> Vec<Vec<u8>> {
    let block = iim(&[VERSION, (2, 25, b"river")]);
    let mut parts = photoshop_split(&[(0x0404, &block), (0x03ed, b"0123456789abcdef")], &[RESOURCE_HEAD + 9]);
    parts.insert(1, synth::segment(0xfe, b"between").unwrap());
    parts
}

/// The size of the head of an image resource (`8BIM`, the ID, an empty name, the size).
const RESOURCE_HEAD: usize = 12;

/// The segment of an IPTC block with these datasets and nothing else.
pub fn iptc_of(datasets: &[(u8, u8, &[u8])]) -> Vec<u8> {
    photoshop(&[(0x0404, &iim(datasets))])
}

/// The datasets of the IPTC block of a photo in which each Photoshop segment is a list: a reading of
/// its own.
pub fn datasets_of(photo: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
    let structure = jpeg::inspect(photo);
    let of_class = |s: &&jpeg::Segment| s.class == jpeg::SegmentClass::PhotoshopIrb;
    let block_in = |segment: &jpeg::Segment| {
        let mut rest = &photo[segment.offset as usize + 18..(segment.offset + segment.length) as usize];
        while !rest.is_empty() {
            assert_eq!((&rest[..4], rest[6]), (&b"8BIM"[..], 0));
            let size = u32::from_be_bytes(rest[8..12].try_into().unwrap()) as usize;
            if rest[4..6] == [4, 4] {
                return Some(&rest[12..12 + size]);
            }
            rest = &rest[(12 + size + size % 2).min(rest.len())..];
        }
        None
    };
    let mut blocks = structure.segments.iter().filter(of_class).filter_map(block_in);
    let mut rest = blocks.next().unwrap_or_default();
    let mut found = Vec::new();
    while let [0x1c, record, number, high, low, behind @ ..] = rest {
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        found.push((*record, *number, behind[..length].to_vec()));
        rest = &behind[length..];
    }
    found
}

const VERSION: (u8, u8, &[u8]) = (2, 0, &[0, 4]);

/// The MD5 of the IPTC block with the keyword `river` and nothing else, as the oracle computes
/// it (`File:CurrentIPTCDigest`). A test checks that the oracle still calls it matching.
const DIGEST_OF_RIVER: [u8; 16] = [
    0x7d, 0xd9, 0x5d, 0x75, 0xce, 0xde, 0xbd, 0xe5, 0xbf, 0x47, 0x6e, 0x5c, 0x81, 0x5c, 0xeb, 0xaa,
];

/// The same of the block of `iptc-declared-utf8`.
const DIGEST_OF_DECLARED: [u8; 16] = [
    0x85, 0x4d, 0x63, 0x0a, 0xa1, 0x18, 0x3d, 0x49, 0x45, 0x41, 0xd0, 0xd5, 0xba, 0x69, 0xf8, 0xaf,
];

/// An entry of a directory of an EXIF block: its tag, its type, its count, and the value's bytes.
type ExifEntry = (u16, u16, u32, Vec<u8>);

/// A directory at `at` in an EXIF block: its entries, with the values that do not fit an entry behind
/// it, and the place of the next directory.
fn exif_directory(little: bool, at: usize, entries: &[ExifEntry], next: u32) -> Vec<u8> {
    let u16_of = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let u32_of = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let mut table = u16_of(entries.len() as u16).to_vec();
    let mut values = Vec::new();
    let values_at = at + 2 + 12 * entries.len() + 4;
    for (tag, kind, count, value) in entries {
        table.extend(u16_of(*tag));
        table.extend(u16_of(*kind));
        table.extend(u32_of(*count));
        if value.len() <= 4 {
            let mut inline = value.clone();
            inline.resize(4, 0);
            table.extend(inline);
        } else {
            table.extend(u32_of((values_at + values.len()) as u32));
            values.extend_from_slice(value);
            values.resize(values.len().next_multiple_of(2), 0);
        }
    }
    table.extend(u32_of(next));
    table.extend(values);
    table
}

/// An EXIF segment with two pictures, as no camera writes them today: one whose place IFD0 gives,
/// and a thumbnail without compression, in two strips, whose places IFD1 gives.
fn exif_with_strips(picture: &[u8], strips: [&[u8]; 2]) -> Vec<u8> {
    let short = |tag: u16, values: &[u16]| {
        let bytes = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        (tag, 3, values.len() as u32, bytes)
    };
    let long = |tag: u16, values: &[u32]| {
        let bytes = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        (tag, 4, values.len() as u32, bytes)
    };
    let length = |part: &[u8]| part.len() as u32;
    let build = |second_at: u32, pictures_at: u32| {
        let first = [
            short(0x0112, &[1]),
            long(0x0201, &[pictures_at]),
            long(0x0202, &[length(picture)]),
        ];
        let strips_at = pictures_at + length(picture);
        let second = [
            short(0x0100, &[4]),
            short(0x0101, &[2]),
            short(0x0102, &[8, 8, 8]),
            short(0x0103, &[1]),
            short(0x0106, &[2]),
            long(0x0111, &[strips_at, strips_at + length(strips[0])]),
            short(0x0115, &[3]),
            short(0x0116, &[1]),
            long(0x0117, &[length(strips[0]), length(strips[1])]),
        ];
        let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
        tiff.extend(exif_directory(false, 8, &first, second_at));
        let second_at = tiff.len() as u32;
        tiff.extend(exif_directory(false, tiff.len(), &second, 0));
        (tiff, second_at)
    };
    let (empty, second_at) = build(0, 0);
    let (tiff, _) = build(second_at, empty.len() as u32);
    let payload = [&b"Exif\0\0"[..], &tiff, picture, strips[0], strips[1]].concat();
    synth::segment(0xe1, &payload).unwrap()
}

/// An EXIF segment as a camera writes it: text in two directories, a tag that is there twice,
/// rationals, and a position.
fn exif(little: bool) -> Vec<u8> {
    let u16_of = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let u32_of = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let directory = |at: usize, entries: &[ExifEntry], next: u32| exif_directory(little, at, entries, next);
    let text = |tag: u16, value: &str| (tag, 2, value.len() as u32 + 1, format!("{value}\0").into_bytes());
    let rationals = |tag: u16, pairs: &[(u32, u32)]| {
        let bytes = pairs.iter().flat_map(|(n, d)| [u32_of(*n), u32_of(*d)]).flatten();
        (tag, 5, pairs.len() as u32, bytes.collect())
    };
    let first = |exif_at: u32, gps_at: u32, next: u32| {
        let entries = [
            text(0x010e, "A picture of a river"),
            text(0x010f, "First maker"),
            text(0x010f, "Second maker"),
            (0x0112, 3, 1, u16_of(1).to_vec()),
            rationals(0x011a, &[(300, 1)]),
            (0x8769, 4, 1, u32_of(exif_at).to_vec()),
            (0x8825, 4, 1, u32_of(gps_at).to_vec()),
        ];
        directory(8, &entries, next)
    };
    let own = |at: usize| {
        let entries = [
            rationals(0x829a, &[(1, 250)]),
            text(0x9003, "2026:11:24 10:20:30"),
            (0xa002, 4, 1, u32_of(96).to_vec()),
        ];
        directory(at, &entries, 0)
    };
    let position = |at: usize| {
        let entries = [
            text(0x0001, "N"),
            rationals(0x0002, &[(59, 1), (54, 1), (5043, 100)]),
            text(0x0003, "E"),
            rationals(0x0004, &[(10, 1), (45, 1), (0, 1)]),
        ];
        directory(at, &entries, 0)
    };
    let exif_at = 8 + first(0, 0, 0).len();
    let gps_at = exif_at + own(exif_at).len();
    let second_at = gps_at + position(gps_at).len();
    let mut tiff = if little {
        b"II\x2a\x00".to_vec()
    } else {
        b"MM\x00\x2a".to_vec()
    };
    tiff.extend(u32_of(8));
    tiff.extend(first(exif_at as u32, gps_at as u32, second_at as u32));
    tiff.extend(own(exif_at));
    tiff.extend(position(gps_at));
    tiff.extend(directory(second_at, &[text(0x010f, "Maker of the preview")], 0));
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    synth::segment(0xe1, &payload).unwrap()
}

/// Two segments of a colour profile that is split, as large profiles are.
fn colour_profile() -> Vec<Vec<u8>> {
    let part = |number: u8| {
        let mut payload = b"ICC_PROFILE\0".to_vec();
        payload.extend_from_slice(&[number, 2]);
        payload.extend((0..300u32).map(|n| (n * 7 % 251) as u8));
        synth::segment(0xe2, &payload).unwrap()
    };
    vec![part(1), part(2)]
}

/// The extended part of a photo's XMP, with these properties and a text of `length` characters.
fn extended(properties: &str, length: usize) -> String {
    format!(
        "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>{}</rdf:RDF></x:xmpmeta>",
        // Words, in a tag that the oracle knows: one long word may be binary data for it, and after
        // a large value of an unknown tag it takes every value of that tag for such (observed).
        description(&format!(
            "{properties}<dc:source>{}end</dc:source>",
            "word ".repeat(length / 5)
        ))
    )
}

/// The standard packet of a photo whose XMP continues in the extended part of this name.
pub fn continued(name: &str) -> Vec<u8> {
    rdf(&format!(
        "<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' \
         xmlns:xmpNote='http://ns.adobe.com/xmp/note/' xmpNote:HasExtendedXMP='{name}'>\
         <dc:subject><rdf:Bag><rdf:li>old</rdf:li></rdf:Bag></dc:subject></rdf:Description>"
    ))
}

/// The properties of the extended part of these profiles, besides the long text.
pub const IN_THE_EXTENDED_PART: &str = "<photoshop:City>Oslo</photoshop:City>\
     <dc:title><rdf:Alt><rdf:li xml:lang='fr'>Un titre</rdf:li></rdf:Alt></dc:title>";

/// The segments of a photo whose extended XMP is complete: the standard packet, and behind it the
/// parts of at most `size` bytes.
pub fn with_extended_xmp(properties: &str, length: usize, size: usize) -> Vec<Vec<u8>> {
    let (name, mut segments) = synth::extended_xmp(&extended(properties, length), size).unwrap();
    segments.insert(0, continued(&name));
    segments
}

/// Photos whose extended XMP cannot be read completely: the name, the segments, the reason.
pub fn incomplete_extended_xmp() -> Vec<(&'static str, Vec<Vec<u8>>, &'static str)> {
    let sound = || with_extended_xmp(IN_THE_EXTENDED_PART, 900, 400);
    let of = |order: &[usize]| -> Vec<Vec<u8>> { order.iter().map(|n| sound().swap_remove(*n)).collect() };
    let last = sound().len() - 1;
    let all_but_last: Vec<usize> = (0..last).collect();
    let part = extended(IN_THE_EXTENDED_PART, 20);
    let wrong = "0123456789ABCDEF0123456789ABCDEF";
    let segment = |at: u32, bytes: &[u8]| synth::extended_xmp_segment(wrong, part.len() as u32, at, bytes).unwrap();
    let other = with_extended_xmp("<photoshop:City>Bergen</photoshop:City>", 10, 60_000).remove(1);
    vec![
        ("extended-first-missing.jpg", of(&[0, 2, 3, 4]), "is missing"),
        ("extended-missing.jpg", of(&[0, 1, 3, 4]), "is missing"),
        ("extended-last-missing.jpg", of(&all_but_last), "is missing"),
        ("extended-doubled.jpg", of(&[0, 1, 2, 2, 3, 4]), "overlap"),
        (
            "extended-overlap.jpg",
            vec![
                continued(wrong),
                segment(0, &part.as_bytes()[..300]),
                segment(299, &part.as_bytes()[299..]),
            ],
            "overlap",
        ),
        (
            "extended-md5.jpg",
            vec![continued(wrong), segment(0, part.as_bytes())],
            "does not have the MD5",
        ),
        (
            "extended-two-names.jpg",
            [sound(), vec![other]].concat(),
            "the same name and length",
        ),
        (
            "extended-unnamed.jpg",
            [vec![xmp(&["old"])], sound().split_off(1)].concat(),
            "that its XMP packet names",
        ),
        (
            "extended-named-otherwise.jpg",
            [vec![continued(wrong)], sound().split_off(1)].concat(),
            "that its XMP packet names",
        ),
        ("extended-not-there.jpg", of(&[0]), "that is not there"),
        (
            "extended-longer.jpg",
            vec![
                continued(wrong),
                synth::extended_xmp_segment(wrong, 10, 0, part.as_bytes()).unwrap(),
            ],
            "longer than it says",
        ),
        (
            "extended-too-short.jpg",
            vec![
                continued(wrong),
                synth::segment(0xe1, b"http://ns.adobe.com/xmp/extension/\0GUID").unwrap(),
            ],
            "cannot be read",
        ),
    ]
}

/// Further forms of XMP, each with the tests of the reader (`xmp.rs`) that name it.
fn xmp_forms() -> Vec<(&'static str, Vec<u8>)> {
    let segment = |packet: &[u8]| {
        let content = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet].concat();
        photo(vec![synth::segment(0xe1, &content).unwrap()])
    };
    let plain = synth::xmp_packet(&["river"]);
    let wide: Vec<u8> = plain.encode_utf16().flat_map(u16::to_be_bytes).collect();
    vec![
        (
            "xmp-containers",
            photo(vec![packet(
                "<dc:subject><rdf:Seq><rdf:li> one </rdf:li><!-- between --><rdf:li/><rdf:li>\n</rdf:li></rdf:Seq></dc:subject>\
                 <dc:creator><rdf:Alt><rdf:li>First</rdf:li><rdf:li>Second</rdf:li></rdf:Alt></dc:creator>\
                 <dc:type>\n <rdf:Bag>\n  <rdf:li>a</rdf:li>\n </rdf:Bag>\n</dc:type>\
                 <photoshop:City><rdf:Bag><rdf:li>Oslo</rdf:li></rdf:Bag></photoshop:City>\
                 <own:choice><rdf:Alt><rdf:li>x</rdf:li></rdf:Alt></own:choice>\
                 <own:Alt>not a container</own:Alt><own:Bag><rdf:Bag><rdf:li>y</rdf:li></rdf:Bag></own:Bag>",
            )]),
        ),
        (
            "xmp-languages-elsewhere",
            photo(vec![packet(
                "<dc:title>Plain</dc:title><dc:rights xml:lang='fr'>Un seul</dc:rights>\
                 <dc:description><rdf:Alt><rdf:li>No language</rdf:li><rdf:li xml:lang='EN-us'>One</rdf:li>\
                 <rdf:li xml:lang='zh-Hans-CN'>Two</rdf:li></rdf:Alt></dc:description>\
                 <own:text><rdf:Alt><rdf:li xml:lang='x-default'>d</rdf:li><rdf:li xml:lang='de'>e</rdf:li></rdf:Alt></own:text>",
            )]),
        ),
        (
            "xmp-structure-forms",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:xmpMM='http://ns.adobe.com/xap/1.0/mm/' \
                 xmlns:stRef='http://ns.adobe.com/xap/1.0/sType/ResourceRef#' xmlns:own='http://example.com/own/' \
                 xmlns:mwg-rs='http://www.metadataworkinggroup.com/schemas/regions/' xmlns:dc='http://purl.org/dc/elements/1.1/'>\
                 <xmpMM:DerivedFrom stRef:instanceID='i' stRef:documentID='d'/>\
                 <xmpMM:ManagedFrom><rdf:Description stRef:instanceID='i'><stRef:documentID>d</stRef:documentID></rdf:Description></xmpMM:ManagedFrom>\
                 <xmpMM:Ingredients><rdf:Bag><rdf:li stRef:instanceID='i'/><rdf:li rdf:parseType='Resource'><stRef:documentID>d</stRef:documentID></rdf:li></rdf:Bag></xmpMM:Ingredients>\
                 <own:thing rdf:parseType='Resource'><own:a rdf:parseType='Resource'><own:bC>1</own:bC></own:a><own:list><rdf:Seq><rdf:li>1</rdf:li></rdf:Seq></own:list>\
                 <own:text><rdf:Alt><rdf:li xml:lang='x-default'>d</rdf:li><rdf:li xml:lang='de'>g</rdf:li></rdf:Alt></own:text><dc:title>t</dc:title></own:thing>\
                 <own:lists><rdf:Bag><rdf:li><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li></rdf:Seq></rdf:li></rdf:Bag></own:lists>\
                 <mwg-rs:Regions rdf:parseType='Resource'><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType='Resource'>\
                 <mwg-rs:Extensions rdf:parseType='Resource'><dc:title>t</dc:title><own:thing>u</own:thing></mwg-rs:Extensions></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>\
                 </rdf:Description>",
            )]),
        ),
        (
            "xmp-qualifiers",
            photo(vec![packet(
                "<photoshop:City rdf:parseType='Resource'><rdf:value>Oslo</rdf:value><own:source>map</own:source></photoshop:City>\
                 <photoshop:Country><rdf:Description><rdf:value>Norway</rdf:value><own:source>map</own:source></rdf:Description></photoshop:Country>\
                 <photoshop:Headline rdf:value='News' own:source='desk'/>\
                 <dc:subject><rdf:Bag><rdf:li rdf:parseType='Resource'><rdf:value>one</rdf:value><own:source>map</own:source></rdf:li><rdf:li>two</rdf:li></rdf:Bag></dc:subject>",
            )]),
        ),
        (
            "xmp-quiet-qualifiers",
            photo(vec![packet(
                "<photoshop:City xml:lang='nb'>Oslo</photoshop:City>\
                 <dc:subject><rdf:Bag><rdf:li xml:lang='de'>eins</rdf:li><rdf:li>two</rdf:li></rdf:Bag></dc:subject>\
                 <own:count rdf:datatype='http://www.w3.org/2001/XMLSchema#int'>3</own:count>",
            )]),
        ),
        (
            "xmp-prefixes",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:a='http://purl.org/dc/elements/1.1/'><a:title>T</a:title></rdf:Description>\
                 <rdf:Description rdf:about='' xmlns:a='http://ns.adobe.com/photoshop/1.0/'><a:City>One</a:City>\
                 <b:Country xmlns:b='http://ns.adobe.com/photoshop/1.0/'>Two</b:Country></rdf:Description>\
                 <rdf:Description rdf:about='' xmlns:c='http://example.com/1/' xmlns:d='http://example.com/1/'><d:thing>x</d:thing></rdf:Description>",
            )]),
        ),
        (
            "xmp-other-rdf-prefix",
            segment(
                b"<x:xapmeta xmlns:x='adobe:ns:meta/' x:xaptk='A toolkit'><r:RDF xmlns:r='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
                  <r:Description r:about='' xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:subject><r:Bag><r:li>river</r:li></r:Bag></dc:subject>\
                  </r:Description></r:RDF></x:xapmeta>\0",
            ),
        ),
        (
            "xmp-about",
            photo(vec![rdf(
                "<rdf:Description rdf:about='uuid:one' xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:format>a</dc:format></rdf:Description>\
                 <rdf:Description about='uuid:one' xmlns:dc='http://purl.org/dc/elements/1.1/' dc:source='b'/>",
            )]),
        ),
        // Every description is an empty-element tag: a new property goes into one of them.
        (
            "xmp-about-attributes",
            photo(vec![rdf(
                "<rdf:Description rdf:about='uuid:one' xmlns:own='http://example.com/own/' own:a='1'/>",
            )]),
        ),
        (
            "xmp-about-attributes-twice",
            photo(vec![rdf(
                "<rdf:Description rdf:about='uuid:one' xmlns:own='http://example.com/own/' own:a='1'/>\n\
                 <rdf:Description rdf:about='uuid:one' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' photoshop:Country='Norway' />",
            )]),
        ),
        (
            "xmp-about-two-resources",
            photo(vec![rdf(
                "<rdf:Description rdf:about='uuid:one' xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:format>a</dc:format></rdf:Description>\
                 <rdf:Description rdf:about='uuid:two' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/'><photoshop:City>Oslo</photoshop:City></rdf:Description>",
            )]),
        ),
        // One resource, which not every description names: an empty value in front, one behind,
        // and none.
        (
            "xmp-about-empty-first",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:format>a</dc:format></rdf:Description>\
                 <rdf:Description xmlns:own='http://example.com/own/'><own:a>1</own:a></rdf:Description>\
                 <rdf:Description rdf:about='uuid:one' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/'><photoshop:City>Oslo</photoshop:City></rdf:Description>",
            )]),
        ),
        (
            "xmp-about-empty-last",
            photo(vec![rdf(
                "<rdf:Description rdf:about='uuid:one' xmlns:dc='http://purl.org/dc/elements/1.1/'><dc:format>a</dc:format></rdf:Description>\
                 <rdf:Description rdf:about='' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/'><photoshop:City>Oslo</photoshop:City></rdf:Description>",
            )]),
        ),
        (
            "xmp-resource",
            photo(vec![packet(
                "<own:link rdf:resource='http://example.com/'/><dc:relation><rdf:Bag><rdf:li rdf:resource='urn:a'/></rdf:Bag></dc:relation>",
            )]),
        ),
        (
            "xmp-doubled-forms",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' photoshop:City='One'>\
                 <photoshop:City>Two</photoshop:City></rdf:Description>",
            )]),
        ),
        (
            "xmp-formats",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:xmp='http://ns.adobe.com/xap/1.0/' xmlns:exif='http://ns.adobe.com/exif/1.0/' \
                 xmlns:aux='http://ns.adobe.com/exif/1.0/aux/' xmlns:xmpMM='http://ns.adobe.com/xap/1.0/mm/' \
                 xmlns:stEvt='http://ns.adobe.com/xap/1.0/sType/ResourceEvent#' xmlns:own='http://example.com/own/' \
                 xmp:CreateDate='2024-01-02T03:04:05.67+01:00' xmp:ModifyDate='2024-01' xmp:MetadataDate='some day' \
                 exif:ExposureTime='1/250' exif:FNumber='28/10' exif:ApertureValue='297/100' exif:ShutterSpeedValue='8/1' \
                 exif:GPSLatitude='59,54.84050N' exif:GPSLongitude='10,45,30W' aux:LensInfo='24/1 70/1 28/10 0/0' own:ratio='1/3'>\
                 <xmpMM:History><rdf:Seq><rdf:li stEvt:action='saved' stEvt:when='2024-01-02T03:04:05'/></rdf:Seq></xmpMM:History>\
                 </rdf:Description>",
            )]),
        ),
        (
            "xmp-white-space",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' photoshop:City=' Os\n\tlo '>\
                 <photoshop:Headline>one\r\ntwo\rthree &amp;\r\nfour</photoshop:Headline></rdf:Description>",
            )]),
        ),
        (
            "xmp-binary",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:GImage='http://ns.google.com/photos/1.0/image/' GImage:Data='aGVsbG8gd29ybGQ='/>",
            )]),
        ),
        (
            "xmp-foreign-prefix",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:dc='http://example.com/not-dublin-core/'><dc:title>T</dc:title></rdf:Description>\
                 <rdf:Description rdf:about='' xmlns:a='http://example.com/1/'><a:thing>T</a:thing></rdf:Description>\
                 <rdf:Description rdf:about='' xmlns:a='http://example.com/2/'><a:thing>U</a:thing></rdf:Description>",
            )]),
        ),
        (
            "xmp-capitals",
            photo(vec![packet("<dc:Title>Not the title</dc:Title><photoshop:city>Not the city</photoshop:city>")]),
        ),
        (
            "xmp-unknown-forms",
            photo(vec![rdf(&format!(
                "{}<own:Typed rdf:about='' xmlns:own='http://example.com/own/'><own:a>1</own:a></own:Typed>",
                description(
                    "<photoshop:City own:source='map'>Oslo</photoshop:City><own:literal rdf:parseType='Literal'>a<b>c</b></own:literal>\
                     <own:typed><own:Typed><own:a>1</own:a></own:Typed></own:typed><own:mixed>text<own:a>1</own:a></own:mixed>\
                     <own:numbered><rdf:Bag><rdf:_1>a</rdf:_1></rdf:Bag></own:numbered><rdf:type rdf:resource='urn:t'/>stray",
                )
            ))]),
        ),
        // Packets that a strict reader refuses.
        (
            "xmp-document-type",
            segment(plain.replace("<x:xmpmeta", "<!DOCTYPE x [<!ENTITY e 'river'>]><x:xmpmeta").as_bytes()),
        ),
        ("xmp-utf-16", segment(&wide)),
        ("xmp-not-utf-8", segment(&plain.replace("river", "@").into_bytes().iter().map(|b| if *b == b'@' { 0xe5 } else { *b }).collect::<Vec<u8>>())),
    ]
}

/// Photos with data after the end of the image that the inspector understands.
pub fn understood_trailers() -> Vec<PhotoWithMore> {
    let note = synth::exif_maker_note_segment(b"a camera's private notes").unwrap();
    let many = |spec: JpegSpec, index_at: usize, further: &[Vec<u8>], little: bool| {
        synth::multi_picture(&spec, index_at, further, little).unwrap()
    };
    vec![
        // A camera's preview: a maker note, the metadata before the index, and the index's
        // numbers with the most significant byte first.
        (
            "preview.jpg",
            many(
                spec_with(vec![note.clone(), iptc(&["river"]), xmp(&["river"])], vec![]),
                3,
                &[preview(2)],
                false,
            ),
            vec![preview(2)],
        ),
        // Two further views, the least significant byte first, and no metadata yet: it is
        // created before the index.
        (
            "views.jpg",
            many(spec_with(vec![], vec![]), 0, &[preview(3), preview(4)], true),
            vec![preview(3), preview(4)],
        ),
        // A phone's trailer, alone and behind a further image.
        (
            "phone.jpg",
            synth::jpeg(&spec_with(vec![xmp(&["river"])], samsung_trailer())).unwrap(),
            vec![],
        ),
        (
            "phone-two-cameras.jpg",
            many(
                spec_with(vec![xmp(&["river"])], samsung_trailer()),
                1,
                &[preview(5)],
                false,
            ),
            vec![preview(5)],
        ),
        // An image that no index lists, in a file where nothing could point to it.
        (
            "appended.jpg",
            synth::jpeg(&spec_with(
                vec![synth::exif_segment(1, None).unwrap(), iptc(&["river"])],
                preview(6),
            ))
            .unwrap(),
            vec![],
        ),
        // An action camera: its settings segment lies behind the index and moves with the
        // images.
        (
            "action.jpg",
            many(
                spec_with(
                    vec![
                        note,
                        iptc(&["river"]),
                        synth::gopro_segment("Photo Global Settings").unwrap(),
                    ],
                    vec![],
                ),
                2,
                &[preview(7)],
                false,
            ),
            vec![preview(7)],
        ),
    ]
}

/// A photo whose EXIF block is not in front of the other metadata: the name, the file, and the
/// pictures in the block. An edit in front of the block moves it.
pub type PhotoWithPictures = (&'static str, Vec<u8>, Vec<Vec<u8>>);

/// Photos whose EXIF block an edit moves, and has no maker note.
pub fn movable_exif() -> Vec<PhotoWithPictures> {
    let thumbnail = preview(9);
    let block = || synth::exif_segment(6, Some(&thumbnail)).unwrap();
    let comment = || synth::segment(0xfe, b"a comment").unwrap();
    let strips: [&[u8]; 2] = [b"one strip of", b"the other---"];
    vec![
        // Both writers rewrite a packet, and an IPTC block, where it is.
        (
            "exif-behind-xmp",
            photo(vec![xmp(&["river"]), block()]),
            vec![thumbnail.clone()],
        ),
        (
            "exif-behind-iptc",
            photo(vec![iptc(&["river"]), block(), xmp(&["river"])]),
            vec![thumbnail.clone()],
        ),
        (
            "exif-behind-both",
            photo(vec![
                iptc(&["river"]),
                xmp(&["river"]),
                exif_with_strips(&preview(8), strips),
            ]),
            vec![preview(8), strips[0].to_vec(), strips[1].to_vec()],
        ),
        // A new packet: the native writer puts it in front of the comment, so the block moves.
        // ExifTool puts it behind the block.
        (
            "exif-behind-a-comment",
            photo(vec![comment(), block()]),
            vec![thumbnail.clone()],
        ),
        (
            "exif-behind-a-comment-strips",
            photo(vec![comment(), exif_with_strips(&preview(8), strips)]),
            vec![preview(8), strips[0].to_vec(), strips[1].to_vec()],
        ),
    ]
}

/// Photos with camera segments that no program describes, and that an edit may move (SPEC.md §6.1,
/// §6.3): the name and the file.
pub fn movable_segments() -> Vec<(&'static str, Vec<u8>)> {
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let note = synth::exif_maker_note_segment(b"a camera's private notes").unwrap();
    let block = || seg(0xe4, &synth::samsung_camera_block(0x1357_2468));
    let zeros = || seg(0xeb, &[0, 0]);
    let private = || seg(0xe7, b"camera-private-data");
    vec![
        // A photo as phones write one: the camera's block, two zero bytes, a trailer.
        (
            "phone-segments.jpg",
            synth::jpeg(&spec_with(vec![note, block(), zeros()], samsung_trailer())).unwrap(),
        ),
        // The same after another program has tagged it, so the segments moved once already.
        (
            "phone-segments-tagged.jpg",
            synth::jpeg(&spec_with(
                vec![
                    synth::exif_segment(6, None).unwrap(),
                    iptc(&["river"]),
                    xmp(&["river"]),
                    block(),
                    zeros(),
                ],
                samsung_trailer(),
            ))
            .unwrap(),
        ),
        ("zero-segment.jpg", photo(vec![seg(0xe5, &[0; 5000])])),
        // Of a kind that nothing says anything about, in which the search finds nothing.
        (
            "private-segment.jpg",
            photo(vec![private(), xmp(&["river"]), seg(0xe9, b"MAKER\0\x01\x02\x03")]),
        ),
    ]
}

/// An AFCP trailer after the published layout: a start record, entries with the absolute position
/// of their data, and an end record with that of the start record. The oracle reads it.
pub fn afcp_trailer(at: usize) -> Vec<u8> {
    let data = iim(&[VERSION, (2, 25, b"river")]);
    let number = |n: usize| u32::try_from(n).unwrap().to_be_bytes();
    let mut out = b"AXS!\x01\0\0\x01\0\0\0\0".to_vec();
    out.extend([&b"IPTC"[..], &number(data.len()), &number(at + 24)].concat());
    out.extend(data);
    out.extend([&b"AXS!"[..], &number(at), &[0; 4]].concat());
    out
}

/// A photo with a trailer that counts its positions from the start of the file, which the oracle
/// corrects in every file that it writes.
pub fn afcp() -> Vec<u8> {
    let image = photo(vec![xmp(&["river"])]);
    let at = image.len();
    [image, afcp_trailer(at)].concat()
}

/// Photos that an edit writes although something in them may be made wrong by it, as ExifTool writes
/// them (SPEC.md §6.1): the name, the file, and words of what the
/// review says. Empty: nothing is announced, because nothing that could be wrong moves.
pub type Lifted = (&'static str, Vec<u8>, &'static str);

/// The photos that FastTagger writes as ExifTool does, with what the review announces (SPEC.md §6.1,
/// §6.2).
pub fn lifted() -> Vec<Lifted> {
    let note = |bytes: &[u8]| synth::exif_maker_note_segment(bytes).unwrap();
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let with_trailer = |segments, trailer: Vec<u8>| synth::jpeg(&spec_with(segments, trailer)).unwrap();
    let many = |segments, at, trailer: Vec<u8>| {
        synth::multi_picture(&spec_with(segments, trailer), at, &[preview(2)], false).unwrap()
    };
    // An index whose entry is one byte off (the entries start 50 bytes behind the index's
    // header; the place is the last four bytes of the first twelve).
    let mut off = many(vec![], 0, vec![]);
    let index = jpeg::inspect(&off)
        .segments
        .iter()
        .find(|s| s.class == jpeg::SegmentClass::Mpf)
        .unwrap()
        .offset as usize;
    off[index + 8 + 50 + 16 + 11] ^= 1;
    // A maker note that holds the position of the picture that the index lists. The position
    // depends only on lengths, so a first pass with another note of that length tells it.
    let pointing = |note_bytes: &[u8]| many(vec![note(note_bytes)], 1, vec![]);
    let position = (pointing(&[0; 8]).len() - preview(2).len()) as u32;
    let pointer = pointing(&[&b"PVW:"[..], &position.to_le_bytes()].concat());
    let mut cut_trailer = samsung_trailer();
    cut_trailer.pop();
    // What a motion photo of a phone looks like: the film behind the image, and the XMP that
    // says how long it is, from the end of the file.
    let film = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom".to_vec();
    let container = "<rdf:Description rdf:about='' xmlns:GCamera='http://ns.google.com/photos/1.0/camera/' \
        GCamera:MicroVideo='1' GCamera:MicroVideoVersion='1' GCamera:MicroVideoOffset='24'/>";
    let packet = synth::xmp_packet(&["river"]).replace("</rdf:RDF>", &format!("{container}</rdf:RDF>"));
    let unrecognised = "after the end of the picture data that FastTagger does not recognise";
    let mut lifted = vec![
        // Data after the image that is not recognised.
        (
            "motion.jpg",
            with_trailer(vec![], b"MotionPhoto_Data".to_vec()),
            unrecognised,
        ),
        (
            "motion-photo.jpg",
            with_trailer(vec![synth::xmp_segment(&packet).unwrap()], film.clone()),
            unrecognised,
        ),
        ("film-behind-preview.jpg", many(vec![], 0, film), unrecognised),
        ("phone-damaged.jpg", with_trailer(vec![], cut_trailer), unrecognised),
        (
            "padding-behind.jpg",
            with_trailer(vec![xmp(&["river"])], vec![0; 2048]),
            unrecognised,
        ),
        // An index of further images that is not followed, or that the edit makes lead elsewhere.
        (
            "mpf.jpg",
            photo(vec![seg(0xe2, b"MPF\0MM\0*\0\0\0\x08")]),
            "index of further pictures (MPF) cannot be read",
        ),
        (
            "mpf-twice.jpg",
            photo(vec![
                seg(0xe2, b"MPF\0MM\0*\0\0\0\x08"),
                seg(0xe2, b"MPF\0MM\0*\0\0\0\x08"),
            ]),
            "index of further pictures (MPF) is there more than once",
        ),
        ("index-off.jpg", off, "points to a place where no such picture is"),
        (
            "behind.jpg",
            many(vec![xmp(&["river"])], 0, vec![]),
            "between the photo's index of further pictures",
        ),
        (
            "unlisted.jpg",
            with_trailer(vec![note(b"camera-private")], preview(2)),
            "no index lists",
        ),
        ("pointer.jpg", pointer, "its EXIF block holds the position"),
        // Segments that nothing describes, or that are signed or hold positions.
        (
            "unknown.jpg",
            // Its own place in the file.
            photo(vec![seg(0xe5, b"vendor-data \x14\0\0\0 with an offset")]),
            "a segment of an unknown kind, and a number in it may be a position",
        ),
        (
            "signed.jpg",
            photo(vec![seg(0xe9, b"SEAL\0<seal seal='1' b='F~S,s~f'/>")]),
            "SPIFF, SEAL or SCALADO",
        ),
        (
            "spiff.jpg",
            photo(vec![seg(0xe8, b"SPIFF\0\x01\x02\0\0\0\0\x40\0\0\0\x60")]),
            "SPIFF, SEAL or SCALADO",
        ),
        (
            "scalado.jpg",
            photo(vec![seg(0xe4, b"SCALADO\0\0\0\0\x05\0\0\0\x10 DATA")]),
            "SPIFF, SEAL or SCALADO",
        ),
        (
            "credentials.jpg",
            photo(vec![
                xmp(&["river"]),
                seg(0xeb, b"JP\0\x01\0\0\0\x01\0\0\0\x08jumb"),
                seg(0xeb, b"JP\0\x01\0\0\0\x02\0\0\0\x08jumb"),
            ]),
            "content credentials (JUMBF)",
        ),
        // The maker note holds the place of a camera segment that is itself harmless: 18 bytes of
        // JFIF, 2 + 10 + 44 of the EXIF block, and the 20 bytes of the note.
        (
            "place-in-exif.jpg",
            photo(vec![note(b"preview at \x5e\0\0\0 here"), seg(0xe4, &[0; 900])]),
            "EXIF block may hold the position of a camera segment",
        ),
        // The block with the maker note moves: an edit of a container in front of it.
        (
            "note-behind-xmp.jpg",
            photo(vec![xmp(&["river"]), note(b"camera-private")]),
            "would move the photo's EXIF block, which has a maker note",
        ),
        (
            "note-behind-iptc.jpg",
            photo(vec![iptc(&["river"]), note(b"camera-private"), xmp(&["river"])]),
            "would move the photo's EXIF block, which has a maker note",
        ),
        // A new container goes behind the block, as with ExifTool, so nothing moves in front of it.
        (
            "note-behind-a-comment.jpg",
            photo(vec![seg(0xfe, b"a comment"), note(b"camera-private")]),
            "",
        ),
        // Several EXIF blocks, and a list of image resources that is split, without an IPTC block:
        // an XMP edit leaves all of them as they are.
        ("exif-twice.jpg", photo(vec![exif(true), exif(false)]), ""),
        (
            "photoshop-split-without-iptc.jpg",
            photo(photoshop_split(
                &[(0x03ed, b"0123456789abcdef"), (0x0426, b"another")],
                &[RESOURCE_HEAD + 16],
            )),
            "",
        ),
    ];
    lifted.extend(bytes_between());
    lifted.extend(bare_markers());
    // A list that is split, with an IPTC block: an IPTC edit joins it, and cuts a long one again. Of several
    // lists it writes the one with the block, and the digest where it is.
    let lists = [split_lists(), long_lists(), lists_apart()];
    // Of several digests, each is renewed where it is. Of several blocks, each gets the edit.
    let digests = [digests_in_one_list(), digests_in_several_lists(), two_blocks()];
    let lists = [lists.concat(), digests.concat()].concat();
    lifted.extend(lists.into_iter().map(|(name, bytes)| (name, bytes, "")));
    lifted
}

/// Bytes between two segments, in front of the XMP packet.
fn in_front_of_the_packet(run: &[u8]) -> Vec<u8> {
    photo(vec![run.to_vec(), xmp(&["river"]), iptc(&["river"])])
}

/// `photo` with `run` in front of each of its segments, but for the first `skipped` of them.
fn in_front_of_all(photo: &[u8], run: &[u8], skipped: usize) -> Vec<u8> {
    let mut out = photo.to_vec();
    for segment in jpeg::inspect(photo).segments.iter().skip(skipped).rev() {
        let at = segment.offset as usize;
        out.splice(at..at, run.iter().copied());
    }
    out
}

/// Photos with markers without contents between their segments (SPEC.md §10.4): FF 00, TEM and
/// a restart marker outside of a scan. ExifTool keeps them where they are.
pub fn bare_markers() -> Vec<Lifted> {
    let exif = || synth::exif_segment(6, Some(&preview(9))).unwrap();
    let plain = || photo(vec![xmp(&["river"]), iptc(&["river"])]);
    let behind_the_start = |run: &[u8]| {
        let photo = plain();
        [&photo[..2], run, &photo[2..]].concat()
    };
    // New containers: in front of the marker.
    let new = |run: &[u8]| photo(vec![exif(), run.to_vec(), synth::segment(0xfe, b"a comment").unwrap()]);
    let scans = synth::jpeg(&JpegSpec {
        coding: Coding::Progressive,
        ..spec_with(vec![exif(), xmp(&["river"]), iptc(&["river"])], vec![])
    })
    .unwrap();
    vec![
        ("bare-zero.jpg", in_front_of_the_packet(b"\xff\0"), ""),
        ("bare-tem.jpg", in_front_of_the_packet(b"\xff\x01"), ""),
        ("bare-restart.jpg", in_front_of_the_packet(b"\xff\xd3"), ""),
        ("bare-zero-first.jpg", behind_the_start(b"\xff\0"), ""),
        ("bare-tem-first.jpg", behind_the_start(b"\xff\x01"), ""),
        ("bare-restart-first.jpg", behind_the_start(b"\xff\xd3"), ""),
        ("bare-zero-new.jpg", new(b"\xff\0"), ""),
        ("bare-tem-new.jpg", new(b"\xff\x01"), ""),
        ("bare-restart-new.jpg", new(b"\xff\xd3"), ""),
        ("bare-everywhere.jpg", in_front_of_all(&scans, b"\xff\x01", 0), ""),
        (
            "bare-several.jpg",
            in_front_of_the_packet(b"\xff\x01\xff\0\xff\xd0\xff\xd7"),
            "",
        ),
        (
            "bare-and-stray.jpg",
            in_front_of_the_packet(b"one\xff\x01two\xff\0three"),
            "",
        ),
    ]
}

/// Photos with bytes between their segments (SPEC.md §10.4): fill bytes in front of a marker,
/// which ExifTool drops, and stray bytes behind a segment, which it keeps there.
pub fn bytes_between() -> Vec<Lifted> {
    let behind = |segment: Vec<u8>, stray: &[u8]| [segment, stray.to_vec()].concat();
    let exif = || synth::exif_segment(6, Some(&preview(9))).unwrap();
    let both = || vec![exif(), xmp(&["river"]), iptc(&["river"])];
    let scans = synth::jpeg(&JpegSpec {
        coding: Coding::Progressive,
        ..spec_with(both(), vec![])
    })
    .unwrap();
    let comment = || synth::segment(0xfe, b"a comment").unwrap();
    vec![
        ("fill-bytes.jpg", in_front_of_the_packet(b"\xff\xff"), ""),
        ("fill-everywhere.jpg", in_front_of_all(&scans, b"\xff", 0), ""),
        // New containers: in front of the fill bytes of the next marker.
        (
            "fill-without-containers.jpg",
            in_front_of_all(&photo(vec![exif()]), b"\xff\xff\xff", 0),
            "",
        ),
        ("stray-bytes.jpg", in_front_of_the_packet(b"stray"), ""),
        ("stray-everywhere.jpg", in_front_of_all(&scans, b"stray", 1), ""),
        ("stray-zeros.jpg", in_front_of_all(&scans, &[0; 600], 1), ""),
        // Without an EXIF block: in so small a photo, one with a thumbnail holds such a number by chance.
        (
            "stray-and-fill.jpg",
            in_front_of_all(&photo(vec![xmp(&["river"]), iptc(&["river"])]), b"stray\xff\xff", 1),
            "",
        ),
        // What the length of a segment left out, as one that is larger than a segment can be: new
        // containers go behind it.
        (
            "stray-behind-exif.jpg",
            photo(vec![behind(exif(), b"a preview that is too large"), comment()]),
            "",
        ),
        (
            "stray-behind-iptc.jpg",
            photo(vec![behind(iptc(&["river"]), b"left out"), comment()]),
            "",
        ),
        // A further image with bytes between its segments, behind the first one.
        (
            "stray-in-a-further-image.jpg",
            synth::jpeg(&spec_with(
                vec![xmp(&["river"])],
                in_front_of_all(&preview(2), b"stray\xff", 1),
            ))
            .unwrap(),
            "",
        ),
        // Their own place in the file, 33: behind 18 bytes of JFIF and 13 of the comment.
        (
            "stray-number.jpg",
            photo(vec![behind(comment(), b"place \x21\0\0\0 of it")]),
            "bytes between its segments, and a number in them may be a position",
        ),
        // More than a segment can hold is not searched.
        (
            "stray-large.jpg",
            photo(vec![
                behind(comment(), &[b'x'; 70_000]),
                behind(comment(), &[b'y'; 70_000]),
            ]),
            "bytes between its segments, and a number in them may be a position",
        ),
        // The maker note holds the place of stray bytes: 18 bytes of JFIF, 2 + 10 + 44 of the EXIF
        // block, 20 of the note, and 13 of the comment.
        (
            "place-of-stray.jpg",
            photo(vec![
                synth::exif_maker_note_segment(b"preview at \x6b\0\0\0 here").unwrap(),
                behind(comment(), b"left out"),
            ]),
            "EXIF block may hold the position of a camera segment or of bytes between the segments",
        ),
        (
            "stray-and-unlisted.jpg",
            synth::jpeg(&spec_with(vec![behind(comment(), b"left out")], preview(2))).unwrap(),
            "no index lists",
        ),
    ]
}

/// Photos whose list of image resources is split over several Photoshop segments directly behind each
/// other, with an IPTC block, which an edit joins into one segment.
pub fn split_lists() -> Vec<(&'static str, Vec<u8>)> {
    let river = iim(&[VERSION, (2, 25, b"river")]);
    let lakes = iim(&[VERSION, (2, 25, b"river"), (2, 25, b"lake")]);
    let (other, digest) = (&b"0123456789abcdef"[..], &DIGEST_OF_RIVER[..]);
    let padded = |data: &[u8]| RESOURCE_HEAD + data.len().next_multiple_of(2);
    let around = [(0x03ed, other), (0x0404, &river), (0x0425, digest), (0x040a, &[1])];
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    vec![
        // Between the resources.
        (
            "photoshop-split-two.jpg",
            photo(photoshop_split(&[(0x0404, &river), (0x03ed, other)], &[padded(&river)])),
        ),
        (
            "photoshop-split-three.jpg",
            photo(photoshop_split(
                &[(0x03ed, other), (0x0404, &lakes), (0x0425, digest)],
                &[padded(other), padded(other) + padded(&lakes)],
            )),
        ),
        // Inside the IPTC block, and behind it in front of its padding.
        (
            "photoshop-split-in-iptc.jpg",
            photo(photoshop_split(
                &[(0x0404, &river), (0x03ed, other)],
                &[RESOURCE_HEAD + 9, RESOURCE_HEAD + river.len()],
            )),
        ),
        // Inside the head of a resource.
        (
            "photoshop-split-in-head.jpg",
            photo(photoshop_split(
                &[(0x03ed, other), (0x0404, &river)],
                &[5, padded(other) + 3],
            )),
        ),
        // Among other segments, with a digest that matches and an XMP packet.
        (
            "photoshop-split-among-others.jpg",
            photo(
                [
                    vec![exif(true), seg(0xfe, b"a comment")],
                    photoshop_split(&around, &[2, padded(other) + 40, padded(other) + padded(&river) + 20]),
                    vec![xmp(&["river"]), seg(0xe5, b"camera-private-data")],
                    colour_profile(),
                ]
                .concat(),
            ),
        ),
        // With stray bytes and fill bytes between the parts.
        (
            "photoshop-split-between.jpg",
            photo(
                photoshop_split(&around, &[padded(other), padded(other) + 30])
                    .into_iter()
                    .zip([&b"stray\xff\xff"[..], b"\xff", b""])
                    .map(|(part, between)| [part, between.to_vec()].concat())
                    .collect(),
            ),
        ),
        // Parts with nothing in them.
        (
            "photoshop-split-empty-parts.jpg",
            photo(photoshop_split(
                &[(0x0404, &river), (0x03ed, other)],
                &[0, 0, padded(&river), padded(&river), padded(&river) + padded(other)],
            )),
        ),
    ]
}

/// Photos with several lists of image resources, which another segment or a marker without contents lies
/// between. The oracle edits each list on its own, and makes an IPTC block in each.
pub fn lists_apart() -> Vec<(&'static str, Vec<u8>)> {
    let river = iim(&[VERSION, (2, 25, b"river")]);
    let lakes = iim(&[VERSION, (2, 25, b"river"), (2, 25, b"lake")]);
    let (other, digest) = (&b"0123456789abcdef"[..], &DIGEST_OF_RIVER[..]);
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let between = || seg(0xfe, b"between");
    let unpadded = photoshop_unpadded().remove(0);
    let padded = |data: &[u8]| RESOURCE_HEAD + data.len().next_multiple_of(2);
    vec![
        // The block in the first list, and in the second.
        (
            "photoshop-apart.jpg",
            photo(vec![
                photoshop(&[(0x0404, &river)]),
                between(),
                photoshop(&[(0x03ed, other)]),
            ]),
        ),
        (
            "photoshop-apart-second.jpg",
            photo(vec![
                photoshop(&[(0x03ed, other)]),
                between(),
                photoshop(&[(0x040a, &[1]), (0x0404, &lakes), (0x0bb7, other)]),
            ]),
        ),
        // A digest that matches in another list than the block, in front of it and behind it.
        (
            "photoshop-apart-digest.jpg",
            photo(vec![
                photoshop(&[(0x03ed, other), (0x0425, digest)]),
                xmp(&["river"]),
                photoshop(&[(0x0404, &river), (0x040a, &[1])]),
            ]),
        ),
        (
            "photoshop-apart-digest-behind.jpg",
            photo(vec![
                exif(true),
                photoshop(&[(0x0404, &river)]),
                b"\xff\x01".to_vec(),
                photoshop(&[(0x0425, digest)]),
                between(),
            ]),
        ),
        // One that does not match.
        (
            "photoshop-apart-stale.jpg",
            photo(vec![
                xmp(&["river"]),
                photoshop(&[(0x0425, &[0x11; 16]), (0x03ed, other)]),
                between(),
                photoshop(&[(0x0404, &river)]),
            ]),
        ),
        // Lists that are split: the one with the block, and one without it.
        (
            "photoshop-apart-split.jpg",
            photo(
                [
                    photoshop_split(&[(0x03ed, other), (0x0bb7, other)], &[padded(other) + 5]),
                    vec![between()],
                    photoshop_split(
                        &[(0x0404, &river), (0x0425, digest), (0x040a, &[1])],
                        &[RESOURCE_HEAD + 9, padded(&river) + 20],
                    ),
                    vec![seg(0xed, b"Adobe_CM\0\x01"), photoshop(&[(0x0bb8, other)])],
                ]
                .concat(),
            ),
        ),
        // The last resource of a list in front has no padding, which is none only where lists come together.
        (
            "photoshop-apart-unpadded.jpg",
            photo(vec![unpadded, between(), photoshop(&[(0x0404, &river)])]),
        ),
        // No block in any of them.
        (
            "photoshop-apart-without-iptc.jpg",
            photo(vec![
                photoshop(&[(0x03ed, other)]),
                between(),
                photoshop(&[(0x040a, &[1])]),
            ]),
        ),
    ]
}

/// Photos whose list of image resources, with an IPTC block, does not fit one segment when an edit is
/// made: it is cut where a segment is full.
pub fn long_lists() -> Vec<(&'static str, Vec<u8>)> {
    let river = iim(&[VERSION, (2, 25, b"river")]);
    let filler = |length: usize| (0..length).map(|n| (n % 251) as u8).collect::<Vec<u8>>();
    let (first, last) = (filler(50_000), filler(40_000));
    let resources: [(u16, &[u8]); 3] = [(0x0bb7, &first), (0x0404, &river), (0x0bb8, &last)];
    let four: [(u16, &[u8]); 4] = [
        (0x0bb7, &first),
        (0x0404, &river),
        (0x0bb8, &last),
        (0x0bb9, &filler(60_001)),
    ];
    let full = filler(65_519 - 2 * RESOURCE_HEAD - river.len().next_multiple_of(2) - 1);
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    vec![
        (
            "photoshop-split-long.jpg",
            photo(photoshop_split(&resources, &[60_000])),
        ),
        // In four segments, cut inside the IPTC block and inside heads, among other segments.
        (
            "photoshop-split-long-among-others.jpg",
            photo(
                [
                    vec![exif(true), seg(0xfe, b"a comment")],
                    photoshop_split(
                        &four,
                        &[50_000 + RESOURCE_HEAD + 5, 50_000 + 2 * RESOURCE_HEAD + 30, 90_030],
                    ),
                    vec![xmp(&["river"]), seg(0xe5, b"camera-private-data")],
                    colour_profile(),
                ]
                .concat(),
            ),
        ),
        // In one segment that has no room for another byte.
        (
            "photoshop-full.jpg",
            photo(vec![photoshop(&[(0x0404, &river), (0x0bb7, &full)])]),
        ),
    ]
}

/// The Photoshop segments of a photo with several digests of its IPTC block, of which FastTagger goes
/// by the last, as ExifTool does when it reads (SPEC.md §10.5): `B` is the block with the keyword
/// `river`, `M` the digest that matches it, `S` and `T` digests of other blocks, `5` and `0` digests
/// of five bytes and of none, `x` and `y` other resources. `|` is a comment, which makes what follows
/// a list of its own.
pub fn digests(layout: &str) -> Vec<Vec<u8>> {
    let river = iim(&[VERSION, (2, 25, b"river")]);
    let resource = |kind: char| -> (u16, &[u8]) {
        match kind {
            'B' => (0x0404, &river),
            'M' => (0x0425, &DIGEST_OF_RIVER),
            'S' => (0x0425, &[0x11; 16]),
            'T' => (0x0425, &[0x22; 16]),
            '5' => (0x0425, &[0x33; 5]),
            '0' => (0x0425, &[]),
            'x' => (0x03ed, b"0123456789abcdef"),
            'y' => (0x0bb7, b"odd"),
            other => unreachable!("{other}"),
        }
    };
    let mut segments = Vec::new();
    for list in layout.split('|') {
        segments.push(synth::segment(0xfe, b"between").unwrap());
        segments.push(photoshop(&list.chars().map(resource).collect::<Vec<_>>()));
    }
    segments.split_off(1)
}

/// Photos with several digests of their IPTC block in one list of image resources. The oracle's reader
/// takes the last; where it makes a new digest, one is left of them.
pub fn digests_in_one_list() -> Vec<(&'static str, Vec<u8>)> {
    let of = |layout: &str| photo([vec![xmp(&["lake"])], digests(layout)].concat());
    let mut photos = vec![
        // The one that matches behind the other, and in front of it.
        ("digest-doubled-last.jpg", of("BSM")),
        ("digest-doubled-first.jpg", of("BMS")),
        // The same around the block and among other resources, and in front of the block.
        ("digest-doubled-around-last.jpg", of("SxByM")),
        ("digest-doubled-around-first.jpg", of("MxByS")),
        ("digest-doubled-in-front-last.jpg", of("SMB")),
        ("digest-doubled-in-front-first.jpg", of("xMSyB")),
        // Both match, none does, and three of them.
        ("digest-doubled-alike.jpg", of("BMxM")),
        ("digest-doubled-stale.jpg", of("BST")),
        ("digest-three.jpg", of("5xB0MM")),
    ];
    // In a list that is split, inside of a digest and between two.
    let parts = digests("xSBMy").remove(0);
    let list = &parts[18..];
    let part = |part: &[u8]| synth::segment(0xed, &[b"Photoshop 3.0\0", part].concat()).unwrap();
    let cuts = [RESOURCE_HEAD + 16 + 20, list.len() - 50];
    let split = [&list[..cuts[0]], &list[cuts[0]..cuts[1]], &list[cuts[1]..]].map(part);
    let segments = [vec![xmp(&["lake"])], split.to_vec()].concat();
    photos.push(("digest-doubled-split.jpg", photo(segments)));
    photos
}

/// Photos with several digests of their IPTC block in several lists of image resources.
pub fn digests_in_several_lists() -> Vec<(&'static str, Vec<u8>)> {
    let of = |layout: &str| photo([vec![xmp(&["lake"])], digests(layout)].concat());
    let mut photos = vec![
        // The one that matches in the last list and in the first, with the block in either.
        ("photoshop-apart-digests-last.jpg", of("S|BM")),
        ("photoshop-apart-digests-first.jpg", of("M|BS")),
        ("photoshop-apart-digests-behind-last.jpg", of("BS|M")),
        ("photoshop-apart-digests-behind-first.jpg", of("BM|S")),
        // Beside a list with the block alone, which is in the middle, and with other resources.
        ("photoshop-apart-digests-around-last.jpg", of("xS|By|5yM")),
        ("photoshop-apart-digests-around-first.jpg", of("xM|yB|S")),
        ("photoshop-apart-digests-three.jpg", of("S|xB|M|y|M")),
    ];
    // With the packet between the two lists, the second of which is split inside of its digest.
    let mut lists = digests("xS|BMy");
    let second = lists.pop().unwrap();
    let list = &second[18..];
    let part = |part: &[u8]| synth::segment(0xed, &[b"Photoshop 3.0\0", part].concat()).unwrap();
    let cut = list.len() - 28;
    lists[1] = xmp(&["lake"]);
    lists.extend([part(&list[..cut]), part(&list[cut..])]);
    photos.push(("photoshop-apart-digests-split.jpg", photo(lists)));
    photos
}

/// Photos with two IPTC blocks, which the oracle shows as `IPTC` and `IPTC2` and writes each with the edit,
/// as FastTagger does too (SPEC.md §10.5). In one list, with a digest of
/// the first block, of the second, or none; with captions; in two segments of one list; and in two lists,
/// which the oracle writes with a warning. Blocks that declare UTF-8 and hold their datasets in their order
/// are edited by both writers into the same bytes.
pub fn two_blocks() -> Vec<(&'static str, Vec<u8>)> {
    let block = |datasets: &[(u8, u8, &[u8])]| {
        let envelope: [(u8, u8, &[u8]); 3] = [(1, 0, &[0, 4]), (1, 90, b"\x1b%G"), VERSION];
        iim(&[&envelope[..], datasets].concat())
    };
    let (one, two) = (block(&[(2, 25, b"one")]), block(&[(2, 25, "två".as_bytes())]));
    let digest = |block: &[u8]| -> Vec<u8> {
        use md5::Digest;
        md5::Md5::digest(block).to_vec()
    };
    let (of_one, of_two) = (digest(&one), digest(&two));
    let captioned = (
        block(&[(2, 25, b"one"), (2, 120, b"first caption")]),
        block(&[(2, 25, b"two"), (2, 120, b"second caption")]),
    );
    let undeclared = |keywords: &[&str]| {
        let keywords = keywords.iter().map(|k| (2, 25, k.as_bytes()));
        iim(&[VERSION].into_iter().chain(keywords).collect::<Vec<_>>())
    };
    let city = iim(&[VERSION, (2, 25, b"two"), (2, 90, b"Oslo")]);
    vec![
        (
            "iptc-two-blocks.jpg",
            photo(vec![
                xmp(&["x1"]),
                photoshop(&[(0x0404, &one), (0x0404, &two), (0x0425, &of_one)]),
            ]),
        ),
        (
            "iptc-two-blocks-digest-of-second.jpg",
            photo(vec![
                xmp(&["x1"]),
                photoshop(&[(0x0404, &one), (0x0404, &two), (0x0425, &of_two)]),
            ]),
        ),
        (
            "iptc-two-blocks-without-digest.jpg",
            photo(vec![photoshop(&[(0x0404, &one), (0x040a, &[1]), (0x0404, &two)])]),
        ),
        (
            "iptc-two-blocks-captions.jpg",
            photo(vec![photoshop(&[(0x0404, &captioned.0), (0x0404, &captioned.1)])]),
        ),
        // Undeclared: the first of them goes where an edit takes out what it holds.
        (
            "iptc-two-blocks-undeclared.jpg",
            photo(vec![photoshop(&[
                (0x0404, &undeclared(&["one", "both"])),
                (0x0404, &city),
            ])]),
        ),
        (
            "iptc-two-segments.jpg",
            photo(vec![
                photoshop(&[(0x0404, &one)]),
                photoshop(&[(0x0404, &two), (0x0425, &of_one)]),
            ]),
        ),
        (
            "iptc-two-lists.jpg",
            photo(vec![
                photoshop(&[(0x0404, &one)]),
                synth::segment(0xfe, b"between").unwrap(),
                photoshop(&[(0x0404, &two)]),
            ]),
        ),
    ]
}

/// Photos whose structure keeps them read-only, whatever the edit is.
pub fn unverifiable() -> Vec<Unverifiable> {
    let case = |name, bytes, words| (name, bytes, RefusalCode::UnsupportedProfile, words);
    let mut cases: Vec<Unverifiable> = Vec::new();
    // The oracle corrects the positions inside, and FastTagger does not.
    cases.push(case("afcp.jpg", afcp(), "an AFCP trailer"));
    cases.extend(
        incomplete_extended_xmp()
            .into_iter()
            .map(|(name, segments, words)| case(name, photo(segments), words)),
    );
    cases
}

/// The profiles on which every writable tag is written alone.
pub const BASE: [&str; 4] = ["plain", "xmp", "iptc", "both"];

/// Every synthetic profile.
pub fn all() -> Vec<Profile> {
    let thumbnail = preview(9);
    let river = iim(&[VERSION, (2, 25, b"river")]);
    let utf8: (u8, u8, &[u8]) = (1, 90, b"\x1b%G");
    let cities: Vec<String> = (0..13).map(|n| format!("City number {n}")).collect();
    let mut doubled_text: Vec<(u8, u8, &[u8])> = vec![VERSION];
    doubled_text.extend(cities.iter().map(|city| (2u8, 90u8, city.as_bytes())));
    doubled_text.extend([(2, 25, &b"second"[..]), (2, 25, b"first")]);
    let cut_packet = synth::xmp_packet(&["river"]).replace("</rdf:RDF>", "");
    let mut cut_off = photo(vec![xmp(&["river"]), iptc(&["river"])]);
    cut_off.truncate(cut_off.len() / 2);
    let named = [
        // The picture itself.
        ("plain", photo(vec![])),
        (
            "no-jfif",
            synth::jpeg(&JpegSpec {
                jfif: false,
                ..spec_with(vec![xmp(&["old"])], vec![])
            })
            .unwrap(),
        ),
        ("restart-markers", coded(Coding::Baseline, 5)),
        ("multi-scan", coded(Coding::BaselineMultiScan, 0)),
        ("progressive", coded(Coding::Progressive, 0)),
        // Keywords where they are expected.
        ("xmp", photo(vec![xmp(&["old"])])),
        ("iptc", photo(vec![iptc(&["old"])])),
        ("both", photo(vec![xmp(&["old", "two"]), iptc(&["old", "two"])])),
        // IPTC: the coding of its text, its order, its other datasets, its digest.
        (
            "iptc-declared-utf8",
            photo(vec![iptc_of(&[
                (1, 0, &[0, 4]),
                utf8,
                VERSION,
                (2, 25, "blåbær".as_bytes()),
            ])]),
        ),
        (
            "iptc-utf8-without-envelope-version",
            photo(vec![iptc_of(&[utf8, VERSION, (2, 25, "øy".as_bytes())])]),
        ),
        (
            "iptc-undeclared-utf8",
            photo(vec![iptc_of(&[VERSION, (2, 25, "blåbær".as_bytes())])]),
        ),
        ("iptc-8-bit", photo(vec![iptc_of(&[VERSION, (2, 25, b"bl\xe5b\xe6r")])])),
        // Text of an older code page in several tags, and beside XMP that holds the same.
        (
            "iptc-8-bit-text",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 5, b"t\xeetle"),
                (2, 25, b"bl\xe5b\xe6r"),
                (2, 25, b"river"),
                (2, 80, b"Bj\xf8rn"),
                (2, 120, b"caf\xe9"),
            ])]),
        ),
        (
            "iptc-8-bit-and-xmp",
            photo(vec![
                xmp(&["blåbær", "river"]),
                iptc_of(&[VERSION, (2, 25, b"bl\xe5b\xe6r"), (2, 25, b"river")]),
            ]),
        ),
        // Declared: ISO 8859-1, another set beside which ASCII is what it is, and one that is not.
        (
            "iptc-declared-latin-1",
            photo(vec![iptc_of(&[
                (1, 90, b"\x1b-A"),
                VERSION,
                (2, 25, b"bl\xe5b\xe6r"),
                (2, 25, b"river"),
                (2, 120, b"caf\xe9"),
            ])]),
        ),
        (
            "iptc-other-character-set",
            photo(vec![iptc_of(&[
                (1, 90, b"\x1b-B"),
                VERSION,
                (2, 25, b"bl\xe5"),
                (2, 90, b"Oslo"),
            ])]),
        ),
        (
            "iptc-unknown-character-set",
            photo(vec![iptc_of(&[(1, 90, b"\x1b(J"), VERSION, (2, 25, b"river")])]),
        ),
        (
            "iptc-fields",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 5, b"Title"),
                (2, 25, b"one"),
                (2, 80, b"First author"),
                (2, 90, b"Oslo"),
                (2, 25, b"two"),
                (2, 80, b"Second author"),
                (2, 101, b"Norway"),
                (2, 105, b"Headline"),
                (2, 116, b"Nobody"),
                (2, 120, b"line one\rline two"),
            ])]),
        ),
        ("iptc-doubled-text", photo(vec![iptc_of(&doubled_text)])),
        (
            "iptc-other-records",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 25, b"river"),
                (2, 231, b"\x01\x02"),
                (3, 10, &[1]),
                (7, 10, &[2]),
            ])]),
        ),
        (
            "iptc-dates",
            photo(vec![iptc_of(&[
                (1, 70, b"20240102"),
                (1, 80, b"101112-0130"),
                VERSION,
                (2, 25, b"river"),
                (2, 47, b"20240102"),
                (2, 47, b"00000000"),
                (2, 55, b"20240102"),
                (2, 60, b"101112+0000"),
                (2, 62, b"2024"),
                (2, 63, b"10:11:12"),
            ])]),
        ),
        (
            "iptc-numbers",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 25, b"river"),
                (2, 200, b""),
                (3, 20, &[1, 2, 3]),
                (3, 55, &[7]),
                (3, 86, &[1; 9]),
                (3, 110, &[0xff; 8]),
            ])]),
        ),
        (
            "iptc-odd-text",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 5, b"padded\0\0"),
                (2, 25, b" one "),
                (2, 25, b"two\0"),
                (2, 80, b""),
                (2, 90, b"  Oslo "),
                (2, 105, b""),
                (2, 116, b"a\0b"),
                (2, 120, b"tab\tand\x01control"),
            ])]),
        ),
        (
            "iptc-declared-utf8-damaged",
            photo(vec![iptc_of(&[
                (1, 0, &[0, 4]),
                utf8,
                VERSION,
                (2, 25, b"good"),
                (2, 25, b"bl\xe5"),
                (2, 90, b"\xc3\xa5\xff"),
            ])]),
        ),
        (
            "iptc-unnamed-datasets",
            photo(vec![iptc_of(&[
                (1, 99, b"envelope"),
                VERSION,
                (2, 25, b"river"),
                (2, 254, "blå".as_bytes()),
                (2, 254, b"\x01\x02"),
                (4, 5, b"unknown record"),
                (240, 1, b"FotoStation"),
            ])]),
        ),
        (
            "iptc-binary",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 25, b"river"),
                (2, 125, b"caption"),
                (3, 70, b"abc"),
                (8, 10, b"first"),
                (8, 10, b"second one"),
            ])]),
        ),
        // Binary data that is not UTF-8 beside text that is.
        (
            "iptc-preview",
            photo(vec![iptc_of(&[
                VERSION,
                (2, 25, "blåbær".as_bytes()),
                (2, 125, b"\xff\x00\xfe"),
                (2, 200, &[0, 11]),
                (2, 201, &[0, 1]),
                (2, 202, b"\xff\xd8\xff\xd9"),
            ])]),
        ),
        // Something else than the declaration in the envelope, and no version of it.
        (
            "iptc-envelope",
            photo(vec![iptc_of(&[
                (1, 30, b"service"),
                utf8,
                VERSION,
                (2, 25, "blåbær".as_bytes()),
            ])]),
        ),
        // What the native reader refuses and the oracle reads.
        (
            "iptc-extended-dataset",
            photo(vec![photoshop(&[(
                0x0404,
                &[iim(&[VERSION]).as_slice(), b"\x1c\x02\x19\x80\x04\0\0\0\x05river"].concat(),
            )])]),
        ),
        (
            "iptc-damaged-length",
            photo(vec![photoshop(&[(0x0404, &river[..river.len() - 1])])]),
        ),
        (
            "iptc-doubled-block",
            photo(vec![photoshop(&[(0x0404, &river), (0x0404, &river)])]),
        ),
        (
            "digest-matching",
            photo(vec![photoshop(&[(0x0404, &river), (0x0425, &DIGEST_OF_RIVER)])]),
        ),
        (
            "digest-matching-declared-utf8",
            photo(vec![photoshop(&[
                (
                    0x0404,
                    &iim(&[(1, 0, &[0, 4]), utf8, VERSION, (2, 25, "blåbær".as_bytes())]),
                ),
                (0x0425, &DIGEST_OF_DECLARED),
            ])]),
        ),
        (
            "digest-stale",
            photo(vec![
                xmp(&["old"]),
                photoshop(&[(0x0404, &river), (0x0425, &[0x11; 16])]),
            ]),
        ),
        (
            "photoshop-resources",
            photo(vec![photoshop(&[
                (0x03ed, &[0, 72, 0, 0, 0, 1, 0, 1, 0, 72, 0, 0, 0, 1, 0, 1]),
                (0x0404, &river),
                (0x040a, &[1]),
            ])]),
        ),
        ("photoshop-without-iptc", photo(vec![photoshop(&[(0x040a, &[1])])])),
        // XMP: the forms of its properties.
        (
            "xmp-languages",
            photo(vec![packet(
                "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>Title</rdf:li>\
                 <rdf:li xml:lang='de'>Titel</rdf:li><rdf:li xml:lang='nb-NO'>Tittel</rdf:li></rdf:Alt></dc:title>\
                 <dc:description><rdf:Alt><rdf:li xml:lang='de'>Nur Deutsch</rdf:li></rdf:Alt></dc:description>",
            )]),
        ),
        (
            "xmp-fields",
            photo(vec![packet(
                "<dc:subject><rdf:Bag><rdf:li>one</rdf:li><rdf:li>two</rdf:li><rdf:li>one</rdf:li></rdf:Bag></dc:subject>\
                 <lr:hierarchicalSubject><rdf:Bag><rdf:li>a|b</rdf:li><rdf:li>a|c</rdf:li></rdf:Bag></lr:hierarchicalSubject>\
                 <dc:creator><rdf:Seq><rdf:li>First</rdf:li><rdf:li>Second</rdf:li></rdf:Seq></dc:creator>\
                 <dc:rights><rdf:Alt><rdf:li xml:lang='x-default'>Nobody</rdf:li></rdf:Alt></dc:rights>\
                 <photoshop:City>Oslo</photoshop:City><photoshop:Country>Norway</photoshop:Country>\
                 <photoshop:Headline>Headline</photoshop:Headline><xmp:Rating>4</xmp:Rating>",
            )]),
        ),
        (
            "xmp-attributes",
            photo(vec![rdf(
                "<rdf:Description rdf:about='' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' \
                 xmlns:xmp='http://ns.adobe.com/xap/1.0/' photoshop:City='Oslo' xmp:Rating='3'/>",
            )]),
        ),
        (
            "xmp-structures",
            photo(vec![packet(
                "<mwg-rs:Regions rdf:parseType='Resource'><mwg-rs:RegionList><rdf:Bag>\
                 <rdf:li rdf:parseType='Resource'><mwg-rs:Name>First</mwg-rs:Name><mwg-rs:Type>Face</mwg-rs:Type></rdf:li>\
                 <rdf:li><rdf:Description><mwg-rs:Name>Second</mwg-rs:Name></rdf:Description></rdf:li>\
                 </rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>",
            )]),
        ),
        (
            "xmp-doubled-property",
            photo(vec![rdf(&[
                description("<photoshop:City>One</photoshop:City>"),
                description("<photoshop:City>Two</photoshop:City>"),
                description("<photoshop:City>Three</photoshop:City>"),
            ]
            .concat())]),
        ),
        (
            "xmp-text",
            photo(vec![packet(
                "<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>line one&#xA;line; two | three</rdf:li></rdf:Alt></dc:description>\
                 <dc:subject><rdf:Bag><rdf:li>&lt;a&gt; &amp; b</rdf:li><rdf:li><![CDATA[<c>]]></rdf:li><rdf:li>2024</rdf:li><rdf:li>true</rdf:li></rdf:Bag></dc:subject>\
                 <photoshop:City> Oslo </photoshop:City>",
            )]),
        ),
        (
            "xmp-empty-values",
            photo(vec![packet(
                "<dc:subject><rdf:Bag></rdf:Bag></dc:subject><photoshop:City></photoshop:City>",
            )]),
        ),
        (
            "xmp-unknown-namespace",
            photo(vec![packet(
                "<own:Thing>value</own:Thing><own:List><rdf:Bag><rdf:li>x</rdf:li></rdf:Bag></own:List>",
            )]),
        ),
        ("xmp-cut-off", photo(vec![synth::xmp_segment(&cut_packet).unwrap()])),
        // EXIF.
        ("exif-little-endian", photo(vec![exif(true)])),
        ("exif-big-endian", photo(vec![exif(false)])),
        (
            "exif-thumbnail",
            photo(vec![synth::exif_segment(6, Some(&thumbnail)).unwrap()]),
        ),
        (
            "exif-maker-note",
            photo(vec![
                synth::exif_maker_note_segment(b"a camera's private notes").unwrap(),
                iptc(&["river"]),
            ]),
        ),
        // A directory that promises more entries than there are bytes.
        (
            "exif-damaged",
            photo(vec![
                synth::segment(0xe1, b"Exif\0\0II\x2a\0\x08\0\0\0\xff\0\x12\x01").unwrap(),
            ]),
        ),
        // Other segments.
        ("colour-profile", photo(colour_profile())),
        (
            "text-segments",
            photo(vec![
                synth::segment(0xfe, b"a comment").unwrap(),
                synth::segment(0xec, b"[picture info]\r\nResolution=1\r\n").unwrap(),
            ]),
        ),
        (
            "gopro",
            photo(vec![
                iptc(&["river"]),
                synth::gopro_segment("Photo Global Settings").unwrap(),
            ]),
        ),
        // What keeps a photo read-only.
        ("xmp-doubled-segment", photo(vec![xmp(&["one"]), xmp(&["two"])])),
        ("photoshop-doubled-segment", photo(vec![iptc(&["one"]), iptc(&["two"])])),
        ("exif-doubled-segment", photo(vec![exif(true), exif(false)])),
        (
            "photoshop-damaged",
            photo(vec![synth::segment(0xed, b"Photoshop 3.0\0no resource").unwrap()]),
        ),
        ("photoshop-split-misfit", photo(photoshop_misfit())),
        ("photoshop-split-unpadded", photo(photoshop_unpadded())),
        ("photoshop-cut-apart", photo(photoshop_cut_apart())),
        // Extended XMP: in one segment, in several, with the parts and the packet in another order,
        // and with a property that is in both parts.
        (
            "extended-xmp",
            photo(with_extended_xmp(IN_THE_EXTENDED_PART, 200, 60_000)),
        ),
        (
            "extended-xmp-parts",
            photo(with_extended_xmp(IN_THE_EXTENDED_PART, 150_000, 65_458)),
        ),
        ("extended-xmp-reordered", {
            let mut segments = with_extended_xmp(IN_THE_EXTENDED_PART, 900, 400);
            segments.rotate_left(2);
            segments.push(iptc(&["old"]));
            photo(segments)
        }),
        (
            "extended-xmp-both",
            photo(with_extended_xmp(
                "<dc:subject><rdf:Bag><rdf:li>extended</rdf:li></rdf:Bag></dc:subject>",
                200,
                60_000,
            )),
        ),
        (
            "content-credentials",
            photo(vec![synth::segment(0xeb, b"JP\0\x01\0\0\0\x01\0\0\0\x08jumb").unwrap()]),
        ),
        ("cut-off", cut_off),
        ("stray-bytes", in_front_of_the_packet(b"stray")),
        ("fill-bytes", in_front_of_the_packet(b"\xff\xff")),
    ];
    let mut profiles: Vec<Profile> = named
        .into_iter()
        .chain(xmp_forms())
        .map(|(name, bytes)| Profile { name, bytes })
        .collect();
    profiles.extend(
        understood_trailers()
            .into_iter()
            .chain(movable_exif())
            .map(|(name, bytes, _)| Profile { name, bytes }),
    );
    let moved = movable_segments().into_iter();
    profiles.extend(moved.map(|(name, bytes)| Profile { name, bytes }));
    profiles.extend(lifted().into_iter().map(|(name, bytes, _)| Profile { name, bytes }));
    profiles.extend(
        unverifiable()
            .into_iter()
            .map(|(name, bytes, _, _)| Profile { name, bytes }),
    );
    profiles
}

/// Profiles for the comparison of a native reader only: the oracle does not give the same answer
/// each time, so it cannot be held against itself.
pub fn unsteady() -> Vec<Profile> {
    let lists = ["<rdf:li>a</rdf:li>", "<rdf:li>b</rdf:li><rdf:li>c</rdf:li>"];
    let lists = lists.map(|items| description(&format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>")));
    vec![Profile {
        name: "xmp-doubled-list",
        bytes: photo(vec![rdf(&lists.concat())]),
    }]
}

/// The profile with this name.
pub fn named(name: &str) -> Vec<u8> {
    let found = all().into_iter().find(|profile| profile.name == name);
    found.expect("a profile with this name").bytes
}
