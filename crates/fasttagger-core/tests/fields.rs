//! The write footprint of every tag that FastTagger writes, through a real backend on synthetic
//! JPEGs (SPEC.md §5.5, §17.2): each tag alone on several file profiles, the default fields
//! together, language alternatives, values with line breaks, the IPTC length limits, and mappings
//! that stay read-only because their footprint is not verified. A tag named by its family 0 group
//! alone (`XMP:Title`) is held against what the oracle writes for that name, on every synthetic
//! profile. The backend is the product's here, and the oracle in `oracle_backend.rs`.
//!
//! Every other write here goes through the whole transaction, so each one is also a metamorphic test:
//! the transaction itself refuses a prepared file in which anything but the planned tags changed
//! or whose picture data differs.

mod common;

use common::oracle::{ExifToolBackend, Lane, Priority};
use common::profiles;
use common::shadow::{self, Scope};
use common::{Lab, iptc, xmp};
use fasttagger_core::commit::{self, FileOutcome, MetadataBackend, Reading};
use fasttagger_core::facts::Pixels;
use fasttagger_core::jpeg::Container;
use fasttagger_core::model::{MetadataValue, RefusalCode, Snapshot, TagId};
use fasttagger_core::plan::{self, FieldDefinition, PHYSICAL_TAGS, PhysicalTag, Plan, PlanState, TagKind};
use fasttagger_core::synth;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Whether a test of writes can run in the place for photos. Where a volume refuses every write by its folder
/// check (macOS exFAT through FSKit), it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("FIELDS")
}

fn field(id: &str, tags: &[&str]) -> FieldDefinition {
    FieldDefinition {
        id: id.to_string(),
        label: id.to_string(),
        tags: tags.iter().map(|tag| tag.to_string()).collect(),
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "user".to_string(),
    }
}

fn committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

/// Stages one entry of one field and writes it.
fn tag(lab: &Lab, photo: &Path, field_id: &str, text: &str) -> FileOutcome {
    let staged = lab.stage_field(photo, field_id, text);
    assert_eq!(staged.staged.len(), 1, "{field_id}: {:?}", staged.not_staged);
    let mut report = lab.write();
    assert_eq!(report.files.len(), 1);
    report.files.remove(0).1
}

/// An XMP packet with the given properties inside its one description.
fn packet(properties: &str) -> Vec<u8> {
    let text = format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         <rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/'>\n\
         {properties}\n\
         </rdf:Description>\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end='w'?>"
    );
    synth::xmp_segment(&text).unwrap()
}

/// The first value of a physical tag by its name, read straight from the file.
fn stored(lab: &Lab, photo: &Path, name: &str) -> Option<MetadataValue> {
    let snapshot = lab.engine.backend().read(&Reading::of(photo).unwrap()).unwrap();
    snapshot
        .occurrences
        .into_iter()
        .find(|occurrence| occurrence.tag.name == name)
        .map(|occurrence| occurrence.value)
}

#[test]
fn every_writable_tag_is_written_replaced_and_removed_on_every_profile() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let fields: Vec<FieldDefinition> = PHYSICAL_TAGS
        .iter()
        .map(|tag| {
            field(
                &tag.id().to_string(),
                &[&format!("{}:{}:{}", tag.family0, tag.group, tag.name)],
            )
        })
        .collect();
    assert!(fields.iter().all(|field| field.writable().is_ok()));
    lab.engine.set_fields(fields.clone());

    type Profile = (&'static str, fn() -> Vec<Vec<u8>>);
    let profiles: [Profile; 4] = [
        ("plain", Vec::new),
        ("xmp", || vec![xmp(&["old"])]),
        ("iptc", || vec![iptc(&["old"])]),
        ("both", || vec![xmp(&["old"]), iptc(&["old"])]),
    ];
    for (profile, segments) in profiles {
        for (tag, field) in PHYSICAL_TAGS.iter().zip(&fields) {
            let case = format!("{} on {profile}", tag.id());
            let photo = lab.photo(&format!("{profile}-{}-{}.jpg", tag.group, tag.name), segments());
            let (first, shown, second, then) = match (tag.kind, tag.allowed) {
                (_, [one, .., other]) => (*one, *one, *other, *other),
                (TagKind::List, _) => ("Ærlig; snø ☃", "Ærlig; snø ☃;", "+++more", "Ærlig; snø ☃; more;"),
                (TagKind::Text, _) => ("Blåbær på fjellet ☃", "Blåbær på fjellet ☃", "Second", "Second"),
            };
            let outcome = tag_outcome(&lab, &photo, &field.id, first);
            // The oracle gives a new EXIF block four tags that the edit does not name; the transaction keeps
            // the photo as it was then.
            if !common::NATIVE && tag.container == Container::Exif {
                let refused = matches!(&outcome, FileOutcome::Refused(r) if r.code == RefusalCode::VerificationFailed);
                assert!(refused, "{case}: {outcome:?}");
                lab.engine
                    .discard(
                        &lab.engine
                            .pending()
                            .unwrap()
                            .iter()
                            .map(|op| op.id.clone())
                            .collect::<Vec<_>>(),
                    )
                    .unwrap();
                continue;
            }
            assert!(committed(&outcome), "{case}: {outcome:?}");
            assert_eq!(lab.field(&photo, &field.id), shown, "{case}");
            let outcome = tag_outcome(&lab, &photo, &field.id, second);
            assert!(committed(&outcome), "{case}: {outcome:?}");
            assert_eq!(lab.field(&photo, &field.id), then, "{case}");
            // An emptied field removes the tag. One that is never removed is refused when it is staged.
            if !tag.removable {
                let refused = lab.stage_field(&photo, &field.id, "");
                assert!(refused.staged.is_empty(), "{case}");
                assert!(
                    format!("{:?}", refused.not_staged).contains("does not remove"),
                    "{case}"
                );
                continue;
            }
            let outcome = tag_outcome(&lab, &photo, &field.id, "");
            assert!(committed(&outcome), "{case}: {outcome:?}");
            assert_eq!(lab.field(&photo, &field.id), "", "{case}");
            assert_eq!(stored(&lab, &photo, tag.name), None, "{case}");
        }
    }
}

/// The same as [`tag`], but for a field that may already hold the keyword of the profile.
fn tag_outcome(lab: &Lab, photo: &Path, field_id: &str, text: &str) -> FileOutcome {
    let staged = lab.stage_field(photo, field_id, text);
    if staged.staged.is_empty() {
        // The profile's own keyword is in this field and the entry changes nothing.
        assert!(staged.not_staged.is_empty(), "{field_id}: {:?}", staged.not_staged);
        assert_eq!(text, "", "{field_id}: only clearing an empty field is no change");
        return FileOutcome::Committed {
            transaction_id: String::new(),
            backup_id: String::new(),
        };
    }
    let mut report = lab.write();
    assert_eq!(report.files.len(), 1);
    report.files.remove(0).1
}

#[test]
fn the_default_fields_are_written_together_in_one_transaction() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("all.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    let entries = [
        ("title", "Blåbærtur", "Blåbærtur"),
        (
            "caption",
            "A long afternoon\non the mountain",
            "A long afternoon on the mountain",
        ),
        // The hierarchy below also gives its two keywords to this flat field.
        ("keywords", "+++fjell", "old; fjell; Norway; Telemark;"),
        ("hierarchical-keywords", "Norway|Telemark", "Norway|Telemark;"),
        ("creator", "Ada Lovelace; Grace Hopper", "Ada Lovelace; Grace Hopper;"),
        ("copyright", "© 2026 The photographers", "© 2026 The photographers"),
        ("city", "Rjukan", "Rjukan"),
        ("country", "Norge", "Norge"),
    ];
    for (field_id, text, _) in entries {
        let staged = lab.stage_field(&photo, field_id, text);
        let expected = if field_id == "hierarchical-keywords" { 2 } else { 1 };
        assert_eq!(staged.staged.len(), expected, "{field_id}: {:?}", staged.not_staged);
    }
    assert_eq!(lab.engine.pending().unwrap().len(), 9);
    let report = lab.write();
    assert_eq!(report.files.len(), 1, "one photo, one transaction");
    assert!(committed(&report.files[0].1), "{:?}", report.files[0].1);
    let view = lab.engine.view(&photo).unwrap();
    for (field_id, _, shown) in entries {
        assert_eq!(view.text(field_id), shown, "{field_id}");
        assert!(view.field(field_id).unwrap().read_only.is_none(), "{field_id}");
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    // The line break that was typed is one space (FPT 4.3 turns it into a space before it writes).
    assert_eq!(
        stored(&lab, &photo, "Description"),
        Some(MetadataValue::Scalar("A long afternoon on the mountain".to_string()))
    );
}

