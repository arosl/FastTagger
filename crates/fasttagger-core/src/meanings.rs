//! What the values of a few tags mean: "sRGB" for an EXIF ColorSpace of 1 (FPT's descriptive
//! values, SPEC.md §3.2). Only View All Metadata and Compare show it, beside the value as it is stored,
//! when the box asks for it. It is never part of a snapshot, never compared and never written
//! (SPEC.md §10.2: "Presentation formatting stays out of snapshots").
//!
//! The meanings are those of the standards (TIFF 6.0, Exif, IPTC IIM, the XMP schemas of Exif, TIFF,
//! Photoshop, Dynamic Media, Camera Raw, PLUS and IPTC Extension) as the pinned ExifTool documents
//! them (`-listx`, its public tag documentation), never from its source. Each table is checked against
//! the oracle's reading without `-n` in the tests (`tests/meanings.rs`). A value that is in no table,
//! or a tag of a table whose meaning a value does not have, is shown as stored; so is a value that two
//! tags of one name would give two meanings (EXIF SensingMethod 1 and 6, which tags 0x9217 and 0xa217
//! read differently), and one of PLUS MediaSummaryCode, whose 2,000 codes are made of parts.
//!
//! The same goes for the other forms in which the oracle prints a value: units and decimals ("50.0 mm",
//! "4.0"), an exposure as a fraction ("1/250", "+1/3"), dates with colons, degrees of GPS, and the fields
//! of a structure (XMP exif:Flash). Each rule was learned from the oracle's reading of photos that
//! hold values at its edges, and is checked against it in the same tests.

use crate::model::MetadataValue;

/// The meaning of a value of a tag (`family0`, its family 1 group and its name), if a table gives it
/// one. A list means what its items, with a space between them, mean (XMP tiff:YCbCrSubSampling
/// "2; 1" is "YCbCr4:2:2 (2 1)", observed with the oracle).
///
/// Where no table has the value, the tag may have a print form: a unit ("50.0 mm"), a fixed number
/// of decimals, a date with colons, degrees of GPS ([`print_form`]). A structure (an XMP exif:Flash)
/// is its own JSON with the meaning of each field that has one ([`fields`]).
pub fn meaning(family0: &str, group: &str, tag: &str, value: &MetadataValue) -> Option<String> {
    let text = match value {
        MetadataValue::Scalar(text) => text.clone(),
        MetadataValue::OrderedList(items) if !items.is_empty() => items.join(" "),
        MetadataValue::Structured(json) => return fields(family0, group, tag, json),
        MetadataValue::OrderedList(_) | MetadataValue::Unsupported(_) => return None,
    };
    if family0 == "EXIF" && tag == "ComponentsConfiguration" {
        return components(&text);
    }
    let in_table = table(family0, group).and_then(|table| {
        let (_, values) = table.iter().find(|(name, _)| *name == tag)?;
        let (_, meant) = values.iter().find(|(stored, _)| *stored == text)?;
        Some((*meant).to_string())
    });
    in_table.or_else(|| print_form(family0, group, tag, &text))
}

/// The tags of every table, by the names of their tables: for the tests that check them.
pub fn tables() -> [(&'static str, &'static [Meanings]); 10] {
    [
        ("EXIF", EXIF),
        ("IPTC", IPTC),
        ("XMP-exif", XMP_EXIF),
        ("XMP-exifEX", XMP_EXIF_EX),
        ("XMP-tiff", XMP_TIFF),
        ("XMP-photoshop", XMP_PHOTOSHOP),
        ("XMP-xmpDM", XMP_XMPDM),
        ("XMP-crs", XMP_CRS),
        ("XMP-plus", XMP_PLUS),
        ("XMP-iptcExt", XMP_IPTC_EXT),
    ]
}

/// The fields of structures by group, for the tests that check them: see [`XMP_FIELDS`].
pub fn field_tables() -> &'static [(&'static str, &'static [Meanings])] {
    XMP_FIELDS
}

/// A tag and the meanings of its values: the value as it is stored, what it means.
pub type Meanings = (&'static str, &'static [(&'static str, &'static str)]);

fn table(family0: &str, group: &str) -> Option<&'static [Meanings]> {
    match (family0, group) {
        ("EXIF", _) => Some(EXIF),
        ("IPTC", _) => Some(IPTC),
        ("XMP", "XMP-exif") => Some(XMP_EXIF),
        ("XMP", "XMP-exifEX") => Some(XMP_EXIF_EX),
        ("XMP", "XMP-tiff") => Some(XMP_TIFF),
        ("XMP", "XMP-photoshop") => Some(XMP_PHOTOSHOP),
        ("XMP", "XMP-xmpDM") => Some(XMP_XMPDM),
        ("XMP", "XMP-crs") => Some(XMP_CRS),
        ("XMP", "XMP-plus") => Some(XMP_PLUS),
        ("XMP", "XMP-iptcExt") => Some(XMP_IPTC_EXT),
        _ => None,
    }
}

/// A structure (a JSON object, or a list of them) with the meaning in place of each field value that
/// a table gives one. A field is found by the name of the structure's tag and the names of the
/// fields down to it, joined (`Flash` and `Mode` are `FlashMode`), as the oracle names the fields it
/// prints one by one. `None` where no field has a meaning.
fn fields(family0: &str, group: &str, tag: &str, json: &str) -> Option<String> {
    if family0 != "XMP" {
        return None;
    }
    let (_, table) = XMP_FIELDS.iter().find(|(named, _)| *named == group)?;
    let mut value: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut changed = false;
    mean_fields(&mut value, tag, table, &mut changed);
    changed.then(|| value.to_string())
}

fn mean_fields(value: &mut serde_json::Value, path: &str, table: &[Meanings], changed: &mut bool) {
    use serde_json::Value;
    match value {
        Value::Object(fields) => {
            for (name, inner) in fields.iter_mut() {
                mean_fields(inner, &format!("{path}{name}"), table, changed);
            }
        }
        Value::Array(items) => {
            for item in items {
                mean_fields(item, path, table, changed);
            }
        }
        Value::String(text) => {
            let meant = table
                .iter()
                .find(|(name, _)| *name == path)
                .and_then(|(_, values)| values.iter().find(|(stored, _)| *stored == text.as_str()));
            if let Some((_, meant)) = meant {
                *text = (*meant).to_string();
                *changed = true;
            }
        }
        _ => {}
    }
}

/// EXIF ComponentsConfiguration: a meaning for each of its numbers ("1 2 3 0": "Y, Cb, Cr, -").
fn components(text: &str) -> Option<String> {
    let parts: Option<Vec<&str>> = text
        .split(' ')
        .map(|number| {
            COMPONENTS
                .iter()
                .find(|(stored, _)| *stored == number)
                .map(|(_, meant)| *meant)
        })
        .collect();
    parts.filter(|parts| !parts.is_empty()).map(|parts| parts.join(", "))
}

/// How the oracle prints a value that no table has, without `-n`, learned from its reading of photos
/// (`tests/meanings.rs`): units, decimals, fractions, dates with colons and degrees of GPS. A tag or a
/// value that is not here is shown as stored; so is one that the form does not take (a number that is
/// not plain, a date of another shape).
fn print_form(family0: &str, group: &str, tag: &str, text: &str) -> Option<String> {
    let xmp = family0 == "XMP";
    let exif = family0 == "EXIF" || group == "XMP-exif";
    // The oracle turns an XMP rational into a decimal of 15 digits; an EXIF one, of 10.
    let digits = if xmp { 15 } else { 10 };
    if xmp
        && XMP_DATES
            .iter()
            .any(|(named, tags)| *named == group && tags.contains(&tag))
    {
        return xmp_date(text);
    }
    if family0 == "IPTC" {
        return match tag {
            t if IPTC_DATES.contains(&t) => iptc_date(text),
            t if IPTC_TIMES.contains(&t) => iptc_time(text),
            _ => None,
        };
    }
    match tag {
        "FNumber" if exif => {
            // Two decimals below 1, one from 1.
            let number = number(text)?;
            Some(match number {
                0.0 => "0".to_string(),
                number if number < 1.0 => format!("{number:.2}"),
                number => format!("{number:.1}"),
            })
        }
        "ApertureValue" | "MaxApertureValue" if exif => {
            // An EXIF value is read as the f-number that the APEX value stands for, an XMP one is not.
            let number = number(text)?;
            Some(format!("{:.1}", if xmp { 2f64.powf(number / 2.0) } else { number }))
        }
        "FocalLength" if exif => Some(format!("{:.1} mm", number(text)?)),
        "FocalLengthIn35mmFormat" if exif => Some(format!("{} mm", whole(text)?)),
        "SubjectDistance" | "GPSAltitude" if exif => Some(format!("{} m", significant(number(text)?, digits)?)),
        "ExposureTime" if exif => exposure_time(number(text)?),
        "ExposureCompensation" if exif => fraction(number(text)?),
        "GPSLatitude" | "GPSLongitude" | "GPSDestLatitude" | "GPSDestLongitude" if family0 == "EXIF" => {
            Some(degrees(number(text)?))
        }
        "GPSLatitude" | "GPSDestLatitude" if exif => xmp_degrees(text, 'N'),
        "GPSLongitude" | "GPSDestLongitude" if exif => xmp_degrees(text, 'E'),
        _ => None,
    }
}

