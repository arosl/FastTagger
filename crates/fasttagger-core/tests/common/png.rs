//! The synthetic PNG profiles of the tests, made by code (SPEC.md §17.8): the
//! metadata of every JPEG profile in the chunks of a PNG, and the forms that only a PNG has.

use super::profiles::{self, Profile};
use super::shadow::{Finding, Refused, Rule, Step, What};
use fasttagger_core::jpeg::{self, SegmentClass};
use fasttagger_core::synth::{self, PngSpec};

pub fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    synth::png_chunk(kind, data).unwrap()
}

pub fn text(keyword: &str, text: &[u8]) -> Vec<u8> {
    synth::png_text_chunk(keyword, text).unwrap()
}

pub fn compressed(keyword: &str, text: &[u8]) -> Vec<u8> {
    synth::png_compressed_text_chunk(keyword, text).unwrap()
}

/// The standard chunk with an XMP packet.
pub fn packet_chunk(packet: &str) -> Vec<u8> {
    synth::png_xmp_chunk(packet).unwrap()
}

pub fn xmp(keywords: &[&str]) -> Vec<u8> {
    packet_chunk(&synth::xmp_packet(keywords))
}

pub fn iptc(keywords: &[&str]) -> Vec<u8> {
    synth::png_iptc_chunk(keywords).unwrap()
}

/// A raw profile in a compressed text chunk, as ImageMagick names and writes it.
pub fn profile_chunk(name: &str, data: &[u8]) -> Vec<u8> {
    compressed(&format!("Raw profile type {name}"), &synth::png_raw_profile(name, data))
}

/// A list of image resources.
pub fn resources(resources: &[(u16, &[u8])]) -> Vec<u8> {
    let all = resources
        .iter()
        .map(|(id, data)| synth::photoshop_resource(*id, data).unwrap());
    all.collect::<Vec<_>>().concat()
}

pub fn spec_with(chunks: Vec<Vec<u8>>) -> PngSpec {
    PngSpec {
        width: 96,
        height: 64,
        chunks,
        ..PngSpec::default()
    }
}

pub fn photo(chunks: Vec<Vec<u8>>) -> Vec<u8> {
    synth::png(&spec_with(chunks)).unwrap()
}

/// The same picture's PNG with its chunks behind the image data.
pub fn photo_behind(behind: Vec<Vec<u8>>) -> Vec<u8> {
    let spec = PngSpec {
        behind,
        ..spec_with(Vec::new())
    };
    synth::png(&spec).unwrap()
}

/// An IPTC block with these keywords.
pub fn block(keywords: &[&str]) -> Vec<u8> {
    let mut datasets: Vec<(u8, u8, &[u8])> = vec![(2, 0, &[0, 4])];
    datasets.extend(keywords.iter().map(|k| (2, 25, k.as_bytes())));
    profiles::iim(&datasets)
}

/// The segments of a JPEG that hold metadata which a PNG can hold, as its chunks.
pub fn chunks_of(segments: &[(SegmentClass, Vec<u8>)]) -> Vec<Vec<u8>> {
    let mut lists: Vec<u8> = Vec::new();
    let mut chunks = Vec::new();
    for (class, whole) in segments {
        let content = |header: &[u8]| whole[4 + header.len()..].to_vec();
        match class {
            SegmentClass::Exif => chunks.push(chunk(b"eXIf", &content(b"Exif\0\0"))),
            SegmentClass::PhotoshopIrb => lists.extend(content(b"Photoshop 3.0\0")),
            SegmentClass::Xmp => {
                let packet = content(b"http://ns.adobe.com/xap/1.0/\0");
                chunks.push(chunk(b"iTXt", &[b"XML:com.adobe.xmp\0\0\0\0\0", &packet[..]].concat()));
            }
            _ => {}
        }
    }
    if !lists.is_empty() {
        let text = synth::png_raw_profile("iptc", &lists);
        chunks.insert(0, compressed("Raw profile type iptc", &text));
    }
    chunks
}

