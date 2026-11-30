//! What the Information box of the window shows of one photo: its file, its picture, when
//! it was taken, its camera and exposure, where it was, and its fields with what is staged for them
//! ([`crate::engine::Engine::facts`]).
//!
//! Each value has one rule of the core, and the window adds none: the fields are read as the keyword panel
//! reads them ([`crate::plan::read_field`]), the date taken as the grid sorts by it ([`crate::sort::taken`]),
//! and each value of the camera from the first of its tags that holds one, EXIF before XMP ([`CAMERA`]), as
//! for the date taken. Nothing here reads a file or writes one.

use crate::heic;
use crate::inspect::Structure;
use crate::model::{MetadataValue, Snapshot, TagId};
use crate::sort::{self, Taken};
use crate::store::StagedOperation;
use serde::Serialize;

/// One value of the camera, as it is shown, with the tag that it is from (`ExifIFD:FNumber`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub tag: String,
}

/// What a photo says of itself besides its fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct About {
    /// "JPEG", "PNG" or "HEIC".
    pub format: &'static str,
    /// The picture's width and height; none where the head of the file does not say.
    pub pixels: Option<Pixels>,
    pub taken: Option<Taken>,
    /// Those of [`CAMERA`] that the photo holds, in that order, and its position.
    pub camera: Vec<Fact>,
}

/// The pixels of a picture as it is stored and as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Pixels {
    /// Width and height as the picture is stored, before its orientation turns it.
    pub stored: (u32, u32),
    /// Width and height as readers show it: those of `stored`, changed places where the orientation turns the
    /// picture by a quarter or three (EXIF 5 to 8; a HEIC's `irot` of 90 or 270 degrees).
    pub shown: (u32, u32),
}

/// The values of the camera and where they are looked for, in this order: the first of the tags that holds
/// one that can be read counts.
pub const CAMERA: [(&str, &[(&str, &str)]); 6] = [
    ("Camera", &[("IFD0", "Model"), ("XMP-tiff", "Model")]),
    (
        "Lens",
        &[
            ("ExifIFD", "LensModel"),
            ("XMP-exifEX", "LensModel"),
            ("XMP-aux", "Lens"),
        ],
    ),
    (
        "Exposure time",
        &[("ExifIFD", "ExposureTime"), ("XMP-exif", "ExposureTime")],
    ),
    ("Aperture", &[("ExifIFD", "FNumber"), ("XMP-exif", "FNumber")]),
    ("ISO", &[("ExifIFD", "ISO"), ("XMP-exif", "ISO")]),
    (
        "Focal length",
        &[("ExifIFD", "FocalLength"), ("XMP-exif", "FocalLength")],
    ),
];

/// The maker of the camera, which goes in front of its model where the model does not name it already.
const MAKE: [(&str, &str); 2] = [("IFD0", "Make"), ("XMP-tiff", "Make")];

/// The position: latitude and longitude, each with the letter of its side, from EXIF's GPS directory or XMP.
const POSITION: [(&str, &str, &str); 2] = [
    ("GPS", "GPSLatitude", "GPSLongitude"),
    ("XMP-exif", "GPSLatitude", "GPSLongitude"),
];

/// A text without what is around it, or none.
fn trimmed(text: &str) -> Option<&str> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!text.is_empty()).then_some(text)
}

/// The text of a tag: a scalar, or the first item of a list (XMP's ISO is a list).
fn text_of<'a>(snapshot: &'a Snapshot, group: &str, name: &str) -> Option<&'a str> {
    match &snapshot.first(&TagId::new(group, name))?.value {
        MetadataValue::Scalar(text) => trimmed(text),
        MetadataValue::OrderedList(items) => trimmed(items.first()?),
        MetadataValue::Structured(_) | MetadataValue::Unsupported(_) => None,
    }
}