/// The date-typed tags of XMP that [`print_form`] writes with colons, by group.
const XMP_DATES: &[(&str, &[&str])] = &[
    ("XMP-exif", &["DateTimeOriginal", "DateTimeDigitized", "GPSDateTime"]),
    ("XMP-xmp", &["CreateDate", "ModifyDate", "MetadataDate"]),
    ("XMP-photoshop", &["DateCreated"]),
    ("XMP-tiff", &["DateTime"]),
    ("XMP-pdf", &["CreationDate", "ModDate"]),
    ("XMP-xmpDM", &["ShotDate", "ReleaseDate"]),
    ("XMP-plus", &["LicenseEndDate"]),
    ("XMP-iptcExt", &["IPTCLastEdited"]),
    ("XMP-microsoft", &["DateAcquired"]),
];

/// The IPTC datasets of a date ("20200102") and of a time ("120000+0100").
pub const IPTC_DATES: &[&str] = &[
    "DateCreated",
    "DigitalCreationDate",
    "ReleaseDate",
    "ExpirationDate",
    "ReferenceDate",
];
pub const IPTC_TIMES: &[&str] = &["TimeCreated", "DigitalCreationTime", "ReleaseTime", "ExpirationTime"];

/// An IPTC date, year month day in eight digits ("20200102") or with hyphens, as "2020:01:02", with
/// no check of the numbers (the oracle prints "0000:00:00" for "00000000"); another text is left alone.
fn iptc_date(text: &str) -> Option<String> {
    let digits: String = text.chars().filter(|letter| *letter != '-').collect();
    let hyphens = text.len() - digits.len();
    let shaped = digits.len() == 8
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (hyphens == 0
            || (hyphens == 2 && text.as_bytes().get(4) == Some(&b'-') && text.as_bytes().get(7) == Some(&b'-')));
    shaped.then(|| format!("{}:{}:{}", &digits[..4], &digits[4..6], &digits[6..]))
}

/// An IPTC time, hours minutes seconds in six digits and perhaps a zone ("120000+0100"), as
/// "12:00:00+01:00". A zone of a sign and four digits gets its colon; any other text after the
/// seconds stays as it is.
fn iptc_time(text: &str) -> Option<String> {
    let (clock, zone) = (text.get(..6)?, &text[6..]);
    if !clock.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let zone = match zone.as_bytes() {
        [b'+' | b'-', rest @ ..] if rest.len() == 4 && rest.iter().all(u8::is_ascii_digit) => {
            format!("{}{}:{}", &zone[..1], &zone[1..3], &zone[3..])
        }
        _ => zone.to_string(),
    };
    Some(format!("{}:{}:{}{zone}", &clock[..2], &clock[2..4], &clock[4..]))
}

/// The date tags of XMP that have a print form, by group: for the tests that check them.
pub fn date_tags() -> &'static [(&'static str, &'static [&'static str])] {
    XMP_DATES
}

/// An XMP date ("2020-01-02T03:04:05+01:00", or less of it) as the oracle prints it: colons in the
/// date, a space for the T ("2020:01:02 03:04:05+01:00"). A text of another shape is left alone.
fn xmp_date(text: &str) -> Option<String> {
    let (date, time) = match text.find(['T', ' ']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let numbers: Vec<&str> = date.split('-').collect();
    let fits = |part: &&str, size: usize| part.len() == size && part.bytes().all(|byte| byte.is_ascii_digit());
    let date_ok =
        (1..=3).contains(&numbers.len()) && fits(&numbers[0], 4) && numbers[1..].iter().all(|part| fits(part, 2));
    let time_ok = time.is_none_or(|time| {
        !time.is_empty()
            && time
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b":.+-Z".contains(&byte))
    });
    if !date_ok || !time_ok {
        return None;
    }
    let date = numbers.join(":");
    Some(match time {
        Some(time) => format!("{date} {time}"),
        None => date,
    })
}

/// A plain number as a standard writes it: decimal digits, or "numerator/denominator" (XMP).
fn number(text: &str) -> Option<f64> {
    match text.split_once('/') {
        Some((top, bottom)) => {
            let bottom = plain(bottom)?;
            (bottom != 0.0).then(|| plain(top).map(|top| top / bottom))?
        }
        None => plain(text),
    }
}

/// A decimal number as a program prints one: digits, a point, digits, perhaps an exponent ("1e-05").
fn plain(text: &str) -> Option<f64> {
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let digits = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, decimals) = digits.split_once('.').unwrap_or((digits, "0"));
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (all_digits(whole) && all_digits(decimals) && all_digits(exponent)).then(|| text.parse().ok())?
}

/// A whole number, as the digits say it.
fn whole(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())?
}

/// A number with this many significant digits and no trailing zeros, as C's `%.{digits}g` prints it.
fn significant(number: f64, digits: usize) -> Option<String> {
    if number == 0.0 {
        return Some("0".to_string());
    }
    let scientific = format!("{:.*e}", digits - 1, number);
    let (mantissa, exponent) = scientific.split_once('e')?;
    let exponent: i32 = exponent.parse().ok()?;
    let trimmed = |text: &str| -> String {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text.to_string()
        }
    };
    if exponent < -4 || exponent >= digits as i32 {
        let sign = if exponent < 0 { '-' } else { '+' };
        return Some(format!("{}e{sign}{:02}", trimmed(mantissa), exponent.abs()));
    }
    Some(trimmed(&format!(
        "{:.*}",
        (digits as i32 - 1 - exponent) as usize,
        number
    )))
}

/// An exposure time in seconds: "1/250" below a quarter of a second, else one decimal without a
/// trailing zero ("0.3", "2", "1.5").
fn exposure_time(seconds: f64) -> Option<String> {
    if seconds == 0.0 {
        return Some("0".to_string());
    }
    if seconds < 0.0 {
        return None;
    }
    if seconds < 0.25001 {
        return Some(format!("1/{}", (0.5 + 1.0 / seconds) as u64));
    }
    let text = format!("{seconds:.1}");
    Some(text.strip_suffix(".0").map_or(text.clone(), str::to_string))
}

/// An exposure compensation as the oracle prints one: a sign and a whole number, or halves or thirds
/// of one, else three significant digits ("+1/3", "+2", "+0.1").
fn fraction(number: f64) -> Option<String> {
    let number = number * 1.00001;
    if number == 0.0 {
        return Some("0".to_string());
    }
    let near = |scaled: f64| (scaled.trunc() / scaled) > 0.999;
    if near(number) {
        return Some(format!("{:+}", number.trunc()));
    }
    if near(number * 2.0) {
        return Some(format!("{:+}/2", (number * 2.0).trunc()));
    }
    if near(number * 3.0) {
        return Some(format!("{:+}/3", (number * 3.0).trunc()));
    }
    let text = significant(number, 3)?;
    Some(if number > 0.0 { format!("+{text}") } else { text })
}

/// Degrees of a GPS coordinate as degrees, minutes and seconds: `47 deg 36' 12.34"`.
fn degrees(value: f64) -> String {
    let mut whole = value.floor();
    let rest = (value - whole) * 60.0;
    let mut minutes = rest.floor();
    let mut seconds = format!("{:.2}", (rest - minutes) * 60.0);
    if seconds == "60.00" {
        seconds = "0.00".to_string();
        minutes += 1.0;
    }
    if minutes == 60.0 {
        minutes = 0.0;
        whole += 1.0;
    }
    format!("{whole} deg {minutes}' {seconds}\"")
}