/// The metadata of a JPEG in a PNG. `None` for one without any, or with some that a PNG has no place for.
pub fn from_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let structure = jpeg::inspect(bytes);
    let held = [
        SegmentClass::Exif,
        SegmentClass::PhotoshopIrb,
        SegmentClass::Xmp,
        SegmentClass::ExtendedXmp,
    ];
    let segments: Vec<(SegmentClass, Vec<u8>)> = structure
        .segments
        .iter()
        .filter(|segment| held.contains(&segment.class))
        .map(|segment| {
            let (from, to) = (segment.offset as usize, (segment.offset + segment.length) as usize);
            (segment.class, bytes[from..to].to_vec())
        })
        .collect();
    let has_extended = segments.iter().any(|(class, _)| *class == SegmentClass::ExtendedXmp);
    let several = |class: SegmentClass| segments.iter().filter(|(c, _)| *c == class).count() > 1;
    if segments.is_empty() || has_extended || several(SegmentClass::Exif) || several(SegmentClass::Xmp) {
        return None;
    }
    Some(photo(chunks_of(&segments)))
}

/// Every profile: those of the JPEGs under their own names, which the rules of the comparison go by (a PNG
/// with the same metadata as another one is left out), and those of this format alone.
pub fn all() -> Vec<Profile> {
    let mut found: Vec<Profile> = own();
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

/// A picture with several frames: the first is the picture itself.
pub fn animation(chunks: Vec<Vec<u8>>) -> Vec<u8> {
    let control = |number: u32| -> Vec<u8> {
        let words = [number, 96, 64, 0, 0];
        let mut data: Vec<u8> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
        data.extend_from_slice(&[0, 1, 0, 10, 0, 0]);
        chunk(b"fcTL", &data)
    };
    // The picture itself is the second frame once more: its data, behind a number.
    let plain = photo(Vec::new());
    let at = plain.windows(4).position(|window| window == b"IDAT").unwrap();
    let length = u32::from_be_bytes(plain[at - 4..at].try_into().unwrap()) as usize;
    let data = [&2u32.to_be_bytes()[..], &plain[at + 4..at + 4 + length]].concat();
    let animated = [&2u32.to_be_bytes()[..], &0u32.to_be_bytes()[..]].concat();
    let spec = PngSpec {
        chunks: [vec![chunk(b"acTL", &animated)], chunks, vec![control(0)]].concat(),
        behind: vec![control(1), chunk(b"fdAT", &data)],
        ..spec_with(Vec::new())
    };
    synth::png(&spec).unwrap()
}

/// A chunk of Apple's that holds how far the image data is from itself.
pub fn image_data_index() -> Vec<u8> {
    let words: [u32; 7] = [2, 0, 32, 40, 32, 32, 40];
    chunk(
        b"iDOT",
        &words.iter().flat_map(|word| word.to_be_bytes()).collect::<Vec<_>>(),
    )
}

/// Chunks of every kind that the specification names, and one that it does not.
pub fn usual_chunks() -> Vec<Vec<u8>> {
    let chromaticities: Vec<u8> = [31270u32, 32900, 64000, 33000, 30000, 60000, 15000, 6000]
        .iter()
        .flat_map(|word| word.to_be_bytes())
        .collect();
    vec![
        chunk(b"cHRM", &chromaticities),
        chunk(b"gAMA", &45_455u32.to_be_bytes()),
        chunk(b"sBIT", &[8, 8, 8]),
        chunk(b"bKGD", &[0; 6]),
        chunk(b"pHYs", &[0, 0, 11, 19, 0, 0, 11, 19, 1]),
        chunk(b"tIME", &[7, 230, 1, 2, 3, 4, 5]),
        chunk(b"prVt", b"private data that nobody knows"),
    ]
}

fn own() -> Vec<Profile> {
    let old = synth::xmp_packet(&["old", "river"]);
    let md5 = |data: &[u8]| {
        use md5::{Digest, Md5};
        Md5::digest(data).to_vec()
    };
    let resolution: &[u8] = &[0, 72, 0, 0, 0, 1, 0, 2, 0, 72, 0, 0, 0, 1, 0, 2];
    let kept = block(&["old", "kept"]);
    let list = resources(&[(0x0404, &kept)]);
    let full = resources(&[(0x03ed, resolution), (0x0404, &kept), (0x0425, &md5(&kept))]);
    let stale = resources(&[(0x0404, &kept), (0x0425, &[0x11; 16])]);
    let international = |language, translated, packed| {
        synth::png_international_text_chunk("XML:com.adobe.xmp", (language, translated), old.as_bytes(), packed)
            .unwrap()
    };
    let exif = |segment: Vec<u8>| chunk(b"eXIf", &segment[10..]);
    let with = |name: &'static str, chunks: Vec<Vec<u8>>| Profile {
        name,
        bytes: photo(chunks),
    };
    let tailed = |trailer: &[u8]| {
        let spec = PngSpec {
            trailer: trailer.to_vec(),
            ..spec_with(vec![xmp(&["old"])])
        };
        synth::png(&spec).unwrap()
    };
    let in_parts = PngSpec {
        data_chunks: 5,
        ..spec_with(vec![xmp(&["old"])])
    };
    let mut usual = usual_chunks();
    usual.insert(3, xmp(&["old"]));
    vec![
        with("png-plain", vec![]),
        with("png-xmp", vec![xmp(&["old", "river"])]),
        with("png-iptc", vec![iptc(&["old", "river"])]),
        with("png-both", vec![iptc(&["old", "river"]), xmp(&["old", "river"])]),
        with("png-xmp-in-front", vec![xmp(&["old"]), iptc(&["old"])]),
        with("png-xmp-compressed", vec![international("", "", true)]),
        with("png-xmp-translated-keyword", vec![international("", "XMP data", false)]),
        with("png-xmp-language", vec![international("en", "XMP data", false)]),
        with("png-xmp-plain-text", vec![text("XML:com.adobe.xmp", old.as_bytes())]),
        with(
            "png-xmp-compressed-text",
            vec![compressed("XML:com.adobe.xmp", old.as_bytes())],
        ),
        with("png-xmp-raw-profile", vec![profile_chunk("xmp", old.as_bytes())]),
        with(
            "png-xmp-raw-app1",
            vec![profile_chunk(
                "APP1",
                &[b"http://ns.adobe.com/xap/1.0/\0", old.as_bytes()].concat(),
            )],
        ),
        Profile {
            name: "png-xmp-behind",
            bytes: photo_behind(vec![xmp(&["old", "river"])]),
        },
        Profile {
            name: "png-both-behind",
            bytes: photo_behind(vec![
                chunk(b"tIME", &[7, 230, 1, 2, 3, 4, 5]),
                iptc(&["old"]),
                xmp(&["old"]),
            ]),
        },
        with("png-iptc-bare", vec![profile_chunk("iptc", &kept)]),
        with(
            "png-iptc-plain-text",
            vec![text("Raw profile type iptc", &synth::png_raw_profile("iptc", &list))],
        ),
        with("png-iptc-8bim", vec![profile_chunk("8bim", &full)]),
        with(
            "png-iptc-resources",
            vec![profile_chunk("iptc", &full), xmp(&["old", "kept"])],
        ),
        with(
            "png-iptc-digest-stale",
            vec![profile_chunk("iptc", &stale), xmp(&["old"])],
        ),
        with(
            "png-iptc-without-a-block",
            vec![profile_chunk("iptc", &resources(&[(0x03ed, resolution)]))],
        ),
        // What ImageMagick makes of a JPEG with both.
        with(
            "png-imagemagick",
            vec![
                profile_chunk("8bim", &resources(&[(0x0404, &kept), (0x0425, &md5(&kept))])),
                text("Raw profile type iptc", &synth::png_raw_profile("iptc", &kept)),
                profile_chunk("xmp", old.as_bytes()),
            ],
        ),
        with(
            "png-exif",
            vec![exif(synth::exif_segment(6, None).unwrap()), xmp(&["old"])],
        ),
        with(
            "png-exif-raw-profile",
            vec![
                profile_chunk("exif", &synth::exif_segment(6, None).unwrap()[4..]),
                xmp(&["old"]),
            ],
        ),
        with(
            "png-exif-thumbnail",
            vec![exif(synth::exif_segment(1, Some(&profiles::preview(3))).unwrap())],
        ),
        with(
            "png-exif-maker-note",
            vec![
                xmp(&["old"]),
                exif(synth::exif_maker_note_segment(b"a maker's note").unwrap()),
            ],
        ),
        with(
            "png-texts",
            vec![
                text(
                    "Title",
                    "Bl\u{e5}b\u{e6}r"
                        .chars()
                        .map(|c| c as u8)
                        .collect::<Vec<_>>()
                        .as_slice(),
                ),
                text("Creation Time", b"2026"),
                text("Title", b"another title"),
                compressed("Comment", b"a long comment"),
                synth::png_international_text_chunk("Description", ("nb", ""), "bl\u{e5}".as_bytes(), false).unwrap(),
                synth::png_international_text_chunk("Author", ("", ""), "S\u{f8}ren".as_bytes(), true).unwrap(),
                xmp(&["old"]),
            ],
        ),
        with("png-usual-chunks", usual),
        with("png-image-data-index", vec![xmp(&["old"]), image_data_index()]),
        Profile {
            name: "png-image-data-in-parts",
            bytes: synth::png(&in_parts).unwrap(),
        },
        Profile {
            name: "png-animation",
            bytes: animation(vec![xmp(&["old"])]),
        },
        with(
            "png-content-credentials",
            vec![xmp(&["old"]), chunk(b"caBX", b"\0\0\0\x0cjumbdata")],
        ),
        with("png-signed", vec![xmp(&["old"]), chunk(b"dSIG", b"a signature")]),
        with(
            "png-unknown-critical-chunk",
            vec![chunk(b"ABCd", b"unknown"), xmp(&["old"])],
        ),
        Profile {
            name: "png-trailer",
            bytes: tailed(b"bytes behind the end of the image"),
        },
        Profile {
            name: "png-trailer-png",
            bytes: tailed(&photo(vec![xmp(&["another"])])),
        },
    ]
}