/// A number as EXIF's reader gives it (`0.004`) or as XMP stores a rational (`1/250`); none where it is no
/// number greater than zero.
fn number(text: &str) -> Option<f64> {
    let value = match text.split_once('/') {
        Some((above, below)) => above.trim().parse::<f64>().ok()? / below.trim().parse::<f64>().ok()?,
        None => text.parse().ok()?,
    };
    (value.is_finite() && value > 0.0).then_some(value)
}

/// A number with at most one decimal, without `.0`.
fn one_decimal(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_string()
}

/// How a value of [`CAMERA`] is shown.
fn shown(label: &str, text: &str) -> Option<String> {
    Some(match label {
        // As a camera's display says it: a fraction of a second up to a quarter, and one of a whole number
        // up to a second; else seconds.
        "Exposure time" => match number(text)? {
            short if short < 0.25001 => format!("1/{} s", (1.0 / short).round()),
            part if part < 1.0 && ((1.0 / part) - (1.0 / part).round()).abs() < 0.01 => {
                format!("1/{} s", (1.0 / part).round())
            }
            long => format!("{} s", one_decimal(long)),
        },
        "Aperture" => format!("f/{}", one_decimal(number(text)?)),
        "ISO" => format!("{}", number(text)?.round()),
        "Focal length" => format!("{} mm", one_decimal(number(text)?)),
        _ => text.to_string(),
    })
}

/// A coordinate in degrees, north and east above zero: EXIF's reader gives the degrees without a sign
/// and the side in a tag of its own (`…Ref`); XMP writes `47,30.5N` or `47,30,30N`.
fn coordinate(snapshot: &Snapshot, group: &str, name: &str) -> Option<f64> {
    let text = text_of(snapshot, group, name)?;
    let (body, side) = match text.char_indices().last()? {
        (at, side @ ('N' | 'S' | 'E' | 'W')) => (&text[..at], Some(side)),
        _ => (text, None),
    };
    let mut degrees = 0.0;
    for (part, unit) in body.split(',').zip([1.0, 60.0, 3600.0]) {
        degrees += part.trim().parse::<f64>().ok()? / unit;
    }
    let side = side.or_else(|| text_of(snapshot, group, &format!("{name}Ref"))?.chars().next());
    let degrees = match side {
        Some('S' | 's' | 'W' | 'w') => -degrees.abs(),
        _ => degrees,
    };
    degrees.is_finite().then_some(degrees)
}

/// Latitude and longitude as `47.50000° N, 8.25000° E`.
fn position(snapshot: &Snapshot) -> Option<Fact> {
    POSITION.iter().find_map(|(group, latitude, longitude)| {
        let (y, x) = (
            coordinate(snapshot, group, latitude)?,
            coordinate(snapshot, group, longitude)?,
        );
        if y.abs() > 90.0 || x.abs() > 180.0 {
            return None;
        }
        let side = |value: f64, plus: char, minus: char| if value < 0.0 { minus } else { plus };
        Some(Fact {
            label: "Position",
            value: format!(
                "{:.5}° {}, {:.5}° {}",
                y.abs(),
                side(y, 'N', 'S'),
                x.abs(),
                side(x, 'E', 'W')
            ),
            tag: format!("{group}:{latitude}"),
        })
    })
}

/// The values of [`CAMERA`] that the photo holds, and its position.
fn camera(snapshot: &Snapshot) -> Vec<Fact> {
    let mut facts: Vec<Fact> = CAMERA
        .iter()
        .filter_map(|(label, tags)| {
            tags.iter().find_map(|(group, name)| {
                let value = shown(label, text_of(snapshot, group, name)?)?;
                Some(Fact {
                    label,
                    value,
                    tag: format!("{group}:{name}"),
                })
            })
        })
        .collect();
    let make = MAKE.iter().find_map(|(group, name)| text_of(snapshot, group, name));
    match (facts.first_mut().filter(|fact| fact.label == "Camera"), make) {
        (Some(model), Some(make)) => {
            let first = |text: &str| text.split_whitespace().next().unwrap_or_default().to_lowercase();
            if first(make) != first(&model.value) {
                model.value = format!("{make} {}", model.value);
            }
        }
        // A maker without a model is said as it is.
        (None, Some(make)) => facts.insert(
            0,
            Fact {
                label: "Camera",
                value: make.to_string(),
                tag: "Make".to_string(),
            },
        ),
        (_, None) => {}
    }
    facts.extend(position(snapshot));
    facts
}