/// XMP exif:GPSLatitude and the like: "47,36.2057N" or "47,36,12.34N" are degrees and minutes, or
/// degrees, minutes and seconds, then the direction; without one the oracle says `usual` (N for a
/// latitude, E for a longitude).
fn xmp_degrees(text: &str, usual: char) -> Option<String> {
    let (numbers, direction) = match text.chars().last().filter(|letter| "NSEW".contains(*letter)) {
        Some(direction) => (&text[..text.len() - 1], direction),
        None => (text, usual),
    };
    let parts: Option<Vec<f64>> = numbers.split(',').map(plain).collect();
    let value = match parts?[..] {
        [degrees] => degrees,
        [degrees, minutes] => degrees + minutes / 60.0,
        [degrees, minutes, seconds] => degrees + minutes / 60.0 + seconds / 3600.0,
        _ => return None,
    };
    Some(format!("{} {direction}", degrees(value)))
}

/// The numbers of EXIF ComponentsConfiguration.
pub const COMPONENTS: &[(&str, &str)] = &[
    ("0", "-"),
    ("1", "Y"),
    ("2", "Cb"),
    ("3", "Cr"),
    ("4", "R"),
    ("5", "G"),
    ("6", "B"),
];

/// EXIF, of every directory.
const EXIF: &[(&str, &[(&str, &str)])] = &[
    (
        "InteropIndex",
        &[
            ("R03", "R03 - DCF option file (Adobe RGB)"),
            ("R98", "R98 - DCF basic file (sRGB)"),
            ("THM", "THM - DCF thumbnail file"),
        ],
    ),
    (
        "SubfileType",
        &[
            ("0", "Full-resolution image"),
            ("1", "Reduced-resolution image"),
            ("2", "Single page of multi-page image"),
            ("3", "Single page of multi-page reduced-resolution image"),
            ("4", "Transparency mask"),
            ("5", "Transparency mask of reduced-resolution image"),
            ("6", "Transparency mask of multi-page image"),
            ("7", "Transparency mask of reduced-resolution multi-page image"),
            ("8", "Depth map"),
            ("9", "Depth map of reduced-resolution image"),
            ("16", "Enhanced image data"),
            ("65537", "Alternate reduced-resolution image"),
            ("65540", "Semantic Mask"),
            ("4294967295", "invalid"),
        ],
    ),
    (
        "OldSubfileType",
        &[
            ("1", "Full-resolution image"),
            ("2", "Reduced-resolution image"),
            ("3", "Single page of multi-page image"),
        ],
    ),
    (
        "Compression",
        &[
            ("1", "Uncompressed"),
            ("2", "CCITT 1D"),
            ("3", "T4/Group 3 Fax"),
            ("4", "T6/Group 4 Fax"),
            ("5", "LZW"),
            ("6", "JPEG (old-style)"),
            ("7", "JPEG"),
            ("8", "Adobe Deflate"),
            ("9", "JBIG B&W or VC-5"),
            ("10", "JBIG Color"),
            ("99", "JPEG"),
            ("262", "Kodak 262"),
            ("32766", "NeXt or Sony ARW Compressed 2"),
            ("32767", "Sony ARW Compressed"),
            ("32769", "Packed RAW"),
            ("32770", "Samsung SRW Compressed"),
            ("32771", "CCIRLEW"),
            ("32772", "Samsung SRW Compressed 2"),
            ("32773", "PackBits"),
            ("32809", "Thunderscan"),
            ("32867", "Kodak KDC Compressed"),
            ("32895", "IT8CTPAD"),
            ("32896", "IT8LW"),
            ("32897", "IT8MP"),
            ("32898", "IT8BL"),
            ("32908", "PixarFilm"),
            ("32909", "PixarLog"),
            ("32946", "Deflate"),
            ("32947", "DCS"),
            ("33003", "Aperio JPEG 2000 YCbCr"),
            ("33005", "Aperio JPEG 2000 RGB"),
            ("34661", "JBIG"),
            ("34676", "SGILog"),
            ("34677", "SGILog24"),
            ("34712", "JPEG 2000"),
            ("34713", "Nikon NEF Compressed"),
            ("34715", "JBIG2 TIFF FX"),
            ("34718", "Microsoft Document Imaging (MDI) Binary Level Codec"),
            ("34719", "Microsoft Document Imaging (MDI) Progressive Transform Codec"),
            ("34720", "Microsoft Document Imaging (MDI) Vector"),
            ("34887", "ESRI Lerc"),
            ("34892", "Lossy JPEG"),
            ("34925", "LZMA2"),
            ("34926", "Zstd (old)"),
            ("34927", "WebP (old)"),
            ("34933", "PNG"),
            ("34934", "JPEG XR"),
            ("50000", "Zstd"),
            ("50001", "WebP"),
            ("50002", "JPEG XL (old)"),
            ("52546", "JPEG XL"),
            ("65000", "Kodak DCR Compressed"),
            ("65535", "Pentax PEF Compressed"),
        ],
    ),
    (
        "PhotometricInterpretation",
        &[
            ("0", "WhiteIsZero"),
            ("1", "BlackIsZero"),
            ("2", "RGB"),
            ("3", "RGB Palette"),
            ("4", "Transparency Mask"),
            ("5", "CMYK"),
            ("6", "YCbCr"),
            ("8", "CIELab"),
            ("9", "ICCLab"),
            ("10", "ITULab"),
            ("32803", "Color Filter Array"),
            ("32844", "Pixar LogL"),
            ("32845", "Pixar LogLuv"),
            ("32892", "Sequential Color Filter"),
            ("34892", "Linear Raw"),
            ("51177", "Depth Map"),
            ("52527", "Semantic Mask"),
        ],
    ),
    (
        "Thresholding",
        &[
            ("1", "No dithering or halftoning"),
            ("2", "Ordered dither or halftone"),
            ("3", "Randomized dither"),
        ],
    ),
    ("FillOrder", &[("1", "Normal"), ("2", "Reversed")]),
    (
        "Orientation",
        &[
            ("1", "Horizontal (normal)"),
            ("2", "Mirror horizontal"),
            ("3", "Rotate 180"),
            ("4", "Mirror vertical"),
            ("5", "Mirror horizontal and rotate 270 CW"),
            ("6", "Rotate 90 CW"),
            ("7", "Mirror horizontal and rotate 90 CW"),
            ("8", "Rotate 270 CW"),
        ],
    ),
    ("PlanarConfiguration", &[("1", "Chunky"), ("2", "Planar")]),
    (
        "GrayResponseUnit",
        &[
            ("1", "0.1"),
            ("2", "0.001"),
            ("3", "0.0001"),
            ("4", "1e-05"),
            ("5", "1e-06"),
        ],
    ),
    ("ResolutionUnit", &[("1", "None"), ("2", "inches"), ("3", "cm")]),
    (
        "Predictor",
        &[
            ("1", "None"),
            ("2", "Horizontal differencing"),
            ("3", "Floating point"),
            ("34892", "Horizontal difference X2"),
            ("34893", "Horizontal difference X4"),
            ("34894", "Floating point X2"),
            ("34895", "Floating point X4"),
        ],
    ),
    ("InkSet", &[("1", "CMYK"), ("2", "Not CMYK")]),
    (
        "ExtraSamples",
        &[
            ("0", "Unspecified"),
            ("1", "Associated Alpha"),
            ("2", "Unassociated Alpha"),
        ],
    ),
    (
        "SampleFormat",
        &[
            ("1", "Unsigned"),
            ("2", "Signed"),
            ("3", "Float"),
            ("4", "Undefined"),
            ("5", "Complex int"),
            ("6", "Complex float"),
        ],
    ),
    (
        "YCbCrSubSampling",
        &[
            ("1 1", "YCbCr4:4:4 (1 1)"),
            ("1 2", "YCbCr4:4:0 (1 2)"),
            ("1 4", "YCbCr4:4:1 (1 4)"),
            ("2 1", "YCbCr4:2:2 (2 1)"),
            ("2 2", "YCbCr4:2:0 (2 2)"),
            ("2 4", "YCbCr4:2:1 (2 4)"),
            ("4 1", "YCbCr4:1:1 (4 1)"),
            ("4 2", "YCbCr4:1:0 (4 2)"),
        ],
    ),
    ("YCbCrPositioning", &[("1", "Centered"), ("2", "Co-sited")]),
    (
        "ExposureProgram",
        &[
            ("0", "Not Defined"),
            ("1", "Manual"),
            ("2", "Program AE"),
            ("3", "Aperture-priority AE"),
            ("4", "Shutter speed priority AE"),
            ("5", "Creative (Slow speed)"),
            ("6", "Action (High speed)"),
            ("7", "Portrait"),
            ("8", "Landscape"),
            ("9", "Bulb"),
        ],
    ),
    (
        "SensitivityType",
        &[
            ("0", "Unknown"),
            ("1", "Standard Output Sensitivity"),
            ("2", "Recommended Exposure Index"),
            ("3", "ISO Speed"),
            ("4", "Standard Output Sensitivity and Recommended Exposure Index"),
            ("5", "Standard Output Sensitivity and ISO Speed"),
            ("6", "Recommended Exposure Index and ISO Speed"),
            (
                "7",
                "Standard Output Sensitivity, Recommended Exposure Index and ISO Speed",
            ),
        ],
    ),
    (
        "MeteringMode",
        &[
            ("0", "Unknown"),
            ("1", "Average"),
            ("2", "Center-weighted average"),
            ("3", "Spot"),
            ("4", "Multi-spot"),
            ("5", "Multi-segment"),
            ("6", "Partial"),
            ("255", "Other"),
        ],
    ),
    (
        "LightSource",
        &[
            ("0", "Unknown"),
            ("1", "Daylight"),
            ("2", "Fluorescent"),
            ("3", "Tungsten (Incandescent)"),
            ("4", "Flash"),
            ("9", "Fine Weather"),
            ("10", "Cloudy"),
            ("11", "Shade"),
            ("12", "Daylight Fluorescent"),
            ("13", "Day White Fluorescent"),
            ("14", "Cool White Fluorescent"),
            ("15", "White Fluorescent"),
            ("16", "Warm White Fluorescent"),
            ("17", "Standard Light A"),
            ("18", "Standard Light B"),
            ("19", "Standard Light C"),
            ("20", "D55"),
            ("21", "D65"),
            ("22", "D75"),
            ("23", "D50"),
            ("24", "ISO Studio Tungsten"),
            ("25", "Daylight"),
            ("26", "Day White"),
            ("27", "Cool White"),
            ("28", "White"),
            ("29", "Warm White"),
            ("30", "Daylight LED"),
            ("31", "Day White LED"),
            ("32", "Cool White LED"),
            ("33", "White LED"),
            ("34", "Warm White LED"),
            ("255", "Other"),
        ],
    ),
    (
        "Flash",
        &[
            ("0", "No Flash"),
            ("1", "Fired"),
            ("5", "Fired, Return not detected"),
            ("7", "Fired, Return detected"),
            ("8", "On, Did not fire"),
            ("9", "On, Fired"),
            ("13", "On, Return not detected"),
            ("15", "On, Return detected"),
            ("16", "Off, Did not fire"),
            ("20", "Off, Did not fire, Return not detected"),
            ("24", "Auto, Did not fire"),
            ("25", "Auto, Fired"),
            ("29", "Auto, Fired, Return not detected"),
            ("31", "Auto, Fired, Return detected"),
            ("32", "No flash function"),
            ("48", "Off, No flash function"),
            ("65", "Fired, Red-eye reduction"),
            ("69", "Fired, Red-eye reduction, Return not detected"),
            ("71", "Fired, Red-eye reduction, Return detected"),
            ("73", "On, Red-eye reduction"),
            ("77", "On, Red-eye reduction, Return not detected"),
            ("79", "On, Red-eye reduction, Return detected"),
            ("80", "Off, Red-eye reduction"),
            ("88", "Auto, Did not fire, Red-eye reduction"),
            ("89", "Auto, Fired, Red-eye reduction"),
            ("93", "Auto, Fired, Red-eye reduction, Return not detected"),
            ("95", "Auto, Fired, Red-eye reduction, Return detected"),
        ],
    ),
    (
        "FocalPlaneResolutionUnit",
        &[("1", "None"), ("2", "inches"), ("3", "cm"), ("4", "mm"), ("5", "um")],
    ),
    (
        "SensingMethod",
        &[
            ("2", "One-chip color area"),
            ("3", "Two-chip color area"),
            ("4", "Three-chip color area"),
            ("5", "Color sequential area"),
            ("7", "Trilinear"),
            ("8", "Color sequential linear"),
        ],
    ),
    (
        "ColorSpace",
        &[
            ("1", "sRGB"),
            ("2", "Adobe RGB"),
            ("65533", "Wide Gamut RGB"),
            ("65534", "ICC Profile"),
            ("65535", "Uncalibrated"),
        ],
    ),
    (
        "FileSource",
        &[
            ("1", "Film Scanner"),
            ("2", "Reflection Print Scanner"),
            ("3", "Digital Camera"),
        ],
    ),
    ("SceneType", &[("1", "Directly photographed")]),
    (
        "CustomRendered",
        &[
            ("0", "Normal"),
            ("1", "Custom"),
            ("2", "HDR (no original saved)"),
            ("3", "HDR (original saved)"),
            ("4", "Original (for HDR)"),
            ("6", "Panorama"),
            ("7", "Portrait HDR"),
            ("8", "Portrait"),
        ],
    ),
    ("ExposureMode", &[("0", "Auto"), ("1", "Manual"), ("2", "Auto bracket")]),
    ("WhiteBalance", &[("0", "Auto"), ("1", "Manual")]),
    (
        "SceneCaptureType",
        &[
            ("0", "Standard"),
            ("1", "Landscape"),
            ("2", "Portrait"),
            ("3", "Night"),
            ("4", "Other"),
        ],
    ),
    (
        "GainControl",
        &[
            ("0", "None"),
            ("1", "Low gain up"),
            ("2", "High gain up"),
            ("3", "Low gain down"),
            ("4", "High gain down"),
        ],
    ),
    ("Contrast", &[("0", "Normal"), ("1", "Low"), ("2", "High")]),
    ("Saturation", &[("0", "Normal"), ("1", "Low"), ("2", "High")]),
    ("Sharpness", &[("0", "Normal"), ("1", "Soft"), ("2", "Hard")]),
    (
        "SubjectDistanceRange",
        &[("0", "Unknown"), ("1", "Macro"), ("2", "Close"), ("3", "Distant")],
    ),
    (
        "CompositeImage",
        &[
            ("0", "Unknown"),
            ("1", "Not a Composite Image"),
            ("2", "General Composite Image"),
            ("3", "Composite Image Captured While Shooting"),
        ],
    ),
    ("GPSLatitudeRef", &[("N", "North"), ("S", "South")]),
    ("GPSLongitudeRef", &[("E", "East"), ("W", "West")]),
    (
        "GPSAltitudeRef",
        &[
            ("0", "Above Sea Level"),
            ("1", "Below Sea Level"),
            ("2", "Positive Sea Level (sea-level ref)"),
            ("3", "Negative Sea Level (sea-level ref)"),
        ],
    ),
    ("GPSStatus", &[("A", "Measurement Active"), ("V", "Measurement Void")]),
    (
        "GPSMeasureMode",
        &[("2", "2-Dimensional Measurement"), ("3", "3-Dimensional Measurement")],
    ),
    ("GPSSpeedRef", &[("K", "km/h"), ("M", "mph"), ("N", "knots")]),
    ("GPSTrackRef", &[("M", "Magnetic North"), ("T", "True North")]),
    ("GPSImgDirectionRef", &[("M", "Magnetic North"), ("T", "True North")]),
    ("GPSDestLatitudeRef", &[("N", "North"), ("S", "South")]),
    ("GPSDestLongitudeRef", &[("E", "East"), ("W", "West")]),
    ("GPSDestBearingRef", &[("M", "Magnetic North"), ("T", "True North")]),
    (
        "GPSDestDistanceRef",
        &[("K", "Kilometers"), ("M", "Miles"), ("N", "Nautical Miles")],
    ),
    (
        "GPSDifferential",
        &[("0", "No Correction"), ("1", "Differential Corrected")],
    ),
];

