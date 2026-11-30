//! The native backend (SPEC.md §10): what is tested of it beyond the tests of the pipeline, the
//! fields, the properties, the classic and the headless workflow and the recovery, which all run on
//! it. How its reads and writes compare with the oracle's is in `shadow.rs`.

mod common;

use common::profiles::{self, preview, samsung_trailer, spec_with};
use common::{Lab, iptc, report, xmp};
use fasttagger_core::commit::{
    self, BackendDiagnostics, FileOutcome, LARGEST_PHOTO, MetadataBackend, PrepareRequest, Reading, Step,
};
use fasttagger_core::engine::{PHOTOS_IN_FLIGHT, StageRequest};
use fasttagger_core::model::{
    FieldValue, MetadataValue, NOT_DECODED, Refusal, RefusalCode, Result, Snapshot, TagOccurrence,
};
use fasttagger_core::native::{self, MetadataSegment, NativeBackend};
use fasttagger_core::plan::{self, Footprint, PlanState, PlannedOperation};
use fasttagger_core::{ErrorKind, jpeg, synth};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn refused(outcome: &FileOutcome) -> &Refusal {
    match outcome {
        FileOutcome::Refused(refusal) => refusal,
        other => unreachable!("expected a refusal, got {other:?}"),
    }
}

fn committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

fn writes_here() -> bool {
    common::writes_here("BACKEND")
}

/// The names of everything in a folder, and in the folders in it, without the AppleDouble companions
/// that macOS makes beside them ([`common::names`]).
fn names(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for name in common::names(folder) {
        let path = folder.join(name);
        if path.is_dir() {
            found.extend(names(&path));
        }
        found.push(path);
    }
    found.sort();
    found
}

// ---------------------------------------------------------------------------------------------
// Reading

/// The entries of the structures that are not decoded: name, and what is said of it.
fn structures(snapshot: &Snapshot) -> Vec<(String, String)> {
    let of_the_file = snapshot.occurrences.iter().filter(|o| o.family0 == "File");
    of_the_file
        .filter_map(|o| match &o.value {
            MetadataValue::Unsupported(what) => Some((o.tag.name.clone(), what.clone())),
            _ => None,
        })
        .collect()
}