/// The width and the height of the picture, as the head of the file says them, and as the picture is shown. A
/// JPEG and a PNG are turned by the EXIF orientation of IFD0, a HEIC by the turns of its picture (`irot`, `imir`)
/// and never by its EXIF block, as the grid and the larger view turn them (an `INTENTIONAL_DIFFERENCE`: FPT
/// shows a HEIC as a blank page).
fn pixels(structure: &Structure, bytes: &[u8], snapshot: &Snapshot) -> Option<Pixels> {
    let pixels = match structure {
        Structure::Jpeg(jpeg) => {
            let frame = jpeg.frame?;
            turned_by_exif((u32::from(frame.width), u32::from(frame.height)), snapshot)
        }
        // The header chunk comes first, right after the signature (PNG 5.3, 11.2.2).
        Structure::Png(_) => {
            let number = |at: usize| Some(u32::from_be_bytes(*bytes.get(at..at + 4)?.first_chunk::<4>()?));
            let stored = (bytes.get(12..16) == Some(b"IHDR")).then(|| Some((number(16)?, number(20)?)))??;
            turned_by_exif(stored, snapshot)
        }
        Structure::Heic(_) => turned_by_properties(&heic::picture(bytes).ok()?),
    };
    (pixels.stored.0 > 0 && pixels.stored.1 > 0).then_some(pixels)
}

/// The pixels of a picture that the EXIF orientation of IFD0 turns: width and height change places for 5 to 8,
/// the orientations that turn it by a quarter (TIFF 6.0). Any other value, or none, leaves it as stored.
fn turned_by_exif(stored: (u32, u32), snapshot: &Snapshot) -> Pixels {
    let orientation = text_of(snapshot, "IFD0", "Orientation").and_then(|text| text.parse::<u8>().ok());
    let shown = match orientation {
        Some(5..=8) => (stored.1, stored.0),
        _ => stored,
    };
    Pixels { stored, shown }
}

/// The pixels of a HEIC's picture, which the turns of its item show (`irot` of 90 or 270 degrees changes width
/// and height; its EXIF block does not count).
fn turned_by_properties(picture: &heic::Picture) -> Pixels {
    Pixels {
        stored: picture.size,
        shown: picture.shown_size(),
    }
}

/// What a photo of these bytes says of itself besides its fields.
pub fn about(structure: &Structure, bytes: &[u8], snapshot: &Snapshot) -> About {
    About {
        format: match structure {
            Structure::Jpeg(_) => "JPEG",
            Structure::Png(_) => "PNG",
            Structure::Heic(_) => "HEIC",
        },
        pixels: pixels(structure, bytes, snapshot),
        taken: sort::taken(snapshot),
        camera: camera(snapshot),
    }
}

/// A time as the date of a file is shown, in a time zone, with the zone named: `2024-01-02 11:00:00 +01:00
/// (Europe/Zurich)`. The offset is the one that the zone has at that time (summer time included). A zone
/// without a name of the database (a fixed offset) is named by its offset alone, and one that the system does not
/// say is UTC, as it says.
pub fn file_date(seconds: i64, zone: &jiff::tz::TimeZone) -> String {
    let Ok(time) = jiff::Timestamp::from_second(seconds) else {
        // Beyond the years that the zones count: the file system's time as UTC, as the core always could.
        return format!("{} +00:00 (UTC)", crate::fsops::civil_time(seconds).replace('T', " "));
    };
    let zoned = time.to_zoned(zone.clone());
    // The offset as `+01:00`, like the zone of the date taken.
    let date = zoned.strftime("%Y-%m-%d %H:%M:%S %:z");
    match zone.iana_name() {
        Some(name) => format!("{date} ({name})"),
        None if zone.is_unknown() => format!("{date} (UTC; the system's time zone is not known)"),
        None => date.to_string(),
    }
}