/// IPTC, of every record.
const IPTC: &[(&str, &[(&str, &str)])] = &[
    ("EditorialUpdate", &[("01", "Additional language")]),
    (
        "Urgency",
        &[
            ("0", "0 (reserved)"),
            ("1", "1 (most urgent)"),
            ("5", "5 (normal urgency)"),
            ("8", "8 (least urgent)"),
            ("9", "9 (user-defined priority)"),
        ],
    ),
    (
        "ActionAdvised",
        &[
            ("01", "Object Kill"),
            ("02", "Object Replace"),
            ("03", "Object Append"),
            ("04", "Object Reference"),
        ],
    ),
    (
        "ObjectCycle",
        &[("a", "Morning"), ("b", "Both Morning and Evening"), ("p", "Evening")],
    ),
    (
        "ImageOrientation",
        &[("L", "Landscape"), ("P", "Portrait"), ("S", "Square")],
    ),
    (
        "AudioType",
        &[
            ("0T", "Text Only"),
            ("1A", "Mono Actuality"),
            ("1C", "Mono Question and Answer Session"),
            ("1M", "Mono Music"),
            ("1Q", "Mono Response to a Question"),
            ("1R", "Mono Raw Sound"),
            ("1S", "Mono Scener"),
            ("1V", "Mono Voicer"),
            ("1W", "Mono Wrap"),
            ("2A", "Stereo Actuality"),
            ("2C", "Stereo Question and Answer Session"),
            ("2M", "Stereo Music"),
            ("2Q", "Stereo Response to a Question"),
            ("2R", "Stereo Raw Sound"),
            ("2S", "Stereo Scener"),
            ("2V", "Stereo Voicer"),
            ("2W", "Stereo Wrap"),
        ],
    ),
    (
        "ObjectPreviewFileFormat",
        &[
            ("0", "No ObjectData"),
            ("1", "IPTC-NAA Digital Newsphoto Parameter Record"),
            ("2", "IPTC7901 Recommended Message Format"),
            ("3", "Tagged Image File Format (Adobe/Aldus Image data)"),
            ("4", "Illustrator (Adobe Graphics data)"),
            ("5", "AppleSingle (Apple Computer Inc)"),
            ("6", "NAA 89-3 (ANPA 1312)"),
            ("7", "MacBinary II"),
            ("8", "IPTC Unstructured Character Oriented File Format (UCOFF)"),
            ("9", "United Press International ANPA 1312 variant"),
            ("10", "United Press International Down-Load Message"),
            ("11", "JPEG File Interchange (JFIF)"),
            ("12", "Photo-CD Image-Pac (Eastman Kodak)"),
            ("13", "Bit Mapped Graphics File [.BMP] (Microsoft)"),
            ("14", "Digital Audio File [.WAV] (Microsoft & Creative Labs)"),
            ("15", "Audio plus Moving Video [.AVI] (Microsoft)"),
            ("16", "PC DOS/Windows Executable Files [.COM][.EXE]"),
            ("17", "Compressed Binary File [.ZIP] (PKWare Inc)"),
            ("18", "Audio Interchange File Format AIFF (Apple Computer Inc)"),
            ("19", "RIFF Wave (Microsoft Corporation)"),
            ("20", "Freehand (Macromedia/Aldus)"),
            ("21", "Hypertext Markup Language [.HTML] (The Internet Society)"),
            ("22", "MPEG 2 Audio Layer 2 (Musicom), ISO/IEC"),
            ("23", "MPEG 2 Audio Layer 3, ISO/IEC"),
            ("24", "Portable Document File [.PDF] Adobe"),
            ("25", "News Industry Text Format (NITF)"),
            ("26", "Tape Archive [.TAR]"),
            ("27", "Tidningarnas Telegrambyra NITF version (TTNITF DTD)"),
            ("28", "Ritzaus Bureau NITF version (RBNITF DTD)"),
            ("29", "Corel Draw [.CDR]"),
        ],
    ),
    (
        "FileFormat",
        &[
            ("0", "No ObjectData"),
            ("1", "IPTC-NAA Digital Newsphoto Parameter Record"),
            ("2", "IPTC7901 Recommended Message Format"),
            ("3", "Tagged Image File Format (Adobe/Aldus Image data)"),
            ("4", "Illustrator (Adobe Graphics data)"),
            ("5", "AppleSingle (Apple Computer Inc)"),
            ("6", "NAA 89-3 (ANPA 1312)"),
            ("7", "MacBinary II"),
            ("8", "IPTC Unstructured Character Oriented File Format (UCOFF)"),
            ("9", "United Press International ANPA 1312 variant"),
            ("10", "United Press International Down-Load Message"),
            ("11", "JPEG File Interchange (JFIF)"),
            ("12", "Photo-CD Image-Pac (Eastman Kodak)"),
            ("13", "Bit Mapped Graphics File [.BMP] (Microsoft)"),
            ("14", "Digital Audio File [.WAV] (Microsoft & Creative Labs)"),
            ("15", "Audio plus Moving Video [.AVI] (Microsoft)"),
            ("16", "PC DOS/Windows Executable Files [.COM][.EXE]"),
            ("17", "Compressed Binary File [.ZIP] (PKWare Inc)"),
            ("18", "Audio Interchange File Format AIFF (Apple Computer Inc)"),
            ("19", "RIFF Wave (Microsoft Corporation)"),
            ("20", "Freehand (Macromedia/Aldus)"),
            ("21", "Hypertext Markup Language [.HTML] (The Internet Society)"),
            ("22", "MPEG 2 Audio Layer 2 (Musicom), ISO/IEC"),
            ("23", "MPEG 2 Audio Layer 3, ISO/IEC"),
            ("24", "Portable Document File [.PDF] Adobe"),
            ("25", "News Industry Text Format (NITF)"),
            ("26", "Tape Archive [.TAR]"),
            ("27", "Tidningarnas Telegrambyra NITF version (TTNITF DTD)"),
            ("28", "Ritzaus Bureau NITF version (RBNITF DTD)"),
            ("29", "Corel Draw [.CDR]"),
        ],
    ),
    (
        "EnvelopePriority",
        &[
            ("0", "0 (reserved)"),
            ("1", "1 (most urgent)"),
            ("5", "5 (normal urgency)"),
            ("8", "8 (least urgent)"),
            ("9", "9 (user-defined priority)"),
        ],
    ),
    (
        "SupplementalType",
        &[
            ("0", "Main Image"),
            ("1", "Reduced Resolution Image"),
            ("2", "Logo"),
            ("3", "Rasterized Caption"),
        ],
    ),
    (
        "ColorRepresentation",
        &[
            ("0", "No Image, Single Frame"),
            ("256", "Monochrome, Single Frame"),
            ("768", "3 Components, Single Frame"),
            ("769", "3 Components, Frame Sequential in Multiple Objects"),
            ("770", "3 Components, Frame Sequential in One Object"),
            ("771", "3 Components, Line Sequential"),
            ("772", "3 Components, Pixel Sequential"),
            ("773", "3 Components, Special Interleaving"),
            ("1024", "4 Components, Single Frame"),
            ("1025", "4 Components, Frame Sequential in Multiple Objects"),
            ("1026", "4 Components, Frame Sequential in One Object"),
            ("1027", "4 Components, Line Sequential"),
            ("1028", "4 Components, Pixel Sequential"),
            ("1029", "4 Components, Special Interleaving"),
        ],
    ),
    (
        "InterchangeColorSpace",
        &[
            ("1", "X,Y,Z CIE"),
            ("2", "RGB SMPTE"),
            ("3", "Y,U,V (K) (D65)"),
            ("4", "RGB Device Dependent"),
            ("5", "CMY (K) Device Dependent"),
            ("6", "Lab (K) CIE"),
            ("7", "YCbCr"),
            ("8", "sRGB"),
        ],
    ),
    (
        "SampleStructure",
        &[
            ("0", "OrthogonalConstangSampling"),
            ("1", "Orthogonal4-2-2Sampling"),
            ("2", "CompressionDependent"),
        ],
    ),
    (
        "ScanningDirection",
        &[
            ("0", "L-R, Top-Bottom"),
            ("1", "R-L, Top-Bottom"),
            ("2", "L-R, Bottom-Top"),
            ("3", "R-L, Bottom-Top"),
            ("4", "Top-Bottom, L-R"),
            ("5", "Bottom-Top, L-R"),
            ("6", "Top-Bottom, R-L"),
            ("7", "Bottom-Top, R-L"),
        ],
    ),
    ("IPTCImageRotation", &[("1", "90"), ("2", "180"), ("3", "270")]),
    (
        "QuantizationMethod",
        &[
            ("0", "Linear Reflectance/Transmittance"),
            ("1", "Linear Density"),
            ("2", "IPTC Ref B"),
            ("3", "Linear Dot Percent"),
            ("4", "AP Domestic Analogue"),
            ("5", "Compression Method Specific"),
            ("6", "Color Space Specific"),
            ("7", "Gamma Compensated"),
        ],
    ),
    ("ExcursionTolerance", &[("0", "Not Allowed"), ("1", "Allowed")]),
    ("SizeMode", &[("0", "Size Not Known"), ("1", "Size Known")]),
];