/// What is said of a container that was not read, with its family.
fn not_decoded(snapshot: &Snapshot) -> Vec<(String, String)> {
    let marks = snapshot.occurrences.iter().filter(|o| o.tag.name == NOT_DECODED);
    marks
        .filter_map(|o| match &o.value {
            MetadataValue::Unsupported(what) => Some((o.family0.clone(), what.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn every_structure_of_a_photo_has_its_entry_with_kind_and_size() {
    let segment = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let profile = |part: u8, length: usize| {
        segment(
            0xe2,
            &[b"ICC_PROFILE\0".as_slice(), &[part, 2], &vec![7; length]].concat(),
        )
    };
    let note = synth::exif_maker_note_segment(b"a camera's private notes").unwrap();
    let spec = spec_with(
        vec![
            note,
            segment(0xe0, b"JFXX\0\x13"),
            profile(1, 300),
            profile(2, 50),
            segment(0xe9, b"MAKER\0\x01\x02\x03"),
            xmp(&["river"]),
            iptc(&["river"]),
            synth::gopro_segment("Photo Global Settings").unwrap(),
            segment(0xec, b"Ducky\0\x01\0\x04\0\0\0d"),
            segment(0xee, b"Adobe\0d\0\0\0\0\x01"),
            segment(0xfe, b"a comment"),
            segment(0xfe, b"another"),
        ],
        samsung_trailer(),
    );
    let photo = synth::multi_picture(&spec, 4, &[preview(2)], false).unwrap();
    let read = native::read(&photo).unwrap();
    let gopro = synth::gopro_segment("Photo Global Settings").unwrap().len() - 4;
    let after = preview(2).len() + samsung_trailer().len();
    let expected: Vec<(&str, String)> = vec![
        ("JFIF", "14 bytes".to_string()),
        ("JFXX", "6 bytes".to_string()),
        ("ICC_Profile", format!("{} bytes in 2 segments", 350 + 2 * 14)),
        ("APP9", "9 bytes".to_string()),
        ("MPF", format!("{} bytes", 4 + 50 + 2 * 16)),
        ("GoPro", format!("{gopro} bytes")),
        ("Ducky", "13 bytes".to_string()),
        ("Adobe", "12 bytes".to_string()),
        ("Comment", "16 bytes in 2 segments".to_string()),
        ("DataAfterTheImage", format!("{after} bytes")),
    ];
    let mut found = structures(&read);
    found.sort();
    let mut expected: Vec<(String, String)> = expected
        .into_iter()
        .map(|(name, size)| (name.to_string(), format!("present, not decoded, {size}")))
        .collect();
    expected.sort();
    assert_eq!(found, expected);
    assert!(not_decoded(&read).is_empty());
    // Decoded: the tags of the three families, and the maker note as one entry.
    for family in ["EXIF", "IPTC", "XMP"] {
        assert!(read.has_family(family), "{family}");
    }
    let note = read.occurrences.iter().find(|o| o.tag.name == "MakerNote").unwrap();
    assert_eq!(
        note.value,
        MetadataValue::Unsupported("maker note, not decoded, 24 bytes".to_string())
    );
    // Nothing is an empty entry, and no two entries are the same one.
    let mut keys: Vec<_> = read
        .occurrences
        .iter()
        .map(|o| (&o.family0, &o.tag, o.copy, &o.path))
        .collect();
    let all = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), all);
}

#[test]
fn a_container_that_cannot_be_read_is_named_and_the_others_are_read() {
    if !writes_here() {
        return;
    }
    let both = |packet: &[u8], content: &[u8]| {
        let xmp = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet].concat();
        let photoshop = [&b"Photoshop 3.0\0"[..], content].concat();
        synth::jpeg(&spec_with(
            vec![
                synth::exif_segment(1, None).unwrap(),
                synth::segment(0xe1, &xmp).unwrap(),
                synth::segment(0xed, &photoshop).unwrap(),
            ],
            vec![],
        ))
        .unwrap()
    };
    let packet = synth::xmp_packet(&["river"]);
    let sound = iptc(&["river"])[4 + 14..].to_vec();
    let extended = synth::photoshop_resource(0x0404, b"\x1c\x02\x19\x80\x04\0\0\0\x05river").unwrap();
    let cut = packet.replace("</rdf:RDF>", "");
    let doctype = packet.replace("<x:xmpmeta", "<!DOCTYPE x [<!ENTITY e 'river'>]><x:xmpmeta");
    // Photoshop parts that are not one list, with the same XMP and EXIF as the others.
    let misfit = {
        let mut segments = vec![
            synth::exif_segment(1, None).unwrap(),
            synth::segment(
                0xe1,
                &[&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat(),
            )
            .unwrap(),
        ];
        segments.extend(profiles::photoshop_misfit());
        synth::jpeg(&spec_with(segments, vec![])).unwrap()
    };
    let cases: Vec<(Vec<u8>, &str, &str)> = vec![
        (both(cut.as_bytes(), &sound), "XMP", "its XMP is not well-formed XML"),
        (
            misfit,
            "Photoshop",
            "its Photoshop data is not a complete list of image resources",
        ),
        (
            both(doctype.as_bytes(), &sound),
            "XMP",
            "its XMP declares a document type or entities",
        ),
        (
            both(packet.as_bytes(), &extended),
            "Photoshop",
            "its IPTC block holds an extended dataset",
        ),
        (
            both(packet.as_bytes(), &sound[..sound.len() - 3]),
            "Photoshop",
            "its Photoshop data is not a complete list of image resources",
        ),
    ];
    for (photo, family, why) in cases {
        let read = native::read(&photo).unwrap();
        let marks = not_decoded(&read);
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert_eq!(marks[0].0, family);
        assert!(
            marks[0].1.starts_with("present, not decoded, ") && marks[0].1.ends_with(&format!(" bytes: {why}")),
            "{marks:?}"
        );
        // The EXIF block and the other container are there.
        assert!(read.has_family("EXIF"));
        assert_eq!(read.has_family("IPTC"), family == "XMP");
        let keywords = read.occurrences.iter().filter(|o| o.tag.name == "Subject").count();
        assert_eq!(keywords, usize::from(family != "XMP"));

        // Unknown is not missing: a field of that container shows why it has no value. The other
        // container's field can still be written, where no rule of the inspector is against it.
        let mut lab = Lab::with_backend(Box::new(NativeBackend));
        let field = |id: &str, tag: &str| plan::FieldDefinition {
            id: id.to_string(),
            label: id.to_string(),
            tags: vec![tag.to_string()],
            multiline: false,
            legacy_size: None,
            legacy_db: None,
            flat_field: None,
            provenance: "test".to_string(),
        };
        lab.engine.set_fields(vec![
            field("keywords", "MWG:Keywords"),
            field("xmp", "XMP:XMP-photoshop:City"),
            field("iptc", "IPTC:City"),
            field("other", "XMP:XMP-own:Thing"),
        ]);
        let path = lab.photos().join("a.jpg");
        std::fs::write(&path, &photo).unwrap();
        let view = lab.engine.view(&path).unwrap();
        let (unread, sound) = if family == "XMP" {
            ("xmp", "iptc")
        } else {
            ("iptc", "xmp")
        };
        assert!(
            matches!(&view.field(unread).unwrap().value, FieldValue::Unsupported(what) if what.ends_with(why)),
            "{view:?}"
        );
        assert_eq!(view.field(sound).unwrap().value, FieldValue::Missing);
        let other = &view.field("other").unwrap().value;
        assert_eq!(*other != FieldValue::Missing, family == "XMP", "{other:?}");
        // MWG: the one that was not read could be the one that counts, so nothing is shown for it.
        assert!(
            matches!(view.field("keywords").unwrap().value, FieldValue::Unsupported(_)),
            "{view:?}"
        );
        // Adding to what is not known is refused when it is staged, and replacing it in the review.
        let staged = lab.stage_field(&path, unread, "+++Oslo");
        assert!(
            staged.staged.is_empty() && staged.not_staged[0].1.message().contains(why),
            "{staged:?}"
        );
        assert_eq!(lab.stage_field(&path, unread, "Oslo").staged.len(), 1);
        let before = names(&lab.photos());
        let review = lab.engine.review().unwrap();
        assert_eq!(review.impact.will_change, 0);
        assert!(matches!(&review.plans[0].state, PlanState::Refused(r) if r.code == RefusalCode::UnsupportedProfile));
        assert_eq!(
            refused(&lab.write().files[0].1).code,
            RefusalCode::UnsupportedProfile,
            "{why}"
        );
        assert_eq!(names(&lab.photos()), before, "nothing was created");
        assert_eq!(std::fs::read(&path).unwrap(), photo);
        lab.engine.discard(&[staged_id(&lab)]).unwrap();
        // The other container's field. (A Photoshop segment that cannot be read keeps the photo
        // read-only as a whole: that is the inspector's answer.)
        assert_eq!(view.read_only.is_some(), family == "Photoshop", "{why}");
        if family == "XMP" {
            lab.stage_field(&path, sound, "Oslo");
            let outcome = lab.write().files.remove(0).1;
            assert!(committed(&outcome), "{why}: {outcome:?}");
            assert_eq!(lab.field(&path, sound), "Oslo");
            assert_eq!(
                not_decoded(&native::read(&std::fs::read(&path).unwrap()).unwrap()),
                marks
            );
        }
    }
}

fn staged_id(lab: &Lab) -> String {
    lab.engine.pending().unwrap().remove(0).id
}

#[test]
fn a_container_behind_the_scan_or_cut_off_is_named_and_not_taken_for_missing() {
    let plain = synth::jpeg(&synth::JpegSpec {
        coding: synth::Coding::Progressive,
        ..Default::default()
    })
    .unwrap();
    let scans: Vec<usize> = jpeg::inspect(&plain)
        .segments
        .iter()
        .filter(|s| s.marker == 0xda)
        .map(|s| s.offset as usize)
        .collect();
    for (segment, family) in [(xmp(&["river"]), "XMP"), (iptc(&["river"]), "Photoshop")] {
        let between = [&plain[..scans[1]], &segment, &plain[scans[1]..]].concat();
        let marks = not_decoded(&native::read(&between).unwrap());
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert_eq!(marks[0].0, family);
        assert!(
            marks[0].1.ends_with("it is behind the start of the picture data"),
            "{marks:?}"
        );
        // The end of the file is in the middle of the segment.
        let whole = synth::jpeg(&spec_with(vec![segment.clone()], vec![])).unwrap();
        let start = whole.windows(segment.len()).position(|w| w == segment).unwrap();
        let cut = &whole[..start + segment.len() - 5];
        let marks = not_decoded(&native::read(cut).unwrap());
        assert_eq!(marks.len(), 1, "{marks:?}");
        assert!(
            marks[0].0 == family && marks[0].1.ends_with("it is cut off"),
            "{marks:?}"
        );
    }
    // An EXIF block that cannot be read to its end.
    let read = native::read(&profiles::named("exif-damaged")).unwrap();
    assert_eq!(not_decoded(&read).len(), 1);
    assert_eq!(not_decoded(&read)[0].0, "EXIF");
}

// ---------------------------------------------------------------------------------------------
// Extended XMP (SPEC.md §10.6)

/// The occurrences of a read whose place is the extended part: name and value.
fn of_the_extended_part(snapshot: &Snapshot) -> Vec<(String, MetadataValue)> {
    let found = snapshot
        .occurrences
        .iter()
        .filter(|o| o.path == "JPEG-APP1-ExtendedXMP");
    found.map(|o| (o.tag.name.clone(), o.value.clone())).collect()
}

/// The segments of a photo that are of this class, as they lie in the file.
fn segments_of(bytes: &[u8], class: jpeg::SegmentClass) -> Vec<Vec<u8>> {
    let segments = jpeg::inspect(bytes).segments.into_iter().filter(|s| s.class == class);
    segments
        .map(|s| bytes[s.offset as usize..(s.offset + s.length) as usize].to_vec())
        .collect()
}

/// Photos whose extended XMP is complete, with the number of its segments.
const COMPLETE: [(&str, usize); 3] = [
    ("extended-xmp", 1),
    ("extended-xmp-parts", 3),
    ("extended-xmp-reordered", 4),
];

#[test]
fn extended_xmp_is_read_completely_and_each_part_is_named() {
    for (name, parts) in COMPLETE {
        let bytes = profiles::named(name);
        assert_eq!(
            segments_of(&bytes, jpeg::SegmentClass::ExtendedXmp).len(),
            parts,
            "{name}"
        );
        let read = native::read(&bytes).unwrap();
        assert!(not_decoded(&read).is_empty(), "{name}");
        assert!(structures(&read).iter().all(|(n, _)| n != "ExtendedXMP"), "{name}");
        let in_part = of_the_extended_part(&read);
        let names: Vec<&str> = in_part.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["City", "Title-fr", "Source"], "{name}");
        let subject = read.occurrences.iter().find(|o| o.tag.name == "Subject").unwrap();
        assert_eq!(subject.path, "JPEG-APP1-XMP", "{name}");
    }
    // A property that is in both parts is there twice, the standard packet's first.
    let read = native::read(&profiles::named("extended-xmp-both")).unwrap();
    let places: Vec<(String, u32)> = read
        .occurrences
        .iter()
        .filter(|o| o.tag.name == "Subject")
        .map(|o| (o.path.clone(), o.copy))
        .collect();
    assert_eq!(
        places,
        [
            ("JPEG-APP1-XMP".to_string(), 0),
            ("JPEG-APP1-ExtendedXMP".to_string(), 0)
        ]
    );
    // Behind the start of the image data, they are not where the XMP of a photo is.
    let plain = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    let scan = jpeg::inspect(&plain)
        .segments
        .iter()
        .find(|s| s.marker == 0xda)
        .unwrap()
        .offset as usize;
    let mut segments = profiles::with_extended_xmp(profiles::IN_THE_EXTENDED_PART, 200, 60_000);
    let extended = segments.remove(1);
    let with_packet = [&plain[..scan], &segments[0], &plain[scan..]].concat();
    let behind = {
        let end = with_packet.len() - 2;
        [&with_packet[..end], &extended, &with_packet[end..]].concat()
    };
    let marks = not_decoded(&native::read(&behind).unwrap());
    assert!(
        marks
            .iter()
            .any(|(_, why)| why.ends_with("it is behind the start of the picture data")),
        "{marks:?}"
    );
    // The same segment in front of the image data is read.
    let before = [&with_packet[..scan], &extended, &with_packet[scan..]].concat();
    assert!(not_decoded(&native::read(&before).unwrap()).is_empty());
}

/// A keyword edit of a photo with complete extended XMP: the extended segments and the property that
/// names them stay as they are, in their places, and the oracle reads the same extended properties
/// before and after. Through the whole transaction, and a restore puts the photo back.
#[test]
fn a_keyword_edit_keeps_the_extended_part_and_what_names_it() {
    if !writes_here() {
        return;
    }
    let oracle = common::oracle_for("what it reads of extended XMP before and after an edit");
    for (name, _) in COMPLETE {
        let lab = Lab::with_backend(Box::new(NativeBackend));
        let photo = lab.photos().join("a.jpg");
        let original = profiles::named(name);
        std::fs::write(&photo, &original).unwrap();
        // Nothing, where there is no oracle.
        let read_by_oracle = || {
            let snapshot = oracle.as_ref()?.read(&Reading::of(&photo).unwrap()).unwrap();
            let extended = snapshot.occurrences.into_iter().filter(|o| {
                ["City", "Title-fr", "Source", "HasExtendedXMP"].contains(&o.tag.name.as_str()) && o.family0 == "XMP"
            });
            Some(extended.map(|o| (o.tag, o.path, o.value)).collect::<Vec<_>>())
        };
        let before = read_by_oracle();
        assert!(before.as_ref().is_none_or(|read| read.len() == 4), "{name}");
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name}");
        let outcome = lab.tag(&photo, "+++delta");
        assert!(committed(&outcome), "{name}: {outcome:?}");
        assert_eq!(lab.keywords(&photo), "old; delta;", "{name}");
        let written = std::fs::read(&photo).unwrap();
        assert_ne!(written, original);
        assert_eq!(
            segments_of(&written, jpeg::SegmentClass::ExtendedXmp),
            segments_of(&original, jpeg::SegmentClass::ExtendedXmp),
            "{name}"
        );
        // But for the IPTC block, which the keywords make where there is none.
        let order = |bytes: &[u8]| -> Vec<jpeg::SegmentClass> {
            let classes = jpeg::inspect(bytes).segments.into_iter().map(|s| s.class);
            classes.filter(|c| *c != jpeg::SegmentClass::PhotoshopIrb).collect()
        };
        assert_eq!(order(&written), order(&original), "{name}");
        assert_eq!(read_by_oracle(), before, "{name}");
        assert_eq!(
            of_the_extended_part(&native::read(&written).unwrap()),
            of_the_extended_part(&native::read(&original).unwrap()),
            "{name}"
        );
        // Removing the added keyword gives the first packet back. (The digest of the IPTC block that
        // one of the photos has is new.)
        let outcome = lab.tag(&photo, "---delta");
        assert!(committed(&outcome), "{name}: {outcome:?}");
        let returned = std::fs::read(&photo).unwrap();
        for class in [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::ExtendedXmp] {
            assert_eq!(segments_of(&returned, class), segments_of(&original, class), "{name}");
        }
        // Taking the last property out keeps the packet: it names the extended part.
        let outcome = lab.tag(&photo, "");
        assert!(committed(&outcome), "{name}: {outcome:?}");
        let emptied = std::fs::read(&photo).unwrap();
        assert_eq!(segments_of(&emptied, jpeg::SegmentClass::Xmp).len(), 1, "{name}");
        assert_eq!(read_by_oracle(), before, "{name}");
    }
}

/// Refused with the photo untouched: an edit of a property that is in the extended part. One that is
/// in neither goes to the standard packet.
#[test]
fn an_edit_of_a_property_of_the_extended_part_is_refused_and_a_new_one_goes_to_the_packet() {
    if !writes_here() {
        return;
    }
    for (name, _) in COMPLETE {
        let mut lab = Lab::with_backend(Box::new(NativeBackend));
        let field = |id: &str, tag: &str| plan::FieldDefinition {
            id: id.to_string(),
            label: id.to_string(),
            tags: vec![tag.to_string()],
            multiline: false,
            legacy_size: None,
            legacy_db: None,
            flat_field: None,
            provenance: "test".to_string(),
        };
        lab.engine.set_fields(vec![
            field("city", "XMP-photoshop:City"),
            field("title", "XMP-dc:Title"),
            field("country", "XMP-photoshop:Country"),
        ]);
        let photo = lab.photos().join("a.jpg");
        let original = profiles::named(name);
        std::fs::write(&photo, &original).unwrap();
        // The city is shown, with the value of the extended part; the title has no default language
        // and is in the extended part all the same.
        assert_eq!(
            lab.engine.view(&photo).unwrap().field("city").unwrap().value,
            FieldValue::Text("Oslo".to_string())
        );
        for (id, text) in [("city", "Bergen"), ("city", ""), ("title", "A title")] {
            assert_eq!(lab.stage_field(&photo, id, text).staged.len(), 1, "{name} {id}");
            let before = names(&lab.photos());
            let review = lab.engine.review().unwrap();
            let PlanState::Refused(refusal) = &review.plans[0].state else {
                unreachable!("{name} {id}: {:?}", review.plans[0].state)
            };
            assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
            assert!(
                refusal.message.contains("in the extended part of its XMP"),
                "{}",
                refusal.message
            );
            assert_eq!(refused(&lab.write().files[0].1), refusal);
            assert_eq!(names(&lab.photos()), before, "{name} {id}: nothing is created");
            assert_eq!(std::fs::read(&photo).unwrap(), original, "{name} {id}");
            lab.engine.discard(&[staged_id(&lab)]).unwrap();
        }
        lab.stage_field(&photo, "country", "Norway");
        let outcome = lab.write().files.remove(0).1;
        assert!(committed(&outcome), "{name}: {outcome:?}");
        let read = native::read(&std::fs::read(&photo).unwrap()).unwrap();
        let country = read.occurrences.iter().find(|o| o.tag.name == "Country").unwrap();
        assert_eq!(country.path, "JPEG-APP1-XMP", "{name}");
    }
}

/// A part that is not complete: the photo is read-only in the panel, in the review and in the write,
/// and every edit leaves it as it is. (The whole pipeline over the same photos is
/// `unverifiable_files_are_refused_and_stay_untouched`.)
#[test]
fn a_photo_whose_extended_part_is_not_complete_is_read_only() {
    for (name, segments, words) in profiles::incomplete_extended_xmp() {
        let lab = Lab::with_backend(Box::new(NativeBackend));
        let photo = lab.photo(name, segments);
        let original = std::fs::read(&photo).unwrap();
        let refusal = lab.engine.view(&photo).unwrap().read_only.expect(name);
        assert!(refusal.message.contains(words), "{name}: {}", refusal.message);
        // The native backend comes to the same answer with code of its own.
        let said = NativeBackend.capabilities(&original, &Footprint::nothing());
        assert_eq!(said.unwrap_err().code, RefusalCode::UnsupportedProfile, "{name}");
        // What is in no part is unknown, not missing.
        let read = native::read(&original).unwrap();
        assert_eq!(not_decoded(&read).len(), 1, "{name}");
        assert!(of_the_extended_part(&read).is_empty(), "{name}");
        lab.stage(&photo, "+++new");
        assert_eq!(refused(&lab.write().files[0].1).code, RefusalCode::UnsupportedProfile);
        assert_eq!(std::fs::read(&photo).unwrap(), original, "{name}");
    }
    // Complete in its bytes, and not XMP: read-only too.
    let (name, parts) = synth::extended_xmp("<a>not RDF</a>", 60_000).unwrap();
    let segments = [vec![profiles::continued(&name)], parts].concat();
    let lab = Lab::with_backend(Box::new(NativeBackend));
    let photo = lab.photo("a.jpg", segments);
    let original = std::fs::read(&photo).unwrap();
    assert_eq!(jpeg::inspect(&original).refusal(), None, "complete for the inspector");
    let refusal = lab.engine.view(&photo).unwrap().read_only.unwrap();
    assert!(refusal.message.contains("in the extended part"), "{}", refusal.message);
    assert!(
        not_decoded(&native::read(&original).unwrap())[0]
            .1
            .contains("in the extended part")
    );
    lab.stage(&photo, "+++new");
    assert_eq!(refused(&lab.write().files[0].1).code, RefusalCode::UnsupportedProfile);
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    // Without a standard packet, nothing names the extended part. The keywords may be in it, so
    // adding to them is refused when it is staged; replacing them is refused in the write.
    let parts = profiles::with_extended_xmp(profiles::IN_THE_EXTENDED_PART, 900, 400).split_off(1);
    let photo = lab.photo("b.jpg", parts);
    let original = std::fs::read(&photo).unwrap();
    let refusal = lab.engine.view(&photo).unwrap().read_only.unwrap();
    assert!(
        refusal.message.contains("that its XMP packet names"),
        "{}",
        refusal.message
    );
    assert!(lab.stage(&photo, "+++new").staged.is_empty());
    assert_eq!(lab.stage(&photo, "new").staged.len(), 1);
    let outcomes = lab.write().files;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| refused(outcome).code == RefusalCode::UnsupportedProfile)
    );
    assert_eq!(std::fs::read(&photo).unwrap(), original);
}