#[test]
fn the_other_languages_of_a_text_stay_as_they_are() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let title = "<dc:title><rdf:Alt>\
                 <rdf:li xml:lang='x-default'>Default title</rdf:li>\
                 <rdf:li xml:lang='de'>Deutscher Titel</rdf:li>\
                 <rdf:li xml:lang='nb-NO'>Norsk tittel</rdf:li>\
                 </rdf:Alt></dc:title>";
    let photo = lab.photo("languages.jpg", vec![packet(title)]);
    assert_eq!(lab.field(&photo, "title"), "Default title");
    let other = |name: &str| stored(&lab, &photo, name);
    let german = Some(MetadataValue::Scalar("Deutscher Titel".to_string()));
    let norwegian = Some(MetadataValue::Scalar("Norsk tittel".to_string()));

    assert!(committed(&tag(&lab, &photo, "title", "New title")));
    assert_eq!(lab.field(&photo, "title"), "New title");
    assert_eq!(
        (other("Title-de"), other("Title-nb-NO")),
        (german.clone(), norwegian.clone())
    );

    assert!(committed(&tag(&lab, &photo, "title", "+++with more")));
    assert_eq!(lab.field(&photo, "title"), "New title with more");

    // Clearing the field removes the default language only.
    assert!(committed(&tag(&lab, &photo, "title", "")));
    assert_eq!(lab.field(&photo, "title"), "");
    assert_eq!((other("Title-de"), other("Title-nb-NO")), (german, norwegian));

    // A text that has only other languages gets a default one, and keeps the others.
    let only_german = "<dc:description><rdf:Alt><rdf:li xml:lang='de'>Nur Deutsch</rdf:li></rdf:Alt></dc:description>";
    let photo = lab.photo("german.jpg", vec![packet(only_german)]);
    assert_eq!(lab.field(&photo, "caption"), "");
    assert!(committed(&tag(&lab, &photo, "caption", "A caption")));
    assert_eq!(lab.field(&photo, "caption"), "A caption");
    assert_eq!(
        stored(&lab, &photo, "Description-de"),
        Some(MetadataValue::Scalar("Nur Deutsch".to_string()))
    );
}

#[test]
fn a_stored_text_with_line_breaks_and_delimiters_is_kept_as_it_is() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let caption = "<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>line one&#xA;line; two | three</rdf:li></rdf:Alt></dc:description>";
    let photo = lab.photo("lines.jpg", vec![packet(caption)]);
    assert_eq!(lab.field(&photo, "caption"), "line one\nline; two | three");
    // Appending keeps the stored line break; the title next to it is written in the same file.
    assert!(committed(&tag(&lab, &photo, "caption", "+++and more")));
    assert_eq!(lab.field(&photo, "caption"), "line one\nline; two | three and more");
    assert!(committed(&tag(&lab, &photo, "title", "a; b | c")));
    assert_eq!(lab.field(&photo, "title"), "a; b | c", "a text is not a list");
    assert_eq!(lab.field(&photo, "caption"), "line one\nline; two | three and more");
    // Removing a part of a text.
    assert!(committed(&tag(&lab, &photo, "caption", "--- and more")));
    assert_eq!(lab.field(&photo, "caption"), "line one\nline; two | three");
}

#[test]
fn a_value_that_xmp_cannot_hold_is_refused_when_it_is_staged() {
    let mut lab = Lab::new();
    lab.engine.set_fields(vec![
        field("keywords", &["MWG:Keywords"]),
        field("city", &["XMP:XMP-photoshop:City"]),
        field("both", &["IPTC:City", "XMP:XMP-photoshop:City"]),
        field("caption", &["IPTC:Caption-Abstract"]),
    ]);
    let photo = lab.photo("controls.jpg", vec![iptc(&["old"])]);
    let before = std::fs::read(&photo).unwrap();
    for id in ["keywords", "city", "both"] {
        for text in ["a\u{1}b", "\u{1f}", "+++a\u{fffe}"] {
            let report = lab.stage_field(&photo, id, text);
            assert!(report.staged.is_empty(), "{id}");
            let [(_, reason)] = &report.not_staged[..] else {
                unreachable!("{id}: {:?}", report.not_staged)
            };
            assert!(
                reason.message().contains("a character that XMP cannot store"),
                "{reason}"
            );
        }
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    // Only XMP has the limit, and what XML can hold is no matter how odd it looks.
    for (id, text) in [("caption", "a\u{1}b"), ("city", "</rdf:li>&amp;\t\u{85}☃")] {
        assert_eq!(lab.stage_field(&photo, id, text).staged.len(), 1, "{id}");
    }
}

/// An INTENTIONAL_DIFFERENCE (SPEC.md §3.1): FPT 4.3 writes an over-length
/// IPTC value whole; FastTagger refuses it with the limit in the message. The caption over 2000 bytes is
/// here; the keyword over 64 bytes is in `pipeline.rs::unverifiable_files_are_refused_and_stay_untouched`.
#[test]
fn a_value_that_iptc_cannot_hold_is_refused_and_never_cut_short() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    lab.engine.set_fields(vec![
        field("city", &["IPTC:City"]),
        field("byline", &["IPTC:By-line"]),
        field("caption", &["IPTC:Caption-Abstract", "XMP:XMP-dc:Description"]),
    ]);
    let photo = lab.photo("limits.jpg", vec![]);
    let before = std::fs::read(&photo).unwrap();
    let cases = [
        ("city", "x".repeat(33)),
        // 32 bytes is the limit, not 32 characters.
        ("city", "æ".repeat(17)),
        ("byline", format!("short; {}", "y".repeat(33))),
        ("caption", "z".repeat(2001)),
    ];
    for (field_id, value) in &cases {
        lab.stage_field(&photo, field_id, value);
        let outcome = lab.write().files.remove(0).1;
        let FileOutcome::Refused(refusal) = &outcome else {
            unreachable!("{field_id}: {outcome:?}")
        };
        assert_eq!(refusal.code, RefusalCode::InvalidValue, "{field_id}");
        assert!(refusal.message.contains("too long"), "{}", refusal.message);
        assert_eq!(std::fs::read(&photo).unwrap(), before, "{field_id}");
        let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&ids).unwrap();
    }
    // What fits is written, to both tags of the field.
    assert!(committed(&tag(&lab, &photo, "city", &"æ".repeat(16))));
    assert!(committed(&tag(&lab, &photo, "caption", &"z".repeat(2000))));
    assert_eq!(
        stored(&lab, &photo, "Caption-Abstract"),
        stored(&lab, &photo, "Description")
    );
    assert_eq!(lab.field(&photo, "caption").len(), 2000);
}

#[test]
fn a_folder_of_any_name_takes_every_field() {
    if !writes_here() {
        return;
    }
    // No name is an argument of another program (SPEC.md §10.1, §14.1): a percent sign, with or
    // without a letter behind it, a mark that a command line would take for something else, and a
    // line break are characters like any other. (The oracle's arguments are its own limit:
    // runtime.rs.)
    if !common::NATIVE {
        return;
    }
    let lab = Lab::new();
    let mut names = vec![
        "100% done %d %f",
        "50%cotton",
        "%2-.3c",
        "-execute",
        "#1 & @x",
        "{ready}",
    ];
    if cfg!(unix) {
        // Windows has no such names.
        names.extend(["two\nlines", "a\r\nb", "<del>", "what?*\"|"]);
    }
    for name in names {
        let folder = lab.photos().join(name);
        std::fs::create_dir(&folder).unwrap();
        let photo = folder.join(format!("{name}.jpg"));
        std::fs::write(&photo, synth::jpeg(&synth::JpegSpec::default()).unwrap()).unwrap();
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name:?}");
        let before = std::fs::read(&photo).unwrap();
        for (field, value) in [
            ("title", "A title"),
            ("caption", "Two sentences. Of one caption."),
            ("copyright", "Nobody"),
            ("keywords", "fjell; snø;"),
            ("city", "Rjukan"),
        ] {
            assert!(committed(&tag(&lab, &photo, field, value)), "{name:?}: {field}");
            assert_eq!(lab.field(&photo, field), value, "{name:?}");
        }
        // Every write is restorable there, too.
        for field in ["city", "keywords", "copyright", "caption", "title"] {
            assert_ne!(lab.field(&photo, field), "", "{name:?}");
            let restored = lab.engine.restore_last_write(&photo).unwrap();
            assert_eq!(restored.restored(), 1, "{name:?}: {field}");
            assert_eq!(lab.field(&photo, field), "", "{name:?}: {field}");
        }
        assert_eq!(std::fs::read(&photo).unwrap(), before, "{name:?}");
    }
}

