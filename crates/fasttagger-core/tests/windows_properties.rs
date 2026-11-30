//! What Windows reads of the keywords, the caption and the title that FastTagger writes (SPEC.md §3.5,
//! §17.7), through the property system that Explorer and the Photos app use (System.Keywords,
//! System.Title, System.Comment).
//!
//! On Windows the test writes a JPEG, a PNG and a HEIC through the engine, with the fields of the product and with those
//! of a new FPT installation, and asks Windows (`windows_properties.ps1`) for the three properties by the two ways that
//! the apps have: the shell's item (Explorer) and `StorageFile.Properties` (Photos). Each value is compared with what
//! was staged, and every difference is reported as a line (`WINDOWS PROPERTIES ...`) that lands in docs/COMPATIBILITY.md.
//! Elsewhere the test reports `NOT_RUN`: there is no property system.

mod common;

use common::{Lab, report};
use std::path::Path;

/// What is staged, and so what an app should show.
const KEYWORDS: [&str; 3] = ["river", "Zürich", "São Paulo"];
const TITLE: &str = "Lake at dawn, Zürich";
const CAPTION: &str = "Fog over the lake at 6 a.m.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Jpeg,
    Png,
    Heic,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::Jpeg, Kind::Png, Kind::Heic];

    /// The kind as the report names it. What Windows reads of a HEIC depends on the Store extensions that the account
    /// has, which `tools/wintest.sh` says in `FASTTAGGER_TEST_HEIC_DECODERS` (`none`, `heif`, `hevc`, `both`).
    fn name(self) -> String {
        match self {
            Kind::Jpeg => "JPEG".to_string(),
            Kind::Png => "PNG".to_string(),
            Kind::Heic => format!(
                "HEIC (extensions: {})",
                std::env::var("FASTTAGGER_TEST_HEIC_DECODERS").unwrap_or_else(|_| "unknown".to_string())
            ),
        }
    }

    fn file(self) -> &'static str {
        match self {
            Kind::Jpeg => "photo.jpg",
            Kind::Png => "photo.png",
            Kind::Heic => "photo.heic",
        }
    }

    /// A photo of this kind that a decoder shows, without metadata.
    fn bytes(self) -> Vec<u8> {
        use fasttagger_core::synth::{self, HEVC_QUARTERS, JpegSpec};
        match self {
            Kind::Jpeg => synth::jpeg(&JpegSpec {
                width: 96,
                height: 64,
                ..JpegSpec::default()
            })
            .unwrap(),
            Kind::Png => common::png::photo(Vec::new()),
            Kind::Heic => {
                common::heic::Layout::new(1, vec![common::heic::decodable(1, &HEVC_QUARTERS)], vec![]).bytes()
            }
        }
    }
}

/// Which fields write the three values: those of the product, or those of a new FPT installation
/// (SPEC.md §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fields {
    Product,
    Fpt,
}

impl Fields {
    const ALL: [Fields; 2] = [Fields::Product, Fields::Fpt];

    fn name(self) -> &'static str {
        match self {
            Fields::Product => "product fields",
            Fields::Fpt => "FPT fields",
        }
    }
}

/// What one way of asking got for one property.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Nothing,
    Text(String),
    List(Vec<String>),
}

impl Seen {
    fn of(value: &serde_json::Value) -> Seen {
        match value {
            serde_json::Value::Null => Seen::Nothing,
            serde_json::Value::String(text) => Seen::Text(text.clone()),
            serde_json::Value::Array(items) => Seen::List(
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_string())
                    .collect(),
            ),
            other => Seen::Text(other.to_string()),
        }
    }

    fn line(&self) -> String {
        match self {
            Seen::Nothing => "nothing".to_string(),
            Seen::Text(text) => format!("{text:?}"),
            Seen::List(items) => format!("{items:?}"),
        }
    }
}

const PROPERTIES: [&str; 3] = ["System.Keywords", "System.Title", "System.Comment"];

fn staged(property: &str) -> Seen {
    match property {
        "System.Keywords" => Seen::List(KEYWORDS.iter().map(ToString::to_string).collect()),
        "System.Title" => Seen::Text(TITLE.to_string()),
        _ => Seen::Text(CAPTION.to_string()),
    }
}