/// A packet that the edit would make larger than its segment is refused: nothing is moved to or from
/// the extended part.
#[test]
fn a_packet_that_would_not_fit_is_refused_and_nothing_is_moved_to_the_extended_part() {
    let lab = Lab::with_backend(Box::new(NativeBackend)).with_xmp_keywords();
    let photo = lab.photo("a.jpg", {
        let (name, parts) =
            synth::extended_xmp(&synth::xmp_packet(&["x"]).replace("dc:subject", "dc:source"), 60_000).unwrap();
        let mut large = profiles::continued(&name);
        let padding = format!("<!--{}-->", "x".repeat(65_000));
        let at = large.windows(10).position(|w| w == b"</rdf:RDF>").unwrap() + 10;
        large.splice(at..at, padding.bytes());
        let length = (large.len() - 2) as u16;
        large[2..4].copy_from_slice(&length.to_be_bytes());
        [vec![large], parts].concat()
    });
    let original = std::fs::read(&photo).unwrap();
    lab.stage(&photo, &"a very long keyword indeed ".repeat(40));
    let outcome = lab.write().files.remove(0).1;
    assert_eq!(refused(&outcome).code, RefusalCode::InvalidValue);
    assert!(refused(&outcome).message.contains("JPEG segment holds at most"));
    assert_eq!(std::fs::read(&photo).unwrap(), original);
}

#[test]
fn what_is_no_photo_is_refused_with_its_reason() {
    for bytes in [&b""[..], b"\xff", b"not a photo", b"GIF89a", b"\x89PNG\r\n\x1a"] {
        let refusal = native::read(bytes).unwrap_err();
        assert!(
            refusal.message.contains("does not start as a JPEG"),
            "{}",
            refusal.message
        );
    }
    // Every cut of a photo with everything is answered.
    for (_, photo, _) in profiles::understood_trailers() {
        for length in (2..photo.len()).step_by(7) {
            native::read(&photo[..length]).unwrap();
        }
    }
}

/// A resource list that is split over several Photoshop segments is read as the one list that it
/// is (SPEC.md §10.5): cut anywhere, also inside a head or inside the IPTC block. Parts that are
/// not one list are one entry that says so, and the bounds are named.
#[test]
fn a_resource_list_split_over_segments_is_read_as_one_or_named() {
    let block = profiles::iim(&[(2, 0, &[0, 4]), (2, 25, b"river"), (2, 25, b"lake")]);
    let resources: [(u16, &[u8]); 3] = [(0x03ed, b"0123456789abcdef"), (0x0404, &block), (0x0425, &[7; 16])];
    let photo = |segments| profiles::photo(segments);
    let whole = native::read(&photo(profiles::photoshop_split(&resources, &[]))).unwrap();
    assert!(whole.occurrences.iter().any(|o| o.tag.name == "Keywords"));
    let length: usize = resources
        .iter()
        .map(|(id, data)| synth::photoshop_resource(*id, data).unwrap().len())
        .sum();
    // Every cut of the list in two, and some in three.
    for cut in 1..length {
        let split = photo(profiles::photoshop_split(&resources, &[cut]));
        assert_eq!(native::read(&split).unwrap(), whole, "cut at {cut}");
    }
    for cuts in [[1, 2], [5, 30], [40, 41], [length - 1, length - 1]] {
        let split = photo(profiles::photoshop_split(&resources, &cuts));
        assert_eq!(native::read(&split).unwrap(), whole, "cuts at {cuts:?}");
    }
    // Parts that do not make a list: the IPTC block is cut, and the next part starts a list.
    let marks = not_decoded(&native::read(&profiles::named("photoshop-split-misfit")).unwrap());
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0].0, "Photoshop");
    assert!(
        marks[0]
            .1
            .ends_with("its Photoshop data is not a complete list of image resources"),
        "{marks:?}"
    );
    // Two segments of one list, each with an IPTC block: both are read, each by its own group, as the
    // oracle names them (SPEC.md §10.5).
    let twice = native::read(&profiles::named("photoshop-doubled-segment")).unwrap();
    assert!(not_decoded(&twice).is_empty());
    let keywords: Vec<(String, MetadataValue)> = twice
        .occurrences
        .iter()
        .filter(|o| o.tag.name == "Keywords")
        .map(|o| (o.tag.group.clone(), o.value.clone()))
        .collect();
    let list = |item: &str| MetadataValue::OrderedList(vec![item.to_string()]);
    assert_eq!(
        keywords,
        [("IPTC".to_string(), list("one")), ("IPTC2".to_string(), list("two"))]
    );
    // The bounds: the number of segments, and the bytes put together.
    let many = |count: usize| {
        let data = vec![1u8; count * 4 - 12];
        let cuts: Vec<usize> = (1..count).map(|n| n * 4).collect();
        native::read(&photo(profiles::photoshop_split(&[(0x03ed, &data)], &cuts))).unwrap()
    };
    assert!(not_decoded(&many(64)).is_empty());
    let marks = not_decoded(&many(65));
    assert!(
        marks[0].1.ends_with("it has more than 64 Photoshop segments"),
        "{marks:?}"
    );
    let full = MetadataSegment::Photoshop.of_one_segment();
    let large = |count: usize| {
        // A list of an even length: its last segment is not longer than the others.
        let data = vec![1u8; count * full - 12 - (count * full) % 2];
        let cuts: Vec<usize> = (1..count).map(|n| n * full).collect();
        native::read(&photo(profiles::photoshop_split(&[(0x03ed, &data)], &cuts))).unwrap()
    };
    assert!(not_decoded(&large(32)).is_empty());
    let marks = not_decoded(&large(33));
    assert!(marks[0].1.contains("hold more than 2097152 bytes"), "{marks:?}");
}

/// Photoshop segments that another segment or a marker without contents lies between hold each a list of
/// their own, which is how the oracle reads them (SPEC.md §10.5): cut between two resources
/// across it, all of them are read; cut inside one, neither part is a list, and that is said.
#[test]
fn resource_lists_with_another_segment_between_them_are_read_each_on_its_own() {
    let block = profiles::iim(&[(2, 0, &[0, 4]), (2, 25, b"river"), (2, 25, b"lake")]);
    let other: &[u8] = b"0123456789abcdef";
    let resources: [(u16, &[u8]); 4] = [(0x03ed, other), (0x0404, &block), (0x0425, &[7; 16]), (0x0bb7, b"odd")];
    let of_photoshop = |photo: &[u8]| -> Vec<TagOccurrence> {
        let read = native::read(photo).unwrap().occurrences.into_iter();
        read.filter(|o| ["IPTC", "Photoshop"].contains(&o.family0.as_str()) || o.tag.name == "CurrentIPTCDigest")
            .collect()
    };
    let whole = of_photoshop(&profiles::photo(profiles::photoshop_split(&resources, &[])));
    assert_eq!(whole.len(), 6);
    let mut ends = Vec::new();
    let mut length = 0;
    for (id, data) in &resources {
        length += synth::photoshop_resource(*id, data).unwrap().len();
        ends.push(length);
    }
    let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
    let separators = [
        synth::segment(0xfe, b"between").unwrap(),
        synth::segment(0xed, b"Adobe_CM\0\x01").unwrap(),
        b"\xff\x01".to_vec(),
        b"stray\xff\xff\xd3\xff".to_vec(),
        packet,
    ];
    let mut named = 0;
    for (cut, separator) in (1..length).flat_map(|cut| separators.iter().map(move |s| (cut, s))) {
        let mut parts = profiles::photoshop_split(&resources, &[cut]);
        parts.insert(1, separator.clone());
        let photo = profiles::photo(parts);
        let found = of_photoshop(&photo);
        if ends.contains(&cut) {
            assert_eq!(found, whole, "cut at {cut}");
            continue;
        }
        let marks = not_decoded(&native::read(&photo).unwrap());
        assert_eq!(marks.len(), 1, "{cut}: {marks:?}");
        let why = "its Photoshop data is not a complete list of image resources";
        assert!(marks[0].0 == "Photoshop" && marks[0].1.ends_with(why), "{marks:?}");
        // No tag of a part is given as if it were all that there is.
        assert_eq!(found.len(), 1, "cut at {cut}: {found:?}");
        assert!(jpeg::inspect(&photo).refusal().is_some(), "cut at {cut}");
        named += 1;
    }
    assert!(named > 300, "{named}");
    // Two lists, the first without its padding, which directly behind each other are none.
    let unpadded = profiles::photoshop_unpadded();
    let mut apart = unpadded.clone();
    apart.insert(1, separators[0].clone());
    assert_eq!(of_photoshop(&profiles::photo(apart)).len(), 3);
    let marks = not_decoded(&native::read(&profiles::photo(unpadded)).unwrap());
    assert_eq!(marks.len(), 1, "{marks:?}");
    // Two blocks in two lists are read as two in one are.
    let twice = vec![iptc(&["one"]), separators[0].clone(), iptc(&["two"])];
    let read = native::read(&profiles::photo(twice)).unwrap();
    assert!(not_decoded(&read).is_empty());
    let groups: Vec<&str> = read
        .occurrences
        .iter()
        .filter(|o| o.tag.name == "Keywords")
        .map(|o| o.tag.group.as_str())
        .collect();
    assert_eq!(groups, ["IPTC", "IPTC2"]);
    // The bounds are those of all lists together.
    let many = |count: usize| {
        let list = profiles::photoshop_split(&[(0x03ed, other)], &[]).remove(0);
        native::read(&profiles::photo(vec![[&list[..], b"\xff\x01"].concat(); count])).unwrap()
    };
    assert!(not_decoded(&many(64)).is_empty());
    let marks = not_decoded(&many(65));
    assert!(
        marks[0].1.ends_with("it has more than 64 Photoshop segments"),
        "{marks:?}"
    );
}

#[test]
fn a_photo_over_the_bounds_is_not_read_and_not_written() {
    // More segments than any photo has.
    let mut many = vec![0xff, 0xd8];
    for _ in 0..20_001 {
        many.extend([0xff, 0xe9, 0, 2]);
    }
    let plain = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    many.extend(&plain[2..]);
    let within = [&many[..2], &many[2 + 4 * 1000..]].concat();
    assert!(native::read(&within).is_ok());
    for refusal in [
        native::read(&many).unwrap_err(),
        NativeBackend.capabilities(&many, &Footprint::nothing()).unwrap_err(),
    ] {
        assert!(
            refusal.message.contains("more than 20000 segments"),
            "{}",
            refusal.message
        );
    }
    // More packets than are read: the first ones are, and the others are named.
    let packets = synth::jpeg(&spec_with(vec![xmp(&["river"]); 12], vec![])).unwrap();
    let read = native::read(&packets).unwrap();
    assert_eq!(read.occurrences.iter().filter(|o| o.tag.name == "Subject").count(), 8);
    let marks = not_decoded(&read);
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert!(marks[0].1.ends_with("it has more than 8 XMP segments"), "{marks:?}");
    // Behind the scan too.
    let end = plain.len() - 2;
    let behind = [&plain[..end], &many[2..2 + 4 * 20_001], &plain[end..]].concat();
    assert!(native::read(&behind).is_err());
    // A file over the limit is not read into memory: this one has no bytes of its own.
    let dir = tempfile::tempdir().unwrap();
    let huge = dir.path().join("huge.jpg");
    std::fs::write(&huge, &plain).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&huge).unwrap();
    file.set_len(LARGEST_PHOTO + 1).unwrap();
    let error = Reading::of(&huge).unwrap_err();
    assert!(error.message.contains("larger than 512 MiB"), "{}", error.message);
    let error = commit::examine(&NativeBackend, &huge).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    // One byte less is not over it.
    file.set_len(LARGEST_PHOTO).unwrap();
    let (bytes, _) = commit::read_photo(&huge).unwrap();
    assert_eq!(bytes.len() as u64, LARGEST_PHOTO);
}

