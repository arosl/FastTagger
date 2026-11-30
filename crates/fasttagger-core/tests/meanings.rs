//! The meanings of values that View All Metadata and Compare show when asked (FPT's descriptive
//! values, SPEC.md §3.2; `meanings.rs`): for every value of every table, a photo that holds it is
//! read by FastTagger and by the oracle without `-n`, and the oracle's text is FastTagger's meaning.
//! One test for each table. `NOT_RUN` without the oracle.
//!
//! The photos hold the values as a camera or a program writes them; each photo holds the n-th value
//! of every tag of a table, so a table is read in as many photos as its longest tag has values.

mod common;

use common::oracle::{ExifToolBackend, Lane, Priority};
use common::{Lab, report};
use fasttagger_core::meanings::{self, Meanings};
use fasttagger_core::synth::{self, JpegSpec};
use std::collections::HashMap;

/// A value that a photo holds, and what FastTagger and the oracle are to say of it.
struct Case {
    /// The group of View All Metadata (`EXIF:ExifIFD`) and of the oracle's `-G1` (`ExifIFD`).
    group: String,
    oracle_group: String,
    tag: String,
    stored: String,
    meant: String,
}

/// The tags of a table, each with the n-th of its values: `None` past its last one.
fn nth<'a>(table: &'a [Meanings], n: usize) -> impl Iterator<Item = (&'a str, &'a str, &'a str)> + 'a {
    table
        .iter()
        .filter_map(move |(tag, values)| values.get(n).map(|(stored, meant)| (*tag, *stored, *meant)))
}

fn longest(table: &[Meanings]) -> usize {
    table.iter().map(|(_, values)| values.len()).max().unwrap_or(0)
}

fn table(name: &str) -> &'static [Meanings] {
    let tables = meanings::tables();
    let found = tables.iter().find(|(named, _)| *named == name);
    found.map(|(_, table)| *table).unwrap_or_default()
}