#[test]
fn a_mapping_without_a_verified_footprint_is_shown_and_cannot_be_edited() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    lab.engine.set_fields(vec![
        // FPT's own examples: a tag without a group, and tags FastTagger has not verified.
        field("bare", &["Title"]),
        field("exif", &["EXIF:Artist"]),
        field("composite", &["MWG:Description"]),
        field("mixed", &["XMP:XMP-dc:Title", "XMP:XMP-dc:Creator"]),
        field("half", &["XMP:XMP-dc:Title", "Headline"]),
        field("fine", &["XMP-dc:Title", "IPTC:ObjectName"]),
    ]);
    let title = "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>Shown</rdf:li></rdf:Alt></dc:title>";
    let photo = lab.photo("unverified.jpg", vec![packet(title)]);
    let before = std::fs::read(&photo).unwrap();
    let view = lab.engine.view(&photo).unwrap();
    assert!(view.read_only.is_none(), "the photo itself can be edited");
    // The value is shown where the tag can be found by its name.
    assert_eq!(view.text("bare"), "Shown");
    assert_eq!(view.text("half"), "Shown");
    for field_id in ["bare", "exif", "composite", "mixed", "half"] {
        let shown = view.field(field_id).unwrap();
        let refusal = shown
            .read_only
            .as_ref()
            .unwrap_or_else(|| unreachable!("{field_id} is editable"));
        assert_eq!(refusal.code, RefusalCode::UnverifiedMapping, "{field_id}");
        let request = fasttagger_core::engine::StageRequest {
            files: vec![photo.clone()],
            field_id: field_id.to_string(),
            text: "new".to_string(),
        };
        assert!(lab.engine.stage(&request).is_err(), "{field_id}: staged");
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    // A field whose tags are all verified is editable, and writes them all.
    assert!(view.field("fine").unwrap().read_only.is_none());
    assert!(committed(&tag(&lab, &photo, "fine", "Both")));
    assert_eq!(
        (stored(&lab, &photo, "Title"), stored(&lab, &photo, "ObjectName")),
        (
            Some(MetadataValue::Scalar("Both".to_string())),
            Some(MetadataValue::Scalar("Both".to_string()))
        )
    );
}

/// SPEC.md §10.2 "unknown is not missing", §10.10 "no silent degradation": a field with a tag that
/// FastTagger does not read says so, and is never shown as empty.
#[test]
fn a_field_with_a_tag_that_is_not_read_says_so() {
    let mut lab = Lab::new();
    // The two read-only fields of a new FPT installation, and other groups that only FPT's reader
    // has: what another structure holds, what the file system says, a maker note's tag.
    let not_read = [
        "Composite:ImageSize",
        "MWG:DateTimeOriginal",
        "ICC_Profile:ProfileDescription",
        "File:FileName",
        "MakerNotes:Nikon:ISO",
        "Nikon:ISO",
    ];
    // A tag of a container that is read, and that the photo does not have, is missing.
    let missing = [
        "EXIF:Artist",
        "ExifIFD:ISO",
        "IPTC:Source",
        "XMP-dc:Format",
        "ISO",
        "GPS:GPSLatitude",
    ];
    let fields = not_read.iter().chain(&missing).map(|tag| field(tag, &[tag]));
    lab.engine.set_fields(fields.collect());
    let photo = lab.photo("read.jpg", vec![xmp(&["river"]), iptc(&["river"])]);
    let view = lab.engine.view(&photo).unwrap();
    for tag in not_read {
        // The oracle shows some of them.
        if common::NATIVE {
            assert_eq!(view.text(tag), "(FastTagger does not read this tag)", "{tag}");
        }
        assert!(view.field(tag).unwrap().read_only.is_some(), "{tag}");
    }
    for tag in missing {
        assert_eq!(view.text(tag), "", "{tag}");
    }
    // Of several photos, which hold the same of it, it says the same.
    let other = lab.photo("other.jpg", vec![]);
    let both = lab.engine.view_selection(&[photo, other], &|| false, &mut |_| {});
    let both = both.unwrap().unwrap();
    let shown = both
        .fields
        .iter()
        .find(|f| f.field_id == "MWG:DateTimeOriginal")
        .unwrap();
    assert_eq!(shown.text, "(FastTagger does not read this tag)");
    assert!(shown.read_only.is_some() && !shown.mixed);
}

/// The fields of the rating tests: the tag alone, by its family 0 name, and with another tag.
fn rating_lab() -> Lab {
    let mut lab = Lab::new();
    lab.engine.set_fields(vec![
        field("rating", &["XMP:XMP-xmp:Rating"]),
        field("by-family", &["XMP:Rating"]),
        field("second", &["XMP-photoshop:Headline", "XMP-xmp:Rating"]),
        field("city", &["XMP-photoshop:City"]),
    ]);
    lab
}

/// A packet with this in its `xmp:Rating`.
fn rated(value: &str) -> Vec<u8> {
    packet(&format!(
        "<xmp:Rating xmlns:xmp='http://ns.adobe.com/xap/1.0/'>{value}</xmp:Rating>"
    ))
}

#[test]
fn a_rating_takes_each_value_of_the_xmp_specification() {
    if !writes_here() {
        return;
    }
    let lab = rating_lab();
    for id in ["rating", "by-family", "second"] {
        let photo = lab.photo(&format!("{id}.jpg"), vec![]);
        for value in ["-1", "0", "1", "2", "3", "4", "5"] {
            // What stands around a value is not part of it.
            let outcome = tag(&lab, &photo, id, &format!(" {value} "));
            assert!(committed(&outcome), "{id} {value}: {outcome:?}");
            assert_eq!(
                stored(&lab, &photo, "Rating"),
                Some(MetadataValue::Scalar(value.to_string())),
                "{id}"
            );
            assert_eq!(lab.field(&photo, "rating"), value);
        }
    }
}