/// What one way of asking (Explorer, Photos) gave: the three properties in order, or why it gave none.
type Answer = (&'static str, Result<Vec<Seen>, String>);

/// What Windows says of the photo, by each way.
fn asked(path: &Path) -> Result<Vec<Answer>, String> {
    let script = include_str!("windows_properties.ps1");
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("FT_PHOTO", path)
        .output()
        .map_err(|error| format!("PowerShell does not start: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .rev()
        .find(|line| line.starts_with('{'))
        .unwrap_or_default();
    let answer: serde_json::Value = serde_json::from_str(line)
        .map_err(|error| format!("{error}: {text} {}", String::from_utf8_lossy(&output.stderr)))?;
    let mut ways = Vec::new();
    for (way, key) in [("Explorer", "explorer"), ("Photos", "photos")] {
        let values = &answer[key];
        ways.push((
            way,
            match values.get("error") {
                Some(error) => Err(error.to_string()),
                None => Ok(PROPERTIES.iter().map(|name| Seen::of(&values[*name])).collect()),
            },
        ));
    }
    Ok(ways)
}

#[test]
fn windows_reads_the_keywords_the_caption_and_the_title_that_fasttagger_writes() {
    if !cfg!(windows) {
        report("WINDOWS PROPERTIES NOT_RUN: there is no Windows property system on this machine");
        return;
    }
    if !common::writes_here("WINDOWS PROPERTIES") {
        return;
    }
    for fields in Fields::ALL {
        for kind in Kind::ALL {
            let mut lab = Lab::new();
            if fields == Fields::Fpt {
                lab = lab.with_fpt_fields();
            }
            let path = lab.photos().join(kind.file());
            std::fs::write(&path, kind.bytes()).unwrap();
            lab.stage_field(&path, "keywords", &KEYWORDS.join("; "));
            lab.stage_field(&path, "title", TITLE);
            lab.stage_field(&path, "caption", CAPTION);
            let mut written = lab.write();
            assert_eq!(written.files.len(), 1);
            let outcome = written.files.remove(0).1;
            assert!(
                matches!(outcome, fasttagger_core::commit::FileOutcome::Committed { .. }),
                "{} with {}: {outcome:?}",
                kind.name(),
                fields.name()
            );
            // A measurement that cannot be made is no pass.
            let ways = asked(&path).unwrap_or_else(|error| panic!("Windows could not be asked: {error}"));
            for (way, seen) in ways {
                let seen = seen.unwrap_or_else(|error| {
                    panic!("{} with {}: {way} gave no answer: {error}", kind.name(), fields.name())
                });
                for (property, seen) in PROPERTIES.iter().zip(seen) {
                    let same = if seen == staged(property) { "SAME" } else { "DIFFERENT" };
                    report(&format!(
                        "WINDOWS PROPERTIES {} {} {way} {property}: {same}: staged {}, seen {}",
                        kind.name(),
                        fields.name(),
                        staged(property).line(),
                        seen.line()
                    ));
                    // What was measured (docs/COMPATIBILITY.md, "What Windows reads"): a value is seen as it was staged,
                    // or not at all. A change of Windows, or of what FastTagger writes, shows here.
                    match reads(kind, fields, property) {
                        Some(true) => assert_eq!(
                            seen,
                            staged(property),
                            "{} {} {way} {property}",
                            kind.name(),
                            fields.name()
                        ),
                        Some(false) => assert_eq!(
                            seen,
                            Seen::Nothing,
                            "{} {} {way} {property}",
                            kind.name(),
                            fields.name()
                        ),
                        None => {}
                    }
                }
            }
        }
    }
}

/// Whether Windows, by either way, shows the value that was staged, as measured in the Windows 11 test VM. `None`:
/// not measured (a HEIC where the account has the HEVC extension alone, or where nobody said which it has).
fn reads(kind: Kind, fields: Fields, property: &str) -> Option<bool> {
    match (kind, property) {
        // No property of Windows holds the caption: it is in XMP's description or IPTC's caption, and neither is
        // System.Comment.
        (_, "System.Comment") => Some(false),
        (Kind::Jpeg, _) => Some(true),
        // The handler of PNG reads XMP, and not the IPTC profile that FPT's Keywords field writes.
        (Kind::Png, "System.Keywords") => Some(fields == Fields::Product),
        (Kind::Png, _) => Some(true),
        // The handler of HEIC comes with the HEIF extension of the Store. FPT's fields are XMP in a HEIC (SPEC.md §6.5).
        (Kind::Heic, _) => match std::env::var("FASTTAGGER_TEST_HEIC_DECODERS").as_deref() {
            Ok("none") => Some(false),
            Ok("heif" | "both") => Some(true),
            _ => None,
        },
    }
}