/// XMP::exif
const XMP_EXIF: &[(&str, &[(&str, &str)])] = &[
    (
        "ColorSpace",
        &[("1", "sRGB"), ("2", "Adobe RGB"), ("65535", "Uncalibrated")],
    ),
    ("Contrast", &[("0", "Normal"), ("1", "Low"), ("2", "High")]),
    ("CustomRendered", &[("0", "Normal"), ("1", "Custom")]),
    ("ExposureMode", &[("0", "Auto"), ("1", "Manual"), ("2", "Auto bracket")]),
    (
        "ExposureProgram",
        &[
            ("0", "Not Defined"),
            ("1", "Manual"),
            ("2", "Program AE"),
            ("3", "Aperture-priority AE"),
            ("4", "Shutter speed priority AE"),
            ("5", "Creative (Slow speed)"),
            ("6", "Action (High speed)"),
            ("7", "Portrait"),
            ("8", "Landscape"),
        ],
    ),
    (
        "FileSource",
        &[
            ("1", "Film Scanner"),
            ("2", "Reflection Print Scanner"),
            ("3", "Digital Camera"),
        ],
    ),
    (
        "FocalPlaneResolutionUnit",
        &[("1", "None"), ("2", "inches"), ("3", "cm"), ("4", "mm"), ("5", "um")],
    ),
    (
        "GainControl",
        &[
            ("0", "None"),
            ("1", "Low gain up"),
            ("2", "High gain up"),
            ("3", "Low gain down"),
            ("4", "High gain down"),
        ],
    ),
    ("GPSAltitudeRef", &[("0", "Above Sea Level"), ("1", "Below Sea Level")]),
    ("GPSDestBearingRef", &[("M", "Magnetic North"), ("T", "True North")]),
    (
        "GPSDestDistanceRef",
        &[("K", "Kilometers"), ("M", "Miles"), ("N", "Nautical Miles")],
    ),
    (
        "GPSDifferential",
        &[("0", "No Correction"), ("1", "Differential Corrected")],
    ),
    ("GPSImgDirectionRef", &[("M", "Magnetic North"), ("T", "True North")]),
    (
        "GPSMeasureMode",
        &[("2", "2-Dimensional Measurement"), ("3", "3-Dimensional Measurement")],
    ),
    ("GPSSpeedRef", &[("K", "km/h"), ("M", "mph"), ("N", "knots")]),
    ("GPSStatus", &[("A", "Measurement Active"), ("V", "Measurement Void")]),
    ("GPSTrackRef", &[("M", "Magnetic North"), ("T", "True North")]),
    (
        "LightSource",
        &[
            ("0", "Unknown"),
            ("1", "Daylight"),
            ("2", "Fluorescent"),
            ("3", "Tungsten (Incandescent)"),
            ("4", "Flash"),
            ("9", "Fine Weather"),
            ("10", "Cloudy"),
            ("11", "Shade"),
            ("12", "Daylight Fluorescent"),
            ("13", "Day White Fluorescent"),
            ("14", "Cool White Fluorescent"),
            ("15", "White Fluorescent"),
            ("16", "Warm White Fluorescent"),
            ("17", "Standard Light A"),
            ("18", "Standard Light B"),
            ("19", "Standard Light C"),
            ("20", "D55"),
            ("21", "D65"),
            ("22", "D75"),
            ("23", "D50"),
            ("24", "ISO Studio Tungsten"),
            ("25", "Daylight"),
            ("26", "Day White"),
            ("27", "Cool White"),
            ("28", "White"),
            ("29", "Warm White"),
            ("30", "Daylight LED"),
            ("31", "Day White LED"),
            ("32", "Cool White LED"),
            ("33", "White LED"),
            ("34", "Warm White LED"),
            ("255", "Other"),
        ],
    ),
    (
        "MeteringMode",
        &[
            ("1", "Average"),
            ("2", "Center-weighted average"),
            ("3", "Spot"),
            ("4", "Multi-spot"),
            ("5", "Multi-segment"),
            ("6", "Partial"),
            ("255", "Other"),
        ],
    ),
    ("Saturation", &[("0", "Normal"), ("1", "Low"), ("2", "High")]),
    (
        "SceneCaptureType",
        &[("0", "Standard"), ("1", "Landscape"), ("2", "Portrait"), ("3", "Night")],
    ),
    ("SceneType", &[("1", "Directly photographed")]),
    (
        "SensingMethod",
        &[
            ("1", "Monochrome area"),
            ("2", "One-chip color area"),
            ("3", "Two-chip color area"),
            ("4", "Three-chip color area"),
            ("5", "Color sequential area"),
            ("6", "Monochrome linear"),
            ("7", "Trilinear"),
            ("8", "Color sequential linear"),
        ],
    ),
    ("Sharpness", &[("0", "Normal"), ("1", "Soft"), ("2", "Hard")]),
    (
        "SubjectDistanceRange",
        &[("0", "Unknown"), ("1", "Macro"), ("2", "Close"), ("3", "Distant")],
    ),
    ("WhiteBalance", &[("0", "Auto"), ("1", "Manual")]),
];