#[test]
fn a_rating_takes_no_other_value_and_nothing_is_added_to_it() {
    let lab = rating_lab();
    let photo = lab.photo("refused.jpg", vec![rated("3")]);
    let before = std::fs::read(&photo).unwrap();
    for id in ["rating", "by-family", "second"] {
        let values = [
            "6",
            "-2",
            "3.5",
            "3.0",
            "03",
            "+3",
            "-0",
            "1; 2",
            "five",
            "★★★",
            "٣",
            "− 1",
            "−1",
        ];
        // Also where the result would be a value, or no change.
        let added = ["+++3", "+++1", "---3", "---9", "---1", "+++five"];
        for text in values.iter().chain(&added) {
            let report = lab.stage_field(&photo, id, text);
            assert!(report.staged.is_empty(), "{id} {text}");
            let [(_, reason)] = &report.not_staged[..] else {
                unreachable!("{id} {text}: {:?}", report.not_staged)
            };
            assert!(reason.message().contains("-1, 0, 1, 2, 3, 4, 5"), "{reason}");
        }
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    assert_eq!(std::fs::read(&photo).unwrap(), before);

    // A plan refuses it too, whatever was staged.
    let facts = commit::examine(lab.engine.backend(), &photo).unwrap();
    for text in ["6", "+++1", "---3"] {
        let PlanState::Refused(refusal) = plan_of("XMP-xmp:Rating", text, &facts).state else {
            unreachable!("{text} is planned")
        };
        assert_eq!(refusal.code, RefusalCode::InvalidValue, "{text}");
    }
}

#[test]
fn a_stored_rating_of_another_form_is_shown_and_kept_until_it_is_edited() {
    if !writes_here() {
        return;
    }
    let lab = rating_lab();
    for (n, held) in ["3.5", "4.0", "7", "good"].into_iter().enumerate() {
        let photo = lab.photo(&format!("{n}.jpg"), vec![rated(held)]);
        let is_stored = |value: &str| stored(&lab, &photo, "Rating") == Some(MetadataValue::Scalar(value.to_string()));
        let view = lab.engine.view(&photo).unwrap();
        assert_eq!(view.text("rating"), held);
        assert!(view.field("rating").unwrap().read_only.is_none());
        // The edit of another field leaves it, and what is there already is no edit.
        assert!(committed(&tag(&lab, &photo, "city", "Oslo")), "{held}");
        assert!(is_stored(held), "{held}");
        let same = lab.stage_field(&photo, "rating", held);
        assert_eq!((same.staged.len(), same.unchanged.len()), (0, 1), "{held}");
        assert!(committed(&tag(&lab, &photo, "rating", "2")), "{held}");
        assert!(is_stored("2"), "{held}");

        let photo = lab.photo(&format!("{n}-removed.jpg"), vec![rated(held)]);
        assert!(committed(&tag(&lab, &photo, "rating", "")), "{held}");
        assert_eq!(stored(&lab, &photo, "Rating"), None, "{held}");
    }
}

#[test]
fn a_rating_with_the_exif_or_the_microsoft_rating_is_read_only() {
    for other in [
        "EXIF:Rating",
        "IFD0:Rating",
        "EXIF:RatingPercent",
        "XMP-microsoft:RatingPercent",
        "XMP:RatingPercent",
        "MWG:Rating",
        "Rating",
    ] {
        let refusal = field("rating", &["XMP-xmp:Rating", other]).writable().unwrap_err();
        assert_eq!(refusal.code, RefusalCode::UnverifiedMapping, "{other}");
    }
}

/// What is typed into a field, or nothing to remove its tags.
const TYPED: &str = "Set by its family";

/// The plan of one entry in a field with this one tag, for the photo as the oracle reads it.
fn plan_of(tag: &str, text: &str, facts: &plan::FileFacts) -> Plan {
    let field = field("one", &[tag]);
    let operation = plan::PlannedOperation {
        id: "1".to_string(),
        field_id: field.id.clone(),
        field_fingerprint: field.fingerprint(),
        action: plan::parse_entry(text, field.kind()).unwrap(),
    };
    plan::plan_for(facts, &[field], &[operation])
}

/// Has the oracle itself write a tag by the name that FPT gives it. `None` when it does not.
fn write_by_name(oracle: &ExifToolBackend, photo: &Path, tag: &str, text: &str) -> Option<Vec<u8>> {
    let folder = tempfile::tempdir().unwrap();
    let output = folder.path().join("by-name.jpg");
    let args = ["-charset", "iptc=utf8", &format!("-{tag}={text}"), "-o"].map(str::to_string);
    let paths = [&output, photo].map(|path: &Path| path.to_str().unwrap().to_string());
    let args = args.into_iter().chain(paths).collect();
    let answer = oracle
        .supervisor()
        .run(Lane::Prepare, Priority::Verification, args)
        .unwrap();
    let created = String::from_utf8_lossy(&answer.stdout).trim() == "1 image files created";
    if answer.status != 0 || !answer.stderr.trim().is_empty() || !created {
        return None;
    }
    std::fs::read(&output).ok()
}

/// The oracle's reading of a file with these bytes.
fn read_back(oracle: &ExifToolBackend, bytes: &[u8]) -> Snapshot {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("prepared.jpg");
    std::fs::write(&file, bytes).unwrap();
    shadow::in_stored_order(oracle.read(&Reading::of(&file).unwrap()).unwrap())
}

/// The tags that two readings do not agree on, without the languages of a text that only the
/// first one holds: ExifTool removes them where no language is named, FastTagger keeps them
/// (SPEC.md §5.1: an edit of one language keeps the others).
fn differing(before: &Snapshot, after: &Snapshot, tag: &PhysicalTag) -> BTreeSet<String> {
    shadow::compare(before, after, Scope::Everything)
        .into_iter()
        .filter(|m| {
            let a_language = tag.lang_alt
                && m.group == tag.group
                && m.name.strip_prefix(tag.name).is_some_and(|l| l.starts_with('-'));
            !(a_language && m.subject.is_empty())
        })
        .map(|m| format!("{}:{}", m.group, m.name))
        .collect()
}

/// The tags that share a family 0 name with a tag of the planner, one by one: the family 0 name, the
/// property that is in the photo, and whether the oracle writes that other tag too when it is given
/// the name.
const RIVALS: [(&str, &str, bool); 17] = [
    (
        "XMP:Rating",
        "<acdsee:rating xmlns:acdsee='http://ns.acdsee.com/iptc/1.0/'>3</acdsee:rating>",
        true,
    ),
    (
        "XMP:Rating",
        "<dex:rating xmlns:dex='http://ns.optimasc.com/dex/1.0/'>3</dex:rating>",
        true,
    ),
    (
        "XMP:Rating",
        "<prism:rating xmlns:prism='http://prismstandard.org/namespaces/basic/2.0/'>3</prism:rating>",
        true,
    ),
    (
        "XMP:Subject",
        "<pdf:Subject xmlns:pdf='http://ns.adobe.com/pdf/1.3/'>old</pdf:Subject>",
        true,
    ),
    (
        "XMP:Subject",
        "<xmpMM:subject xmlns:xmpMM='http://ns.adobe.com/xap/1.0/mm/'><rdf:Seq><rdf:li>old</rdf:li></rdf:Seq></xmpMM:subject>",
        true,
    ),
    (
        "XMP:Title",
        "<pdf:Title xmlns:pdf='http://ns.adobe.com/pdf/1.3/'>old</pdf:Title>",
        true,
    ),
    (
        "XMP:Title",
        "<xmp:Title xmlns:xmp='http://ns.adobe.com/xap/1.0/'><rdf:Alt><rdf:li xml:lang='x-default'>old</rdf:li></rdf:Alt></xmp:Title>",
        true,
    ),
    (
        "XMP:Title",
        "<xmp:Title xmlns:xmp='http://ns.adobe.com/xap/1.0/'><rdf:Alt><rdf:li xml:lang='de'>old</rdf:li></rdf:Alt></xmp:Title>",
        true,
    ),
    (
        "XMP:Description",
        "<crd:Description xmlns:crd='http://ns.adobe.com/camera-raw-defaults/1.0/'><rdf:Alt><rdf:li xml:lang='x-default'>old</rdf:li></rdf:Alt></crd:Description>",
        true,
    ),
    (
        "XMP:Description",
        "<crs:Description xmlns:crs='http://ns.adobe.com/camera-raw-settings/1.0/'><rdf:Alt><rdf:li xml:lang='x-default'>old</rdf:li></rdf:Alt></crs:Description>",
        true,
    ),
    (
        "XMP:Description",
        "<xmp:Description xmlns:xmp='http://ns.adobe.com/xap/1.0/'><rdf:Alt><rdf:li xml:lang='x-default'>old</rdf:li></rdf:Alt></xmp:Description>",
        true,
    ),
    (
        "XMP:Creator",
        "<pdf:Creator xmlns:pdf='http://ns.adobe.com/pdf/1.3/'>old</pdf:Creator>",
        true,
    ),
    (
        "XMP:Headline",
        "<e:Headline xmlns:e='http://iptc.org/std/Iptc4xmpExt/2008-02-29/'><rdf:Alt><rdf:li xml:lang='x-default'>old</rdf:li></rdf:Alt></e:Headline>",
        true,
    ),
    // What the oracle leaves alone: it would show the first of these in the field, all the same.
    (
        "XMP:Title",
        "<own:title xmlns:own='http://example.com/own/'>old</own:title>",
        false,
    ),
    (
        "XMP:City",
        "<own:City xmlns:own='http://example.com/own/'>old</own:City>",
        false,
    ),
    (
        "XMP:Rights",
        "<own:rights xmlns:own='http://example.com/own/'><rdf:Alt><rdf:li xml:lang='de'>alt</rdf:li></rdf:Alt></own:rights>",
        false,
    ),
    (
        "XMP:Creator",
        "<e:Creator xmlns:e='http://iptc.org/std/Iptc4xmpExt/2008-02-29/'><rdf:Bag><rdf:li rdf:parseType='Resource'>\
         <e:Name>old</e:Name></rdf:li></rdf:Bag></e:Creator>",
        false,
    ),
];

#[test]
fn a_family_0_name_writes_what_the_oracle_writes_for_it_on_every_profile() {
    // The plan of a name is held against the oracle's own write of it, by the oracle both times:
    // there is nothing of this program's backend in it, so one program is enough.
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("what it writes for a family 0 name") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::synthetic_cases(dir.path());
    // How many writes of each tag were compared, and on which profiles the name is ambiguous.
    let mut compared: BTreeMap<String, usize> = BTreeMap::new();
    let (mut by_neither, mut ambiguous) = (0, BTreeSet::new());
    for case in &cases {
        let Ok(facts) = commit::examine(&oracle, &case.path) else {
            continue;
        };
        for tag in PHYSICAL_TAGS {
            let name = format!("{}:{}", tag.family0, tag.name);
            for text in [tag.allowed.first().unwrap_or(&TYPED), ""] {
                let at = format!("{name} on {}, \"{text}\"", case.label);
                let plan = plan_of(&name, text, &facts);
                match &plan.state {
                    PlanState::Change => {}
                    PlanState::NoOp => continue,
                    PlanState::Refused(refusal) => {
                        if refusal.code == RefusalCode::UnverifiedMapping {
                            ambiguous.insert(format!("{name} on {}", case.label));
                        } else {
                            // The photo refuses the edit, whatever the tag is called.
                            let full = format!("{}:{}:{}", tag.family0, tag.group, tag.name);
                            assert_eq!(plan_of(&full, text, &facts).state, plan.state, "{at}");
                        }
                        continue;
                    }
                    PlanState::Conflict(conflict) => unreachable!("{at}: {}", conflict.message),
                }
                // Nothing but the one physical tag is planned: of several IPTC blocks, in each that changes
                // (SPEC.md §10.5), as the oracle writes it into each.
                let planned: Vec<_> = plan.footprint.effects.iter().map(|effect| &effect.tag).collect();
                let of_the_tag = |planned: &&TagId| {
                    let of_a_block = tag.container == Container::Iptc && plan::iptc_block(&planned.group).is_some();
                    planned.name == tag.name && (planned.group == tag.group || of_a_block)
                };
                assert!(
                    !planned.is_empty() && planned.iter().all(of_the_tag),
                    "{at}: {planned:?}"
                );
                let of_another_block = planned.iter().any(|planned| planned.group != tag.group);
                assert!(!of_another_block || facts.profile.iptc_blocks > 1, "{at}");
                let (ours, _) = shadow::prepare(&oracle, &case.path, &facts, &plan.footprint);
                // An EXIF tag is written as the number that it is, as the oracle's backend writes it.
                let number = if tag.container == Container::Exif { "#" } else { "" };
                let of_oracle = write_by_name(&oracle, &case.path, &format!("{name}{number}"), text);
                let (ours, of_oracle) = match (ours, of_oracle) {
                    (Ok(ours), Some(of_oracle)) => (ours, of_oracle),
                    (Err(_), None) => {
                        by_neither += 1;
                        continue;
                    }
                    (ours, _) => unreachable!("{at}: only one of the two is written ({})", ours.is_ok()),
                };
                let (ours, of_oracle) = (read_back(&oracle, &ours), read_back(&oracle, &of_oracle));
                assert_eq!(differing(&ours, &of_oracle, tag), BTreeSet::new(), "{at}");
                *compared.entry(name.clone()).or_default() += 1;
            }
        }
    }
    let fewest = PHYSICAL_TAGS
        .iter()
        .map(|tag| compared.get(&format!("{}:{}", tag.family0, tag.name)).copied())
        .min()
        .flatten()
        .unwrap_or(0);
    common::report(&format!(
        "FAMILY 0 on {} profiles: {} writes as the oracle's by name (at least {fewest} of each tag), {by_neither} by neither, ambiguous: {ambiguous:?}",
        cases.len(),
        compared.values().sum::<usize>(),
    ));
    assert!(fewest >= 40, "{compared:?}");
}

#[test]
fn a_family_0_name_is_refused_in_a_photo_that_holds_another_tag_of_the_name() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let oracle = common::oracle_for("why a family 0 name is refused, and what it shows for one");
    let mut fields = Vec::new();
    for (name, ..) in &RIVALS {
        if !fields.iter().any(|known: &FieldDefinition| known.id == *name) {
            fields.push(field(name, &[name]));
        }
    }
    fields.push(field("full", &["XMP:XMP-dc:Title"]));
    assert!(fields.iter().all(|field| field.writable().is_ok()));
    lab.engine.set_fields(fields);

    for (n, (name, rival, oracle_writes_it)) in RIVALS.iter().enumerate() {
        let plain = lab.photo(&format!("{n}-plain.jpg"), vec![]);
        let tag = PHYSICAL_TAGS
            .iter()
            .find(|tag| format!("{}:{}", tag.family0, tag.name) == *name)
            .unwrap();
        let new = tag.allowed.last().copied().unwrap_or("new");
        let photo = lab.photo(&format!("{n}.jpg"), vec![packet(rival)]);
        let before = std::fs::read(&photo).unwrap();
        // Why: the oracle's write changes more than the one tag.
        if let Some(oracle) = &oracle {
            let held = read_back(oracle, &before);
            let after = read_back(oracle, &write_by_name(oracle, &photo, name, new).unwrap());
            let mut changed = differing(&held, &after, tag);
            changed.retain(|changed| !changed.ends_with(":XMPToolkit"));
            assert!(changed.remove(&tag.id().to_string()), "{name} {n}: {changed:?}");
            assert_eq!(!changed.is_empty(), *oracle_writes_it, "{name} {n}: {changed:?}");
        }

        // The field is shown, and neither staged nor written in this photo.
        let refused = lab.engine.view(&photo).unwrap().field(name).unwrap().read_only.clone();
        assert_eq!(refused.unwrap().code, RefusalCode::UnverifiedMapping, "{name} {n}");
        for text in [new, "+++more", ""] {
            let report = lab.stage_field(&photo, name, text);
            assert!(report.staged.is_empty(), "{name} {n}: {text}");
            assert!(
                report.not_staged[0].1.message().contains("read-only in this photo"),
                "{name} {n}"
            );
        }
        // The same entry goes to the photos that hold no such tag.
        let both = [plain.clone(), photo.clone()];
        let shown = lab
            .engine
            .view_selection(&both, &|| false, &mut |_| {})
            .unwrap()
            .unwrap();
        let of_selection = |view: &fasttagger_core::engine::SelectionView| {
            view.fields
                .iter()
                .find(|f| f.field_id == *name)
                .unwrap()
                .read_only
                .clone()
        };
        assert_eq!(of_selection(&shown), None, "{name} {n}");
        let only = std::slice::from_ref(&photo);
        let shown = lab
            .engine
            .view_selection(only, &|| false, &mut |_| {})
            .unwrap()
            .unwrap();
        assert!(of_selection(&shown).is_some(), "{name} {n}");
        let staged = lab
            .engine
            .stage(&fasttagger_core::engine::StageRequest {
                files: both.to_vec(),
                field_id: name.to_string(),
                text: new.to_string(),
            })
            .unwrap();
        assert_eq!((staged.staged.len(), staged.not_staged.len()), (1, 1), "{name} {n}");
        let report = lab.write();
        assert!(committed(&report.files[0].1), "{name} {n}: {:?}", report.files[0].1);
        let wanted = match tag.kind {
            TagKind::List => "new;",
            TagKind::Text => new,
        };
        assert_eq!(lab.field(&plain, name), wanted, "{name} {n}");
        assert_eq!(std::fs::read(&photo).unwrap(), before, "{name} {n}");
    }

    // What the panel shows is what the oracle shows for the name; the full name is not ambiguous.
    let dc = "<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>DC</rdf:li></rdf:Alt></dc:title>";
    let pdf = "<pdf:Title xmlns:pdf='http://ns.adobe.com/pdf/1.3/'>PDF</pdf:Title>";
    for (n, (properties, expected)) in [
        (dc.to_string(), "DC"),
        (format!("{pdf}{dc}"), "DC"),
        (format!("{dc}{pdf}"), "DC"),
        (pdf.to_string(), "PDF"),
    ]
    .iter()
    .enumerate()
    {
        let photo = lab.photo(&format!("shown-{n}.jpg"), vec![packet(properties)]);
        let shown = lab.field(&photo, "XMP:Title");
        assert_eq!(shown, *expected, "{properties}");
        if let Some(oracle) = &oracle {
            let args = ["-s3", "-XMP:Title", photo.to_str().unwrap()]
                .map(str::to_string)
                .to_vec();
            let answer = oracle
                .supervisor()
                .run(Lane::Read, Priority::Verification, args)
                .unwrap();
            assert_eq!(shown, String::from_utf8_lossy(&answer.stdout).trim(), "{properties}");
        }
        assert!(
            committed(&tag(&lab, &photo, "full", "By its full name")),
            "{properties}"
        );
        assert_eq!(lab.field(&photo, "full"), "By its full name");
        let stays = properties.contains("PDF");
        assert_eq!(
            String::from_utf8_lossy(&std::fs::read(&photo).unwrap()).contains(">PDF<"),
            stays
        );
    }
}