/// The tag holds the planned value already, in a form that the field does not show as its value. The
/// new file would be the photo byte for byte: nothing is written, and nothing needs recovery.
#[test]
fn an_edit_that_changes_no_byte_replaces_nothing() {
    if !writes_here() {
        return;
    }
    let packet = synth::xmp_packet(&["river"])
        .replace(
            "<rdf:Description ",
            "<rdf:Description xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' ",
        )
        .replace(
            "</rdf:Description>",
            "<photoshop:City><rdf:Bag><rdf:li>Oslo</rdf:li></rdf:Bag></photoshop:City></rdf:Description>",
        );
    let mut lab = Lab::with_backend(Box::new(NativeBackend));
    lab.engine.set_fields(vec![plan::FieldDefinition {
        id: "city".to_string(),
        label: "City".to_string(),
        tags: vec!["XMP:XMP-photoshop:City".to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "test".to_string(),
    }]);
    let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&packet).unwrap()]);
    let before = std::fs::read(&photo).unwrap();
    let staged = lab.stage_field(&photo, "city", "Oslo");
    assert_eq!(staged.staged.len(), 1, "{:?}", staged.not_staged);
    let outcome = lab.write().files.remove(0).1;
    assert_eq!(outcome, FileOutcome::NoOp);
    assert_eq!(std::fs::read(&photo).unwrap(), before);
}

/// The bytes of the reading are what is read: the file itself is not opened again.
#[test]
fn a_photo_is_read_from_one_reading_of_its_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    let first = synth::jpeg(&spec_with(vec![xmp(&["river"])], vec![])).unwrap();
    std::fs::write(&path, &first).unwrap();
    let reading = Reading::of(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let read = NativeBackend.read(&reading).unwrap();
    assert_eq!(read, native::read(&first).unwrap());
    assert_eq!(reading.structure.jpeg(), Some(&jpeg::inspect(&first)));
}

// ---------------------------------------------------------------------------------------------
// What can be written is known before

/// The plan of one entry of one field, as `NativeBackend` reads the photo.
fn plan_of(lab: &Lab, photo: &Path, field: &str, text: &str) -> plan::Plan {
    let facts = commit::examine(lab.engine.backend(), photo).unwrap();
    let field = lab.engine.fields().iter().find(|f| f.id == field).unwrap();
    let operation = PlannedOperation {
        id: "1".to_string(),
        field_id: field.id.clone(),
        field_fingerprint: field.fingerprint(),
        action: plan::parse_entry(text, field.kind()).unwrap(),
    };
    plan::plan_for(&facts, lab.engine.fields(), &[operation])
}

/// The native backend, which says of every photo that it can write nothing in it. Test code only.
struct NothingHere;

impl MetadataBackend for NothingHere {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        NativeBackend.read(reading)
    }

    fn capabilities(&self, _: &[u8], _: &Footprint) -> std::result::Result<(), Refusal> {
        Err(Refusal::new(
            RefusalCode::UnsupportedProfile,
            "nothing can be written here",
        ))
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        NativeBackend.prepare(request)
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        NativeBackend.diagnostics()
    }
}

#[test]
fn a_refusal_of_the_writer_is_known_before_anything_is_created() {
    // A second start of the image in front of the packet, whatever the edit is. (The inspector refuses
    // such a photo too, and says so first.)
    let plain = synth::jpeg(&spec_with(vec![xmp(&["river"])], vec![])).unwrap();
    let packet_at = plain.windows(2).position(|w| w == [0xff, 0xe1]).unwrap();
    let with = |run: &[u8]| [&plain[..packet_at], run, &plain[packet_at..]].concat();
    let refusal = NativeBackend
        .capabilities(&with(b"\xff\xd8"), &Footprint::nothing())
        .unwrap_err();
    assert!(
        refusal.message.contains("a second start-of-image marker"),
        "{}",
        refusal.message
    );
    for sound in [plain.clone(), with(b"\xff"), with(b"stray"), with(b"\xff\x01")] {
        assert_eq!(NativeBackend.capabilities(&sound, &Footprint::nothing()), Ok(()));
    }
    // The packet is the first segment, and bytes that are no segment follow it: without it, they would
    // be at the start of the file.
    let stray_behind_the_first = synth::jpeg(&synth::JpegSpec {
        jfif: false,
        ..spec_with(vec![[xmp(&["river"]), b"stray".to_vec()].concat()], vec![])
    })
    .unwrap();

    let qualified = profiles::named("xmp-qualifiers");
    let two_resources = profiles::named("xmp-about-two-resources");
    let large = {
        let padding = "x".repeat(65_000);
        let packet = synth::xmp_packet(&["river"]).replace("</rdf:RDF>", &format!("</rdf:RDF><!--{padding}-->"));
        synth::jpeg(&spec_with(vec![synth::xmp_segment(&packet).unwrap()], vec![])).unwrap()
    };
    let long = "a very long keyword indeed ".repeat(40);
    type Case<'a> = (&'a str, Box<dyn MetadataBackend>, &'a [u8], &'a str, &'a str, bool);
    let cases: [Case<'_>; 5] = [
        (
            "bytes at the start of the file",
            Box::new(NativeBackend),
            &stray_behind_the_first,
            "",
            "the segment at the start of the file",
            false,
        ),
        (
            "two resources in one packet",
            Box::new(NativeBackend),
            &two_resources,
            "+++new",
            "different rdf:about values",
            false,
        ),
        (
            "nothing of the photo",
            Box::new(NothingHere),
            &plain,
            "+++new",
            "nothing can be written here",
            true,
        ),
        (
            "a qualifier that would be lost",
            Box::new(NativeBackend),
            &qualified,
            "two",
            "qualifiers",
            false,
        ),
        (
            "too large",
            Box::new(NativeBackend),
            &large,
            &long,
            "JPEG segment holds at most",
            false,
        ),
    ];
    for (what, backend, photo, text, words, whole_photo) in cases {
        let lab = Lab::with_backend(backend).with_xmp_keywords();
        let path = lab.photos().join("a.jpg");
        std::fs::write(&path, photo).unwrap();
        // In the panel, where no edit is possible at all.
        let shown = lab.engine.view(&path).unwrap().read_only;
        assert_eq!(shown.is_some(), whole_photo, "{what}: {shown:?}");
        if let Some(shown) = shown {
            assert!(shown.message.contains(words), "{what}: {}", shown.message);
        }
        // In the review, and in the write; and nothing is created for it.
        assert_eq!(lab.stage(&path, text).staged.len(), 1, "{what}");
        let before = names(&lab.photos());
        let review = lab.engine.review().unwrap();
        let PlanState::Refused(refusal) = &review.plans[0].state else {
            unreachable!("{what}: {:?}", review.plans[0].state)
        };
        assert!(refusal.message.contains(words), "{what}: {}", refusal.message);
        assert_eq!(refused(&lab.write().files[0].1), refusal, "{what}");
        assert_eq!(names(&lab.photos()), before, "{what}");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{what}");
        assert_eq!(std::fs::read(&path).unwrap(), photo, "{what}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{what}: the intent is kept");
    }
}

/// `capabilities` says what `prepare` does, on every profile and every edit: a footprint that it
/// lets through is prepared, and one that it refuses is refused with the same words.
#[test]
fn the_capabilities_are_what_the_preparation_does() {
    let lab = Lab::with_backend(Box::new(NativeBackend));
    let staging = lab.photos().join("staging");
    std::fs::create_dir(&staging).unwrap();
    let (mut prepared, mut refusals) = (0, 0);
    for profile in profiles::all().into_iter().chain(profiles::unsteady()) {
        let path = lab
            .photos()
            .join(format!("{}.jpg", profile.name.trim_end_matches(".jpg")));
        std::fs::write(&path, &profile.bytes).unwrap();
        let Ok(reading) = Reading::of(&path) else { continue };
        for (field, text) in [
            ("keywords", "+++delta"),
            ("keywords", ""),
            ("title", "A title"),
            ("city", ""),
        ] {
            let plan = plan_of(&lab, &path, field, text);
            let output_name = format!("{prepared}-{refusals}.jpg");
            let request = PrepareRequest {
                source: &path,
                source_sha256: &reading.sha256,
                source_bytes: None,
                staging: "staging",
                output_name: &output_name,
                footprint: &plan.footprint,
            };
            let said = NativeBackend.capabilities(&reading.bytes, &plan.footprint);
            match (said, NativeBackend.prepare(&request)) {
                (Ok(()), Ok(())) => {
                    prepared += 1;
                    // Nothing but the two segments, and where nothing is planned not a byte.
                    if plan.footprint.effects.is_empty() {
                        assert_eq!(std::fs::read(request.output()).unwrap(), reading.bytes);
                    }
                }
                (Err(refusal), Err(error)) => {
                    refusals += 1;
                    assert_eq!(refusal.message, error.message, "{}", profile.name);
                    assert!(!request.output().exists());
                }
                (said, done) => unreachable!("{}: said {said:?}, done {done:?}", profile.name),
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), profile.bytes);
    }
    assert!(prepared > 150 && refusals > 10, "{prepared} {refusals}");
}

// ---------------------------------------------------------------------------------------------
// Preparing

#[test]
fn a_preparation_creates_the_new_file_and_nothing_else_and_never_over_another() {
    let lab = Lab::with_backend(Box::new(NativeBackend));
    let photo = lab.photo("a.jpg", vec![xmp(&["river"]), iptc(&["river"])]);
    let original = std::fs::read(&photo).unwrap();
    let plan = plan_of(&lab, &photo, "keywords", "+++delta");
    std::fs::create_dir_all(lab.photos().join("one").join("two")).unwrap();
    let before = names(&lab.photos());
    let sha256 = plan.source.sha256.clone();
    let request = PrepareRequest {
        source: &photo,
        source_sha256: &sha256,
        source_bytes: None,
        staging: "one/two",
        output_name: "prepared.jpg",
        footprint: &plan.footprint,
    };
    NativeBackend.prepare(&request).unwrap();
    let output = lab.photos().join("one").join("two").join("prepared.jpg");
    let mut expected = before.clone();
    expected.push(output.clone());
    expected.sort();
    assert_eq!(names(&lab.photos()), expected);
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    let prepared = std::fs::read(&output).unwrap();
    assert_ne!(prepared, original);

    // A file that is there already stays: the name is an error, as any failure of the disk is.
    let error = NativeBackend.prepare(&request).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Io);
    assert_eq!(std::fs::read(&output).unwrap(), prepared);
    std::fs::write(&output, b"somebody else's").unwrap();
    NativeBackend.prepare(&request).unwrap_err();
    assert_eq!(std::fs::read(&output).unwrap(), b"somebody else's");

    // Another revision than the one that was planned for, and a folder that is not there.
    for (source_sha256, staging) in [("0".repeat(64), "one"), (sha256.clone(), "three")] {
        let request = PrepareRequest {
            source_sha256: &source_sha256,
            staging,
            ..request
        };
        let error = NativeBackend.prepare(&request).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Io, "{}", error.message);
        assert_eq!(names(&lab.photos()), expected);
    }
    assert_eq!(std::fs::read(&photo).unwrap(), original);
}