/// A PNG that no edit may change: the name, the file, and words of the reason.
pub fn unverifiable() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let good = photo(vec![xmp(&["old"])]);
    let broken = |at: usize| {
        let mut bytes = good.clone();
        bytes[at] ^= 0x55;
        bytes
    };
    let place = |kind: &[u8; 4]| good.windows(4).position(|window| window == kind).unwrap();
    let without_start = [&good[..8], &good[8 + 25..]].concat();
    vec![
        (
            "png-checksum-of-the-data",
            broken(place(b"IDAT") + 8),
            "the checksum of a chunk is wrong",
        ),
        (
            "png-checksum-of-the-packet",
            // The checksum itself, which is in front of the length of the next chunk.
            broken(place(b"IDAT") - 6),
            "the checksum of a chunk is wrong",
        ),
        (
            "png-cut-in-the-data",
            good[..place(b"IDAT") + 20].to_vec(),
            "it ends inside a chunk",
        ),
        (
            "png-without-an-end",
            good[..good.len() - 12].to_vec(),
            "it has no end of the picture data",
        ),
        (
            "png-without-a-header",
            without_start,
            "it does not start with the header of a picture",
        ),
        (
            "png-without-image-data",
            [&good[..place(b"IDAT") - 4], &good[good.len() - 12..]].concat(),
            "it has no picture data",
        ),
        (
            "png-two-packets",
            photo(vec![xmp(&["old"]), xmp(&["other"])]),
            "more than one XMP packet",
        ),
        (
            "png-two-packets-in-two-forms",
            photo(vec![
                xmp(&["old"]),
                profile_chunk("xmp", synth::xmp_packet(&["other"]).as_bytes()),
            ]),
            "more than one XMP packet",
        ),
    ]
}