#[test]
fn every_other_family_0_name_stays_read_only_with_its_reason() {
    for name in [
        "XMP:Keywords",
        "XMP:Nickname",
        "XMP:Source",
        "XMP:Title-de",
        "XMP:State",
        "IPTC:Title",
        "IPTC:Subject",
        "EXIF:Artist",
        "EXIF:ImageDescription",
        "EXIF:Copyright",
        "Composite:ImageSize",
        "MWG:Creator",
        "File:Comment",
    ] {
        let refusal = field("other", &[name]).writable().unwrap_err();
        assert_eq!(refusal.code, RefusalCode::UnverifiedMapping, "{name}");
        assert!(refusal.message.contains(name), "{}", refusal.message);
    }
}

/// The labels and the sorting of the grid (FPT's thumbnail labels and its sort by any field,
/// SPEC.md §3.2): what is read for them, from the photo up to its image data, is what the panel
/// shows of it, with what is staged.
#[test]
fn the_grid_has_the_values_of_the_panel_and_reads_no_more_than_the_head() {
    let lab = Lab::new();
    let agree = |photo: &Path, what: &str| {
        let staged = lab.engine.pending().unwrap();
        let of_photo: Vec<_> = staged.iter().filter(|op| Path::new(&op.path) == photo).collect();
        // Before the panel has read it, and from memory.
        let values = lab.engine.field_values(photo, &of_photo);
        let view = lab.engine.view(photo);
        let (Ok(values), Ok(view)) = (&values, &view) else {
            assert_eq!(values.is_err(), view.is_err(), "{what}: {values:?}, {view:?}");
            return;
        };
        let shown: Vec<_> = view.fields.iter().map(|field| field.projected.clone()).collect();
        assert_eq!(*values, shown, "{what}");
        assert_eq!(
            lab.engine.field_values(photo, &of_photo).unwrap(),
            shown,
            "{what}, again"
        );
    };
    let photo = |name: &str, bytes: &[u8]| {
        let path = lab.photos().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let profiles = profiles::all();
    assert!(profiles.len() > 50);
    for (number, profile) in profiles.iter().enumerate() {
        let path = photo(&format!("small-{number}.jpg"), &profile.bytes);
        agree(&path, profile.name);
        // The same photo, longer than what is read of it.
        let mut long = profile.bytes.clone();
        long.resize(700_000, 0);
        agree(&photo(&format!("long-{number}.jpg"), &long), profile.name);
    }
    // Of a PNG everything is read but the data of its picture: its tags may be behind that.
    // (The oracle opens the file itself and asks the structure, which needs the picture, for the
    // coding of the texts.)
    for (number, profile) in common::png::all().iter().enumerate().filter(|_| common::NATIVE) {
        agree(&photo(&format!("{number}.png"), &profile.bytes), profile.name);
    }
    // Of a HEIC the tables and the metadata.
    for (number, profile) in common::heic::all().iter().enumerate().filter(|_| common::NATIVE) {
        agree(&photo(&format!("{number}.heic"), &profile.bytes), profile.name);
    }

    // A head that is longer than one step is read to its end, and the image data is not.
    let segments = profiles::with_extended_xmp(profiles::IN_THE_EXTENDED_PART, 400_000, 60_000);
    let mut bytes = profiles::photo(segments);
    bytes.resize(4_000_000, 0);
    let path = photo("extended.jpg", &bytes);
    let read = Reading::of_head(&path).unwrap().bytes.len();
    assert!((400_000..1_200_000).contains(&read), "{read} bytes were read");
    agree(&path, "extended");
    assert_eq!(lab.field(&path, "city"), "Oslo");
    // Long segments in front of the metadata, as a camera writes them: the head is read to about
    // its end, which their lengths tell, and not by a large step.
    let mut bytes = profiles::photo(vec![
        synth::segment(0xe9, &vec![1; 60_000]).unwrap(),
        synth::segment(0xe9, &vec![2; 50_000]).unwrap(),
        xmp(&["river"]),
    ]);
    let head = fasttagger_core::native::header_end(&bytes).unwrap();
    bytes.resize(4_000_000, 0);
    let path = photo("camera.jpg", &bytes);
    let read = Reading::of_head(&path).unwrap().bytes.len();
    assert!(
        (head..head + 8192).contains(&read),
        "{read} bytes were read of a head of {head}"
    );
    agree(&path, "camera");
    assert_eq!(lab.keywords(&path), "river;");
    // A short head: the first step, which is all of a small photo.
    let small = profiles::photo(vec![xmp(&["river"])]);
    let path = photo("large.jpg", &{
        let mut bytes = small.clone();
        bytes.resize(4_000_000, 0);
        bytes
    });
    assert_eq!(Reading::of_head(&path).unwrap().bytes.len(), 16 * 1024);
    assert!(small.len() < 16 * 1024);
    // Each byte of a small photo is read once: what tells its kind is not read again.
    #[cfg(target_os = "linux")]
    {
        let path = photo("small.jpg", &small);
        let read_by_this_thread = || {
            let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
            let line = io.lines().find_map(|line| line.strip_prefix("rchar: ")).unwrap();
            line.trim().parse::<usize>().unwrap()
        };
        let before = read_by_this_thread();
        assert_eq!(Reading::of_head(&path).unwrap().bytes, small);
        // The counters themselves are read too, once in between: a few hundred bytes.
        let read = read_by_this_thread() - before;
        assert!(
            (small.len()..small.len() + 1024).contains(&read),
            "{read} bytes were read of a photo of {}",
            small.len()
        );
    }
    // What is no photo is not read to its end either.
    let path = photo("none.jpg", &vec![7; 2_000_000]);
    assert_eq!(Reading::of_head(&path).unwrap().bytes.len(), 16 * 1024);
    // The oracle says what it is, and that is no error of it.
    if common::NATIVE {
        assert!(lab.engine.field_values(&path, &[]).is_err());
    }

    // Staged edits count, and what another program writes is read again.
    let path = photo("edited.jpg", &profiles::photo(vec![xmp(&["river"]), iptc(&["river"])]));
    lab.stage(&path, "+++lake");
    lab.stage_field(&path, "title", "A title");
    agree(&path, "staged");
    assert_eq!(lab.keywords(&path), "river;", "the photo holds what it held");
    std::fs::write(&path, profiles::photo(vec![xmp(&["geyser", "steam"])])).unwrap();
    agree(&path, "changed");
    std::fs::remove_file(&path).unwrap();
    assert!(lab.engine.field_values(&path, &[]).is_err());
}

/// An XMP packet with these properties (`exif:DateTimeOriginal`, `xmp:CreateDate`,
/// `photoshop:DateCreated`) and their texts.
fn dates_packet(dates: &[(&str, &str)]) -> String {
    let properties: String = dates
        .iter()
        .map(|(name, text)| format!("<{name}>{text}</{name}>\n"))
        .collect();
    format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         <rdf:Description rdf:about='' xmlns:exif='http://ns.adobe.com/exif/1.0/' \
         xmlns:xmp='http://ns.adobe.com/xap/1.0/' xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/'>\n\
         {properties}</rdf:Description>\n\
         </rdf:RDF>\n\
         </x:xmpmeta>\n\
         <?xpacket end='w'?>"
    )
}