/// XMP::exifEX
const XMP_EXIF_EX: &[(&str, &[(&str, &str)])] = &[
    ("ChromaticAberrationCorrection", &[("0", "No"), ("1", "Yes")]),
    (
        "CompositeImage",
        &[
            ("0", "Unknown"),
            ("1", "Not a Composite Image"),
            ("2", "General Composite Image"),
            ("3", "Composite Image Captured While Shooting"),
        ],
    ),
    ("DistortionCorrection", &[("0", "No"), ("1", "Yes")]),
    (
        "GPSAltitudeRef",
        &[
            ("0", "Above Sea Level"),
            ("1", "Below Sea Level"),
            ("2", "Positive Sea Level (sea-level ref)"),
            ("3", "Negative Sea Level (sea-level ref)"),
        ],
    ),
    (
        "InteropIndex",
        &[
            ("R03", "R03 - DCF option file (Adobe RGB)"),
            ("R98", "R98 - DCF basic file (sRGB)"),
            ("THM", "THM - DCF thumbnail file"),
        ],
    ),
    (
        "LightSource",
        &[
            ("0", "Unknown"),
            ("1", "Daylight"),
            ("2", "Fluorescent"),
            ("3", "Tungsten (Incandescent)"),
            ("4", "Flash"),
            ("9", "Fine Weather"),
            ("10", "Cloudy"),
            ("11", "Shade"),
            ("12", "Daylight Fluorescent"),
            ("13", "Day White Fluorescent"),
            ("14", "Cool White Fluorescent"),
            ("15", "White Fluorescent"),
            ("16", "Warm White Fluorescent"),
            ("17", "Standard Light A"),
            ("18", "Standard Light B"),
            ("19", "Standard Light C"),
            ("20", "D55"),
            ("21", "D65"),
            ("22", "D75"),
            ("23", "D50"),
            ("24", "ISO Studio Tungsten"),
            ("25", "Daylight"),
            ("26", "Day White"),
            ("27", "Cool White"),
            ("28", "White"),
            ("29", "Warm White"),
            ("30", "Daylight LED"),
            ("31", "Day White LED"),
            ("32", "Cool White LED"),
            ("33", "White LED"),
            ("34", "Warm White LED"),
            ("255", "Other"),
        ],
    ),
    (
        "NoiseReduction",
        &[("0", "No"), ("1", "Low"), ("2", "Normal"), ("3", "High")],
    ),
    (
        "SensitivityType",
        &[
            ("0", "Unknown"),
            ("1", "Standard Output Sensitivity"),
            ("2", "Recommended Exposure Index"),
            ("3", "ISO Speed"),
            ("4", "Standard Output Sensitivity and Recommended Exposure Index"),
            ("5", "Standard Output Sensitivity and ISO Speed"),
            ("6", "Recommended Exposure Index and ISO Speed"),
            (
                "7",
                "Standard Output Sensitivity, Recommended Exposure Index and ISO Speed",
            ),
        ],
    ),
    ("ShadingCorrection", &[("0", "No"), ("1", "Yes")]),
];