/// Everything that the Information box shows of one photo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhotoFacts {
    /// The photo, as the file system spells it.
    pub path: String,
    /// The bytes of the file.
    pub size: u64,
    /// When the file was changed last, in the system's time zone, which it names ([`file_date`]).
    pub changed: String,
    pub about: About,
    /// Its fields on disk, each with what it will hold once what is staged for it is written.
    pub fields: Vec<crate::engine::FieldView>,
    /// The staged operations of the photo.
    pub staged: usize,
}

impl PhotoFacts {
    pub(crate) fn new(
        view: crate::engine::PhotoView,
        identity: &crate::model::FileIdentity,
        about: About,
        staged: &[&StagedOperation],
    ) -> PhotoFacts {
        let changed = file_date(
            identity.mtime_ns.div_euclid(1_000_000_000),
            &jiff::tz::TimeZone::system(),
        );
        PhotoFacts {
            path: view.path,
            size: identity.size,
            changed,
            about,
            fields: view.fields,
            staged: staged.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TagOccurrence;

    fn snapshot(tags: &[(&str, &str, &str)]) -> Snapshot {
        Snapshot {
            occurrences: tags
                .iter()
                .map(|(group, name, value)| TagOccurrence {
                    family0: if group.starts_with("XMP") { "XMP" } else { "EXIF" }.to_string(),
                    tag: TagId::new(group, name),
                    copy: 0,
                    path: String::new(),
                    value: MetadataValue::Scalar(value.to_string()),
                    note_of: None,
                })
                .collect(),
        }
    }

    fn values(tags: &[(&str, &str, &str)]) -> Vec<(&'static str, String, String)> {
        camera(&snapshot(tags))
            .into_iter()
            .map(|fact| (fact.label, fact.value, fact.tag))
            .collect()
    }

    #[test]
    fn each_value_of_the_camera_is_read_from_the_first_of_its_tags_that_holds_one() {
        let exif = [
            ("IFD0", "Make", "Canon"),
            ("IFD0", "Model", "Canon EOS R5"),
            ("ExifIFD", "LensModel", "RF24-105mm F4 L IS USM"),
            ("ExifIFD", "ExposureTime", "0.004"),
            ("ExifIFD", "FNumber", "5.6"),
            ("ExifIFD", "ISO", "200"),
            ("ExifIFD", "FocalLength", "50"),
            ("GPS", "GPSLatitude", "47.5"),
            ("GPS", "GPSLatitudeRef", "N"),
            ("GPS", "GPSLongitude", "8.25"),
            ("GPS", "GPSLongitudeRef", "W"),
        ];
        let xmp = [
            ("XMP-tiff", "Make", "Other"),
            ("XMP-tiff", "Model", "Other X"),
            ("XMP-exifEX", "LensModel", "Other lens"),
            ("XMP-exif", "ExposureTime", "1/30"),
            ("XMP-exif", "FNumber", "28/10"),
            ("XMP-exif", "ISO", "6400"),
            ("XMP-exif", "FocalLength", "35/1"),
            ("XMP-exif", "GPSLatitude", "10,30.0S"),
            ("XMP-exif", "GPSLongitude", "20,15,0E"),
        ];
        let both: Vec<_> = xmp.iter().chain(&exif).copied().collect();
        let line = |label: &'static str, value: &str, tag: &str| (label, value.to_string(), tag.to_string());
        let from_exif = vec![
            line("Camera", "Canon EOS R5", "IFD0:Model"),
            line("Lens", "RF24-105mm F4 L IS USM", "ExifIFD:LensModel"),
            line("Exposure time", "1/250 s", "ExifIFD:ExposureTime"),
            line("Aperture", "f/5.6", "ExifIFD:FNumber"),
            line("ISO", "200", "ExifIFD:ISO"),
            line("Focal length", "50 mm", "ExifIFD:FocalLength"),
            line("Position", "47.50000° N, 8.25000° W", "GPS:GPSLatitude"),
        ];
        // EXIF counts where both are there, whatever their order in the file.
        assert_eq!(values(&both), from_exif);
        assert_eq!(values(&exif), from_exif);
        assert_eq!(
            values(&xmp),
            vec![
                line("Camera", "Other X", "XMP-tiff:Model"),
                line("Lens", "Other lens", "XMP-exifEX:LensModel"),
                line("Exposure time", "1/30 s", "XMP-exif:ExposureTime"),
                line("Aperture", "f/2.8", "XMP-exif:FNumber"),
                line("ISO", "6400", "XMP-exif:ISO"),
                line("Focal length", "35 mm", "XMP-exif:FocalLength"),
                line("Position", "10.50000° S, 20.25000° E", "XMP-exif:GPSLatitude"),
            ]
        );
        // A tag that holds nothing that can be read is passed over.
        let broken = [
            ("IFD0", "Model", "  "),
            ("XMP-tiff", "Model", "Other X"),
            ("ExifIFD", "ExposureTime", "inf"),
            ("XMP-exif", "ExposureTime", "2"),
            ("ExifIFD", "FNumber", "undef"),
            ("ExifIFD", "ISO", "0"),
            ("GPS", "GPSLatitude", "95"),
            ("GPS", "GPSLongitude", "8"),
        ];
        assert_eq!(
            values(&broken),
            vec![
                line("Camera", "Other X", "XMP-tiff:Model"),
                line("Exposure time", "2 s", "XMP-exif:ExposureTime"),
            ]
        );
        assert_eq!(values(&[]), vec![]);
    }

    #[test]
    fn the_pixels_are_those_of_the_picture_as_its_orientation_shows_it() {
        let stored = (4000, 3000);
        let of = |orientation: &[(&str, &str, &str)]| turned_by_exif(stored, &snapshot(orientation));
        // The four that turn by a quarter change width and height; the others, and no orientation, do not.
        for (value, quarter) in [
            ("1", false),
            ("2", false),
            ("3", false),
            ("4", false),
            ("5", true),
            ("6", true),
            ("7", true),
            ("8", true),
            ("0", false),
            ("9", false),
            ("six", false),
        ] {
            let pixels = of(&[("IFD0", "Orientation", value)]);
            assert_eq!(pixels.stored, stored, "{value}");
            assert_eq!(pixels.shown, if quarter { (3000, 4000) } else { stored }, "{value}");
        }
        assert_eq!(of(&[]).shown, stored);
        // Only IFD0's orientation counts, not another group's (XMP's is the sum of other rules).
        assert_eq!(of(&[("XMP-tiff", "Orientation", "6")]).shown, stored);
    }

    #[test]
    fn the_pixels_of_a_heic_are_turned_by_its_rotation_and_not_by_its_exif_block() {
        use crate::heic::{Picture, Turn};
        let picture = |turns: Vec<Turn>| Picture {
            size: (4000, 3000),
            turns,
            thumbnails: Vec::new(),
            exif: None,
            icc: None,
        };
        let shown = |turns: Vec<Turn>| turned_by_properties(&picture(turns)).shown;
        assert_eq!(shown(vec![]), (4000, 3000));
        assert_eq!(shown(vec![Turn::Anticlockwise(0)]), (4000, 3000));
        assert_eq!(shown(vec![Turn::Anticlockwise(1)]), (3000, 4000));
        assert_eq!(shown(vec![Turn::Anticlockwise(2)]), (4000, 3000));
        assert_eq!(shown(vec![Turn::Anticlockwise(3)]), (3000, 4000));
        // A mirror changes nothing of the size; a mirror after a quarter turn keeps the turn.
        assert_eq!(shown(vec![Turn::Mirror { left_right: true }]), (4000, 3000));
        assert_eq!(
            shown(vec![Turn::Anticlockwise(1), Turn::Mirror { left_right: false }]),
            (3000, 4000)
        );
        assert_eq!(
            turned_by_properties(&picture(vec![Turn::Anticlockwise(3)])).stored,
            (4000, 3000)
        );
    }

    #[test]
    fn the_date_of_a_file_is_in_the_time_zone_that_is_named_with_the_offset_of_that_date() {
        use jiff::tz::{Offset, TimeZone};
        // 2024-01-02 10:00:00 UTC, and the same in July.
        let (winter, summer) = (1_704_189_600, 1_720_000_000);
        let fixed = TimeZone::fixed(Offset::from_seconds(5 * 3600 + 30 * 60).unwrap());
        assert_eq!(file_date(winter, &fixed), "2024-01-02 15:30:00 +05:30");
        assert_eq!(file_date(winter, &TimeZone::UTC), "2024-01-02 10:00:00 +00:00 (UTC)");
        // A zone of the database has a different offset in summer, and is named.
        // (The database is the system's, and on Windows the one that comes with the crate.)
        let zurich = TimeZone::get("Europe/Zurich").expect("the time zone database has Zurich");
        assert_eq!(file_date(winter, &zurich), "2024-01-02 11:00:00 +01:00 (Europe/Zurich)");
        assert_eq!(file_date(summer, &zurich), "2024-07-03 11:46:40 +02:00 (Europe/Zurich)");
        let new_york = TimeZone::get("America/New_York").expect("the time zone database has New York");
        assert_eq!(
            file_date(winter, &new_york),
            "2024-01-02 05:00:00 -05:00 (America/New_York)"
        );
        // The day before is the day before in the west.
        assert_eq!(file_date(0, &new_york), "1969-12-31 19:00:00 -05:00 (America/New_York)");
        // The system's zone, which no test chooses: the date is in the form, and an offset is there.
        let here = file_date(winter, &TimeZone::system());
        assert!(here.starts_with("2024-01-02 "), "{here}");
        assert!(
            here.split(' ').nth(2).is_some_and(|zone| zone.starts_with(['+', '-'])),
            "{here}"
        );
        // A zone that the system does not say is UTC, and says so.
        assert_eq!(
            file_date(winter, &TimeZone::unknown()),
            "2024-01-02 10:00:00 +00:00 (UTC; the system's time zone is not known)"
        );
        // A time beyond what the zones count is shown in UTC.
        assert!(file_date(i64::MAX / 4, &TimeZone::UTC).ends_with("+00:00 (UTC)"));
    }

    #[test]
    fn values_of_the_camera_are_shown_as_a_camera_shows_them() {
        let one = |label: &str, text: &str| shown(label, text);
        assert_eq!(one("Exposure time", "0.3333333333").as_deref(), Some("1/3 s"));
        assert_eq!(one("Exposure time", "0.25").as_deref(), Some("1/4 s"));
        assert_eq!(one("Exposure time", "0.6").as_deref(), Some("0.6 s"));
        assert_eq!(one("Exposure time", "30").as_deref(), Some("30 s"));
        assert_eq!(one("Exposure time", "1/0"), None);
        assert_eq!(one("Aperture", "8").as_deref(), Some("f/8"));
        assert_eq!(one("Aperture", "1.4142").as_deref(), Some("f/1.4"));
        assert_eq!(one("Focal length", "4.25").as_deref(), Some("4.2 mm"));
        assert_eq!(one("ISO", "-1"), None);
        // The maker goes in front only where the model does not start with it.
        let camera = |make: &str, model: &str| values(&[("IFD0", "Make", make), ("IFD0", "Model", model)])[0].1.clone();
        assert_eq!(camera("NIKON CORPORATION", "NIKON D850"), "NIKON D850");
        assert_eq!(camera("Apple", "iPhone 15 Pro"), "Apple iPhone 15 Pro");
        assert_eq!(camera("SONY", "S1"), "SONY S1");
        assert_eq!(values(&[("IFD0", "Make", "Apple")])[0].1, "Apple");
    }
}