/// An IPTC segment with the day (IIM 2:55) and, if given, the time (2:60) of its creation.
fn iptc_dates(day: &str, time: Option<&str>) -> Vec<u8> {
    let mut iim = vec![0x1c, 0x02, 0x00, 0x00, 0x02, 0x00, 0x04];
    for (number, text) in std::iter::once((55, day)).chain(time.map(|time| (60, time))) {
        iim.extend_from_slice(&[0x1c, 0x02, number]);
        iim.extend_from_slice(&(text.len() as u16).to_be_bytes());
        iim.extend_from_slice(text.as_bytes());
    }
    let mut payload = b"Photoshop 3.0\0".to_vec();
    payload.extend_from_slice(&synth::photoshop_resource(0x0404, &iim).unwrap());
    synth::segment(0xed, &payload).unwrap()
}

/// The date a photo was taken (FPT's sort by any field, SPEC.md §3.2): the first of its tags that
/// holds a date, in the order of `sort::TAKEN`, read from the head of a JPEG, a PNG and a HEIC as the
/// grid reads it, and the same as from the whole photo.
#[test]
fn the_date_taken_is_read_from_the_head_of_each_format() {
    use fasttagger_core::sort::Moment;
    use synth::{CREATE_DATE, DATE_TIME_ORIGINAL, SUB_SEC_TIME_DIGITIZED, SUB_SEC_TIME_ORIGINAL};
    let lab = Lab::new();
    let taken = |name: &str, bytes: &[u8]| -> Option<String> {
        let path = lab.photos().join(name);
        std::fs::write(&path, bytes).unwrap();
        let values = lab.engine.sort_values(&path, &[]).unwrap();
        let identity = fasttagger_core::fsops::identity(&path).unwrap().unwrap();
        assert_eq!(values.changed, identity.mtime_ns, "{name}: the date of the file");
        // From memory, and from what the panel read of the whole photo, the date is the same.
        assert_eq!(
            lab.engine.sort_values(&path, &[]).unwrap(),
            values,
            "{name}: from memory"
        );
        let viewed = lab.photos().join(format!("viewed-{name}"));
        std::fs::write(&viewed, bytes).unwrap();
        lab.engine.view(&viewed).unwrap();
        let again = lab.engine.sort_values(&viewed, &[]).unwrap();
        assert_eq!(again.taken, values.taken, "{name}: from the whole photo");
        values.taken.map(|moment| moment.to_string())
    };
    let exif = |texts: &[(u16, &str)]| synth::exif_texts_segment(texts).unwrap();
    let packet = |dates: &[(&str, &str)]| synth::xmp_segment(&dates_packet(dates)).unwrap();
    let jpeg = |segments: Vec<Vec<u8>>| profiles::photo(segments);
    let original = [
        (DATE_TIME_ORIGINAL, "2011:01:01 10:00:00"),
        (SUB_SEC_TIME_ORIGINAL, "042"),
        (CREATE_DATE, "2013:01:01 00:00:00"),
        (SUB_SEC_TIME_DIGITIZED, "25"),
    ];
    let xmp_dates = [
        ("exif:DateTimeOriginal", "2012-01-01T08:00:00.75+02:00"),
        ("xmp:CreateDate", "2014-01-01T00:00:00"),
        ("photoshop:DateCreated", "2015-01-01"),
    ];
    // JPEG: each place in its turn.
    let all = || {
        vec![
            exif(&original),
            packet(&xmp_dates),
            iptc_dates("20160101", Some("101500+0100")),
        ]
    };
    let wanted = "2011-01-01 10:00:00.042";
    assert_eq!(taken("all.jpg", &jpeg(all())).as_deref(), Some(wanted));
    let broken = exif(&[
        (DATE_TIME_ORIGINAL, "0000:00:00 00:00:00"),
        (CREATE_DATE, "2013:01:01 00:00:00"),
    ]);
    // A name, the segments of the photo, and its date taken.
    type Case<'a> = (&'a str, Vec<Vec<u8>>, Option<&'a str>);
    let cases: Vec<Case> = vec![
        (
            "xmp",
            vec![broken.clone(), packet(&xmp_dates)],
            Some("2012-01-01 08:00:00.75"),
        ),
        (
            "created",
            vec![exif(&original[2..]), packet(&xmp_dates[1..])],
            Some("2013-01-01 00:00:00.25"),
        ),
        (
            "xmp-created",
            vec![packet(&xmp_dates[1..])],
            Some("2014-01-01 00:00:00"),
        ),
        ("photoshop", vec![packet(&xmp_dates[2..])], Some("2015-01-01 00:00:00")),
        (
            "iptc",
            vec![
                packet(&[("exif:DateTimeOriginal", "never")]),
                iptc_dates("20160101", Some("101500+0100")),
            ],
            Some("2016-01-01 10:15:00"),
        ),
        (
            "iptc-day",
            vec![iptc_dates("20160101", None)],
            Some("2016-01-01 00:00:00"),
        ),
        ("none", vec![], None),
        (
            "broken",
            vec![exif(&[(DATE_TIME_ORIGINAL, "2011:02:30 10:00:00")])],
            None,
        ),
        ("keywords", vec![xmp(&["2011:01:01 10:00:00"])], None),
    ];
    for (name, segments, wanted) in cases {
        assert_eq!(
            taken(&format!("{name}.jpg"), &jpeg(segments)).as_deref(),
            wanted,
            "{name}"
        );
    }
    // A JPEG whose head is longer than what is read at first.
    let mut long = jpeg(all());
    long.resize(3_000_000, 0);
    assert_eq!(taken("long.jpg", &long).as_deref(), Some(wanted));

    // PNG: its EXIF, its packet and its text "Creation Time". (The oracle opens the file itself.)
    if common::NATIVE {
        let png = |chunks: Vec<Vec<u8>>| {
            synth::png(&synth::PngSpec {
                chunks,
                ..synth::PngSpec::default()
            })
            .unwrap()
        };
        let exif_chunk = synth::png_chunk(b"eXIf", &synth::exif_texts(&original).unwrap()).unwrap();
        let packet_chunk = synth::png_xmp_chunk(&dates_packet(&xmp_dates[1..])).unwrap();
        let created = synth::png_text_chunk("Creation Time", b"2017-01-01T09:30:00Z").unwrap();
        let rfc = synth::png_text_chunk("Creation Time", b"Sun, 01 Jan 2017 09:30:00 GMT").unwrap();
        let all = vec![exif_chunk.clone(), packet_chunk.clone(), created.clone()];
        assert_eq!(taken("all.png", &png(all)).as_deref(), Some(wanted));
        let packet_first = vec![packet_chunk, created.clone()];
        assert_eq!(
            taken("xmp.png", &png(packet_first)).as_deref(),
            Some("2014-01-01 00:00:00")
        );
        assert_eq!(
            taken("text.png", &png(vec![created])).as_deref(),
            Some("2017-01-01 09:30:00")
        );
        assert_eq!(
            taken("rfc.png", &png(vec![rfc])),
            None,
            "no date as EXIF, XMP and IPTC write it"
        );
        assert_eq!(taken("none.png", &png(vec![])), None);

        // HEIC: its EXIF item, and its packet.
        let heic = |item| common::heic::photo(Some(item));
        let exif_item = common::heic::exif_of(2, &exif(&original));
        assert_eq!(taken("exif.heic", &heic(exif_item)).as_deref(), Some(wanted));
        let packet_item = common::heic::packet(2, dates_packet(&xmp_dates).as_bytes());
        assert_eq!(
            taken("xmp.heic", &heic(packet_item)).as_deref(),
            Some("2012-01-01 08:00:00.75")
        );
        assert_eq!(taken("none.heic", &common::heic::photo(None)), None);
    }
    // A date is a date to the nanosecond, and compares as one.
    let a = Moment::parse("2011:01:01 10:00:00.042").unwrap();
    assert!(a < Moment::parse("2011-01-01T10:00:00.0421").unwrap());
}