/// XMP::tiff
const XMP_TIFF: &[(&str, &[(&str, &str)])] = &[
    (
        "Compression",
        &[
            ("1", "Uncompressed"),
            ("2", "CCITT 1D"),
            ("3", "T4/Group 3 Fax"),
            ("4", "T6/Group 4 Fax"),
            ("5", "LZW"),
            ("6", "JPEG (old-style)"),
            ("7", "JPEG"),
            ("8", "Adobe Deflate"),
            ("9", "JBIG B&W or VC-5"),
            ("10", "JBIG Color"),
            ("99", "JPEG"),
            ("262", "Kodak 262"),
            ("32766", "NeXt or Sony ARW Compressed 2"),
            ("32767", "Sony ARW Compressed"),
            ("32769", "Packed RAW"),
            ("32770", "Samsung SRW Compressed"),
            ("32771", "CCIRLEW"),
            ("32772", "Samsung SRW Compressed 2"),
            ("32773", "PackBits"),
            ("32809", "Thunderscan"),
            ("32867", "Kodak KDC Compressed"),
            ("32895", "IT8CTPAD"),
            ("32896", "IT8LW"),
            ("32897", "IT8MP"),
            ("32898", "IT8BL"),
            ("32908", "PixarFilm"),
            ("32909", "PixarLog"),
            ("32946", "Deflate"),
            ("32947", "DCS"),
            ("33003", "Aperio JPEG 2000 YCbCr"),
            ("33005", "Aperio JPEG 2000 RGB"),
            ("34661", "JBIG"),
            ("34676", "SGILog"),
            ("34677", "SGILog24"),
            ("34712", "JPEG 2000"),
            ("34713", "Nikon NEF Compressed"),
            ("34715", "JBIG2 TIFF FX"),
            ("34718", "Microsoft Document Imaging (MDI) Binary Level Codec"),
            ("34719", "Microsoft Document Imaging (MDI) Progressive Transform Codec"),
            ("34720", "Microsoft Document Imaging (MDI) Vector"),
            ("34887", "ESRI Lerc"),
            ("34892", "Lossy JPEG"),
            ("34925", "LZMA2"),
            ("34926", "Zstd (old)"),
            ("34927", "WebP (old)"),
            ("34933", "PNG"),
            ("34934", "JPEG XR"),
            ("50000", "Zstd"),
            ("50001", "WebP"),
            ("50002", "JPEG XL (old)"),
            ("52546", "JPEG XL"),
            ("65000", "Kodak DCR Compressed"),
            ("65535", "Pentax PEF Compressed"),
        ],
    ),
    (
        "Orientation",
        &[
            ("1", "Horizontal (normal)"),
            ("2", "Mirror horizontal"),
            ("3", "Rotate 180"),
            ("4", "Mirror vertical"),
            ("5", "Mirror horizontal and rotate 270 CW"),
            ("6", "Rotate 90 CW"),
            ("7", "Mirror horizontal and rotate 90 CW"),
            ("8", "Rotate 270 CW"),
        ],
    ),
    (
        "PhotometricInterpretation",
        &[
            ("0", "WhiteIsZero"),
            ("1", "BlackIsZero"),
            ("2", "RGB"),
            ("3", "RGB Palette"),
            ("4", "Transparency Mask"),
            ("5", "CMYK"),
            ("6", "YCbCr"),
            ("8", "CIELab"),
            ("9", "ICCLab"),
            ("10", "ITULab"),
            ("32803", "Color Filter Array"),
            ("32844", "Pixar LogL"),
            ("32845", "Pixar LogLuv"),
            ("32892", "Sequential Color Filter"),
            ("34892", "Linear Raw"),
            ("51177", "Depth Map"),
            ("52527", "Semantic Mask"),
        ],
    ),
    ("PlanarConfiguration", &[("1", "Chunky"), ("2", "Planar")]),
    ("ResolutionUnit", &[("1", "None"), ("2", "inches"), ("3", "cm")]),
    ("YCbCrPositioning", &[("1", "Centered"), ("2", "Co-sited")]),
    (
        "YCbCrSubSampling",
        &[
            ("1 1", "YCbCr4:4:4 (1 1)"),
            ("1 2", "YCbCr4:4:0 (1 2)"),
            ("1 4", "YCbCr4:4:1 (1 4)"),
            ("2 1", "YCbCr4:2:2 (2 1)"),
            ("2 2", "YCbCr4:2:0 (2 2)"),
            ("2 4", "YCbCr4:2:1 (2 4)"),
            ("4 1", "YCbCr4:1:1 (4 1)"),
            ("4 2", "YCbCr4:1:0 (4 2)"),
        ],
    ),
];

/// XMP::photoshop
const XMP_PHOTOSHOP: &[(&str, &[(&str, &str)])] = &[
    (
        "ColorMode",
        &[
            ("0", "Bitmap"),
            ("1", "Grayscale"),
            ("2", "Indexed"),
            ("3", "RGB"),
            ("4", "CMYK"),
            ("7", "Multichannel"),
            ("8", "Duotone"),
            ("9", "Lab"),
        ],
    ),
    (
        "Urgency",
        &[
            ("0", "0 (reserved)"),
            ("1", "1 (most urgent)"),
            ("5", "5 (normal urgency)"),
            ("8", "8 (least urgent)"),
            ("9", "9 (user-defined priority)"),
        ],
    ),
];

/// XMP xmpDM: the tags whose values have meanings.
#[rustfmt::skip]
const XMP_XMPDM: &[Meanings] = &[
    ("AudioSampleType", &[("16Int", "16-bit integer"), ("24Int", "24-bit integer"), ("32Float", "32-bit float"), ("32Int", "32-bit integer"), ("8Int", "8-bit integer")]),
    ("VideoAlphaMode", &[("none", "None"), ("pre-multiplied", "Pre-multiplied"), ("straight", "Straight")]),
    ("VideoPixelDepth", &[("16Int", "16-bit integer"), ("24Int", "24-bit integer"), ("32Float", "32-bit float"), ("32Int", "32-bit integer"), ("8Int", "8-bit integer")]),
];

/// XMP crs: the tags whose values have meanings.
#[rustfmt::skip]
const XMP_CRS: &[Meanings] = &[
    ("CropUnit", &[("0", "pixels"), ("1", "inches"), ("2", "cm")]),
    ("CropUnits", &[("0", "pixels"), ("1", "inches"), ("2", "cm")]),
    ("PerspectiveUpright", &[("0", "Off"), ("1", "Auto"), ("2", "Full"), ("3", "Level"), ("4", "Vertical"), ("5", "Guided")]),
    ("PostCropVignetteStyle", &[("1", "Highlight Priority"), ("2", "Color Priority"), ("3", "Paint Overlay")]),
];