/// The oracle's reading of a photo without `-n`: its texts by `-G1` group and name, as it prints
/// them (`-args`: one `-Group:Tag=text` line each; no value of these photos has a line break).
fn oracle_texts(oracle: &ExifToolBackend, photo: &std::path::Path) -> HashMap<String, String> {
    let args = ["-args", "-G1", "-a", "-charset", "iptc=utf8", photo.to_str().unwrap()].map(str::to_string);
    let answer = oracle
        .supervisor()
        .run(Lane::Read, Priority::Verification, args.to_vec())
        .unwrap();
    let text = String::from_utf8(answer.stdout).unwrap();
    text.lines()
        .filter_map(|line| line.strip_prefix('-')?.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Reads each photo with FastTagger and with the oracle, and says what does not agree.
fn compare(what: &str, photos: Vec<(Vec<u8>, Vec<Case>)>) {
    let Some(oracle) = common::oracle_for(what) else { return };
    let lab = Lab::new();
    let mut wrong = Vec::new();
    let mut checked = 0;
    for (at, (bytes, cases)) in photos.into_iter().enumerate() {
        let photo = lab.photos().join(format!("meanings-{at}.jpg"));
        std::fs::write(&photo, &bytes).unwrap();
        let rows = lab.engine.all_metadata(&photo).unwrap();
        let said = oracle_texts(&oracle, &photo);
        for case in cases {
            let row = rows.iter().find(|row| row.group == case.group && row.tag == case.tag);
            let Some(row) = row else {
                wrong.push(format!("{} {}: not read, in {rows:?}", case.group, case.tag));
                continue;
            };
            let key = format!("{}:{}", case.oracle_group, case.tag);
            let oracle_says = said.get(&key).map(String::as_str);
            if row.value != case.stored
                || row.meaning.as_deref() != Some(case.meant.as_str())
                || oracle_says != Some(case.meant.as_str())
            {
                wrong.push(format!(
                    "{key} stored {:?} (read {:?}): table {:?}, FastTagger {:?}, oracle {oracle_says:?}",
                    case.stored, row.value, case.meant, row.meaning
                ));
            }
            checked += 1;
        }
    }
    assert!(
        wrong.is_empty(),
        "{what}: {} of {checked} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(checked > 0, "{what}: nothing was checked");
    report(&format!("{what}: {checked} values, as the oracle says"));
}

fn jpeg(segments: Vec<Vec<u8>>) -> Vec<u8> {
    synth::jpeg(&JpegSpec {
        segments,
        ..JpegSpec::default()
    })
    .unwrap()
}

// ---------------------------------------------------------------------------------------------
// EXIF

/// Where an EXIF tag is, and its type.
#[derive(Clone, Copy)]
enum Kind {
    Short,
    Long,
    Byte,
    Ascii,
    Undefined,
    /// Unsigned rationals, "numerator/denominator" separated by spaces.
    Rational,
}

/// The directories of the EXIF block that the tests write: IFD0, ExifIFD, GPS, InteropIFD.
const DIRECTORIES: [(&str, &str); 4] = [
    ("EXIF:IFD0", "IFD0"),
    ("EXIF:ExifIFD", "ExifIFD"),
    ("EXIF:GPS", "GPS"),
    ("EXIF:InteropIFD", "InteropIFD"),
];

/// The tags of the EXIF table: name, number, directory, type. SensingMethod and
/// FocalPlaneResolutionUnit are both tags of TIFF/EP (in IFD0) and of Exif.
const EXIF_TAGS: &[(&str, u16, usize, Kind)] = &[
    ("SubfileType", 0x00fe, 0, Kind::Long),
    ("OldSubfileType", 0x00ff, 0, Kind::Short),
    ("Compression", 0x0103, 0, Kind::Short),
    ("PhotometricInterpretation", 0x0106, 0, Kind::Short),
    ("Thresholding", 0x0107, 0, Kind::Short),
    ("FillOrder", 0x010a, 0, Kind::Short),
    ("Orientation", 0x0112, 0, Kind::Short),
    ("PlanarConfiguration", 0x011c, 0, Kind::Short),
    ("GrayResponseUnit", 0x0122, 0, Kind::Short),
    ("ResolutionUnit", 0x0128, 0, Kind::Short),
    ("Predictor", 0x013d, 0, Kind::Short),
    ("InkSet", 0x014c, 0, Kind::Short),
    ("ExtraSamples", 0x0152, 0, Kind::Short),
    ("SampleFormat", 0x0153, 0, Kind::Short),
    ("YCbCrSubSampling", 0x0212, 0, Kind::Short),
    ("YCbCrPositioning", 0x0213, 0, Kind::Short),
    ("FocalPlaneResolutionUnit", 0x9210, 0, Kind::Short),
    ("SensingMethod", 0x9217, 0, Kind::Short),
    ("ExposureProgram", 0x8822, 1, Kind::Short),
    ("SensitivityType", 0x8830, 1, Kind::Short),
    ("MeteringMode", 0x9207, 1, Kind::Short),
    ("LightSource", 0x9208, 1, Kind::Short),
    ("Flash", 0x9209, 1, Kind::Short),
    ("ColorSpace", 0xa001, 1, Kind::Short),
    ("FocalPlaneResolutionUnit", 0xa210, 1, Kind::Short),
    ("SensingMethod", 0xa217, 1, Kind::Short),
    ("FileSource", 0xa300, 1, Kind::Undefined),
    ("SceneType", 0xa301, 1, Kind::Undefined),
    ("CustomRendered", 0xa401, 1, Kind::Short),
    ("ExposureMode", 0xa402, 1, Kind::Short),
    ("WhiteBalance", 0xa403, 1, Kind::Short),
    ("SceneCaptureType", 0xa406, 1, Kind::Short),
    ("GainControl", 0xa407, 1, Kind::Short),
    ("Contrast", 0xa408, 1, Kind::Short),
    ("Saturation", 0xa409, 1, Kind::Short),
    ("Sharpness", 0xa40a, 1, Kind::Short),
    ("SubjectDistanceRange", 0xa40c, 1, Kind::Short),
    ("CompositeImage", 0xa460, 1, Kind::Short),
    ("GPSLatitudeRef", 0x0001, 2, Kind::Ascii),
    ("GPSLongitudeRef", 0x0003, 2, Kind::Ascii),
    ("GPSAltitudeRef", 0x0005, 2, Kind::Byte),
    ("GPSStatus", 0x0009, 2, Kind::Ascii),
    ("GPSMeasureMode", 0x000a, 2, Kind::Ascii),
    ("GPSSpeedRef", 0x000c, 2, Kind::Ascii),
    ("GPSTrackRef", 0x000e, 2, Kind::Ascii),
    ("GPSImgDirectionRef", 0x0010, 2, Kind::Ascii),
    ("GPSDestLatitudeRef", 0x0013, 2, Kind::Ascii),
    ("GPSDestLongitudeRef", 0x0015, 2, Kind::Ascii),
    ("GPSDestBearingRef", 0x0017, 2, Kind::Ascii),
    ("GPSDestDistanceRef", 0x0019, 2, Kind::Ascii),
    ("GPSDifferential", 0x001e, 2, Kind::Short),
    ("InteropIndex", 0x0001, 3, Kind::Ascii),
    ("ComponentsConfiguration", 0x9101, 1, Kind::Undefined),
];

/// One entry of a directory: number, type, count, the value's bytes (little-endian).
type Entry = (u16, u16, u32, Vec<u8>);

fn entry(number: u16, kind: Kind, stored: &str) -> Entry {
    let numbers = || stored.split(' ').map(|n| n.parse::<u64>().unwrap());
    match kind {
        Kind::Short => {
            let bytes: Vec<u8> = numbers().flat_map(|n| (n as u16).to_le_bytes()).collect();
            (number, 3, (bytes.len() / 2) as u32, bytes)
        }
        Kind::Long => (number, 4, 1, (numbers().next().unwrap() as u32).to_le_bytes().to_vec()),
        Kind::Byte => (number, 1, 1, vec![numbers().next().unwrap() as u8]),
        Kind::Undefined => {
            let bytes: Vec<u8> = numbers().map(|n| n as u8).collect();
            (number, 7, bytes.len() as u32, bytes)
        }
        Kind::Ascii => {
            let mut bytes = stored.as_bytes().to_vec();
            bytes.push(0);
            (number, 2, bytes.len() as u32, bytes)
        }
        Kind::Rational => {
            let mut bytes = Vec::new();
            for pair in stored.split(' ') {
                let (top, bottom) = pair.split_once('/').unwrap();
                bytes.extend_from_slice(&top.parse::<u32>().unwrap().to_le_bytes());
                bytes.extend_from_slice(&bottom.parse::<u32>().unwrap().to_le_bytes());
            }
            (number, 5, (bytes.len() / 8) as u32, bytes)
        }
    }
}

/// An APP1 EXIF segment with these entries in IFD0, ExifIFD, GPS and InteropIFD, little-endian.
fn exif_segment(mut directories: [Vec<Entry>; 4]) -> Vec<u8> {
    // The pointers, as placeholders that are filled in once the places are known.
    directories[0].push((0x8769, 4, 1, vec![0; 4]));
    directories[0].push((0x8825, 4, 1, vec![0; 4]));
    directories[1].push((0xa005, 4, 1, vec![0; 4]));
    for directory in &mut directories {
        directory.sort_by_key(|(number, ..)| *number);
    }
    let size = |entries: &[Entry]| {
        let values: usize = entries
            .iter()
            .map(|(.., bytes)| {
                if bytes.len() > 4 {
                    bytes.len().next_multiple_of(2)
                } else {
                    0
                }
            })
            .sum();
        2 + 12 * entries.len() + 4 + values
    };
    let mut places = Vec::new();
    let mut at = 8;
    for directory in &directories {
        places.push(at);
        at += size(directory);
    }
    let pointer = |number: u16| -> Option<usize> {
        match number {
            0x8769 => Some(places[1]),
            0x8825 => Some(places[2]),
            0xa005 => Some(places[3]),
            _ => None,
        }
    };
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    for (directory, start) in directories.iter().zip(&places) {
        let mut values = Vec::new();
        let values_at = start + 2 + 12 * directory.len() + 4;
        tiff.extend_from_slice(&(directory.len() as u16).to_le_bytes());
        for (number, kind, count, bytes) in directory {
            tiff.extend_from_slice(&number.to_le_bytes());
            tiff.extend_from_slice(&kind.to_le_bytes());
            tiff.extend_from_slice(&count.to_le_bytes());
            if let Some(place) = pointer(*number).filter(|_| *kind == 4) {
                tiff.extend_from_slice(&(place as u32).to_le_bytes());
            } else if bytes.len() <= 4 {
                let mut inline = bytes.clone();
                inline.resize(4, 0);
                tiff.extend(inline);
            } else {
                tiff.extend_from_slice(&((values_at + values.len()) as u32).to_le_bytes());
                values.extend_from_slice(bytes);
                values.resize(values.len().next_multiple_of(2), 0);
            }
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend(values);
    }
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    synth::segment(0xe1, &payload).unwrap()
}

#[test]
fn the_meanings_of_exif_values_are_the_oracles() {
    let table = table("EXIF");
    let components: [&[u8]; 3] = [&[1, 2, 3, 0], &[4, 5, 6, 0], &[3, 2, 1, 6]];
    let photos = (0..longest(table).max(components.len()))
        .map(|n| {
            let mut directories: [Vec<Entry>; 4] = Default::default();
            let mut cases = Vec::new();
            for (tag, stored, meant) in nth(table, n) {
                for (_, number, directory, kind) in EXIF_TAGS.iter().filter(|(name, ..)| *name == tag) {
                    directories[*directory].push(entry(*number, *kind, stored));
                    let (group, oracle_group) = DIRECTORIES[*directory];
                    cases.push(Case {
                        group: group.to_string(),
                        oracle_group: oracle_group.to_string(),
                        tag: tag.to_string(),
                        stored: stored.to_string(),
                        meant: meant.to_string(),
                    });
                }
            }
            // ComponentsConfiguration: a meaning for each of its numbers.
            if let Some(numbers) = components.get(n) {
                let stored: Vec<String> = numbers.iter().map(u8::to_string).collect();
                let stored = stored.join(" ");
                directories[1].push(entry(0x9101, Kind::Undefined, &stored));
                let meant: Vec<&str> = numbers
                    .iter()
                    .map(|number| {
                        let number = number.to_string();
                        let found = meanings::COMPONENTS.iter().find(|(key, _)| *key == number);
                        found.map(|(_, meant)| *meant).unwrap()
                    })
                    .collect();
                cases.push(Case {
                    group: "EXIF:ExifIFD".to_string(),
                    oracle_group: "ExifIFD".to_string(),
                    tag: "ComponentsConfiguration".to_string(),
                    stored,
                    meant: meant.join(", "),
                });
            }
            (jpeg(vec![exif_segment(directories)]), cases)
        })
        .collect();
    compare("EXIF meanings", photos);
}

/// Every tag of the EXIF table is one that the test writes.
#[test]
fn each_tag_of_the_exif_table_is_written_by_its_test() {
    for (tag, _) in table("EXIF") {
        assert!(EXIF_TAGS.iter().any(|(name, ..)| name == tag), "{tag}");
    }
}

// ---------------------------------------------------------------------------------------------
// IPTC

/// The datasets of the IPTC table: name, record, number, type (`digits` and `string` are text).
const IPTC_TAGS: &[(&str, u8, u8, &str)] = &[
    ("FileFormat", 1, 20, "int16u"),
    ("EnvelopePriority", 1, 60, "text"),
    ("EditorialUpdate", 2, 8, "text"),
    ("Urgency", 2, 10, "text"),
    ("ActionAdvised", 2, 42, "text"),
    ("ObjectCycle", 2, 75, "text"),
    ("ImageOrientation", 2, 131, "text"),
    ("AudioType", 2, 150, "text"),
    ("ObjectPreviewFileFormat", 2, 200, "int16u"),
    ("SupplementalType", 3, 55, "int8u"),
    ("ColorRepresentation", 3, 60, "int16u"),
    ("InterchangeColorSpace", 3, 64, "int8u"),
    ("SampleStructure", 3, 90, "int8u"),
    ("ScanningDirection", 3, 100, "int8u"),
    ("IPTCImageRotation", 3, 102, "int8u"),
    ("QuantizationMethod", 3, 120, "int8u"),
    ("ExcursionTolerance", 3, 130, "int8u"),
    ("SizeMode", 7, 10, "int8u"),
];

#[test]
fn the_meanings_of_iptc_values_are_the_oracles() {
    let table = table("IPTC");
    for (tag, _) in table {
        assert!(IPTC_TAGS.iter().any(|(name, ..)| name == tag), "{tag}");
    }
    let photos = (0..longest(table))
        .map(|n| {
            let mut datasets: Vec<(u8, u8, Vec<u8>)> = Vec::new();
            let mut cases = Vec::new();
            for (tag, stored, meant) in nth(table, n) {
                let (_, record, number, kind) = IPTC_TAGS.iter().find(|(name, ..)| *name == tag).unwrap();
                let data = match *kind {
                    "int16u" => stored.parse::<u16>().unwrap().to_be_bytes().to_vec(),
                    "int8u" => vec![stored.parse::<u8>().unwrap()],
                    _ => stored.as_bytes().to_vec(),
                };
                datasets.push((*record, *number, data));
                cases.push(Case {
                    group: "IPTC".to_string(),
                    oracle_group: "IPTC".to_string(),
                    tag: tag.to_string(),
                    stored: stored.to_string(),
                    meant: meant.to_string(),
                });
            }
            datasets.sort_by_key(|(record, number, _)| (*record, *number));
            let mut iim = Vec::new();
            for (record, number, data) in datasets {
                iim.extend_from_slice(&[0x1c, record, number]);
                iim.extend_from_slice(&(data.len() as u16).to_be_bytes());
                iim.extend(data);
            }
            let mut payload = b"Photoshop 3.0\0".to_vec();
            payload.extend(synth::photoshop_resource(0x0404, &iim).unwrap());
            (jpeg(vec![synth::segment(0xed, &payload).unwrap()]), cases)
        })
        .collect();
    compare("IPTC meanings", photos);
}

// ---------------------------------------------------------------------------------------------
// XMP

/// A table of XMP: its name, the prefix and the URI of its namespace.
fn xmp_meanings(name: &str, prefix: &str, uri: &str) {
    let table = table(name);
    assert!(!table.is_empty(), "{name}");
    let photos = (0..longest(table))
        .map(|n| {
            let mut properties = String::new();
            let mut cases = Vec::new();
            for (tag, stored, meant) in nth(table, n) {
                let lowered = format!("{}{}", tag[..1].to_lowercase(), &tag[1..]);
                let property = match (prefix, tag) {
                    ("exifEX", "InteropIndex") => "InteroperabilityIndex",
                    // The properties of these two schemas begin with a small letter, and the oracle
                    // names two of IPTC's differently from the schema.
                    ("xmpDM", _) => lowered.as_str(),
                    ("iptcExt", "AudioBitrateMode") => "audioBitRateMode",
                    ("iptcExt", "VideoBitrateMode") => "videoBitRateMode",
                    ("iptcExt", "VisualColor") => "VisualColour",
                    _ => tag,
                };
                let value = match (prefix, tag) {
                    // An ordered list of numbers in the schema.
                    ("tiff", "YCbCrSubSampling") => {
                        let items: Vec<String> = stored
                            .split(' ')
                            .map(|item| format!("<rdf:li>{item}</rdf:li>"))
                            .collect();
                        format!("<rdf:Seq>{}</rdf:Seq>", items.concat())
                    }
                    _ => stored.to_string(),
                };
                properties.push_str(&format!("<{prefix}:{property}>{value}</{prefix}:{property}>"));
                cases.push(Case {
                    group: format!("XMP:{name}"),
                    oracle_group: name.to_string(),
                    tag: tag.to_string(),
                    stored: stored.split(' ').collect::<Vec<_>>().join("; "),
                    meant: meant.to_string(),
                });
            }
            let packet = format!(
                "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'>\
                 <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
                 <rdf:Description rdf:about='' xmlns:{prefix}='{uri}'>{properties}</rdf:Description>\
                 </rdf:RDF></x:xmpmeta><?xpacket end='w'?>"
            );
            (jpeg(vec![synth::xmp_segment(&packet).unwrap()]), cases)
        })
        .collect();
    compare(&format!("{name} meanings"), photos);
}

#[test]
fn the_meanings_of_xmp_exif_values_are_the_oracles() {
    xmp_meanings("XMP-exif", "exif", "http://ns.adobe.com/exif/1.0/");
}

#[test]
fn the_meanings_of_xmp_exif_ex_values_are_the_oracles() {
    xmp_meanings("XMP-exifEX", "exifEX", "http://cipa.jp/exif/1.0/");
}

#[test]
fn the_meanings_of_xmp_tiff_values_are_the_oracles() {
    xmp_meanings("XMP-tiff", "tiff", "http://ns.adobe.com/tiff/1.0/");
}

#[test]
fn the_meanings_of_xmp_photoshop_values_are_the_oracles() {
    xmp_meanings("XMP-photoshop", "photoshop", "http://ns.adobe.com/photoshop/1.0/");
}

#[test]
fn the_meanings_of_xmp_xmp_dm_values_are_the_oracles() {
    xmp_meanings("XMP-xmpDM", "xmpDM", "http://ns.adobe.com/xmp/1.0/DynamicMedia/");
}

#[test]
fn the_meanings_of_xmp_crs_values_are_the_oracles() {
    xmp_meanings("XMP-crs", "crs", "http://ns.adobe.com/camera-raw-settings/1.0/");
}

#[test]
fn the_meanings_of_xmp_plus_values_are_the_oracles() {
    xmp_meanings("XMP-plus", "plus", "http://ns.useplus.org/ldf/xmp/1.0/");
}

#[test]
fn the_meanings_of_xmp_iptc_ext_values_are_the_oracles() {
    xmp_meanings("XMP-iptcExt", "iptcExt", "http://iptc.org/std/Iptc4xmpExt/2008-02-29/");
}

// ---------------------------------------------------------------------------------------------
// The fields of structures

/// A property on the way to a field: its namespace prefix, its name in the packet, and whether it
/// is a list of structures.
type Step = (&'static str, &'static str, bool);

/// Where each field of `meanings::field_tables()` is in a packet, and the name under which the
/// oracle prints it: group, the table's name for the field, the properties down to it, the oracle's
/// name.
const FIELD_PATHS: &[(&str, &str, &[Step], &str)] = &[
    (
        "XMP-exif",
        "FlashMode",
        &[("exif", "Flash", false), ("exif", "Mode", false)],
        "FlashMode",
    ),
    (
        "XMP-exif",
        "FlashReturn",
        &[("exif", "Flash", false), ("exif", "Return", false)],
        "FlashReturn",
    ),
    (
        "XMP-exifEX",
        "DevelopmentTypeDevelopmentCharacteristic",
        &[
            ("exifEX", "DevelopmentType", false),
            ("exifEX", "DevelopmentCharacteristic", false),
        ],
        "DevelopmentTypeCharacteristic",
    ),
    (
        "XMP-exifEX",
        "DevelopmentTypeFactoryDefault",
        &[
            ("exifEX", "DevelopmentType", false),
            ("exifEX", "FactoryDefault", false),
        ],
        "DevelopmentTypeFactoryDefault",
    ),
    (
        "XMP-xmpDM",
        "AltTimecodeTimeFormat",
        &[("xmpDM", "altTimecode", false), ("xmpDM", "timeFormat", false)],
        "AltTimecodeTimeFormat",
    ),
    (
        "XMP-xmpDM",
        "ProjectRefType",
        &[("xmpDM", "projectRef", false), ("xmpDM", "type", false)],
        "ProjectRefType",
    ),
    (
        "XMP-xmpDM",
        "StartTimecodeTimeFormat",
        &[("xmpDM", "startTimecode", false), ("xmpDM", "timeFormat", false)],
        "StartTimecodeTimeFormat",
    ),
    (
        "XMP-xmpDM",
        "VideoAlphaPremultipleColorMode",
        &[("xmpDM", "videoAlphaPremultipleColor", false), ("xmpG", "mode", false)],
        "VideoAlphaPremultipleColorMode",
    ),
    (
        "XMP-plus",
        "LicensorLicensorTelephoneType1",
        &[("plus", "Licensor", true), ("plus", "LicensorTelephoneType1", false)],
        "LicensorTelephoneType1",
    ),
    (
        "XMP-plus",
        "LicensorLicensorTelephoneType2",
        &[("plus", "Licensor", true), ("plus", "LicensorTelephoneType2", false)],
        "LicensorTelephoneType2",
    ),
    (
        "XMP-iptcExt",
        "ImageRegionRegionBoundaryRbShape",
        &[
            ("iptcExt", "ImageRegion", true),
            ("iptcExt", "RegionBoundary", false),
            ("iptcExt", "rbShape", false),
        ],
        "ImageRegionBoundaryShape",
    ),
    (
        "XMP-iptcExt",
        "ImageRegionRegionBoundaryRbUnit",
        &[
            ("iptcExt", "ImageRegion", true),
            ("iptcExt", "RegionBoundary", false),
            ("iptcExt", "rbUnit", false),
        ],
        "ImageRegionBoundaryUnit",
    ),
    (
        "XMP-iptcExt",
        "LocationCreatedGPSAltitudeRef",
        &[
            ("iptcExt", "LocationCreated", true),
            ("iptcExt", "GPSAltitudeRef", false),
        ],
        "LocationCreatedGPSAltitudeRef",
    ),
    (
        "XMP-iptcExt",
        "LocationShownGPSAltitudeRef",
        &[("iptcExt", "LocationShown", true), ("iptcExt", "GPSAltitudeRef", false)],
        "LocationShownGPSAltitudeRef",
    ),
    (
        "XMP-iptcExt",
        "RatingRatingRegionGPSAltitudeRef",
        &[
            ("iptcExt", "Rating", true),
            ("iptcExt", "RatingRegion", true),
            ("iptcExt", "GPSAltitudeRef", false),
        ],
        "RatingRegionGPSAltitudeRef",
    ),
    (
        "XMP-iptcExt",
        "SnapshotUsedVideoFrameTimeFormat",
        &[
            ("iptcExt", "SnapshotLink", true),
            ("iptcExt", "UsedVideoFrame", false),
            ("xmpDM", "timeFormat", false),
        ],
        "SnapshotUsedVideoFrameTimeFormat",
    ),
];

/// A packet with one field of a structure set to `value`.
fn field_packet(path: &[Step], value: &str) -> String {
    let (leaf, outer) = path.split_last().unwrap();
    let mut xml = format!("<{0}:{1}>{value}</{0}:{1}>", leaf.0, leaf.1);
    for (prefix, name, list) in outer.iter().rev() {
        xml = if *list {
            format!(
                "<{prefix}:{name}><rdf:Bag><rdf:li rdf:parseType='Resource'>{xml}</rdf:li></rdf:Bag></{prefix}:{name}>"
            )
        } else {
            format!("<{prefix}:{name} rdf:parseType='Resource'>{xml}</{prefix}:{name}>")
        };
    }
    format!(
        "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'>\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
         <rdf:Description rdf:about='' xmlns:exif='http://ns.adobe.com/exif/1.0/' \
         xmlns:exifEX='http://cipa.jp/exif/1.0/' xmlns:xmpDM='http://ns.adobe.com/xmp/1.0/DynamicMedia/' \
         xmlns:xmpG='http://ns.adobe.com/xap/1.0/g/' xmlns:plus='http://ns.useplus.org/ldf/xmp/1.0/' \
         xmlns:iptcExt='http://iptc.org/std/Iptc4xmpExt/2008-02-29/'>{xml}</rdf:Description>\
         </rdf:RDF></x:xmpmeta><?xpacket end='w'?>"
    )
}

/// The field of a structure that these properties lead to: its text, in the JSON of the structure
/// (a list is taken at its first item, a field is named by its property with a capital letter).
fn field_of<'a>(json: &'a serde_json::Value, path: &[Step]) -> Option<&'a str> {
    let mut at = json;
    for (_, name, _) in &path[1..] {
        if let Some(items) = at.as_array() {
            at = items.first()?;
        }
        let key = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
        at = at.get(key)?;
    }
    if let Some(items) = at.as_array() {
        at = items.first()?;
    }
    at.as_str()
}

/// Every field of every structure in the tables: a photo that holds each of its values is read by
/// FastTagger and by the oracle, which prints the field by itself, and the two agree. A structure
/// row means what its fields mean, in its own JSON.
#[test]
fn the_meanings_of_structure_fields_are_the_oracles() {
    let Some(oracle) = common::oracle_for("structure field meanings") else {
        return;
    };
    let lab = Lab::new();
    let mut wrong = Vec::new();
    let mut checked = 0;
    let mut written = 0;
    for (group, fields) in meanings::field_tables() {
        for (key, values) in *fields {
            let (_, _, path, oracle_name) = FIELD_PATHS
                .iter()
                .find(|(named, field, ..)| named == group && field == key)
                .unwrap_or_else(|| panic!("{group} {key} is written by no test"));
            written += 1;
            for (stored, meant) in *values {
                let photo = lab.photos().join(format!("fields-{checked}.jpg"));
                std::fs::write(
                    &photo,
                    jpeg(vec![synth::xmp_segment(&field_packet(path, stored)).unwrap()]),
                )
                .unwrap();
                checked += 1;
                let rows = lab.engine.all_metadata(&photo).unwrap();
                // The structure's row: its tag is the first part of the field's name in the table
                // (the oracle calls the property SnapshotLink "Snapshot").
                let row = rows.iter().find(|row| {
                    row.group == format!("XMP:{group}")
                        && key.starts_with(row.tag.as_str())
                        && row.value.starts_with(['{', '['])
                });
                let said = oracle_texts(&oracle, &photo);
                let oracle_says = said.get(&format!("{group}:{oracle_name}")).map(String::as_str);
                let json = row
                    .and_then(|row| row.meaning.as_ref())
                    .and_then(|meaning| serde_json::from_str::<serde_json::Value>(meaning).ok());
                let ours = json.as_ref().and_then(|json| field_of(json, path));
                if ours != Some(*meant) || oracle_says != Some(*meant) {
                    wrong.push(format!(
                        "{group}:{oracle_name} {stored:?}: table {meant:?}, FastTagger {ours:?}, oracle {oracle_says:?}; row {row:?}"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let tables: usize = meanings::field_tables().iter().map(|(_, fields)| fields.len()).sum();
    assert_eq!(written, tables);
    report(&format!(
        "structure fields: {checked} values of {written} fields, as the oracle says"
    ));
}

// ---------------------------------------------------------------------------------------------
// What has no meaning

/// A value that no table gives a meaning is shown as stored; so is a tag of a group that has no
/// table, and a value that two tags of one name would read differently.
#[test]
fn a_value_without_a_known_meaning_has_none() {
    use fasttagger_core::model::MetadataValue::{OrderedList, Scalar, Structured};
    let meaning = |family0: &str, group: &str, tag: &str, value| meanings::meaning(family0, group, tag, &value);
    assert_eq!(
        meaning("EXIF", "ExifIFD", "ColorSpace", Scalar("1".into())).as_deref(),
        Some("sRGB")
    );
    assert_eq!(meaning("EXIF", "ExifIFD", "ColorSpace", Scalar("7".into())), None);
    assert_eq!(meaning("EXIF", "ExifIFD", "ColorSpace", Scalar(" 1".into())), None);
    assert_eq!(meaning("EXIF", "ExifIFD", "Model", Scalar("1".into())), None);
    assert_eq!(meaning("XMP", "XMP-dc", "ColorSpace", Scalar("1".into())), None);
    assert_eq!(meaning("EXIF", "ExifIFD", "SensingMethod", Scalar("1".into())), None);
    assert_eq!(
        meaning("EXIF", "ExifIFD", "SensingMethod", Scalar("2".into())).as_deref(),
        Some("One-chip color area")
    );
    assert_eq!(
        meaning("EXIF", "ExifIFD", "ComponentsConfiguration", Scalar("1 2 9 0".into())),
        None
    );
    assert_eq!(meaning("XMP", "XMP-exif", "ColorSpace", Structured("{}".into())), None);
    assert_eq!(meaning("XMP", "XMP-exif", "ColorSpace", OrderedList(Vec::new())), None);
    // A list means what its items mean together.
    let list = |items: &[&str]| OrderedList(items.iter().map(|item| item.to_string()).collect());
    assert_eq!(
        meaning("XMP", "XMP-tiff", "YCbCrSubSampling", list(&["2", "1"])).as_deref(),
        Some("YCbCr4:2:2 (2 1)")
    );
    assert_eq!(meaning("XMP", "XMP-tiff", "YCbCrSubSampling", list(&["2"])), None);
    assert_eq!(
        meaning("XMP", "XMP-exif", "ColorSpace", list(&["1"])).as_deref(),
        Some("sRGB")
    );
    assert_eq!(meaning("XMP", "XMP-exif", "ColorSpace", list(&["1", "65535"])), None);
}

// ---------------------------------------------------------------------------------------------
// Print forms

/// What a photo shows for a value: its meaning where it has one, else the value as it is stored.
fn shown(row: &fasttagger_core::engine::MetadataRow) -> &str {
    row.meaning.as_deref().unwrap_or(&row.value)
}

/// A tag whose print form is checked: where it is, and the values that a photo holds.
struct Form {
    group: &'static str,
    oracle_group: &'static str,
    tag: &'static str,
    values: Vec<String>,
}

/// Reads one photo for each n with the n-th value of every form; what FastTagger shows is what the
/// oracle prints, and for each form at least one value is printed differently from how it is stored
/// (a form that never changes a value would not be needed).
fn compare_forms(what: &str, forms: &[Form], photo_with: impl Fn(&[(&Form, &str)]) -> Vec<u8>) {
    let Some(oracle) = common::oracle_for(what) else { return };
    let lab = Lab::new();
    let most = forms.iter().map(|form| form.values.len()).max().unwrap();
    let mut wrong = Vec::new();
    let mut changed = vec![0; forms.len()];
    let mut checked = 0;
    for n in 0..most {
        let held: Vec<(&Form, &str)> = forms
            .iter()
            .filter_map(|form| form.values.get(n).map(|value| (form, value.as_str())))
            .collect();
        let photo = lab.photos().join(format!("forms-{n}.jpg"));
        std::fs::write(&photo, photo_with(&held)).unwrap();
        let rows = lab.engine.all_metadata(&photo).unwrap();
        let said = oracle_texts(&oracle, &photo);
        for (form, value) in held {
            let row = rows.iter().find(|row| row.group == form.group && row.tag == form.tag);
            let oracle_says = said
                .get(&format!("{}:{}", form.oracle_group, form.tag))
                .map(String::as_str);
            let Some(row) = row else {
                wrong.push(format!("{} {} {value:?}: not read", form.group, form.tag));
                continue;
            };
            checked += 1;
            if oracle_says != Some(row.value.as_str()) {
                changed[forms.iter().position(|other| std::ptr::eq(other, form)).unwrap()] += 1;
            }
            if oracle_says != Some(shown(row)) {
                wrong.push(format!(
                    "{} {} {value:?}: stored {:?}, FastTagger shows {:?}, oracle {oracle_says:?}",
                    form.group,
                    form.tag,
                    row.value,
                    shown(row)
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{what}: {} of {checked} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    for (form, changed) in forms.iter().zip(&changed) {
        assert!(
            *changed > 0,
            "{} {}: no value is printed differently from how it is stored",
            form.group,
            form.tag
        );
    }
    report(&format!("{what}: {checked} values, as the oracle says"));
}

fn values(list: &[&str]) -> Vec<String> {
    list.iter().map(|value| value.to_string()).collect()
}

/// EXIF tags that the oracle prints in another form: name, number, directory, type, values.
const EXIF_FORMS: &[(&str, u16, usize, Kind, &[&str])] = &[
    (
        "FNumber",
        0x829d,
        1,
        Kind::Rational,
        &[
            "4/1",
            "28/10",
            "0/1",
            "25/100",
            "35/100",
            "95/100",
            "99/100",
            "999/1000",
            "5/10",
            "123/1000",
            "1/1000",
            "1/1",
            "104/100",
            "105/100",
            "5657/1000",
            "11/1",
            "225/100",
            "235/100",
            "64/1",
            "1000/1",
        ],
    ),
    (
        "ApertureValue",
        0x9202,
        1,
        Kind::Rational,
        &["4/1", "0/1", "25/10", "275/100", "35/100", "10/1", "12/1", "6/1", "1/1"],
    ),
    (
        "MaxApertureValue",
        0x9205,
        1,
        Kind::Rational,
        &["4/1", "0/1", "5/1", "35/10", "45/100", "9/1", "3/1"],
    ),
    (
        "ExposureTime",
        0x829a,
        1,
        Kind::Rational,
        &[
            "1/250",
            "1/4",
            "1/3",
            "3/10",
            "1/2",
            "2/1",
            "15/10",
            "0/1",
            "30/1",
            "1/8000",
            "5/10000",
            "26/100",
            "25/100",
            "4/10",
            "13/10",
            "249/1000",
            "2501/10000",
            "25001/100000",
            "1/100000",
            "1/1",
            "10/1",
            "60/1",
            "1/3200",
            "7/10",
            "95/100",
            "1/60",
            "1/15",
            "1/6",
            "4294967295/1",
            "1/4294967295",
            "1000/1",
        ],
    ),
    (
        "FocalLength",
        0x920a,
        1,
        Kind::Rational,
        &[
            "50/1", "0/1", "245/10", "2/3", "55/10", "1/20", "125/1000", "105/1", "1200/1", "85/10", "35/1",
        ],
    ),
    (
        "SubjectDistance",
        0x9206,
        1,
        Kind::Rational,
        &[
            "5/2",
            "0/1",
            "100/1",
            "4294967295/1",
            "1/3",
            "12345/100",
            "1/20",
            "12/1",
            "1/1000",
            "1/100000",
            "99999/1",
        ],
    ),
    (
        "ExposureCompensation",
        0x9204,
        1,
        Kind::Rational,
        &[
            "0/1", "1/3", "2/3", "1/1", "4/3", "1/2", "5/1", "10/1", "1/10", "5/3", "3/2", "7/3", "8/3", "10/3",
            "17/10", "7/10", "1/4", "1/20", "9/10", "99/100", "1/6", "21/10", "5/2", "100/1", "3/1",
        ],
    ),
    (
        "GPSAltitude",
        0x0006,
        2,
        Kind::Rational,
        &[
            "512/1",
            "0/1",
            "1234/10",
            "1/3",
            "55/100",
            "125/100",
            "8848/1",
            "1/1000",
            "123456789/1",
            "4000000000/7",
            "100000/3",
        ],
    ),
    (
        "GPSLatitude",
        0x0002,
        2,
        Kind::Rational,
        &[
            "47/1 36/1 1234/100",
            "0/1 0/1 0/1",
            "47/1 0/1 0/1",
            "90/1 0/1 0/1",
            "12/1 59/1 5999/100",
            "12/1 59/1 59999/1000",
            "47/1 36/1 5/1",
            "47/1 1234/100 0/1",
            "1/1 1/1 1/1",
            "0/1 0/1 1/100",
            "89/1 59/1 5995/100",
            "33/1 51/1 3600/100",
            "51/1 28/1 3999/100",
            "0/1 30/1 0/1",
            "23/1 26/1 2999/100",
            "47/1 36/1 123456/10000",
            "47/1 36/1 12005/1000",
            "47/1 36/1 12015/1000",
            "40/1 44/1 5511/100",
        ],
    ),
    (
        "GPSLongitude",
        0x0004,
        2,
        Kind::Rational,
        &[
            "8/1 32/1 0/1",
            "179/1 59/1 5999/100",
            "0/1 0/1 0/1",
            "122/1 25/1 1000/100",
            "73/1 59/1 807/100",
            "0/1 0/1 49/100",
            "2/1 21/1 7/1",
        ],
    ),
    (
        "GPSDestLatitude",
        0x0014,
        2,
        Kind::Rational,
        &["10/1 20/1 30/1", "45/1 15/1 4567/100"],
    ),
    (
        "GPSDestLongitude",
        0x0016,
        2,
        Kind::Rational,
        &["10/1 20/1 30/1", "100/1 15/1 4567/100"],
    ),
    (
        "FocalLengthIn35mmFormat",
        0xa405,
        1,
        Kind::Short,
        &["75", "0", "24", "1200", "65535", "35"],
    ),
];

/// Where the EXIF forms are written: the directory's group and the oracle's.
fn exif_forms() -> Vec<Form> {
    EXIF_FORMS
        .iter()
        .map(|(tag, _, directory, _, list)| Form {
            group: DIRECTORIES[*directory].0,
            oracle_group: DIRECTORIES[*directory].1,
            tag,
            values: values(list),
        })
        .collect()
}

#[test]
fn the_print_forms_of_exif_values_are_the_oracles() {
    let forms = exif_forms();
    compare_forms("EXIF print forms", &forms, |held| {
        let mut directories: [Vec<Entry>; 4] = Default::default();
        for (form, value) in held {
            let (_, number, directory, kind, _) = EXIF_FORMS.iter().find(|(tag, ..)| *tag == form.tag).unwrap();
            directories[*directory].push(entry(*number, *kind, value));
        }
        jpeg(vec![exif_segment(directories)])
    });
}

/// XMP tags that the oracle prints in another form: group, prefix and namespace, property, the tag's
/// name, values.
type XmpForm = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
);

const EXIF_NS: &str = "http://ns.adobe.com/exif/1.0/";
const DATES: &[&str] = &[
    "2020-01-02T03:04:05",
    "2020-01-02T03:04:05+01:00",
    "2020-01-02T03:04:05Z",
    "2020-01-02",
    "2020-01",
    "2020",
    "2020-01-02T03:04",
    "2020-01-02T03:04Z",
    "2020-01-02T03:04:05.123",
    "2020-01-02T03:04:05.5-05:00",
    "2020-01-02 03:04:05",
    "2020:01:02 03:04:05",
    "2020-01-02T03:04:05+0100",
    "0001-01-01T00:00:00Z",
    "garbage",
    "2020-13-45T25:61:61",
];

const XMP_FORMS: &[XmpForm] = &[
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "FNumber",
        "FNumber",
        &["28/10", "4/1", "4", "2.8", "0/1", "1/2", "999/1000", "11/1"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "ApertureValue",
        "ApertureValue",
        &["4/1", "0/1", "25/10", "3"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "MaxApertureValue",
        "MaxApertureValue",
        &["4/1", "0/1", "35/10"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "ExposureTime",
        "ExposureTime",
        &["1/250", "1/4", "0.5", "2", "1/3", "3/10", "0/1", "0.004", "10/1"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "FocalLength",
        "FocalLength",
        &["50/1", "24.5", "245/10", "0/1", "2/3"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "FocalLengthIn35mmFilm",
        "FocalLengthIn35mmFormat",
        &["75", "0", "1200"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "SubjectDistance",
        "SubjectDistance",
        &["5/2", "0/1", "100/1", "1/3", "12.5"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "ExposureBiasValue",
        "ExposureCompensation",
        &[
            "1/3", "0/1", "-1/3", "-1/2", "-2/1", "5/2", "0.3", "-0.7", "1", "2/3", "-4/3", "-1/10",
        ],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "GPSAltitude",
        "GPSAltitude",
        &["512/1", "0/1", "1234/10", "1/3", "55.5"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "GPSLatitude",
        "GPSLatitude",
        &[
            "47,36.2057N",
            "47,36,12.34N",
            "47,36.2057S",
            "0,0.0000N",
            "90,0.0000N",
            "47,36,5N",
            "12,59.9999N",
            "47.5N",
            "47,36.2057",
            "89,59.9999S",
            "33,51,36S",
        ],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "GPSLongitude",
        "GPSLongitude",
        &[
            "8,32.5W",
            "8,32,30E",
            "179,59.9999E",
            "0,0.0000E",
            "122,25.1667W",
            "8,32.5",
        ],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "GPSDestLatitude",
        "GPSDestLatitude",
        &["10,20.5N", "45,15,45.67S"],
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "DateTimeOriginal",
        "DateTimeOriginal",
        DATES,
    ),
    (
        "XMP-exif",
        "exif",
        EXIF_NS,
        "DateTimeDigitized",
        "DateTimeDigitized",
        DATES,
    ),
    ("XMP-exif", "exif", EXIF_NS, "GPSTimeStamp", "GPSDateTime", DATES),
    (
        "XMP-xmp",
        "xmp",
        "http://ns.adobe.com/xap/1.0/",
        "CreateDate",
        "CreateDate",
        DATES,
    ),
    (
        "XMP-xmp",
        "xmp",
        "http://ns.adobe.com/xap/1.0/",
        "ModifyDate",
        "ModifyDate",
        DATES,
    ),
    (
        "XMP-xmp",
        "xmp",
        "http://ns.adobe.com/xap/1.0/",
        "MetadataDate",
        "MetadataDate",
        DATES,
    ),
    (
        "XMP-photoshop",
        "photoshop",
        "http://ns.adobe.com/photoshop/1.0/",
        "DateCreated",
        "DateCreated",
        DATES,
    ),
    (
        "XMP-tiff",
        "tiff",
        "http://ns.adobe.com/tiff/1.0/",
        "DateTime",
        "DateTime",
        DATES,
    ),
    (
        "XMP-pdf",
        "pdf",
        "http://ns.adobe.com/pdf/1.3/",
        "CreationDate",
        "CreationDate",
        DATES,
    ),
    (
        "XMP-pdf",
        "pdf",
        "http://ns.adobe.com/pdf/1.3/",
        "ModDate",
        "ModDate",
        DATES,
    ),
    (
        "XMP-xmpDM",
        "xmpDM",
        "http://ns.adobe.com/xmp/1.0/DynamicMedia/",
        "shotDate",
        "ShotDate",
        DATES,
    ),
    (
        "XMP-xmpDM",
        "xmpDM",
        "http://ns.adobe.com/xmp/1.0/DynamicMedia/",
        "releaseDate",
        "ReleaseDate",
        DATES,
    ),
    (
        "XMP-plus",
        "plus",
        "http://ns.useplus.org/ldf/xmp/1.0/",
        "LicenseEndDate",
        "LicenseEndDate",
        DATES,
    ),
    (
        "XMP-iptcExt",
        "iptcExt",
        "http://iptc.org/std/Iptc4xmpExt/2008-02-29/",
        "IptcLastEdited",
        "IPTCLastEdited",
        DATES,
    ),
    (
        "XMP-microsoft",
        "MicrosoftPhoto",
        "http://ns.microsoft.com/photo/1.0",
        "DateAcquired",
        "DateAcquired",
        DATES,
    ),
];

#[test]
fn the_print_forms_of_xmp_values_are_the_oracles() {
    let forms: Vec<Form> = XMP_FORMS
        .iter()
        .map(|(group, _, _, _, tag, list)| Form {
            group: Box::leak(format!("XMP:{group}").into_boxed_str()),
            oracle_group: group,
            tag,
            values: values(list),
        })
        .collect();
    compare_forms("XMP print forms", &forms, |held| {
        let mut declared = String::new();
        let mut properties = String::new();
        for (form, value) in held {
            let (_, prefix, uri, property, ..) = XMP_FORMS
                .iter()
                .find(|(group, _, _, _, tag, _)| form.group.ends_with(group) && *tag == form.tag)
                .unwrap();
            let declaration = format!(" xmlns:{prefix}='{uri}'");
            if !declared.contains(&declaration) {
                declared.push_str(&declaration);
            }
            properties.push_str(&format!("<{prefix}:{property}>{value}</{prefix}:{property}>"));
        }
        let packet = format!(
            "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'>\
             <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description rdf:about=''{declared}>{properties}</rdf:Description>\
             </rdf:RDF></x:xmpmeta><?xpacket end='w'?>"
        );
        jpeg(vec![synth::xmp_segment(&packet).unwrap()])
    });
}

/// IPTC dates and times: name, record, number, values.
const IPTC_FORMS: &[(&str, u8, u8, &[&str])] = &[
    (
        "DateCreated",
        2,
        55,
        &[
            "20200102",
            "19991231",
            "20201231",
            "2020",
            "202001",
            "garbage",
            "2020010",
            "00000000",
            "20201301",
            "2020-01-02",
        ],
    ),
    ("DigitalCreationDate", 2, 62, &["20200102", "19991231"]),
    ("ReleaseDate", 2, 30, &["20200102"]),
    ("ExpirationDate", 2, 37, &["20200102"]),
    ("ReferenceDate", 2, 47, &["20200102"]),
    (
        "TimeCreated",
        2,
        60,
        &[
            "120000",
            "120000+0100",
            "120000-0500",
            "1200",
            "12",
            "235959Z",
            "240000",
            "garbage",
            "120000+01",
            "120000+01:00",
            "000000+0000",
            "1200000",
            "12:00:00",
        ],
    ),
    ("DigitalCreationTime", 2, 63, &["120000", "235959+0530"]),
    ("ReleaseTime", 2, 35, &["120000+0100"]),
    ("ExpirationTime", 2, 38, &["120000"]),
];

#[test]
fn the_print_forms_of_iptc_values_are_the_oracles() {
    let forms: Vec<Form> = IPTC_FORMS
        .iter()
        .map(|(tag, _, _, list)| Form {
            group: "IPTC",
            oracle_group: "IPTC",
            tag,
            values: values(list),
        })
        .collect();
    compare_forms("IPTC print forms", &forms, |held| {
        let mut datasets: Vec<(u8, u8, &str)> = held
            .iter()
            .map(|(form, value)| {
                let (_, record, number, _) = IPTC_FORMS.iter().find(|(tag, ..)| *tag == form.tag).unwrap();
                (*record, *number, *value)
            })
            .collect();
        datasets.sort_by_key(|(record, number, _)| (*record, *number));
        let mut iim = Vec::new();
        for (record, number, data) in datasets {
            iim.extend_from_slice(&[0x1c, record, number]);
            iim.extend_from_slice(&(data.len() as u16).to_be_bytes());
            iim.extend_from_slice(data.as_bytes());
        }
        let mut payload = b"Photoshop 3.0\0".to_vec();
        payload.extend(synth::photoshop_resource(0x0404, &iim).unwrap());
        jpeg(vec![synth::segment(0xed, &payload).unwrap()])
    });
}

/// Every tag that has a print form is one that a test above writes.
#[test]
fn each_tag_with_a_print_form_is_written_by_its_test() {
    for (group, tags) in meanings::date_tags() {
        for tag in *tags {
            assert!(
                XMP_FORMS
                    .iter()
                    .any(|(named, _, _, _, name, _)| named == group && name == tag),
                "{group} {tag}"
            );
        }
    }
    for tag in meanings::IPTC_DATES.iter().chain(meanings::IPTC_TIMES) {
        assert!(IPTC_FORMS.iter().any(|(name, ..)| name == tag), "{tag}");
    }
}

/// What the oracle prints, written down: these hold without the oracle too. A text that a form does
/// not take stays as stored (no meaning).
#[test]
fn a_print_form_is_applied_only_to_the_tag_and_the_text_it_takes() {
    use fasttagger_core::model::MetadataValue::Scalar;
    let meaning = |family0: &str, group: &str, tag: &str, text: &str| {
        meanings::meaning(family0, group, tag, &Scalar(text.to_string()))
    };
    assert_eq!(
        meaning("EXIF", "ExifIFD", "FocalLength", "50").as_deref(),
        Some("50.0 mm")
    );
    assert_eq!(meaning("EXIF", "ExifIFD", "FNumber", "4").as_deref(), Some("4.0"));
    assert_eq!(meaning("EXIF", "ExifIFD", "FNumber", "0.5").as_deref(), Some("0.50"));
    assert_eq!(
        meaning("EXIF", "ExifIFD", "ExposureTime", "0.004").as_deref(),
        Some("1/250")
    );
    assert_eq!(
        meaning("EXIF", "ExifIFD", "ExposureCompensation", "0.3333333333").as_deref(),
        Some("+1/3")
    );
    assert_eq!(
        meaning("EXIF", "GPS", "GPSLatitude", "47.6034277777778").as_deref(),
        Some("47 deg 36' 12.34\"")
    );
    assert_eq!(
        meaning("XMP", "XMP-exif", "FocalLength", "245/10").as_deref(),
        Some("24.5 mm")
    );
    assert_eq!(
        meaning("XMP", "XMP-exif", "ApertureValue", "4/1").as_deref(),
        Some("4.0")
    );
    assert_eq!(
        meaning("XMP", "XMP-exif", "GPSLongitude", "8,32.5W").as_deref(),
        Some("8 deg 32' 30.00\" W")
    );
    assert_eq!(
        meaning("XMP", "XMP-xmp", "CreateDate", "2020-01-02T03:04:05Z").as_deref(),
        Some("2020:01:02 03:04:05Z")
    );
    assert_eq!(
        meaning("IPTC", "IPTC", "TimeCreated", "120000+0100").as_deref(),
        Some("12:00:00+01:00")
    );
    assert_eq!(
        meaning("IPTC", "IPTC", "DateCreated", "20200102").as_deref(),
        Some("2020:01:02")
    );
    // Not a number, a date or a time: as stored.
    assert_eq!(meaning("EXIF", "ExifIFD", "FocalLength", "unknown"), None);
    assert_eq!(meaning("EXIF", "ExifIFD", "FocalLength", "1/0"), None);
    assert_eq!(meaning("EXIF", "ExifIFD", "FocalLength", ""), None);
    assert_eq!(meaning("XMP", "XMP-exif", "FocalLength", "5/0"), None);
    assert_eq!(meaning("XMP", "XMP-xmp", "CreateDate", "yesterday"), None);
    assert_eq!(meaning("XMP", "XMP-xmp", "CreateDate", "2020-01-02Tnoon"), None);
    assert_eq!(meaning("IPTC", "IPTC", "TimeCreated", "noon"), None);
    // The same name in another group or another family has no form.
    assert_eq!(meaning("XMP", "XMP-aux", "FocalLength", "50"), None);
    assert_eq!(meaning("XMP", "XMP-dc", "CreateDate", "2020-01-02"), None);
    assert_eq!(meaning("IPTC", "IPTC", "FocalLength", "50"), None);
    // A structure has a meaning only where a field has one.
    use fasttagger_core::model::MetadataValue::Structured;
    let flash = Structured(r#"{"Fired":"True","Mode":"3","Return":"2"}"#.into());
    assert_eq!(
        meanings::meaning("XMP", "XMP-exif", "Flash", &flash).as_deref(),
        Some(r#"{"Fired":"True","Mode":"Auto","Return":"Return not detected"}"#)
    );
    let other = Structured(r#"{"Fired":"True"}"#.into());
    assert_eq!(meanings::meaning("XMP", "XMP-exif", "Flash", &other), None);
    assert_eq!(
        meanings::meaning("XMP", "XMP-exif", "Flash", &Structured("not json".into())),
        None
    );
    assert_eq!(meanings::meaning("EXIF", "IFD0", "Flash", &flash), None);
}