/// A photo that is saved by another program between the plan and the preparation is a conflict,
/// and nothing is prepared from the other content.
#[test]
fn a_photo_that_changes_before_it_is_prepared_is_a_conflict() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::with_backend(Box::new(NativeBackend));
    let photo = lab.photo("a.jpg", vec![xmp(&["river"])]);
    lab.stage(&photo, "+++delta");
    let theirs = synth::jpeg(&spec_with(vec![xmp(&["theirs"])], vec![])).unwrap();
    let (path, bytes) = (photo.clone(), theirs.clone());
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == commit::Step::Recorded {
            std::fs::write(&path, &bytes).unwrap();
        }
        Ok(())
    })));
    let outcome = lab.write().files.remove(0).1;
    assert!(
        matches!(&outcome, FileOutcome::Conflict(c) if c.code == fasttagger_core::model::ConflictCode::SourceChanged),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&photo).unwrap(), theirs);
}

/// The toolkit note of another program's packet stays, and only a new packet has FastTagger's
/// (SPEC.md §10.6); the review says which of the two it will be.
#[test]
fn a_packet_is_signed_only_when_it_is_new_and_the_review_says_so() {
    if !writes_here() {
        return;
    }
    let toolkit = |photo: &Path| {
        let read = native::read(&std::fs::read(photo).unwrap()).unwrap();
        let note = read.occurrences.into_iter().find(|o| o.tag.name == "XMPToolkit");
        note.map(|o| o.value)
    };
    let signed = synth::xmp_packet(&["river"]).replace("<x:xmpmeta", "<x:xmpmeta x:xmptk='Some toolkit'");
    let theirs = Some(MetadataValue::Scalar("Some toolkit".to_string()));
    let ours = Some(MetadataValue::Scalar(fasttagger_core::xmp::TOOLKIT.to_string()));
    let created = "An XMP packet is created, with FastTagger's toolkit note.";
    let removed = "The XMP packet is removed when nothing is left in it.";
    for (name, segments, text, says, then) in [
        ("new.jpg", vec![], "delta", Some(created), ours),
        (
            "kept.jpg",
            vec![synth::xmp_segment(&signed).unwrap()],
            "+++delta",
            None,
            theirs.clone(),
        ),
        ("unsigned.jpg", vec![xmp(&["river"])], "+++delta", None, None),
        (
            "emptied.jpg",
            vec![synth::xmp_segment(&signed).unwrap()],
            "",
            Some(removed),
            None,
        ),
    ] {
        let lab = Lab::with_backend(Box::new(NativeBackend)).with_xmp_keywords();
        let photo = lab.photo(name, segments);
        lab.stage(&photo, text);
        let notes = lab.engine.review().unwrap().plans[0].footprint.side_effects.clone();
        assert_eq!(
            notes,
            says.map(str::to_string).into_iter().collect::<Vec<_>>(),
            "{name}"
        );
        let outcome = lab.write().files.remove(0).1;
        assert!(committed(&outcome), "{name}: {outcome:?}");
        assert_eq!(toolkit(&photo), then, "{name}");
    }
}

/// Packets in which every description is an empty-element tag and says what it is about: each XMP
/// tag is set and taken out again, through the whole transaction. The packet keeps its descriptions,
/// about the same as before, and gets no other one. (The comparison with the oracle over the same
/// photos is in `shadow.rs`.)
#[test]
fn every_xmp_tag_is_written_into_descriptions_that_are_empty_element_tags() {
    if !writes_here() {
        return;
    }
    let tags = || plan::PHYSICAL_TAGS.iter().filter(|tag| tag.family0 == "XMP");
    let mut lab = Lab::with_backend(Box::new(NativeBackend));
    let field = |tag: &plan::PhysicalTag| plan::FieldDefinition {
        id: tag.name.to_string(),
        label: tag.name.to_string(),
        tags: vec![tag.id().to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "test".to_string(),
    };
    lab.engine.set_fields(tags().map(field).collect());
    let starts_of_descriptions = |bytes: &[u8]| -> Vec<String> {
        let segment = segments_of(bytes, jpeg::SegmentClass::Xmp).remove(0);
        let text = String::from_utf8(segment[4..].to_vec()).unwrap();
        let (_, descriptions) = text.split_once("<rdf:Description").unwrap();
        let starts = descriptions.split("<rdf:Description").map(|description| {
            let start = description.split_once('>').unwrap().0;
            start.trim_end_matches('/').to_string()
        });
        starts.collect()
    };
    let abouts = |bytes: &[u8]| -> Vec<MetadataValue> {
        let about = fasttagger_core::model::TagId::new("XMP-rdf", "About");
        let read = native::read(bytes).unwrap();
        read.all(&about).map(|o| o.value.clone()).collect()
    };
    for (name, descriptions) in [("xmp-about-attributes", 1), ("xmp-about-attributes-twice", 2)] {
        let original = profiles::named(name);
        let one = MetadataValue::Scalar("uuid:one".to_string());
        assert_eq!(abouts(&original), vec![one; descriptions], "{name}");
        let before = starts_of_descriptions(&original);
        assert_eq!(before.len(), descriptions, "{name}");
        for tag in tags() {
            let case = format!("{name}, {}", tag.name);
            let photo = lab.photos().join(format!("{name}-{}.jpg", tag.name));
            std::fs::write(&photo, &original).unwrap();
            let is_there = !lab.field(&photo, tag.name).is_empty();
            let text = tag.allowed.last().copied().unwrap_or("Blåbær ☃");
            for (text, is_removed) in [(text, false), ("", true)] {
                let staged = lab.stage_field(&photo, tag.name, text);
                assert_eq!(staged.staged.len(), 1, "{case}: {:?}", staged.not_staged);
                let outcome = lab.write().files.remove(0).1;
                assert!(committed(&outcome), "{case}: {outcome:?}");
                assert!(lab.field(&photo, tag.name).starts_with(text), "{case}");
                assert_eq!(lab.field(&photo, tag.name).is_empty(), is_removed, "{case}");
                let written = std::fs::read(&photo).unwrap();
                assert_eq!(abouts(&written), abouts(&original), "{case}");
                // A value that was an attribute is changed where it stands, and goes from there.
                if !is_there {
                    assert_eq!(starts_of_descriptions(&written), before, "{case}");
                }
                assert_eq!(starts_of_descriptions(&written).len(), descriptions, "{case}");
            }
        }
    }
}

/// A packet with these properties. Those that stay in every test below are behind them: one that is
/// called as the language of a keyword would be, and another.
fn packet_with(properties: &str) -> String {
    format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
         <x:xmpmeta xmlns:x='adobe:ns:meta/'>\n\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n\
         <rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' \
         xmlns:photoshop='http://ns.adobe.com/photoshop/1.0/' xmlns:xmp='http://ns.adobe.com/xap/1.0/'>\
         {properties}<dc:subjectLang>de</dc:subjectLang><dc:format>image/jpeg</dc:format></rdf:Description>\n\
         </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end='w'?>"
    )
}

/// The native backend with the default fields, and one for the rating.
fn lab_with_rating(backend: Box<dyn MetadataBackend>) -> Lab {
    let mut lab = Lab::with_backend(backend);
    let mut fields = plan::default_fields();
    let rating = plan::FieldDefinition {
        id: "rating".to_string(),
        label: "Rating".to_string(),
        tags: vec!["XMP:XMP-xmp:Rating".to_string()],
        ..fields[0].clone()
    };
    fields.push(rating);
    lab.engine.set_fields(fields);
    lab
}

/// SPEC.md §9.3, §10.6: a value with a language or a type is removed, replaced, cleared
/// and put into another order, in a list and as a text, through the whole transaction. The language
/// and the type go where the value goes, and nothing else of the packet changes.
#[test]
fn a_value_with_a_language_or_a_type_is_taken_out_replaced_and_moved() {
    if !writes_here() {
        return;
    }
    let subject = |items: &str| format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>");
    let (de, integer) = (
        "xml:lang='de'",
        "rdf:datatype='http://www.w3.org/2001/XMLSchema#integer'",
    );
    let mut cases: Vec<(&str, String, &str, String)> = Vec::new();
    for note in [de, integer, "xml:lang='de' rdf:datatype='urn:t'"] {
        let river = format!("<rdf:li {note}>river</rdf:li>");
        let two = "<rdf:li>two</rdf:li>";
        let see = format!("<rdf:li {note}>see</rdf:li>");
        let keywords = format!("{river}{two}{see}");
        for (entry, then) in [
            ("---river", format!("{two}{see}")),
            ("---river; see", two.to_string()),
            ("---two", format!("{river}{see}")),
            ("+++Oslo", format!("{keywords}<rdf:li>Oslo</rdf:li>")),
            ("Oslo", "<rdf:li>Oslo</rdf:li>".to_string()),
            ("Oslo; see", format!("<rdf:li>Oslo</rdf:li>{see}")),
            ("see; two; river", format!("{see}{two}{river}")),
            ("two; river; Oslo", format!("{two}{river}<rdf:li>Oslo</rdf:li>")),
        ] {
            cases.push(("keywords", subject(&keywords), entry, subject(&then)));
        }
        cases.push(("keywords", subject(&keywords), "", String::new()));
        // Repeats go with the first removal, as the rule of the field is (SPEC.md §3.6: MWG-linked dedupe).
        let repeated = subject(&format!("<rdf:li>river</rdf:li>{river}{two}"));
        cases.push(("keywords", repeated, "---two", subject("<rdf:li>river</rdf:li>")));
        // Of the list as a whole, and of a text where a list belongs.
        let of_all = |items: &str| format!("<dc:subject {note}><rdf:Bag>{items}</rdf:Bag></dc:subject>");
        cases.push((
            "keywords",
            of_all(&keywords),
            "---river",
            of_all(&format!("{two}{see}")),
        ));
        cases.push(("keywords", of_all(&keywords), "", String::new()));
        let text = format!("<dc:subject {note}>river</dc:subject>");
        cases.push(("keywords", text.clone(), "---river", String::new()));
        cases.push(("keywords", text, "", String::new()));
        // A text; also as the one item of a list, and as one of several.
        let city = |name: &str| format!("<photoshop:City {note}>{name}</photoshop:City>");
        cases.push(("city", city("Oslo"), "Bergen", city("Bergen")));
        cases.push(("city", city("Oslo"), "---Oslo", String::new()));
        cases.push(("city", city("Oslo"), "", String::new()));
        let one =
            |name: &str| format!("<photoshop:City><rdf:Bag><rdf:li {note}>{name}</rdf:li></rdf:Bag></photoshop:City>");
        cases.push(("city", one("Oslo"), "Bergen", one("Bergen")));
        cases.push(("city", one("Oslo"), "", String::new()));
        let several = format!(
            "<photoshop:City><rdf:Seq><rdf:li {note}>Oslo</rdf:li><rdf:li>Moss</rdf:li></rdf:Seq></photoshop:City>"
        );
        let only = |item: &str| format!("<photoshop:City><rdf:Seq>{item}</rdf:Seq></photoshop:City>");
        cases.push(("city", several.clone(), "Bergen", only("<rdf:li>Bergen</rdf:li>")));
        cases.push(("city", several.clone(), "Moss", only("<rdf:li>Moss</rdf:li>")));
        cases.push(("city", several, "", String::new()));
        let rating = |stars: &str| format!("<xmp:Rating {note}>{stars}</xmp:Rating>");
        cases.push(("rating", rating("3"), "4", rating("4")));
        cases.push(("rating", rating("3"), "", String::new()));
        // Another list, where the order is that of the authors.
        let creator = |items: &str| format!("<dc:creator><rdf:Seq>{items}</rdf:Seq></dc:creator>");
        let me = format!("<rdf:li {note}>me</rdf:li>");
        let you = "<rdf:li>you</rdf:li>";
        cases.push((
            "creator",
            creator(&format!("{me}{you}")),
            "you; me",
            creator(&format!("{you}{me}")),
        ));
        cases.push(("creator", creator(&format!("{me}{you}")), "---me", creator(you)));
    }
    // The type of one of the alternatives of a text, and of all of them.
    let alternative = |language: &str, text: &str| {
        format!("<rdf:li xml:lang='{language}' rdf:datatype='urn:{language}'>{text}</rdf:li>")
    };
    let title = |items: &str| format!("<dc:title rdf:datatype='urn:all'><rdf:Alt>{items}</rdf:Alt></dc:title>");
    let (default, german) = (alternative("x-default", "T"), alternative("de", "D"));
    let both = title(&format!("{default}{german}"));
    let new = alternative("x-default", "N");
    cases.push(("title", both.clone(), "N", title(&format!("{new}{german}"))));
    cases.push(("title", both, "", title(&german)));
    cases.push(("title", title(&default), "", String::new()));
    let added = "<rdf:li xml:lang=\"x-default\">N</rdf:li>";
    cases.push(("title", title(&german), "N", title(&format!("{added}{german}"))));
    let plain = |text: &str| format!("<dc:title rdf:datatype='urn:t'>{text}</dc:title>");
    cases.push(("title", plain("T"), "N", plain("N")));
    cases.push(("title", plain("T"), "", String::new()));

    for (field, before, entry, then) in &cases {
        let lab = lab_with_rating(Box::new(NativeBackend));
        let source = packet_with(before);
        let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
        let original = std::fs::read(&photo).unwrap();
        assert_eq!(
            lab.stage_field(&photo, field, entry).staged.len(),
            1,
            "{before} {entry}"
        );
        // The review says it where a language or a type goes: one of those of the edited tag.
        let review = lab.engine.review().unwrap();
        let says = review.plans[0].footprint.side_effects.iter().any(|note| {
            note.starts_with(
                "The language or the type that the XMP packet gives for a removed value goes with it (XMP-",
            )
        });
        let notes = |text: &str| text.matches("xml:lang=").count() + text.matches("rdf:datatype=").count();
        // (The language of an alternative is no tag of its own, and the one that is added is new.)
        let alternatives =
            |text: &str| text.matches("<rdf:li xml:lang='x-default'").count() + text.matches(added).count();
        let goes = notes(before) - alternatives(before) > notes(then) - alternatives(then);
        assert_eq!(
            says, goes,
            "{before} {entry}: {:?}",
            review.plans[0].footprint.side_effects
        );
        let outcome = lab.write().files.remove(0).1;
        assert!(committed(&outcome), "{before} {entry}: {outcome:?}");
        let written = std::fs::read(&photo).unwrap();
        let packet = segments_of(&written, jpeg::SegmentClass::Xmp);
        let expected = synth::xmp_segment(&packet_with(then)).unwrap();
        assert!(
            packet == [expected],
            "{before} {entry}: {}",
            String::from_utf8_lossy(&packet.concat())
        );
        // And back: the first bytes.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
        assert!(std::fs::read(&photo).unwrap() == original, "{before} {entry}");
    }
    assert!(cases.len() > 80, "{}", cases.len());
}