/// The arrangement of the photos is kept, and what cannot be read is the one of a new installation.
#[test]
fn the_arrangement_is_kept_as_far_as_the_fields_allow() {
    use fasttagger_core::sort::{Arrangement, Level, SortBy};
    let mut lab = Lab::new();
    assert_eq!(lab.engine.arrangement(), Arrangement::default());
    let arrangement = Arrangement {
        thumbnail_size: 320,
        labels: vec!["title".to_string(), "city".to_string()],
        date_label: true,
        ascending: false,
        first: Level {
            by: SortBy::Field("city".to_string()),
            promote: "Oslo^2 \"New York\"~1".to_string(),
        },
        second: Some(Level {
            by: SortBy::DateTaken,
            promote: String::new(),
        }),
    };
    lab.engine.save_arrangement(&arrangement).unwrap();
    lab = lab.restart();
    assert_eq!(lab.engine.arrangement(), arrangement);
    let mut fields = lab.engine.fields().to_vec();
    fields.retain(|field| field.id != "city");
    lab.engine.set_fields(fields);
    let usable = lab.engine.arrangement();
    // The date needs no field: it is the first level now.
    assert_eq!(
        (usable.labels, usable.first, usable.second, usable.date_label),
        (
            vec!["title".to_string()],
            Level {
                by: SortBy::DateTaken,
                promote: String::new()
            },
            None,
            true
        )
    );
    lab.engine
        .store()
        .set_setting("arrangement", &serde_json::json!("not an arrangement"), "user")
        .unwrap();
    assert_eq!(lab.engine.arrangement(), Arrangement::default());
}