/// A PNG whose IPTC block cannot be edited: the name, the file, and words of the reason.
pub fn unverifiable_iptc() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let (one, other) = (block(&["one"]), block(&["other"]));
    let twice = resources(&[(0x0404, &one), (0x0404, &one)]);
    vec![
        (
            "png-iptc-two-blocks",
            photo(vec![
                profile_chunk("8bim", &resources(&[(0x0404, &one)])),
                profile_chunk("iptc", &other),
            ]),
            "more than one IPTC block",
        ),
        (
            "png-iptc-two-in-one-list",
            photo(vec![profile_chunk("iptc", &twice)]),
            "more than one IPTC block",
        ),
        (
            "png-iptc-one-name-twice",
            photo(vec![profile_chunk("iptc", &one), profile_chunk("iptc", &one)]),
            "two profiles with IPTC data under one name",
        ),
        (
            "png-iptc-no-list",
            photo(vec![profile_chunk("iptc", b"neither a list nor a block")]),
            "a profile with IPTC data is not a list of image resources",
        ),
        (
            // A keyword and nothing behind it.
            "png-iptc-keyword-alone",
            photo(vec![chunk(b"zTXt", b"Raw profile type iptc")]),
            "a profile with IPTC data cannot be read",
        ),
        (
            "png-iptc-not-a-profile",
            photo(vec![compressed("Raw profile type iptc", b"no digits at all")]),
            "a profile with IPTC data cannot be read",
        ),
    ]
}