/// What cannot be taken out of its place is refused in the plan, with its reason, and nothing is
/// prepared for it.
#[test]
fn a_value_with_a_language_that_cannot_be_edited_is_refused_in_the_plan() {
    for (field, properties, entry, words) in [
        (
            "keywords",
            "<dc:subject xml:lang='de'>river</dc:subject>",
            "+++Oslo",
            "in a form that FastTagger does not change",
        ),
        (
            "keywords",
            "<dc:subject><rdf:Bag><rdf:li xml:lang='de' rdf:value='river' dc:source='map'/></rdf:Bag></dc:subject>",
            "---river",
            "qualifiers",
        ),
        (
            "title",
            "<dc:title xml:lang='de' rdf:datatype='urn:t'>D</dc:title>",
            "N",
            "in a form that FastTagger does not change",
        ),
    ] {
        let lab = Lab::with_backend(Box::new(NativeBackend));
        let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&packet_with(properties)).unwrap()]);
        let original = std::fs::read(&photo).unwrap();
        assert_eq!(lab.stage_field(&photo, field, entry).staged.len(), 1);
        let review = lab.engine.review().unwrap();
        let PlanState::Refused(refusal) = &review.plans[0].state else {
            unreachable!("{properties}: {:?}", review.plans[0].state)
        };
        assert!(refusal.message.contains(words), "{properties}: {}", refusal.message);
        assert_eq!(refused(&lab.write().files[0].1), refusal);
        assert!(lab.engine.store().open_transactions().unwrap().is_empty());
        assert_eq!(std::fs::read(&photo).unwrap(), original);
    }
}

/// The native backend, which then changes something in the packet of the prepared file. With
/// `whole_packets`, it says of itself that it rewrites whole packets, so that the inside of the
/// packet is not compared. Test code only.
struct NoteChanger {
    from: &'static str,
    to: &'static str,
    whole_packets: bool,
}

impl MetadataBackend for NoteChanger {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        NativeBackend.read(reading)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        NativeBackend.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        NativeBackend.prepare(request)?;
        let prepared = std::fs::read(request.output()).unwrap();
        let container = native::Container::parse(&prepared).unwrap();
        let packet = container.content(MetadataSegment::Xmp).unwrap().unwrap();
        let packet = std::str::from_utf8(&packet).unwrap();
        assert_eq!(packet.matches(self.from).count(), 1, "{} in {packet}", self.from);
        let packet = packet.replacen(self.from, self.to, 1);
        let edits = native::Edits {
            xmp: native::Edit::Set(packet.as_bytes()),
            ..native::Edits::default()
        };
        std::fs::write(request.output(), container.with(&edits).unwrap()).unwrap();
        Ok(())
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        self.whole_packets.then(|| fasttagger_core::xmp::TOOLKIT.to_string())
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        NativeBackend.diagnostics()
    }
}

/// The controls of the test above: whatever else happens to a language or a type, the photo is not
/// touched. The tags say it and not only the comparison inside of the packet.
#[test]
fn a_language_or_a_type_that_does_not_go_with_its_value_never_reaches_the_photo() {
    if !writes_here() {
        return;
    }
    const SOURCE: &str = "<dc:subject><rdf:Bag><rdf:li xml:lang='de'>river</rdf:li><rdf:li>two</rdf:li>\
        <rdf:li rdf:datatype='urn:t'>see</rdf:li></rdf:Bag></dc:subject>\
        <dc:creator><rdf:Seq><rdf:li xml:lang='nb'>me</rdf:li></rdf:Seq></dc:creator>";
    const LANG: &str = "the tag XMP:XMP-dc:SubjectLang changed outside the edit";
    const TYPE: &str = "the tag XMP:XMP-dc:SubjectDatatype changed outside the edit";
    const CREATOR: &str = "the tag XMP:XMP-dc:CreatorLang changed outside the edit";
    let see = "<rdf:li rdf:datatype='urn:t'>see</rdf:li>";
    let cases: [(&str, &str, &'static str, &'static str, &str); 14] = [
        // Gone, although its value stays.
        ("is lost", "---river", see, "<rdf:li>see</rdf:li>", TYPE),
        (
            "is lost where another value is added",
            "+++Oslo",
            "<rdf:li xml:lang='de'>river</rdf:li>",
            "<rdf:li>river</rdf:li>",
            LANG,
        ),
        (
            "is lost where its value gets another place",
            "two; see; river",
            "<rdf:li xml:lang='de'>river</rdf:li>",
            "<rdf:li>river</rdf:li>",
            LANG,
        ),
        // New, or with another value.
        (
            "is new",
            "---river",
            "<rdf:li>two</rdf:li>",
            "<rdf:li xml:lang='de'>two</rdf:li>",
            LANG,
        ),
        (
            "is another",
            "+++Oslo",
            "<rdf:li xml:lang='de'>river</rdf:li>",
            "<rdf:li xml:lang='da'>river</rdf:li>",
            LANG,
        ),
        (
            "is of the new value",
            "+++Oslo",
            "<rdf:li>Oslo</rdf:li>",
            "<rdf:li xml:lang='de'>Oslo</rdf:li>",
            LANG,
        ),
        (
            "is of all values",
            "---river",
            "<dc:subject>",
            "<dc:subject xml:lang='de'>",
            LANG,
        ),
        (
            "changes places",
            "+++Oslo",
            "<rdf:li xml:lang='de'>river</rdf:li><rdf:li>two</rdf:li>",
            "<rdf:li>river</rdf:li><rdf:li xml:lang='de'>two</rdf:li>",
            LANG,
        ),
        // The note of another value, which the edit is not about.
        (
            "of another tag is lost",
            "---river",
            "<rdf:li xml:lang='nb'>me</rdf:li>",
            "<rdf:li>me</rdf:li>",
            CREATOR,
        ),
        // A property with the name is no note: it is not what goes, and not what stays.
        (
            "the property goes",
            "---river",
            "<dc:subjectLang>de</dc:subjectLang>",
            "",
            LANG,
        ),
        (
            "the property is another",
            "---river",
            "<dc:subjectLang>de</dc:subjectLang>",
            "<dc:subjectLang>da</dc:subjectLang>",
            LANG,
        ),
        (
            "a property comes for the note",
            "---river; see",
            "<dc:format>",
            "<dc:subjectDatatype>urn:t</dc:subjectDatatype><dc:format>",
            TYPE,
        ),
        (
            "the note comes back as the property",
            "---river",
            see,
            "<rdf:li>see</rdf:li></rdf:Bag></dc:subject><dc:subjectDatatype>urn:t</dc:subjectDatatype><dc:subject><rdf:Bag>",
            TYPE,
        ),
        (
            "a property becomes a note",
            "---river",
            "<dc:subject><rdf:Bag><rdf:li>two</rdf:li>",
            "<dc:subject><rdf:Bag><rdf:li xml:lang='de'>two</rdf:li>",
            LANG,
        ),
    ];
    for (what, entry, from, to, words) in cases {
        for whole_packets in [false, true] {
            let backend = NoteChanger {
                from,
                to,
                whole_packets,
            };
            let lab = Lab::with_backend(Box::new(backend));
            // The note of the packet's toolkit is FastTagger's: a writer that says it rewrites whole
            // packets signs them.
            let source = packet_with(SOURCE).replace(
                "xmlns:x='adobe:ns:meta/'",
                &format!("xmlns:x='adobe:ns:meta/' x:xmptk='{}'", fasttagger_core::xmp::TOOLKIT),
            );
            let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
            let original = std::fs::read(&photo).unwrap();
            let outcome = lab.tag(&photo, entry);
            let refusal = refused(&outcome);
            assert_eq!(refusal.code, RefusalCode::VerificationFailed, "{what}");
            assert!(refusal.message.contains(words), "{what}: {}", refusal.message);
            let inside = refusal.message.contains("in the XMP packet")
                || refusal.message.contains("outside the edited properties");
            assert_eq!(inside, !whole_packets, "{what}: {}", refusal.message);
            assert!(std::fs::read(&photo).unwrap() == original, "{what}");
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "{what}");
        }
    }
    // Without a change, the same edits are written.
    for entry in ["---river", "+++Oslo", "two; see; river", "---river; see"] {
        for whole_packets in [false, true] {
            let backend = NoteChanger {
                from: "<dc:format>",
                to: "<dc:format>",
                whole_packets,
            };
            let lab = Lab::with_backend(Box::new(backend));
            let source = packet_with(SOURCE).replace(
                "xmlns:x='adobe:ns:meta/'",
                &format!("xmlns:x='adobe:ns:meta/' x:xmptk='{}'", fasttagger_core::xmp::TOOLKIT),
            );
            let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
            let outcome = lab.tag(&photo, entry);
            assert!(committed(&outcome), "{entry}: {outcome:?}");
        }
    }
}