/// The EXIF segment of a camera: maker, model, lens, exposure, the date taken with its zone, and a position.
fn camera_exif() -> Vec<u8> {
    use synth::ExifValue::{Ratios, Short, Text};
    let tiff = synth::exif_directories(
        &[(0x010f, Text("Canon")), (0x0110, Text("Canon EOS R5"))],
        &[
            (0x829a, Ratios(&[(1, 250)])),
            (0x829d, Ratios(&[(56, 10)])),
            (0x8827, Short(200)),
            (0x9003, Text("2024:05:01 10:20:30")),
            (0x9011, Text("+02:00")),
            (0x920a, Ratios(&[(50, 1)])),
            (0xa434, Text("RF24-105mm F4 L IS USM")),
        ],
        &[
            (0x0001, Text("S")),
            (0x0002, Ratios(&[(47, 1), (30, 1), (0, 1)])),
            (0x0003, Text("E")),
            (0x0004, Ratios(&[(8, 1), (15, 1), (0, 1)])),
        ],
    )
    .unwrap();
    synth::segment(0xe1, &[b"Exif\0\0".as_slice(), &tiff].concat()).unwrap()
}

/// The pixels in the Information box are those of the picture as it is shown: by the EXIF
/// orientation of a JPEG and of a PNG, by the rotation of a HEIC's picture and never by its EXIF block.
#[test]
fn the_information_box_gives_the_pixels_as_the_photo_is_shown_with_the_stored_size() {
    use common::heic::{Layout, coded, exif_of, extent, with_turns};
    let lab = Lab::new();
    let pixels = |name: &str| {
        lab.engine
            .facts(&lab.photos().join(name))
            .unwrap()
            .about
            .pixels
            .expect(name)
    };
    let jpeg = |orientation: u16| {
        synth::jpeg(&synth::JpegSpec {
            width: 96,
            height: 64,
            segments: vec![synth::exif_segment(orientation, None).unwrap()],
            ..synth::JpegSpec::default()
        })
        .unwrap()
    };
    for orientation in 1..=8u16 {
        let jpeg = jpeg(orientation);
        std::fs::write(lab.photos().join(format!("o{orientation}.jpg")), &jpeg).unwrap();
        std::fs::write(
            lab.photos().join(format!("o{orientation}.png")),
            common::png::from_jpeg(&jpeg).unwrap(),
        )
        .unwrap();
        let shown = if orientation >= 5 { (64, 96) } else { (96, 64) };
        for name in [format!("o{orientation}.jpg"), format!("o{orientation}.png")] {
            assert_eq!(
                pixels(&name),
                Pixels {
                    stored: (96, 64),
                    shown
                },
                "{name}"
            );
        }
    }
    // A HEIC is turned by its rotation (irot: quarter turns anticlockwise), and its EXIF block, whose
    // orientation says 6, does not count.
    for (angle, shown) in [(0u8, (96, 64)), (1, (64, 96)), (2, (96, 64)), (3, (64, 96))] {
        let mut picture = with_turns(coded(1, 1), &[(b"irot", angle)]);
        picture.properties[1] = extent(96, 64);
        let items = vec![picture, exif_of(2, &synth::exif_segment(6, None).unwrap()).hidden()];
        let mut layout = Layout::new(1, items, vec![(b"cdsc", 2, vec![1])]);
        layout.essential = true;
        let name = format!("irot{angle}.heic");
        std::fs::write(lab.photos().join(&name), layout.bytes()).unwrap();
        assert_eq!(
            pixels(&name),
            Pixels {
                stored: (96, 64),
                shown
            },
            "{name}"
        );
    }
}

#[test]
fn the_information_box_reads_what_a_photo_says_of_itself_by_the_rules_of_the_core() {
    let lab = Lab::new();
    let title = packet("<dc:title><rdf:Alt><rdf:li xml:lang='x-default'>Lake</rdf:li></rdf:Alt></dc:title>");
    let jpeg = synth::jpeg(&synth::JpegSpec {
        width: 96,
        height: 64,
        segments: vec![camera_exif(), title],
        ..synth::JpegSpec::default()
    })
    .unwrap();
    let photos = [
        ("camera.jpg", jpeg.clone(), "JPEG"),
        ("camera.png", common::png::from_jpeg(&jpeg).unwrap(), "PNG"),
        ("camera.heic", common::heic::from_jpeg(&jpeg).unwrap(), "HEIC"),
    ];
    for (name, bytes, format) in photos {
        let photo = lab.photos().join(name);
        std::fs::write(&photo, &bytes).unwrap();
        let facts = lab.engine.facts(&photo).unwrap();
        assert_eq!(facts.about.format, format);
        assert_eq!(facts.size, bytes.len() as u64, "{name}");
        assert!(facts.about.pixels.is_some(), "{name}");
        let taken = facts.about.taken.as_ref().expect("the date taken");
        assert_eq!(
            (taken.moment.to_string(), taken.zone.as_deref(), taken.tag.as_str()),
            (
                "2024-05-01 10:20:30".to_string(),
                Some("+02:00"),
                "ExifIFD:DateTimeOriginal"
            ),
            "{name}"
        );
        let camera: Vec<(&str, &str)> = facts.about.camera.iter().map(|f| (f.label, f.value.as_str())).collect();
        assert_eq!(
            camera,
            [
                ("Camera", "Canon EOS R5"),
                ("Lens", "RF24-105mm F4 L IS USM"),
                ("Exposure time", "1/250 s"),
                ("Aperture", "f/5.6"),
                ("ISO", "200"),
                ("Focal length", "50 mm"),
                ("Position", "47.50000° S, 8.25000° E"),
            ],
            "{name}"
        );
        let field = |id: &str| facts.fields.iter().find(|field| field.field_id == id).unwrap().clone();
        assert_eq!(
            (field("title").text, field("title").staged_text),
            ("Lake".to_string(), None)
        );
        assert_eq!(facts.staged, 0);
        // What is staged is the value to come, and the photo still holds its own.
        lab.stage_field(&photo, "title", "Lake at dawn");
        let facts = lab.engine.facts(&photo).unwrap();
        let title = facts.fields.iter().find(|field| field.field_id == "title").unwrap();
        assert_eq!(
            (title.text.as_str(), title.staged_text.as_deref()),
            ("Lake", Some("Lake at dawn"))
        );
        assert_eq!(facts.staged, 1);
        // Reading never writes.
        assert_eq!(std::fs::read(&photo).unwrap(), bytes, "{name}");
    }
    assert_eq!(
        lab.engine.facts(&lab.photos().join("camera.jpg")).unwrap().about.pixels,
        Some(Pixels {
            stored: (96, 64),
            shown: (96, 64)
        })
    );
    // A photo that says nothing of itself: no date taken, and the date of its file is not one.
    let bare = lab.photo("bare.jpg", Vec::new());
    let facts = lab.engine.facts(&bare).unwrap();
    assert_eq!((facts.about.taken, facts.about.camera), (None, Vec::new()));
    assert!(facts.changed.starts_with("20"), "{}", facts.changed);
    assert!(lab.engine.facts(&lab.photos().join("gone.jpg")).is_err());
}