/// The allowed differences of a PNG, besides those of the containers themselves ([`super::shadow::RULES`]).
pub const PNG_RULES: &[Rule] = &[
    Rule {
        name: "png-iptc-two-blocks",
        why: "two IPTC blocks in a PNG are one entry, present and not decoded, and not edited (two blocks \
              are written in a JPEG only); the oracle reads both",
        fixture: "photoshop-doubled-segment",
        allows: |f| {
            let doubled = ["iptc-doubled-block", "photoshop-doubled-segment"].contains(&f.profile);
            let two = doubled || profiles::two_blocks().iter().any(|(name, _)| *name == f.profile);
            let unread = match &f.what {
                What::Tag(m) => {
                    let of_iptc = ["IPTC", super::shadow::IPTC_DIGEST].contains(&m.family);
                    f.step == Step::Read && of_iptc && m.subject.is_empty()
                }
                _ => false,
            };
            two && unread
        },
    },
    Rule {
        name: "png-behind-the-image",
        why: "the oracle moves what lies behind the image data in front of it; here it stays where it is",
        fixture: "png-xmp-behind",
        allows: |f| {
            let moved = ["png-xmp-behind", "png-both-behind"].contains(&f.profile);
            let place = |text: &String| text.ends_with(" is not where it must be");
            moved && only_the_subject(f).is_some_and(|violations| violations.iter().all(place))
        },
    },
    Rule {
        name: "png-image-data-index",
        why: "the oracle puts a new chunk between Apple's index of the image data and that data, and the \
              distance in it is wrong then; here it goes in front of both",
        fixture: "png-image-data-index",
        allows: |f| {
            let expected = |text: &String| {
                text.ends_with(" is not where it must be") || text.starts_with("the index of the picture data (iDOT)")
            };
            f.profile == "png-image-data-index"
                && only_the_subject(f).is_some_and(|violations| violations.iter().all(expected))
        },
    },
    Rule {
        name: "png-packet-in-an-old-form",
        why: "of a packet in a raw profile the oracle edits that and makes a second one in the standard chunk; \
              here there is one packet, and it is in the standard chunk",
        fixture: "png-xmp-raw-profile",
        allows: |f| {
            let old = ["png-xmp-raw-profile", "png-xmp-raw-app1", "png-imagemagick"].contains(&f.profile);
            match &f.what {
                What::Tag(m) => {
                    let once = m.oracle.len() == 2 && m.subject.len() == 1 && m.oracle.contains(&m.subject[0]);
                    let note = m.group == "XMP-x" && m.name == "XMPToolkit";
                    old && f.step == Step::Prepared && m.family == "XMP" && (once || note)
                }
                _ => {
                    let second = |text: &String| {
                        text.ends_with(" is not where it must be")
                            || text.ends_with("the file has more than one XMP packet.")
                            || (text.starts_with("the tag XMP-") && text.ends_with(" does not hold the planned value"))
                    };
                    old && only_the_subject(f).is_some_and(|violations| violations.iter().all(second))
                }
            }
        },
    },
    Rule {
        name: "png-resources-profile",
        why: "where the IPTC block is in the raw profile 8bim alone, the oracle edits it there and makes a second \
              one in the profile iptc",
        fixture: "png-iptc-8bim",
        allows: |f| {
            let second = |text: &String| text == "the IPTC profile is not where it must be";
            f.profile == "png-iptc-8bim" && only_the_subject(f).is_some_and(|violations| violations.iter().all(second))
        },
    },
    Rule {
        name: "png-note-of-extended-xmp",
        why: "the oracle takes out the property that names an extended part, which a PNG cannot have; here \
              every other property stays",
        fixture: "extended-not-there.jpg",
        allows: |f| match &f.what {
            What::Tag(m) => m.name == "HasExtendedXMP" && m.oracle.is_empty() && f.step == Step::Prepared,
            _ => {
                let note = |text: &String| text.contains("XMP-xmpNote:HasExtendedXMP changed outside the edit");
                only_the_subject(f).is_some_and(|violations| violations.iter().all(note))
            }
        },
    },
    Rule {
        name: "png-exif-new-block",
        why: "a new EXIF block of the oracle gets a tag that the edit does not name (YCbCrPositioning); here it \
              holds the orientation alone",
        fixture: "png-plain",
        allows: |f| match &f.what {
            What::Tag(m) => {
                let added = m.group == "IFD0" && m.name == "YCbCrPositioning";
                added && f.step == Step::Prepared && m.subject.is_empty() && m.oracle.len() == 1
            }
            _ => {
                let added = |text: &String| text == "the tag EXIF:IFD0:YCbCrPositioning changed outside the edit";
                only_the_subject(f).is_some_and(|violations| !violations.is_empty() && violations.iter().all(added))
            }
        },
    },
];