/// SPEC.md §9.3: what a user can do to a list that holds a value more than once, with comments
/// or with other white space between its items. Where the value stays, the first of its items stays,
/// and what is between the items stays around those that stay.
#[test]
fn a_list_with_repeated_values_and_comments_between_them_is_edited() {
    if !writes_here() {
        return;
    }
    let li = |value: &str| format!("<rdf:li>{value}</rdf:li>");
    let list = |name: &str, items: &str| {
        let mut items = items.to_string();
        for value in ["a", "b", "c", "d", "x"] {
            items = items.replace(&format!("{value}."), &li(value));
        }
        format!("<{name}><rdf:Bag>{items}</rdf:Bag></{name}>")
    };
    // The field, its list, what is typed, and the list that is written.
    for (field, before, entry, then) in [
        // A Remove drops the repeats of the values that stay (SPEC.md §3.6: MWG-linked dedupe).
        (
            "keywords",
            "<!--1-->a.<!--2-->b.<!--3-->b.<!--4-->",
            "---a",
            "<!--1--><!--2-->b.<!--3--><!--4-->",
        ),
        (
            "keywords",
            "a.<!--1-->b.<!--2-->c.<!--3-->b.<!--4-->",
            "---a; c",
            "<!--1-->b.<!--2--><!--3--><!--4-->",
        ),
        (
            "keywords",
            "a.<!--1-->x.<!--2-->b.<!--3-->x.<!--4-->b.",
            "---x",
            "a.<!--1--><!--2-->b.<!--3--><!--4-->",
        ),
        // An Append too, and the new value takes the place of the repeat.
        (
            "keywords",
            "<!--1-->a.<!--2-->b.<!--3-->a.<!--4-->",
            "+++b; d",
            "<!--1-->a.<!--2-->b.<!--3-->d.<!--4-->",
        ),
        // Values in a new order, which are not in it more than once.
        (
            "keywords",
            "<!--1-->b.<!--2-->a.<!--3-->c.<!--4-->c.<!--5-->",
            "d; a; b",
            "<!--1-->d.<!--2-->a.<!--3--><!--4-->b.<!--5-->",
        ),
        // No comment, and the two values that stay have the white space between them that they had.
        ("keywords", "c. b.   c.b.", "x; c; b", "x.c. b."),
        ("creator", "c. b.   c.b.", "x; c; b", "x.c. b."),
        // A text that is one of several in a list.
        (
            "city",
            "<!--1-->a.<!--2-->b.<!--3-->b.<!--4-->",
            "b",
            "<!--1--><!--2-->b.<!--3--><!--4-->",
        ),
    ] {
        let name = match field {
            "creator" => "dc:creator",
            "city" => "photoshop:City",
            _ => "dc:subject",
        };
        let source = packet_with(&list(name, before));
        let lab = Lab::with_backend(Box::new(NativeBackend));
        let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
        let original = std::fs::read(&photo).unwrap();
        assert_eq!(lab.stage_field(&photo, field, entry).staged.len(), 1);
        let outcome = lab.write().files.remove(0).1;
        assert!(committed(&outcome), "{before} {entry}: {outcome:?}");
        let packet = segments_of(&std::fs::read(&photo).unwrap(), jpeg::SegmentClass::Xmp);
        let expected = synth::xmp_segment(&packet_with(&list(name, then))).unwrap();
        assert!(
            packet == [expected],
            "{before} {entry}: {}",
            String::from_utf8_lossy(&packet.concat())
        );
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
        assert!(std::fs::read(&photo).unwrap() == original, "{before} {entry}");
    }
    // A replace writes the same list to both tags of a field, as in FPT, and an action may hold repeats. So
    // a list with repeats can become another one with repeats.
    let mut lab = Lab::with_backend(Box::new(NativeBackend));
    let mut fields = plan::default_fields();
    fields.push(plan::FieldDefinition {
        id: "both".to_string(),
        label: "Both".to_string(),
        tags: vec![
            "XMP:XMP-lr:HierarchicalSubject".to_string(),
            "XMP:XMP-dc:Subject".to_string(),
        ],
        flat_field: None,
        ..fields[0].clone()
    });
    lab.engine.set_fields(fields);
    let both = |first: &str, second: &str| {
        let first = list("lr:hierarchicalSubject", first);
        let lr = "<lr:hierarchicalSubject xmlns:lr='http://ns.adobe.com/lightroom/1.0/'>";
        packet_with(&format!(
            "{}{}",
            first.replacen("<lr:hierarchicalSubject>", lr, 1),
            list("dc:subject", second)
        ))
    };
    let source = both("d.a.b.a.x.a.", "<!--1-->b.<!--2-->a.<!--3-->c.<!--4-->c.<!--5-->");
    let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
    let repeats = ["d", "a", "b", "a", "a"].map(str::to_string).to_vec();
    let replace = fasttagger_core::model::EditAction::Set(FieldValue::List(repeats));
    let lists = lab.engine.library();
    let staged = lab.engine.stage_actions(
        std::slice::from_ref(&photo),
        "both",
        &[replace],
        &lists.library.fingerprint,
    );
    assert_eq!(staged.unwrap().staged.len(), 1);
    let outcome = lab.write().files.remove(0).1;
    assert!(committed(&outcome), "{outcome:?}");
    let expected = both("d.a.b.a.a.", "<!--1-->d.<!--2-->a.<!--3--><!--4-->b.a.a.<!--5-->");
    let packet = segments_of(&std::fs::read(&photo).unwrap(), jpeg::SegmentClass::Xmp);
    assert!(
        packet == [synth::xmp_segment(&expected).unwrap()],
        "{}",
        String::from_utf8_lossy(&packet.concat())
    );
    // The controls: a comment that is lost or new, or that moves over the value that stays. Nothing
    // but the comparison inside of the packet sees it.
    for (from, to) in [
        ("<!--3-->", ""),
        ("<!--2--><rdf:li>b</rdf:li>", "<rdf:li>b</rdf:li><!--2-->"),
        ("<rdf:li>b</rdf:li><!--3-->", "<!--3--><rdf:li>b</rdf:li>"),
        ("<!--4-->", "<!--4--><!--5-->"),
    ] {
        for whole_packets in [false, true] {
            let lab = Lab::with_backend(Box::new(NoteChanger {
                from,
                to,
                whole_packets,
            }));
            let source = packet_with(&list("dc:subject", "<!--1-->a.<!--2-->b.<!--3-->b.<!--4-->")).replace(
                "xmlns:x='adobe:ns:meta/'",
                &format!("xmlns:x='adobe:ns:meta/' x:xmptk='{}'", fasttagger_core::xmp::TOOLKIT),
            );
            let photo = lab.photo("a.jpg", vec![synth::xmp_segment(&source).unwrap()]);
            let original = std::fs::read(&photo).unwrap();
            let outcome = lab.tag(&photo, "---a");
            if whole_packets {
                assert!(committed(&outcome), "{from}: {outcome:?}");
                continue;
            }
            let refusal = refused(&outcome);
            assert_eq!(refusal.code, RefusalCode::VerificationFailed, "{from}");
            let words = "XMP-dc:Subject in the XMP packet: something between the items was changed";
            assert!(refusal.message.contains(words), "{from}: {}", refusal.message);
            assert!(std::fs::read(&photo).unwrap() == original, "{from}");
        }
    }
}

/// Through the whole transaction: a packet that fills its segment to the last byte, and one that
/// would have one byte more.
#[test]
fn a_packet_is_written_up_to_the_limit_of_its_segment() {
    if !writes_here() {
        return;
    }
    let lab = Lab::with_backend(Box::new(NativeBackend)).with_xmp_keywords();
    let photo = lab.photo("a.jpg", vec![xmp(&["river"])]);
    let limit = MetadataSegment::Xmp.limit();
    let size = |photo: &Path| {
        let bytes = std::fs::read(photo).unwrap();
        let of_class = |s: &&jpeg::Segment| s.class == jpeg::SegmentClass::Xmp;
        let segments = jpeg::inspect(&bytes).segments;
        let segment = segments.iter().find(of_class).unwrap();
        segment.length as usize - 4 - b"http://ns.adobe.com/xap/1.0/\0".len()
    };
    assert!(committed(&lab.tag(&photo, "river; y")));
    // One more character is one more byte, so the keyword that fills the segment is known.
    let longest = "y".repeat(1 + limit - size(&photo));
    let before = std::fs::read(&photo).unwrap();
    lab.stage(&photo, &format!("river; {longest}y"));
    assert_eq!(refused(&lab.write().files[0].1).code, RefusalCode::InvalidValue);
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    lab.engine.discard(&[staged_id(&lab)]).unwrap();
    assert!(committed(&lab.tag(&photo, &format!("river; {longest}"))));
    assert_eq!(size(&photo), limit);
    assert_eq!(lab.keywords(&photo), format!("river; {longest};"));
}

// ---------------------------------------------------------------------------------------------
// In the thread that asks, between two files, and without a process

/// The native backend, with the thread of each of its reads, and the thread's name.
type Threads = Arc<std::sync::Mutex<Vec<(std::thread::ThreadId, Option<String>)>>>;
struct Counted(Threads);

impl MetadataBackend for Counted {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        let thread = std::thread::current();
        self.0
            .lock()
            .unwrap()
            .push((thread.id(), thread.name().map(str::to_string)));
        NativeBackend.read(reading)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        NativeBackend.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        NativeBackend.prepare(request)
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        NativeBackend.diagnostics()
    }
}

#[test]
fn reads_are_made_in_the_thread_that_asks_and_those_of_a_selection_end_between_two_photos() {
    let reads = Threads::default();
    let lab = Lab::with_backend(Box::new(Counted(reads.clone())));
    let photos: Vec<PathBuf> = (0..8)
        .map(|n| lab.photo(&format!("p{n}.jpg"), vec![xmp(&["old"])]))
        .collect();
    // The selection moves on after three photos: no further one is read. Each is read in the thread
    // that asks.
    let seen = AtomicUsize::new(0);
    let stop = || seen.load(Ordering::SeqCst) >= 3;
    let mut progress = |n: usize| seen.store(n, Ordering::SeqCst);
    let view = lab.engine.view_selection(&photos, &stop, &mut progress).unwrap();
    assert_eq!(view, None);
    let asking = std::thread::current().id();
    let interactive = std::mem::take(&mut *reads.lock().unwrap());
    assert_eq!(interactive.len(), 3);
    assert!(
        interactive.iter().all(|(thread, _)| *thread == asking),
        "{interactive:?}"
    );
    // A write reads what it needs, whatever was cancelled: the photo, and what was prepared of it.
    // Both in the thread that writes the photo (SPEC.md §10.2): one of FastTagger's own, which is
    // there for that photo alone.
    if !writes_here() {
        return;
    }
    lab.stage(&photos[7], "+++new");
    reads.lock().unwrap().clear();
    assert_eq!(lab.write().count(committed), 1);
    let writing = reads.lock().unwrap().clone();
    assert_eq!(writing.len(), 2, "{writing:?}");
    assert_eq!(
        writing[0], writing[1],
        "the planning read and the verification are in one thread"
    );
    assert_ne!(writing[0].0, asking);
    assert_eq!(writing[0].1.as_deref(), Some("photo 0"));
}

/// The native backend, with how many of its preparations go on at once. Each waits a moment for
/// another one to come in.
#[derive(Default)]
struct Preparing {
    inside: std::sync::Mutex<usize>,
    came_in: std::sync::Condvar,
    most: AtomicUsize,
}

struct Watched(Arc<Preparing>);

impl MetadataBackend for Watched {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        NativeBackend.read(reading)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        NativeBackend.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let Watched(preparing) = self;
        let mut inside = preparing.inside.lock().unwrap();
        *inside += 1;
        preparing.most.fetch_max(*inside, Ordering::SeqCst);
        preparing.came_in.notify_all();
        let alone = |inside: &mut usize| *inside == 1;
        let (mut inside, _) = preparing
            .came_in
            .wait_timeout_while(inside, Duration::from_millis(200), alone)
            .unwrap();
        *inside -= 1;
        drop(inside);
        NativeBackend.prepare(request)
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        NativeBackend.diagnostics()
    }
}

/// Preparation is serial per process (SPEC.md §10.2): the photos that a write has in flight
/// prepare one at a time, also when all of them come to it at once.
#[test]
fn the_photos_in_flight_are_prepared_one_at_a_time() {
    if !writes_here() {
        return;
    }
    let preparing = Arc::new(Preparing::default());
    let mut lab = Lab::with_backend(Box::new(Watched(preparing.clone())));
    let photos: Vec<PathBuf> = (0..PHOTOS_IN_FLIGHT)
        .map(|n| lab.photo(&format!("p{n}.jpg"), vec![xmp(&["old"])]))
        .collect();
    for photo in &photos {
        lab.stage(photo, "+++new");
    }
    // Each photo waits at its journal's PREPARING until all of them are there.
    let there = Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new()));
    let seen = there.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::Recorded {
            let (count, changed) = &*seen;
            *count.lock().unwrap() += 1;
            changed.notify_all();
            let all = |count: &mut usize| *count < PHOTOS_IN_FLIGHT;
            let waited = changed
                .wait_timeout_while(count.lock().unwrap(), Duration::from_secs(60), all)
                .unwrap();
            assert!(!waited.1.timed_out(), "all photos are in flight");
        }
        Ok(())
    })));
    assert_eq!(lab.write().count(committed), PHOTOS_IN_FLIGHT);
    assert_eq!(preparing.most.load(Ordering::SeqCst), 1, "preparations at once");
}