/// XMP plus: the tags whose values have meanings.
#[rustfmt::skip]
const XMP_PLUS: &[Meanings] = &[
    ("AdultContentWarning", &[("CW-AWR", "Adult Content Warning Required"), ("CW-NRQ", "Not Required"), ("CW-UNK", "Unknown")]),
    ("CopyrightStatus", &[("CS-PRO", "Protected"), ("CS-PUB", "Public Domain"), ("CS-UNK", "Unknown")]),
    ("CreditLineRequired", &[("CR-CAI", "Credit Adjacent To Image"), ("CR-CCA", "Credit in Credits Area"), ("CR-COI", "Credit on Image"), ("CR-NRQ", "Not Required")]),
    ("DataMining", &[("DMI-ALLOWED", "Allowed"), ("DMI-PROHIBITED", "Prohibited"), ("DMI-PROHIBITED-AIMLTRAINING", "Prohibited for AI/ML training"), ("DMI-PROHIBITED-EXCEPTSEARCHENGINEINDEXING", "Prohibited except for search engine indexing"), ("DMI-PROHIBITED-GENAIMLTRAINING", "Prohibited for Generative AI/ML training"), ("DMI-PROHIBITED-SEECONSTRAINT", "Prohibited, see plus:OtherConstraints"), ("DMI-PROHIBITED-SEEEMBEDDEDRIGHTSEXPR", "Prohibited, see iptcExt:EmbdEncRightsExpr"), ("DMI-PROHIBITED-SEELINKEDRIGHTSEXPR", "Prohibited, see iptcExt:LinkedEncRightsExpr"), ("DMI-UNSPECIFIED", "Unspecified - no prohibition defined")]),
    ("ImageAlterationConstraints", &[("AL-CLR", "No Colorization"), ("AL-CRP", "No Cropping"), ("AL-DCL", "No De-Colorization"), ("AL-FLP", "No Flipping"), ("AL-MRG", "No Merging"), ("AL-RET", "No Retouching")]),
    ("ImageDuplicationConstraints", &[("DP-LIC", "Duplication Only as Necessary Under License"), ("DP-NDC", "No Duplication Constraints"), ("DP-NOD", "No Duplication")]),
    ("ImageFileConstraints", &[("IF-MFN", "Maintain File Name"), ("IF-MFT", "Maintain File Type"), ("IF-MID", "Maintain ID in File Name"), ("IF-MMD", "Maintain Metadata")]),
    ("ImageFileFormatAsDelivered", &[("FF-BMP", "Windows Bitmap (BMP)"), ("FF-DNG", "Digital Negative (DNG)"), ("FF-EPS", "Encapsulated PostScript (EPS)"), ("FF-GIF", "Graphics Interchange Format (GIF)"), ("FF-JPG", "JPEG Interchange Formats (JPG, JIF, JFIF)"), ("FF-OTR", "Other"), ("FF-PIC", "Macintosh Picture (PICT)"), ("FF-PNG", "Portable Network Graphics (PNG)"), ("FF-PSD", "Photoshop Document (PSD)"), ("FF-RAW", "Proprietary RAW Image Format"), ("FF-TIF", "Tagged Image File Format (TIFF)"), ("FF-WMP", "Windows Media Photo (HD Photo)")]),
    ("ImageFileSizeAsDelivered", &[("SZ-G50", "Greater than 50 MB"), ("SZ-U01", "Up to 1 MB"), ("SZ-U10", "Up to 10 MB"), ("SZ-U30", "Up to 30 MB"), ("SZ-U50", "Up to 50 MB")]),
    ("ImageType", &[("TY-ILL", "Illustrated Image"), ("TY-MCI", "Multimedia or Composited Image"), ("TY-OTR", "Other"), ("TY-PHO", "Photographic Image"), ("TY-VID", "Video")]),
    ("MinorModelAgeDisclosure", &[("AG-A15", "Age 15"), ("AG-A16", "Age 16"), ("AG-A17", "Age 17"), ("AG-A18", "Age 18"), ("AG-A19", "Age 19"), ("AG-A20", "Age 20"), ("AG-A21", "Age 21"), ("AG-A22", "Age 22"), ("AG-A23", "Age 23"), ("AG-A24", "Age 24"), ("AG-A25", "Age 25 or Over"), ("AG-U14", "Age 14 or Under"), ("AG-UNK", "Age Unknown")]),
    ("ModelReleaseStatus", &[("MR-LMR", "Limited or Incomplete Model Releases"), ("MR-NAP", "Not Applicable"), ("MR-NON", "None"), ("MR-UMR", "Unlimited Model Releases")]),
    ("PropertyReleaseStatus", &[("PR-LPR", "Limited or Incomplete Property Releases"), ("PR-NAP", "Not Applicable"), ("PR-NON", "None"), ("PR-UPR", "Unlimited Property Releases")]),
    ("Reuse", &[("RE-NAP", "Not Applicable"), ("RE-REU", "Repeat Use")]),
];

/// XMP iptcExt: the tags whose values have meanings.
#[rustfmt::skip]
const XMP_IPTC_EXT: &[Meanings] = &[
    ("AudioBitrateMode", &[("fixed", "Fixed"), ("variable", "Variable")]),
    ("StreamReady", &[("false", "False"), ("true", "True"), ("unknown", "Unknown")]),
    ("VideoBitrateMode", &[("fixed", "Fixed"), ("variable", "Variable")]),
    ("VisualColor", &[("bw-monochrome", "Monochrome"), ("colour", "Color")]),
];

/// The fields of structures, by group: the name of the structure's tag and the names of the fields
/// it is reached through, joined (`FlashMode`, `AltTimecodeTimeFormat`).
#[rustfmt::skip]
const XMP_FIELDS: &[(&str, &[Meanings])] = &[
  ("XMP-exif", &[
      ("FlashMode", &[("0", "Unknown"), ("1", "On"), ("2", "Off"), ("3", "Auto")]),
      ("FlashReturn", &[("0", "No return detection"), ("2", "Return not detected"), ("3", "Return detected")]),
  ]),
  ("XMP-exifEX", &[
      ("DevelopmentTypeDevelopmentCharacteristic", &[("1", "Accurate Reproduction"), ("2", "Small Differences"), ("4", "Extreme Differences")]),
      ("DevelopmentTypeFactoryDefault", &[("1", "Factory Default Settings"), ("2", "Not Default Settings"), ("4", "Unknown Settings")]),
  ]),
  ("XMP-xmpDM", &[
      ("AltTimecodeTimeFormat", &[("23976Timecode", "23.976 fps"), ("24Timecode", "24 fps"), ("25Timecode", "25 fps"), ("2997DropTimecode", "29.97 fps (drop)"), ("2997NonDropTimecode", "29.97 fps (non-drop)"), ("30Timecode", "30 fps"), ("50Timecode", "50 fps"), ("5994DropTimecode", "59.94 fps (drop)"), ("5994NonDropTimecode", "59.94 fps (non-drop)"), ("60Timecode", "60 fps")]),
      ("ProjectRefType", &[("audio", "Audio"), ("custom", "Custom"), ("movie", "Movie"), ("still", "Still Image")]),
      ("StartTimecodeTimeFormat", &[("23976Timecode", "23.976 fps"), ("24Timecode", "24 fps"), ("25Timecode", "25 fps"), ("2997DropTimecode", "29.97 fps (drop)"), ("2997NonDropTimecode", "29.97 fps (non-drop)"), ("30Timecode", "30 fps"), ("50Timecode", "50 fps"), ("5994DropTimecode", "59.94 fps (drop)"), ("5994NonDropTimecode", "59.94 fps (non-drop)"), ("60Timecode", "60 fps")]),
      ("VideoAlphaPremultipleColorMode", &[("LAB", "Lab")]),
  ]),
  ("XMP-plus", &[
      ("LicensorLicensorTelephoneType1", &[("cell", "Cell"), ("fax", "FAX"), ("home", "Home"), ("pager", "Pager"), ("work", "Work")]),
      ("LicensorLicensorTelephoneType2", &[("cell", "Cell"), ("fax", "FAX"), ("home", "Home"), ("pager", "Pager"), ("work", "Work")]),
  ]),
  ("XMP-iptcExt", &[
      ("ImageRegionRegionBoundaryRbShape", &[("circle", "Circle"), ("polygon", "Polygon"), ("rectangle", "Rectangle")]),
      ("ImageRegionRegionBoundaryRbUnit", &[("pixel", "Pixel"), ("relative", "Relative")]),
      ("LocationCreatedGPSAltitudeRef", &[("0", "Above Sea Level"), ("1", "Below Sea Level")]),
      ("LocationShownGPSAltitudeRef", &[("0", "Above Sea Level"), ("1", "Below Sea Level")]),
      ("RatingRatingRegionGPSAltitudeRef", &[("0", "Above Sea Level"), ("1", "Below Sea Level")]),
      ("SnapshotUsedVideoFrameTimeFormat", &[("23976Timecode", "23.976 fps"), ("24Timecode", "24 fps"), ("25Timecode", "25 fps"), ("2997DropTimecode", "29.97 fps (drop)"), ("2997NonDropTimecode", "29.97 fps (non-drop)"), ("30Timecode", "30 fps"), ("50Timecode", "50 fps"), ("5994DropTimecode", "59.94 fps (drop)"), ("5994NonDropTimecode", "59.94 fps (non-drop)"), ("60Timecode", "60 fps")]),
  ]),
];