/// What the verification says against the oracle's file, where it accepts the subject's alone.
pub fn only_the_subject<'f>(finding: &'f Finding<'_>) -> Option<&'f [String]> {
    match &finding.what {
        What::OneSided {
            oracle_accepts: false,
            refusal: Refused::Verification,
            violations,
        } => Some(violations),
        _ => None,
    }
}

/// The type and the data of a chunk.
pub type Part = ([u8; 4], Vec<u8>);

/// The chunks of a PNG, as far as it has any, and what is behind them.
pub fn taken_apart(bytes: &[u8]) -> (Vec<Part>, Vec<u8>) {
    let mut found = Vec::new();
    let mut rest = bytes.get(8..).unwrap_or(&[]);
    while let Some((head, behind)) = rest.split_first_chunk::<8>() {
        let length = u32::from_be_bytes(head[..4].try_into().unwrap()) as usize;
        let Some(data) = behind.get(..length).filter(|_| behind.len() >= length + 4) else {
            break;
        };
        let kind: [u8; 4] = head[4..].try_into().unwrap();
        found.push((kind, data.to_vec()));
        rest = &behind[length + 4..];
        if &kind == b"IEND" {
            break;
        }
    }
    (found, rest.to_vec())
}

/// A PNG with these chunks, each with its checksum, and these bytes behind them.
pub fn put_together(chunks: &[Part], rest: &[u8]) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in chunks {
        bytes.extend(chunk(kind, data));
    }
    bytes.extend_from_slice(rest);
    bytes
}

/// The bytes of a PNG without these containers.
pub fn without(bytes: &[u8], containers: &[jpeg::Container]) -> Vec<u8> {
    use fasttagger_core::png::{self, ChunkClass};
    let class = |container: &jpeg::Container| match container {
        jpeg::Container::Xmp => Some(ChunkClass::Xmp),
        jpeg::Container::Iptc => Some(ChunkClass::Iptc),
        jpeg::Container::Exif => Some(ChunkClass::Exif),
        // A PNG has none.
        jpeg::Container::ItemProperties => None,
    };
    let classes: Vec<ChunkClass> = containers.iter().filter_map(class).collect();
    let mut left = bytes[..8].to_vec();
    let mut at = 8;
    for chunk in png::inspect(bytes).chunks {
        at = (chunk.offset + chunk.length) as usize;
        if !classes.contains(&chunk.class) {
            left.extend_from_slice(&bytes[chunk.offset as usize..at]);
        }
    }
    left.extend_from_slice(&bytes[at..]);
    left
}

/// A packet in one of the forms that a PNG may hold it in.
pub fn packet_in_form(form: usize, packet: &[u8]) -> Vec<u8> {
    let compressed_form = |packed| {
        let is_plain = form.is_multiple_of(2);
        let fields = ("", if is_plain { "" } else { "a translated keyword" });
        synth::png_international_text_chunk("XML:com.adobe.xmp", fields, packet, packed).unwrap()
    };
    match form % 7 {
        0 | 1 => compressed_form(false),
        2 => compressed_form(true),
        3 => text("XML:com.adobe.xmp", packet),
        4 => compressed("XML:com.adobe.xmp", packet),
        5 => profile_chunk("xmp", packet),
        _ => profile_chunk("APP1", &[b"http://ns.adobe.com/xap/1.0/\0", packet].concat()),
    }
}