#[test]
fn the_backend_says_what_it_is() {
    let said = NativeBackend.diagnostics();
    assert_eq!(said.name, "FastTagger native");
    assert_eq!(said.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(NativeBackend.rewrites_whole_packets(), None);
}

// ---------------------------------------------------------------------------------------------
// What it costs

/// Reads, prepares and writes 500 synthetic photos with the oracle's backend (the prototype's, where
/// it is) and with the native one, and writes the times into the log. Nothing is judged (SPEC.md
/// §17.6). The best of three rounds each, because other work on the machine only adds:
///
/// ```text
/// cargo test --release -p fasttagger-core --test native_backend -- --ignored --exact the_times_of_500_photos
/// ```
#[test]
#[ignore = "a measurement, run by hand in a release build"]
fn the_times_of_500_photos() {
    const PHOTOS: usize = 500;
    let thumbnail = synth::jpeg(&synth::JpegSpec {
        width: 160,
        height: 120,
        ..Default::default()
    })
    .unwrap();
    let photo = synth::jpeg(&synth::JpegSpec {
        width: 1600,
        height: 1200,
        segments: vec![
            synth::exif_segment(1, Some(&thumbnail)).unwrap(),
            iptc(&["river", "delta"]),
            xmp(&["river", "delta"]),
        ],
        ..Default::default()
    })
    .unwrap();
    report(&format!(
        "BACKEND TIMES: {PHOTOS} photos of {} bytes each, with an EXIF thumbnail, IPTC and XMP; best of three rounds",
        photo.len()
    ));
    let native: fn() -> Option<Box<dyn MetadataBackend>> = || Some(Box::new(NativeBackend));
    let oracle: fn() -> Option<Box<dyn MetadataBackend>> = || Some(Box::new(common::oracle_for("the times")?));
    for (name, backend) in [("ExifTool", oracle), ("native", native)] {
        let mut best = [f64::MAX; 4];
        for _ in 0..3 {
            let Some(backend) = backend() else { continue };
            let lab = Lab::with_backend(backend);
            let staging = lab.photos().join("staging");
            std::fs::create_dir(&staging).unwrap();
            let photos: Vec<PathBuf> = (0..PHOTOS).map(|n| lab.photos().join(format!("{n}.jpg"))).collect();
            for path in &photos {
                std::fs::write(path, &photo).unwrap();
            }
            let engine = &lab.engine;
            // The first command starts ExifTool.
            commit::examine(engine.backend(), &photos[0]).unwrap();
            let readings: Vec<Reading> = photos.iter().map(|path| Reading::of(path).unwrap()).collect();
            let timed = |work: &mut dyn FnMut()| {
                let since = std::time::Instant::now();
                work();
                since.elapsed().as_secs_f64()
            };
            let read = timed(&mut || {
                for reading in &readings {
                    engine.backend().read(reading).unwrap();
                }
            });
            let examined = timed(&mut || {
                for path in &photos {
                    commit::examine(engine.backend(), path).unwrap();
                }
            });
            let plan = plan_of(&lab, &photos[0], "keywords", "+++new");
            let prepared = timed(&mut || {
                for (n, reading) in readings.iter().enumerate() {
                    let request = PrepareRequest {
                        source: &photos[n],
                        source_sha256: &reading.sha256,
                        source_bytes: None,
                        staging: "staging",
                        output_name: &format!("{n}.jpg"),
                        footprint: &plan.footprint,
                    };
                    engine.backend().prepare(&request).unwrap();
                }
            });
            let request = StageRequest {
                files: photos.clone(),
                field_id: "keywords".to_string(),
                text: "+++new".to_string(),
            };
            assert_eq!(engine.stage(&request).unwrap().staged.len(), PHOTOS);
            let mut written = 0;
            let wrote = timed(&mut || written = lab.write().count(committed));
            assert_eq!(written, PHOTOS);
            for (best, time) in best.iter_mut().zip([read, examined, prepared, wrote]) {
                *best = best.min(time);
            }
        }
        if best[0] == f64::MAX {
            continue;
        }
        let [read, examined, prepared, wrote] = best.map(|seconds| format!("{:.2} s", seconds));
        report(&format!(
            "BACKEND TIMES {name}: read {read}; read with hash and structure {examined}; prepare {prepared}; whole transactions {wrote}"
        ));
    }
}

/// The body of [`no_process_is_started`]: every profile is read and written through the whole
/// pipeline, with a restore. In a process of its own, so that the children that it counts are its
/// own.
#[test]
#[ignore = "started as a second process by no_process_is_started"]
fn the_whole_pipeline_in_a_process_of_its_own() {
    if std::env::var_os("FASTTAGGER_TEST_NO_PROCESS").is_none() {
        return;
    }
    let before = threads();
    let lab = Lab::with_backend(Box::new(NativeBackend));
    let mut staged = 0;
    for profile in profiles::all() {
        let path = lab
            .photos()
            .join(format!("{}.jpg", profile.name.trim_end_matches(".jpg")));
        std::fs::write(&path, &profile.bytes).unwrap();
        let _ = lab.engine.view(&path);
        let _ = lab.engine.all_metadata(&path);
        let request = StageRequest {
            files: vec![path],
            field_id: "keywords".to_string(),
            text: "+++delta; øy".to_string(),
        };
        staged += lab.engine.stage(&request).unwrap().staged.len();
    }
    lab.engine.review().unwrap();
    let batch = lab.write();
    let written = batch.count(committed);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let restored = lab
        .engine
        .restore_batch(&batch.batch_id, &cancel, &mut |_, _| {})
        .unwrap()
        .restored();
    assert!(written > 40 && restored == written, "{staged} {written} {restored}");
    // Each thread of a photo is joined before the batch returns
    // (a_write_returns_after_the_thread_of_its_photo_has_ended). Linux still lists a joined thread
    // for the last steps of its exit, which come after the join is answered: a moment, so the
    // count may take that moment.
    let waited = std::time::Instant::now();
    while threads() != before && waited.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(threads(), before, "a thread was started");
    assert_eq!(children(), 0, "a process was started");
    // The control: a process that is there is seen. It waits for the end of its input, so that it
    // is alive while it is counted.
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_child_that_waits", "--ignored"])
        .env("FASTTAGGER_TEST_NO_PROCESS", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let seen = children();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(seen, 1, "the measure does not see a process");
    println!("PROFILES {written}");
}

/// The control's child: waits until its input ends.
#[test]
#[ignore = "started as a child by the_whole_pipeline_in_a_process_of_its_own"]
fn a_child_that_waits() {
    if std::env::var_os("FASTTAGGER_TEST_NO_PROCESS").is_none() {
        return;
    }
    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
}

/// Whether a write has returned, and whether the thread of its photo has ended.
#[derive(Default)]
struct ThreadEnd {
    state: std::sync::Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

/// Held in a thread-local of a photo's thread: its drop is a part of the end of that thread, after
/// the photo's own code. It holds the end until the write has returned, for a second at most.
struct HoldsTheEnd(Arc<ThreadEnd>);

impl Drop for HoldsTheEnd {
    fn drop(&mut self) {
        let HoldsTheEnd(end) = self;
        let state = end.state.lock().unwrap();
        let (mut state, _) = end
            .changed
            .wait_timeout_while(state, Duration::from_secs(1), |(returned, _)| !*returned)
            .unwrap();
        state.1 = true;
        end.changed.notify_all();
    }
}

thread_local! {
    static END: std::cell::RefCell<Option<HoldsTheEnd>> = const { std::cell::RefCell::new(None) };
}

/// The native backend, whose preparation puts a [`HoldsTheEnd`] in the thread that prepares.
struct EndHeld(Arc<ThreadEnd>);

impl MetadataBackend for EndHeld {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        NativeBackend.read(reading)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        NativeBackend.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        END.with(|end| *end.borrow_mut() = Some(HoldsTheEnd(self.0.clone())));
        NativeBackend.prepare(request)
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        NativeBackend.diagnostics()
    }
}

/// A write returns only after the thread of each of its photos has ended, not only its code:
/// `thread::scope` alone let a photo's thread run on after the write, and
/// `no_process_is_started` counted it now and then. The end of the photo's thread is held until the
/// write returns (a second at most), so a write that does not wait for it returns first, at once.
#[test]
fn a_write_returns_after_the_thread_of_its_photo_has_ended() {
    if !writes_here() {
        return;
    }
    let end = Arc::new(ThreadEnd::default());
    let lab = Lab::with_backend(Box::new(EndHeld(end.clone())));
    let photo = lab.photo("held.jpg", vec![xmp(&["old"])]);
    assert!(committed(&lab.tag(&photo, "+++new")));
    let mut state = end.state.lock().unwrap();
    let ended = state.1;
    state.0 = true;
    end.changed.notify_all();
    // The control: the end was held, and it ends when the write has returned.
    let (state, _) = end
        .changed
        .wait_timeout_while(state, Duration::from_secs(10), |(_, ended)| !*ended)
        .unwrap();
    assert!(state.1, "the photo's thread held no end");
    assert!(ended, "the write returned before the thread of its photo had ended");
}

/// The threads of this process.
#[cfg(target_os = "linux")]
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

/// The children of this process that are there. Linux: each thread lists its own.
#[cfg(target_os = "linux")]
fn children() -> usize {
    let mut there = 0;
    for task in std::fs::read_dir("/proc/self/task").unwrap() {
        let listed = std::fs::read_to_string(task.unwrap().path().join("children")).unwrap_or_default();
        there += listed.split_whitespace().count();
    }
    there
}

/// The lines that a system tool prints, without the header lines that the caller names.
#[cfg(target_os = "macos")]
fn tool_lines(output: std::process::Output) -> usize {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

/// The threads of this process: `ps -M` prints a header and a line for each thread. macOS.
#[cfg(target_os = "macos")]
fn threads() -> usize {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("/bin/ps")
        .args(["-M", "-p", &pid])
        .output()
        .unwrap();
    tool_lines(output) - 1
}

/// The children of this process that are there: `pgrep -P` prints a line for each. macOS.
#[cfg(target_os = "macos")]
fn children() -> usize {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("/usr/bin/pgrep")
        .args(["-P", &pid])
        .output()
        .unwrap();
    tool_lines(output)
}

/// The threads of this process (`threads`) or the processes that have it as parent, from a
/// Toolhelp snapshot. Windows.
#[cfg(windows)]
#[allow(unsafe_code)]
fn snapshot_count(threads: bool) -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    let me = std::process::id();
    let mut count = 0;
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(if threads { TH32CS_SNAPTHREAD } else { TH32CS_SNAPPROCESS }, 0);
        assert!(snapshot != INVALID_HANDLE_VALUE, "no snapshot");
        if threads {
            let mut entry = THREADENTRY32 {
                dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                count += usize::from(entry.th32OwnerProcessID == me);
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
        } else {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                count += usize::from(entry.th32ParentProcessID == me);
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
        }
        CloseHandle(snapshot);
    }
    count
}

/// The threads of this process. Windows.
#[cfg(windows)]
fn threads() -> usize {
    snapshot_count(true)
}

/// The processes whose parent is this one that are there. Windows.
#[cfg(windows)]
fn children() -> usize {
    snapshot_count(false)
}

#[test]
fn no_process_is_started() {
    // The code of the backend names no program and no process.
    for file in ["native.rs", "iptc.rs", "xmp.rs", "exif_tags.rs"] {
        let path = common::repository_root().join("crates/fasttagger-core/src").join(file);
        let code = std::fs::read_to_string(path).unwrap();
        for word in ["std::process", "Command", "std::thread", "thread::spawn"] {
            assert!(!code.contains(word), "{file} holds {word}");
        }
    }
    // And none is there after it has read and written every profile.
    if !writes_here() {
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_whole_pipeline_in_a_process_of_its_own",
            "--ignored",
            "--nocapture",
        ])
        .env("FASTTAGGER_TEST_NO_PROCESS", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && said.contains("PROFILES "),
        "{said}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
