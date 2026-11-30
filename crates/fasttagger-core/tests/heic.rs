//! HEIC through the whole of FastTagger (SPEC.md §6.5, §10.8, §17.9): what is read,
//! written and refused, held against the oracle, against the source, against random layouts and against planted
//! changes.

mod common;

use common::heic::{self, HEIC_RULES, Item, Layout, Top};
use common::shadow::{self, RULES, Scope, Shadow};
use common::{Lab, Random, report};
use fasttagger_core::commit::{self, FileOutcome, MetadataBackend};
use fasttagger_core::engine::StageRequest;
use fasttagger_core::inspect::{self, Structure};
use fasttagger_core::jpeg::Container;
use fasttagger_core::model::{EditAction, MetadataValue, Reason, Refusal, RefusalCode, TagId};
use fasttagger_core::native::{self, NativeBackend};
use fasttagger_core::native_heic;
use fasttagger_core::plan::{self, FileFacts, Footprint, PlanState, PlannedOperation};
use fasttagger_core::synth;
use fasttagger_core::thumbs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

fn photo(lab: &Lab, name: &str, bytes: &[u8]) -> PathBuf {
    let path = lab.photos().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn restore_all(lab: &Lab) -> usize {
    let batch = lab.engine.restorable_batch().unwrap().expect("a batch to restore");
    let never = std::sync::atomic::AtomicBool::new(false);
    let report = lab.engine.restore_batch(&batch.batch_id, &never, &mut |_, _| {});
    report.unwrap().restored()
}

/// The keywords that the packet of a HEIC holds, read by the tests alone.
fn subject_of(bytes: &[u8]) -> Vec<String> {
    let apart = heic::taken_apart(bytes);
    let Some((_, packet)) = apart.packet() else {
        return Vec::new();
    };
    let read = fasttagger_core::xmp::Packet::parse(&packet.data).expect("a packet that can be read");
    let read = read.snapshot("x");
    match read.first(&TagId::new("XMP-dc", "Subject")).map(|o| &o.value) {
        Some(MetadataValue::OrderedList(items)) => items.clone(),
        Some(MetadataValue::Scalar(one)) => vec![one.clone()],
        _ => Vec::new(),
    }
}

#[test]
fn keywords_are_written_to_the_packet_of_the_picture_and_an_original_comes_back() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    for profile in heic::all()
        .into_iter()
        .filter(|profile| profile.name.starts_with("heic-"))
    {
        let path = photo(&lab, &format!("{}.heic", profile.name), &profile.bytes);
        let outcome = lab.tag(&path, "one; two");
        assert!(
            matches!(outcome, FileOutcome::Committed { .. }),
            "{}: {outcome:?}",
            profile.name
        );
        assert_eq!(lab.keywords(&path), "one; two;", "{}", profile.name);
        let written = std::fs::read(&path).unwrap();
        if profile.name != "heic-packet-deflated" {
            assert_eq!(subject_of(&written), ["one", "two"], "{}", profile.name);
        }
        // Everything else is as it was, by the tests' own reading.
        assert!(
            heic::without_packet(&written) == heic::without_packet(&profile.bytes),
            "{}",
            profile.name
        );
        assert_eq!(restore_all(&lab), 1, "{}", profile.name);
        assert!(std::fs::read(&path).unwrap() == profile.bytes, "{}", profile.name);
    }
}

/// A new packet is a hidden item with the next number, first in the media data, and describes the picture and what
/// is tone-mapped of it.
#[test]
fn a_new_packet_is_made_as_the_oracle_makes_it() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    for (name, source, id, about, wide) in [
        ("plain", Layout::simple(vec![], vec![]).bytes(), 2, vec![1], false),
        ("phone", heic::phone(2, 2, None).bytes(), 8, vec![5], false),
        ("toned", heic::tone_mapped(vec![]).bytes(), 7, vec![3, 5], false),
        (
            "wide",
            Layout {
                iloc: 2,
                wide_items: true,
                wide_primary: true,
                ..Layout::new(70_000, vec![heic::coded(70_000, 1)], vec![])
            }
            .bytes(),
            70_001,
            vec![70_000],
            true,
        ),
        (
            "group",
            Layout {
                // Not the number of the group, which the oracle takes.
                extra: vec![heic::group(2, &[1])],
                ..Layout::simple(vec![], vec![])
            }
            .bytes(),
            3,
            vec![1],
            false,
        ),
    ] {
        let path = photo(&lab, &format!("{name}.heic"), &source);
        assert!(matches!(lab.tag(&path, "one"), FileOutcome::Committed { .. }), "{name}");
        let written = std::fs::read(&path).unwrap();
        let apart = heic::taken_apart(&written);
        let (found, packet) = apart.packet().expect(name);
        assert_eq!(found, id, "{name}");
        let expected = [
            &[if wide { 3 } else { 2 }, 0, 0, 1][..],
            &id.to_be_bytes()[if wide { 0 } else { 2 }..],
            b"\0\0mime\0application/rdf+xml\0",
        ];
        assert_eq!(packet.entry, expected.concat(), "{name}");
        assert_eq!(apart.references.last(), Some(&(*b"cdsc", id, about)), "{name}");
        let media = heic::boxes_of(&written, 0, written.len());
        let media = media.iter().find(|(kind, ..)| kind == b"mdat").unwrap();
        assert_eq!(packet.pieces, [(media.2, packet.data.len())], "{name}");
        assert!(packet.data.starts_with(b"<?xpacket begin="), "{name}");
    }
}

/// A packet stays where it is and in the form that it has.
#[test]
fn a_packet_is_replaced_where_it_is() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    let source = heic::all()
        .into_iter()
        .find(|p| p.name == "heic-packet-between")
        .unwrap();
    let path = photo(&lab, "a.heic", &source.bytes);
    let place = |bytes: &[u8]| heic::taken_apart(bytes).packet().unwrap().1.pieces.clone();
    // Longer, shorter, and without a keyword.
    for (entry, keywords) in [
        (
            "a; much; longer; list; of; keywords",
            "a; much; longer; list; of; keywords;",
        ),
        ("x", "x;"),
        ("", ""),
    ] {
        assert!(
            matches!(lab.tag(&path, entry), FileOutcome::Committed { .. }),
            "{entry}"
        );
        assert_eq!(lab.keywords(&path), keywords);
        let written = std::fs::read(&path).unwrap();
        let (was, is) = (place(&source.bytes), place(&written));
        assert_eq!((is.len(), is[0].0), (1, was[0].0), "{entry}");
        assert!(
            heic::without_packet(&written) == heic::without_packet(&source.bytes),
            "{entry}"
        );
    }
    // One that is compressed stays so.
    let path = photo(&lab, "b.heic", &heic::photo(Some(heic::deflated(2, &["old"]))));
    assert!(matches!(lab.tag(&path, "+++new"), FileOutcome::Committed { .. }));
    assert_eq!(lab.keywords(&path), "old; new;");
    let written = std::fs::read(&path).unwrap();
    let apart = heic::taken_apart(&written);
    assert!(apart.packet().unwrap().1.data.starts_with(&[0x78]), "zlib");
}

/// A packet in which nothing is left stays, without a tag; ExifTool leaves an item without bytes, which the format
/// reads as all of the file. Such an item gets its packet.
#[test]
fn a_packet_without_a_tag_stays_and_one_without_bytes_is_filled() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    let source = heic::photo(None);
    let path = photo(&lab, "a.heic", &source);
    assert!(matches!(lab.tag(&path, "one"), FileOutcome::Committed { .. }));
    lab.stage(&path, "");
    let review = lab.engine.review().unwrap();
    let said = &review.plans[0].footprint.side_effects;
    assert_eq!(*said, ["The XMP packet stays, also when nothing is left in it."]);
    assert!(matches!(lab.write().files[0].1, FileOutcome::Committed { .. }));
    let written = std::fs::read(&path).unwrap();
    let (id, packet) = heic::taken_apart(&written)
        .packet()
        .map(|(id, p)| (id, p.clone()))
        .unwrap();
    assert_eq!(id, 2);
    assert!(!packet.data.is_empty() && subject_of(&written).is_empty());
    assert!(matches!(lab.tag(&path, "again"), FileOutcome::Committed { .. }));
    let again = heic::taken_apart(&std::fs::read(&path).unwrap());
    assert_eq!(again.packet().unwrap().0, 2, "no second item");

    let empty = heic::photo(Some(heic::packet(2, b"")));
    let path = photo(&lab, "b.heic", &empty);
    assert_eq!(lab.keywords(&path), "");
    assert!(matches!(lab.tag(&path, "one"), FileOutcome::Committed { .. }));
    let written = std::fs::read(&path).unwrap();
    assert_eq!(heic::taken_apart(&written).packet().unwrap().0, 2);
    assert_eq!(subject_of(&written), ["one"]);
}

/// What is done with several photos is done with JPEGs, PNGs and HEICs alike.
#[test]
fn a_folder_of_jpegs_pngs_and_heics_is_tagged_and_restored_as_one() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    let packet = synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap();
    let spec = synth::JpegSpec {
        segments: vec![packet],
        ..synth::JpegSpec::default()
    };
    photo(&lab, "IMG_1.jpg", &synth::jpeg(&spec).unwrap());
    photo(&lab, "IMG_2.heic", &heic::photo(Some(heic::xmp(2, &["river"]))));
    photo(&lab, "IMG_3.HEIC", &heic::phone(2, 2, None).bytes());
    photo(&lab, "IMG_4.png", &synth::png(&synth::PngSpec::default()).unwrap());
    photo(&lab, "IMG_10.heif", &heic::photo(None));
    photo(&lab, "IMG_11.hif", &heic::photo(None));
    photo(&lab, "IMG_12.heic", b"not a picture");
    photo(&lab, "IMG_13.avif", &heic::photo(None));

    let listing = thumbs::list_folder(&lab.photos()).unwrap();
    let names: Vec<&str> = listing.entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "IMG_1.jpg",
            "IMG_2.heic",
            "IMG_3.HEIC",
            "IMG_4.png",
            "IMG_10.heif",
            "IMG_11.hif",
            "IMG_12.heic"
        ]
    );
    let paths: Vec<PathBuf> = listing.entries.iter().map(|entry| entry.path.clone()).collect();
    // No decoder: the reason is shown in the place of the picture. Where the system has a HEIC decoder (macOS,
    // ImageIO; Windows depends on its extensions) a generated HEIC may be shown or refused, so
    // only the JPEG and the PNG (shown always) and the file that is no picture (refused always) are fixed there.
    let system_decoder = cfg!(target_os = "macos")
        || (cfg!(windows) && std::env::var("FASTTAGGER_TEST_HEIC_DECODERS").is_ok_and(|v| v == "both"));
    for (path, shown) in paths.iter().zip([true, false, false, true, false, false, false]) {
        let name = path.file_name().unwrap().to_string_lossy();
        let either = system_decoder && !shown && name != "IMG_12.heic";
        match thumbs::picture(path, 160) {
            Ok(_) => assert!(shown || either, "{}", path.display()),
            Err(why) => assert!(
                !shown && why.message.starts_with("the photo cannot be shown: "),
                "{why}"
            ),
        }
    }
    let read = || -> Vec<Vec<u8>> { paths.iter().map(|path| std::fs::read(path).unwrap()).collect() };
    let originals = read();
    let staged = lab
        .engine
        .stage(&StageRequest {
            files: paths.clone(),
            field_id: "keywords".to_string(),
            text: "+++glacier".to_string(),
        })
        .unwrap();
    assert_eq!((staged.staged.len(), staged.not_staged.len()), (6, 1), "{staged:?}");
    assert!(read() == originals, "staging writes nothing");
    let written = lab.write();
    let committed = |outcome: &FileOutcome| matches!(outcome, FileOutcome::Committed { .. });
    assert!(
        written.files.len() == 6 && written.files.iter().all(|(_, outcome)| committed(outcome)),
        "{written:?}"
    );
    let held: Vec<String> = paths[..6].iter().map(|path| lab.keywords(path)).collect();
    let both = "river; glacier;";
    assert_eq!(held, [both, both, "glacier;", "glacier;", "glacier;", "glacier;"]);
    assert_eq!(restore_all(&lab), 6);
    assert!(read() == originals, "each original comes back byte for byte");
}

// ---------------------------------------------------------------------------------------------
// The shadow comparison (SPEC.md §17.2)

/// What is decoded of a HEIC: every standard tag. IPTC has no place there.
const DECODED: Scope<'static> = Scope::Only(&["EXIF", "XMP"]);

#[test]
fn the_native_code_reads_and_writes_what_the_oracle_does_on_every_heic_profile() {
    let Some(oracle) = common::oracle_for("the shadow comparison of HEIC") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::cases_named(heic::all(), "heic", dir.path());
    let rules = [RULES, HEIC_RULES].concat();
    let shadow = Shadow {
        oracle: &oracle,
        subject: &NativeBackend,
        subject_numbers_copies: false,
        scope: DECODED,
        rules: &rules,
    };
    // FPT's Keywords field, IPTC:Keywords, is XMP keywords in a HEIC, and its Caption
    // field, IPTC:Caption-Abstract, the XMP description (SPEC.md §6.5).
    let fpt = |text: &str| shadow::Edit::one("IPTC:Keywords", text);
    let caption = |text: &str| shadow::Edit::one("IPTC:Caption-Abstract", text);
    let long = "ø".repeat(1100);
    let edits = |label: &str| {
        let mut edits = shadow::common_edits_of(&["XMP"]);
        edits.push(fpt("+++delta; øy ☃"));
        edits.push(caption("Ved elva, øy ☃"));
        if ["heic-plain", "heic-xmp", "heic-both"].contains(&label) {
            edits.extend(shadow::single_edits_of("XMP"));
            edits.push(shadow::markup_edit());
            edits.extend(["Ærlig; snø ☃", "+++more", "---river", ""].map(fpt));
            edits.extend(["Ærlig, snø ☃", "+++more", "", long.as_str()].map(caption));
            edits.push(shadow::Edit {
                entries: [("IPTC:Caption-Abstract", "Ved elva"), ("IPTC:Keywords", "+++glacier")]
                    .map(|(field, text)| (field.to_string(), text.to_string()))
                    .to_vec(),
            });
        }
        edits
    };
    let reports = [shadow.reads(&cases), shadow.writes(&cases, &edits)];
    for (what, found) in ["READS", "WRITES"].iter().zip(&reports) {
        report(&format!("SHADOW {what} HEIC {found}"));
    }
    for found in &reports {
        assert!(
            found.passes(),
            "the shadow comparison (HEIC) found differences: {found}"
        );
    }
    let [reads, writes] = &reports;
    assert_eq!(
        shadow::idle_rules(HEIC_RULES, &[reads, writes]),
        Vec::<&str>::new(),
        "a rule that its fixture does not need explains nothing"
    );
}

// ---------------------------------------------------------------------------------------------
// Random layouts, held against the source

/// Other layouts of a photo: what is different, and how.
type Changes<'a> = Vec<(&'static str, &'a dyn Fn(&mut Layout))>;

/// What was made of one layout.
struct Made {
    source: Vec<u8>,
    facts: FileFacts,
    footprint: Footprint,
    new: Vec<u8>,
}

fn field(id: &str) -> plan::FieldDefinition {
    let id = if id == "subject" { "XMP-dc:Subject" } else { id };
    let fields = shadow::fields();
    fields
        .into_iter()
        .find(|field| field.id == id)
        .expect("a field of the edits")
}

/// The plan of an entry, and the file that the native backend prepares of it. `None` where the plan refuses it, and
/// where there is nothing to do.
fn made(source: Vec<u8>, id: &str, entry: &str) -> Option<Made> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.heic");
    std::fs::write(&path, &source).unwrap();
    let facts = commit::examine(&NativeBackend, &path).unwrap();
    let field = field(id);
    let operation = PlannedOperation {
        id: "1".to_string(),
        field_id: field.id.clone(),
        field_fingerprint: field.fingerprint(),
        action: plan::parse_entry(entry, field.kind()).unwrap(),
    };
    let planned = plan::plan_for(&facts, &[field], &[operation]);
    if planned.state != PlanState::Change {
        return None;
    }
    let (new, left) = shadow::prepare(&NativeBackend, &path, &facts, &planned.footprint);
    assert!(!left);
    Some(Made {
        source,
        facts,
        footprint: planned.footprint,
        new: new.expect("what the plan says can be written can be written"),
    })
}

impl Made {
    /// What the transaction finds in a file in the place of the prepared one.
    fn found(&self, bytes: &[u8]) -> Vec<String> {
        let after = Structure::of(bytes);
        let mut found = inspect::compare(&self.facts.structure, &after, &self.footprint.containers);
        found.extend(inspect::compare_inside(
            (&self.facts.structure, &self.source),
            (&after, bytes),
            &self.footprint,
        ));
        match native::read(bytes) {
            Ok(snapshot) => found.extend(plan::verify_snapshot(
                &self.facts.snapshot,
                &snapshot,
                &self.footprint,
                None,
                inspect::moves(&self.facts.structure, &after),
            )),
            Err(refusal) => found.push(refusal.message),
        }
        found
    }
}

/// How many times as much a long run tries: `FASTTAGGER_HEIC_ROUNDS`.
fn times() -> usize {
    let times = std::env::var("FASTTAGGER_HEIC_ROUNDS").ok();
    times.and_then(|times| times.parse().ok()).unwrap_or(1).max(1)
}

/// At least 1,000 layouts a run. Each edit keeps every byte outside of the packet, by the inspector and by the tests'
/// own reading, and is accepted; the same of the edit that follows it.
#[test]
fn every_byte_of_random_layouts_is_kept() {
    let rounds = 1000 * times();
    let mut random = Random(0x4e1c_0001);
    let (mut new, mut replaced, mut refused) = (0, 0, 0);
    for round in 0..rounds {
        let source = heic::random(&mut random).bytes();
        let structure = Structure::of(&source);
        assert_eq!(structure.refusal(), None, "layout {round}");
        let had = structure.has_xmp();
        let Some(first) = made(source, "keywords", "+++new; words") else {
            refused += 1;
            continue;
        };
        assert_eq!(first.found(&first.new), Vec::<String>::new(), "layout {round}");
        let check = |made: &Made, keywords: &[&str]| {
            assert!(
                heic::without_packet(&made.new) == heic::without_packet(&made.source),
                "layout {round}"
            );
            let compressed = heic::taken_apart(&made.new)
                .packet()
                .is_some_and(|(_, p)| p.data[0] == 0x78);
            let held = if compressed { vec![] } else { subject_of(&made.new) };
            let ends = keywords.iter().all(|keyword| held.iter().any(|held| held == keyword));
            assert!(compressed || ends, "layout {round}: {held:?}");
        };
        check(&first, &["new", "words"]);
        if had {
            replaced += 1
        } else {
            new += 1
        }
        // Shorter than it was, and longer.
        for entry in ["---new; words", "+++a longer list; of; many more; keywords"] {
            let Some(second) = made(first.new.clone(), "keywords", entry) else {
                continue;
            };
            assert_eq!(second.found(&second.new), Vec::<String>::new(), "layout {round}");
            check(&second, if entry.starts_with('+') { &["many more"] } else { &[] });
        }
    }
    report(&format!(
        "HEIC LAYOUTS: {rounds} random ones, {new} with a new packet, {replaced} with one that was there, {refused} refused; every byte outside of the packet was kept"
    ));
    assert!(new * 3 > rounds && replaced * 5 > rounds && refused == 0);
}

/// What the oracle makes of the same layouts holds the same items, or its file is damaged: the comparison is with the
/// source, and not with the oracle alone (SPEC.md §10.8).
#[test]
fn what_the_oracle_keeps_of_random_layouts_is_kept() {
    let Some(oracle) = common::oracle_for("random layouts of HEIC") else {
        return;
    };
    let mut random = Random(0x4e1c_0002);
    let dir = tempfile::tempdir().unwrap();
    let (mut compared, mut damaged, mut not_written) = (0, 0, 0);
    for round in 0..60 {
        let source = heic::random(&mut random).bytes();
        let Some(ours) = made(source.clone(), "subject", "new") else {
            continue;
        };
        let path = dir.path().join(format!("{round}.heic"));
        std::fs::write(&path, &source).unwrap();
        let (theirs, _) = shadow::prepare(&oracle, &path, &ours.facts, &ours.footprint);
        let Ok(theirs) = theirs else {
            not_written += 1;
            continue;
        };
        // Every item that is no packet: what it is, and its data.
        let items = |bytes: &[u8]| -> Vec<(u32, [u8; 4], Vec<u8>)> {
            let apart = heic::taken_apart(bytes);
            let own = apart.packet().map(|(id, _)| id);
            let others = apart.items.into_iter().filter(|(id, _)| Some(*id) != own);
            others.map(|(id, item)| (id, item.kind, item.data)).collect()
        };
        assert!(items(&ours.new) == items(&source), "layout {round}");
        if items(&theirs) != items(&source) {
            damaged += 1;
            continue;
        }
        compared += 1;
        let (a, b) = (heic::taken_apart(&ours.new), heic::taken_apart(&theirs));
        assert_eq!(a.primary, b.primary, "layout {round}");
        let links = |apart: &heic::Apart| -> Vec<_> {
            let own = apart.packet().map(|(id, _)| id);
            let mut links: Vec<_> = apart
                .references
                .iter()
                .map(|(kind, from, to)| {
                    // The number of a new item may be another: ours is never that of a group.
                    (*kind, if Some(*from) == own { 0 } else { *from }, to.clone())
                })
                .collect();
            links.sort();
            links
        };
        assert_eq!(links(&a), links(&b), "layout {round}");
        assert_eq!(subject_of_any(&ours.new), subject_of_any(&theirs), "layout {round}");
    }
    report(&format!(
        "HEIC LAYOUTS AND THE ORACLE: {compared} compared, {damaged} damaged by the oracle, {not_written} not written by it"
    ));
    assert!(compared >= 40, "{compared}");
}

/// The oracle takes a packet and a directory of the EXIF block for one where three times the place of the packet is
/// twice the place of the EXIF item with the place of the directory in it, and shows one of them only. A new packet
/// in front of an EXIF block has white space that keeps the two apart.
#[test]
fn the_oracle_reads_a_new_packet_and_the_exif_block_behind_it() {
    let Some(oracle) = common::oracle_for("a new packet in front of an EXIF block") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // A packet that needs no white space, and what it is with the directory at its place behind it.
    let plain = made(heic::photo(None), "subject", "one").unwrap().new;
    let text = heic::taken_apart(&plain).packet().unwrap().1.data.clone();
    let layout = |free: usize, packet: bool| {
        let mut items = vec![heic::exif(2).hidden()];
        let mut references: Vec<(&'static [u8; 4], u32, Vec<u32>)> = vec![(b"cdsc", 2, vec![1])];
        if packet {
            items.push(heic::packet(3, &text).hidden());
            references.push((b"cdsc", 3, vec![1]));
        }
        let mut layout = Layout::simple(items, references);
        layout.top.insert(0, Top::Bytes(heic::boxed(b"free", &vec![0; free])));
        layout.order = vec![3, 2, 1];
        layout.bytes()
    };
    let place = |bytes: &[u8]| heic::taken_apart(bytes).packet().unwrap().1.pieces[0].0;
    // Three times the place is twice that of the item behind it (and 10 and 8 bytes into that).
    let wanted = 2 * text.len() + 10 + 8;
    let free = wanted - place(&layout(0, true));
    assert_eq!(place(&layout(free, true)), wanted);
    let read = |bytes: &[u8], name: String| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let read = oracle
            .read(&fasttagger_core::commit::Reading::of(&path).unwrap())
            .unwrap();
        let has = |group: &str, name: &str| read.first(&TagId::new(group, name)).is_some();
        (
            has("XMP-dc", "Subject"),
            has("IFD0", "Orientation"),
            has("ExifTool", "Warning"),
        )
    };
    let (subject, orientation, warning) = read(&layout(free, true), "control.heic".to_string());
    assert!(warning && subject != orientation, "the oracle shows one of them only");
    for more in (0..4000).step_by(250) {
        let source = layout(free.saturating_sub(600) + more, false);
        let first = made(source, "subject", "one").unwrap();
        let name = format!("{more}.heic");
        assert_eq!(read(&first.new, name.clone()), (true, true, false), "{more}");
        // An edit of it makes it longer, and shorter.
        for entry in ["+++two; three; four; five; a somewhat longer keyword", "x"] {
            let second = made(first.new.clone(), "subject", entry).unwrap();
            assert_eq!(read(&second.new, name.clone()), (true, true, false), "{more}: {entry}");
        }
    }
}

fn subject_of_any(bytes: &[u8]) -> Option<MetadataValue> {
    let read = native::read(bytes).unwrap();
    read.first(&TagId::new("XMP-dc", "Subject")).map(|o| o.value.clone())
}

// ---------------------------------------------------------------------------------------------
// The check of a prepared file (SPEC.md §9.3)

/// Small photos with something of everything.
fn rich() -> Vec<(&'static str, Vec<u8>)> {
    let tail = |layout: &mut Layout| {
        layout.top.push(Top::Film(1, false, true));
        layout.top.push(Top::Bytes(heic::motion_part()));
        layout.top.insert(1, Top::Bytes(heic::boxed(b"Wxyz", b"unknown")));
        layout.extra.push(heic::group(99, &[1]));
        layout.zeros = 3;
        layout.gap = b"gap".to_vec();
    };
    let mut with = heic::tone_mapped(vec![
        (heic::xmp(7, &["old", "river"]), vec![3, 5]),
        (heic::xmp(8, &["map"]), vec![4]),
    ]);
    tail(&mut with);
    let mut without = heic::tone_mapped(vec![]);
    tail(&mut without);
    without.base = 4;
    without.items.iter_mut().for_each(|item| item.based = true);
    let mut pieces = heic::phone(1, 2, None);
    tail(&mut pieces);
    pieces.index = 4;
    pieces
        .items
        .iter_mut()
        .filter(|item| item.method == 0)
        .for_each(|item| item.pieces = 2);
    vec![
        ("with a packet", with.bytes()),
        ("without", without.bytes()),
        ("in pieces", pieces.bytes()),
        ("compressed", heic::photo(Some(heic::deflated(2, &["old", "river"])))),
    ]
}

/// The control of the check: no bit of a prepared file can be another one. A usual run plants one in each byte, a
/// long one all eight.
#[test]
fn every_bit_of_a_prepared_file_is_checked() {
    let mut planted = 0;
    let is_long = times() > 1;
    for (name, source) in rich() {
        let made = made(source, "keywords", "new; river").unwrap();
        assert_eq!(made.found(&made.new), Vec::<String>::new(), "{name}: the control");
        let (start, end) = {
            let apart = heic::taken_apart(&made.new);
            let (at, length) = apart.packet().unwrap().1.pieces[0];
            (at, at + length)
        };
        let is_new = !made.facts.structure.has_xmp();
        for at in 0..made.new.len() {
            for bit in 0..8 {
                // The text of a packet is checked as that of a JPEG is: one bit of each of its bytes is enough, and
                // a new one is only held to say nothing else.
                if (start..end).contains(&at) && (bit > 0 || is_new) {
                    continue;
                }
                if !is_long && bit != at % 8 && !(start..end).contains(&at) {
                    continue;
                }
                let mut bytes = made.new.clone();
                bytes[at] ^= 1 << bit;
                planted += 1;
                assert!(
                    !made.found(&bytes).is_empty(),
                    "{name}: bit {bit} of byte {at} of {}",
                    made.new.len()
                );
            }
        }
        for length in [0, 1, made.new.len() / 2, made.new.len() - 1] {
            assert!(!made.found(&made.new[..length]).is_empty(), "{name}: cut to {length}");
        }
        for tail in [&b"\0"[..], b"x", b"\0\0\0\x08free"] {
            let longer = [&made.new[..], tail].concat();
            assert!(!made.found(&longer).is_empty(), "{name}: {tail:?} behind it");
        }
    }
    report(&format!("HEIC CHECK: {planted} planted changes, each of them found"));
}

// ---------------------------------------------------------------------------------------------
// Turns

/// The plan of a turn of the picture, and the file that the native backend prepares of it.
fn made_turn(source: Vec<u8>, turn: plan::Turn) -> Made {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.heic");
    std::fs::write(&path, &source).unwrap();
    let facts = commit::examine(&NativeBackend, &path).unwrap();
    let field = plan::orientation_field();
    let now = plan::read_field(field, &facts.snapshot, &facts.profile);
    let operation = PlannedOperation {
        id: "1".to_string(),
        field_id: field.id.clone(),
        field_fingerprint: field.fingerprint(),
        action: EditAction::Set(plan::turned(&now, turn).unwrap()),
    };
    let planned = plan::plan_for(&facts, &[], &[operation]);
    assert_eq!(planned.state, PlanState::Change, "{:?}", planned.footprint);
    let (new, left) = shadow::prepare(&NativeBackend, &path, &facts, &planned.footprint);
    assert!(!left);
    Made {
        source,
        facts,
        footprint: planned.footprint,
        new: new.expect("what the plan says can be written can be written"),
    }
}

/// Turned photos with something of everything: rotations that are shared, own and new, mirrors, a tile that has the
/// picture's rotation, a packet and EXIF in the media data, a film, an unknown box, positions behind a base.
fn turned_rich() -> Vec<(&'static str, Vec<u8>)> {
    use heic::with_turns;
    let rotation: (&[u8; 4], u8) = (b"irot", 3);
    let mut picture = heic::grid(3, 1, 2);
    picture.properties.retain(|property| &property[4..8] != b"irot");
    let items = vec![
        with_turns(heic::coded(1, 1).hidden(), &[rotation]),
        heic::coded(2, 2).hidden(),
        with_turns(picture, &[rotation]),
        with_turns(heic::coded(4, 9), &[rotation, (b"imir", 1)]).hidden(),
        with_turns(heic::gain_map(5, 5), &[rotation]),
        heic::exif(6).hidden(),
        heic::xmp(7, &["kept"]).hidden(),
    ];
    let references = vec![
        (b"dimg", 3, vec![1, 2]),
        (b"thmb", 4, vec![3]),
        (b"auxl", 5, vec![3]),
        (b"cdsc", 6, vec![3]),
        (b"cdsc", 7, vec![3]),
    ];
    let mut phone = Layout::new(3, items, references);
    phone.essential = true;
    phone.top.push(Top::Film(1, false, true));
    phone.top.insert(1, Top::Bytes(heic::boxed(b"Wxyz", b"unknown")));
    let mut bare = Layout::simple(vec![heic::coded(2, 4).hidden()], vec![(b"thmb", 2, vec![1])]);
    bare.base = 4;
    bare.iloc = 2;
    bare.index = 4;
    bare.items.iter_mut().for_each(|item| item.based = true);
    let mirrored = Layout::simple(
        vec![with_turns(heic::coded(2, 4), &[(b"imir", 1)]).hidden()],
        vec![(b"thmb", 2, vec![1])],
    );
    let mut mirrored = mirrored;
    mirrored.items[0] = with_turns(heic::coded(1, 1), &[(b"irot", 2), (b"imir", 0)]);
    // A tone-mapped picture whose size the picture shares (landscape, the Samsung S25 Ultra's), and one
    // of its own (portrait); a stereo pair.
    let landscape = heic::toned_phone(None, true);
    let mut portrait = heic::toned_phone(Some(3), false);
    portrait.items.push(heic::xmp(9, &["kept"]).hidden());
    portrait.references.push((b"cdsc", 9, vec![3, 6]));
    let stereo = heic::stereo_pair(&[(b"irot", 1)], &[]);
    vec![
        ("phone", phone.bytes()),
        ("bare", bare.bytes()),
        ("mirrored", mirrored.bytes()),
        ("tone-mapped landscape", landscape.bytes()),
        ("tone-mapped portrait", portrait.bytes()),
        ("stereo pair", stereo.bytes()),
    ]
}

/// Random layouts with random turns of their pictures and thumbnails, each turned right and then left: each turn is
/// accepted by the check (no false alarm), and shows each picture that belongs to the picture turned by the quarter,
/// and every other item as it was, by the tests' own reader.
#[test]
fn every_turn_of_random_layouts_is_accepted_and_turns_what_it_must() {
    let rounds = 500 * times();
    let mut random = Random(0x4e1c_7a17);
    let mut turned = 0;
    let mut refused: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let one: [&[(&[u8; 4], u8)]; 9] = [
        &[],
        &[(b"irot", 0)],
        &[(b"irot", 1)],
        &[(b"irot", 3)],
        &[(b"imir", 0)],
        &[(b"imir", 1)],
        &[(b"irot", 2), (b"imir", 1)],
        &[(b"irot", 1), (b"imir", 0)],
        &[(b"irot", 3), (b"imir", 0)],
    ];
    for round in 0..rounds {
        let mut layout = heic::random(&mut random);
        layout.essential = random.chance(50);
        // The rotation of the grid of the tests goes where another one is given.
        let primary = layout.primary;
        for item in layout.items.iter_mut() {
            let belongs = item.id == primary || random.chance(30);
            if belongs && item.kind != *b"tmap" {
                let turns = random.pick(&one);
                if !turns.is_empty() {
                    item.properties
                        .retain(|property| &property[4..8] != b"irot" && &property[4..8] != b"imir");
                }
                *item = heic::with_turns(item.clone(), turns);
            }
        }
        // A tone-mapped picture that is as large as the picture becomes as large as the picture is shown.
        let of_primary = layout.items.iter().find(|item| item.id == primary).unwrap();
        let size = heic::size_of(of_primary).unwrap();
        let rotation = of_primary.properties.iter().find(|property| &property[4..8] == b"irot");
        let shown = match rotation.map_or(0, |property| property[8]) % 2 {
            1 => (size.1, size.0),
            _ => size,
        };
        for item in layout.items.iter_mut().filter(|item| item.kind == *b"tmap") {
            if heic::size_of(item) == Some(size) {
                *item = heic::sized(item.clone(), shown);
            }
        }
        let source = layout.bytes();
        let structure = Structure::of(&source);
        let Structure::Heic(heic_structure) = &structure else {
            panic!("layout {round}")
        };
        let problem = structure.refusal().map(|refusal| refusal.message);
        if let Some(problem) = problem.or(heic_structure.turn_problem.map(str::to_string)) {
            *refused.entry(problem).or_default() += 1;
            continue;
        }
        let belongs: Vec<u32> = heic_structure.turned.clone();
        let toned: Vec<u32> = heic_structure.tone_maps.clone();
        let mut bytes = source;
        for turn in [plan::Turn::Right, plan::Turn::Left] {
            let made = made_turn(bytes.clone(), turn);
            assert_eq!(made.found(&made.new), Vec::<String>::new(), "layout {round} {turn:?}");
            let (before, after) = (heic::turns(&made.source).0, heic::turns(&made.new).0);
            for (item, turns) in &before {
                let now = after.get(item).map_or(&[][..], Vec::as_slice);
                match belongs.contains(item) {
                    true => assert_eq!(
                        heic::shown(now),
                        heic::after(heic::shown(turns), turn),
                        "layout {round}: {item}"
                    ),
                    false => assert_eq!(now, turns.as_slice(), "layout {round}: {item}"),
                }
            }
            // The size of a tone-mapped picture turns with its picture; every other one stays.
            let (sizes_before, sizes_after) = (heic::sizes(&made.source), heic::sizes(&made.new));
            for (item, (width, height)) in &sizes_before {
                let expected = match toned.contains(item) {
                    true => (*height, *width),
                    false => (*width, *height),
                };
                assert_eq!(
                    sizes_after.get(item),
                    Some(&expected),
                    "layout {round}: the size of {item}"
                );
            }
            // Every byte of the data of the items is as it was.
            let data = |bytes: &[u8]| -> Vec<Vec<u8>> {
                heic::taken_apart(bytes)
                    .items
                    .into_values()
                    .map(|item| item.data)
                    .collect()
            };
            assert_eq!(data(&made.new), data(&made.source), "layout {round} {turn:?}");
            bytes = made.new;
        }
        turned += 1;
    }
    report(&format!(
        "HEIC TURNED LAYOUTS: {rounds} random ones, {turned} turned right and left; not turned: {refused:?}"
    ));
    assert!(turned * 2 > rounds, "{turned} of {rounds}");
    // A tone-mapped picture of another size, a group that holds what does not turn, or of a kind that does not.
    let expected = [
        "a tone-mapped picture of it",
        "group of pictures",
        "a picture of its group",
    ];
    for reason in refused.keys() {
        assert!(expected.iter().any(|known| reason.contains(known)), "{reason}");
    }
}

/// The control of the check of a turn: no bit of a turned file can be another one, no two bytes of its tables can
/// change places, and it cannot be cut or be longer. A usual run plants one bit in each byte, a long one all eight.
#[test]
fn every_bit_of_a_turned_file_is_checked() {
    let mut planted = 0;
    let is_long = times() > 1;
    for (name, source) in turned_rich() {
        for turn in [plan::Turn::Right, plan::Turn::Left] {
            let made = made_turn(source.clone(), turn);
            assert_eq!(
                made.found(&made.new),
                Vec::<String>::new(),
                "{name} {turn:?}: the control"
            );
            assert!(made.footprint.containers.contains(&Container::ItemProperties));
            for at in 0..made.new.len() {
                for bit in 0..8 {
                    if !is_long && bit != at % 8 {
                        continue;
                    }
                    let mut bytes = made.new.clone();
                    bytes[at] ^= 1 << bit;
                    planted += 1;
                    assert!(
                        !made.found(&bytes).is_empty(),
                        "{name} {turn:?}: bit {bit} of byte {at} of {}",
                        made.new.len()
                    );
                }
            }
            // Two bytes of the tables that change places.
            let apart = heic::boxes_of(&made.new, 0, made.new.len());
            let (_, _, from, to) = *apart.iter().find(|(kind, ..)| kind == b"meta").unwrap();
            for at in from..to - 1 {
                if made.new[at] == made.new[at + 1] {
                    continue;
                }
                let mut bytes = made.new.clone();
                bytes.swap(at, at + 1);
                planted += 1;
                assert!(
                    !made.found(&bytes).is_empty(),
                    "{name} {turn:?}: bytes {at} and {} swapped",
                    at + 1
                );
            }
            for length in [0, 1, made.new.len() / 2, made.new.len() - 1] {
                assert!(!made.found(&made.new[..length]).is_empty(), "{name}: cut to {length}");
            }
            let longer = [&made.new[..], b"\0"].concat();
            assert!(!made.found(&longer).is_empty(), "{name}: a zero behind it");
            // The untouched source is no turned file either.
            assert!(!made.found(&made.source).is_empty(), "{name} {turn:?}: the source");
        }
    }
    report(&format!(
        "HEIC TURN CHECK: {planted} planted changes, each of them found"
    ));
}

/// Boxes, items, entries and pieces that go, come or change places are found, also where every other number is
/// right.
#[test]
fn boxes_and_entries_that_go_come_or_move_are_found() {
    // The same photo in other layouts, each in the place of the prepared file.
    let packet = |keywords: &[&str]| heic::xmp(3, keywords);
    let base = || {
        let items = vec![heic::exif(2), packet(&["new"])];
        Layout::simple(items, vec![(b"cdsc", 2, vec![1]), (b"cdsc", 3, vec![1])])
    };
    let source = {
        let mut layout = base();
        layout.items[2] = packet(&["old"]);
        layout.top.push(Top::Bytes(heic::boxed(b"free", b"a")));
        layout
            .top
            .push(Top::Bytes(heic::boxed(b"uuid", b"0123456789abcdef-private")));
        layout.bytes()
    };
    let made = made(source, "subject", "new").unwrap();
    let expected = |change: &dyn Fn(&mut Layout)| {
        let mut layout = base();
        layout.top.push(Top::Bytes(heic::boxed(b"free", b"a")));
        layout
            .top
            .push(Top::Bytes(heic::boxed(b"uuid", b"0123456789abcdef-private")));
        change(&mut layout);
        layout.bytes()
    };
    assert_eq!(made.found(&expected(&|_| {})), Vec::<String>::new(), "the control");
    let changes: Changes<'_> = vec![
        ("a box in front of another", &|layout| layout.top.swap(2, 3)),
        ("the media data behind a box", &|layout| layout.top.swap(1, 2)),
        ("a box less", &|layout| drop(layout.top.pop())),
        ("a box more", &|layout| {
            layout.top.push(Top::Bytes(heic::boxed(b"free", b"a")))
        }),
        ("more media data", &|layout| layout.top.push(Top::MoreMedia(Vec::new()))),
        ("the length in eight bytes", &|layout| layout.media = heic::Length::Long),
        ("zeros behind", &|layout| layout.zeros = 1),
        ("another picture", &|layout| layout.primary = 2),
        ("items in another order", &|layout| layout.items.swap(1, 2)),
        ("an item more", &|layout| layout.items.push(heic::coded(9, 9))),
        ("an item less", &|layout| drop(layout.items.remove(1))),
        ("hidden now", &|layout| layout.items[2].hidden = true),
        ("named now", &|layout| layout.items[1].name = "x"),
        ("another number", &|layout| {
            layout.items[2].id = 4;
            layout.references[1].1 = 4;
        }),
        ("references in another order", &|layout| layout.references.swap(0, 1)),
        ("a reference more", &|layout| {
            layout.references.push((b"cdsc", 3, vec![2]))
        }),
        ("a reference to more", &|layout| layout.references[1].2.push(2)),
        ("data in another order", &|layout| layout.order = vec![2, 1, 3]),
        ("the packet in front", &|layout| layout.order = vec![3, 1, 2]),
        ("the packet between", &|layout| layout.order = vec![1, 3, 2]),
        ("a gap behind the pieces", &|layout| layout.gap = b"x".to_vec()),
        ("data in two pieces", &|layout| layout.items[0].pieces = 2),
        ("the packet in two pieces", &|layout| layout.items[2].pieces = 2),
        ("wider positions", &|layout| layout.offset = 8),
        ("a base", &|layout| layout.base = 4),
        ("another table of places", &|layout| layout.iloc = 0),
        ("the places first", &|layout| layout.places_first = true),
        ("another property", &|layout| {
            layout.items[0].properties.push(heic::extent(1, 1))
        }),
        ("another brand", &|layout| layout.brands.push(b"heix")),
        ("a box of tables more", &|layout| {
            layout.extra.push(heic::group(50, &[1]))
        }),
        ("compressed", &|layout| layout.items[2] = heic::deflated(3, &["new"])),
        ("without bytes", &|layout| layout.items[2] = heic::packet(3, b"")),
        ("no packet", &|layout| {
            layout.items.remove(2);
            layout.references.remove(1);
        }),
        ("another keyword", &|layout| layout.items[2] = heic::xmp(3, &["neW"])),
        ("another picture's data", &|layout| {
            layout.items[0].data.as_mut().unwrap()[9] ^= 1
        }),
    ];
    for (what, change) in &changes {
        assert!(!made.found(&expected(change)).is_empty(), "{what}");
    }
}

/// A new packet is held to its place, its number, its entries and what it describes.
#[test]
fn a_new_packet_is_held_to_its_form() {
    let base = || heic::tone_mapped(vec![]);
    let made = made(base().bytes(), "subject", "new").unwrap();
    let text = heic::taken_apart(&made.new).packet().unwrap().1.data.clone();
    let order = vec![7, 1, 2, 4, 6];
    let expected = |change: &dyn Fn(&mut Layout)| {
        let mut layout = heic::tone_mapped(vec![(heic::packet(7, &text).hidden(), vec![3, 5])]);
        layout.order = order.clone();
        change(&mut layout);
        layout.bytes()
    };
    assert!(
        expected(&|_| {}) == made.new,
        "the same bytes as a file that is laid out with the packet"
    );
    let changes: Changes<'_> = vec![
        ("not first", &|layout| layout.order = vec![1, 7, 2, 4, 6]),
        ("last", &|layout| layout.order.clear()),
        ("not hidden", &|layout| layout.items[6].hidden = false),
        ("named", &|layout| layout.items[6].name = "XMP"),
        ("with a coding", &|layout| layout.items[6].coding = Some("")),
        ("protected", &|layout| layout.items[6].protection = 1),
        ("another number", &|layout| {
            layout.items[6].id = 8;
            layout.order[0] = 8;
            layout.references[4].1 = 8;
        }),
        ("the picture alone", &|layout| layout.references[4].2 = vec![3]),
        ("another order", &|layout| layout.references[4].2 = vec![5, 3]),
        ("the gain map too", &|layout| layout.references[4].2.push(4)),
        ("its entry first", &|layout| layout.items.rotate_right(1)),
        ("its reference first", &|layout| layout.references.rotate_right(1)),
    ];
    for (what, change) in &changes {
        assert!(!made.found(&expected(change)).is_empty(), "{what}");
    }
}

// ---------------------------------------------------------------------------------------------
// What is refused, and what is announced

fn refused(lab: &Lab, path: &Path, field: &str) -> Refusal {
    let staged = lab.stage_field(path, field, "one; two");
    assert_eq!(staged.staged.len(), 1, "{:?}", staged.not_staged);
    let mut report = lab.write();
    lab.engine.discard(&[staged.staged[0].id.clone()]).unwrap();
    match report.files.remove(0).1 {
        FileOutcome::Refused(refusal) => refusal,
        other => unreachable!("{}: {other:?}", path.display()),
    }
}

/// A field with an IPTC tag that has no XMP tag in its place ([`plan::in_xmp_instead`]), staged for a HEIC: nothing is
/// staged, the photo is named with the reason, and its panel shows the field read-only with the same reason (SPEC.md
/// §6.5, §3.7 "unsupported items stay visible"). The photo stays as it is.
fn refused_at_staging(lab: &Lab, path: &Path, field: &str) {
    let before = std::fs::read(path).unwrap();
    let expected = fasttagger_core::heic::no_place_for_iptc();
    assert_eq!(expected.code, RefusalCode::UnsupportedProfile);
    assert!(expected.message.contains("a HEIC file has no place for IPTC tags"));
    let staged = lab.stage_field(path, field, "one; two");
    assert!(staged.staged.is_empty(), "{field}: {:?}", staged.staged);
    let named = (path.to_string_lossy().into_owned(), Reason::Refused(expected.clone()));
    assert_eq!(staged.not_staged, [named], "{field}");
    let view = lab.engine.view(path).unwrap();
    assert_eq!(view.read_only, None, "{field}: the photo itself can be edited");
    let shown = view.field(field).expect(field);
    assert_eq!(shown.read_only.as_ref(), Some(&expected), "{field}");
    assert!(lab.engine.pending().unwrap().is_empty(), "{field}");
    assert!(std::fs::read(path).unwrap() == before, "{field}");
}

#[test]
fn what_cannot_be_verified_is_refused_with_its_reason_and_stays_as_it_is() {
    let lab = Lab::new();
    let files = heic::unverifiable().into_iter().chain(heic::unverifiable_xmp());
    for (name, bytes, reason) in files {
        let path = photo(&lab, &format!("{name}.heic"), &bytes);
        let view = lab.engine.view(&path).unwrap();
        let refusal = view.read_only.expect(name);
        assert_eq!(refusal.code, RefusalCode::UnsupportedProfile, "{name}");
        assert!(refusal.message.contains(reason), "{name}: {}", refusal.message);
        let refusal = refused(&lab, &path, "keywords");
        assert!(refusal.message.contains(reason), "{name}: {}", refusal.message);
        assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
    }
}

/// What the writer refuses is refused by the inspector as well, and the other way round: neither goes by the other.
#[test]
fn the_writer_and_the_inspector_refuse_the_same_files() {
    let footprint = made(heic::photo(None), "subject", "new").unwrap().footprint;
    let files = heic::unverifiable().into_iter().chain(heic::unverifiable_xmp());
    for (name, bytes, _) in files {
        let structure = Structure::of(&bytes);
        assert!(structure.refusal_for(&[Container::Xmp]).is_some(), "{name}");
        assert!(NativeBackend.capabilities(&bytes, &footprint).is_err(), "{name}");
    }
    for profile in heic::all() {
        let structure = Structure::of(&profile.bytes);
        assert_eq!(structure.refusal_for(&[Container::Xmp]), None, "{}", profile.name);
    }
}

/// What a review says of IPTC tags that are written as XMP in a photo, in its order.
fn said_in_xmp(footprint: &Footprint) -> Vec<&'static str> {
    let notes = footprint.side_effects.iter();
    let known = |note: &String| {
        [plan::KEYWORDS_IN_XMP, plan::CAPTION_IN_XMP]
            .into_iter()
            .find(|n| n == note)
    };
    notes.filter_map(known).collect()
}

/// The tags that the review says a write of the one pending photo changes, and what it says of IPTC tags that are
/// XMP there.
fn reviewed(lab: &Lab) -> (Vec<String>, Vec<&'static str>) {
    let review = lab.engine.review().unwrap();
    assert_eq!(review.plans.len(), 1);
    let footprint = &review.plans[0].footprint;
    assert!(!footprint.renew_digest, "no digest in a HEIC");
    let tags = footprint.effects.iter().map(|effect| effect.tag.to_string()).collect();
    (tags, said_in_xmp(footprint))
}

const KEYWORDS: &[&str] = &[plan::KEYWORDS_IN_XMP];
const CAPTION: &[&str] = &[plan::CAPTION_IN_XMP];

/// IPTC has no place in a HEIC (SPEC.md §6.5). A field whose only keyword tag is
/// `IPTC:Keywords`, FPT's default field, reads and writes `XMP-dc:Subject` there; one with an XMP tag as well writes
/// the XMP tag, as ExifTool does. The review says so. `MWG:Keywords` is the XMP tag alone, and says nothing. A field
/// with another IPTC tag is refused with the reason. Everything but the packet stays.
#[test]
fn a_field_that_writes_iptc_keywords_writes_xmp_keywords_in_a_heic() {
    if !common::writes_here("HEIC") {
        return;
    }
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let like = |id: &str, tags: &[&str]| {
        let mut field = fields.iter().find(|field| field.id == "keywords").unwrap().clone();
        (field.id, field.label) = (id.to_string(), id.to_string());
        field.tags = tags.iter().map(|tag| (*tag).to_string()).collect();
        field
    };
    let more = [
        like("iptc", &["IPTC:Keywords"]),
        like("both", &["XMP-dc:Subject", "IPTC:Keywords"]),
        like("paths", &["IPTC:Keywords", "XMP-lr:HierarchicalSubject"]),
        like("by-line", &["IPTC:Keywords", "IPTC:By-line"]),
    ];
    fields.extend(more);
    lab.engine.set_fields(fields);
    // A phone's layout: tiles, a grid, a thumbnail, an EXIF item and the packet.
    let packet = synth::xmp_packet(&["old"]);
    let source = heic::phone(2, 2, Some(packet.as_bytes())).bytes();
    let path = photo(&lab, "a.heic", &source);
    let committed = |lab: &Lab| matches!(lab.write().files[0].1, FileOutcome::Committed { .. });
    assert_eq!(lab.field(&path, "iptc"), "old;", "the field shows the XMP keywords");
    assert_eq!(lab.field(&path, "paths"), "", "the field shows its XMP tag");

    lab.stage_field(&path, "iptc", "+++new");
    assert_eq!(reviewed(&lab), (vec!["XMP-dc:Subject".to_string()], KEYWORDS.to_vec()));
    assert!(committed(&lab));
    assert_eq!(subject_of(&std::fs::read(&path).unwrap()), ["old", "new"]);
    assert_eq!(
        (lab.field(&path, "iptc"), lab.keywords(&path)),
        ("old; new;".into(), "old; new;".into())
    );
    // IPTC's limit of 64 bytes for a keyword is not that of XMP (SPEC.md §6.5).
    let long = "x".repeat(70);
    let staged = lab.stage_field(&path, "iptc", &format!("new; {long}"));
    assert_eq!(staged.staged.len(), 1, "{:?}", staged.not_staged);
    assert!(committed(&lab));
    assert_eq!(subject_of(&std::fs::read(&path).unwrap()), ["new", long.as_str()]);

    lab.stage_field(&path, "both", "one; two");
    assert_eq!(reviewed(&lab), (vec!["XMP-dc:Subject".to_string()], KEYWORDS.to_vec()));
    assert!(committed(&lab));
    assert_eq!(lab.field(&path, "iptc"), "one; two;");

    lab.stage_field(&path, "paths", "a|b");
    assert_eq!(
        reviewed(&lab),
        (vec!["XMP-lr:HierarchicalSubject".to_string()], KEYWORDS.to_vec())
    );
    assert!(committed(&lab));
    assert_eq!(
        (lab.field(&path, "paths"), lab.keywords(&path)),
        ("a|b;".into(), "one; two;".into())
    );

    lab.stage(&path, "+++three");
    assert_eq!(reviewed(&lab), (vec!["XMP-dc:Subject".to_string()], vec![]));
    assert!(committed(&lab));

    refused_at_staging(&lab, &path, "by-line");
    let written = std::fs::read(&path).unwrap();
    assert!(
        heic::without_packet(&written) == heic::without_packet(&source),
        "only the packet changed"
    );
    let exif = |bytes: &[u8]| {
        let read = native::read(bytes).unwrap();
        read.occurrences
            .into_iter()
            .filter(|o| o.family0 == "EXIF")
            .collect::<Vec<_>>()
    };
    assert!(
        !exif(&source).is_empty() && exif(&written) == exif(&source),
        "the EXIF item is read as it was"
    );
}

/// The XMP description of a HEIC in a language (`Description-de`), read by the native reader.
fn description_of(bytes: &[u8], name: &str) -> Option<String> {
    let read = native::read(bytes).unwrap();
    match read.first(&TagId::new("XMP-dc", name)).map(|o| &o.value) {
        Some(MetadataValue::Scalar(text)) => Some(text.clone()),
        None => None,
        other => unreachable!("{name}: {other:?}"),
    }
}

/// A packet with the keyword "old" and a description in the default language, with a line break, and in German.
fn packet_with_a_description() -> String {
    let description = "<dc:description><rdf:Alt><rdf:li xml:lang='x-default'>line one&#xA;line two, ø</rdf:li>\
                       <rdf:li xml:lang='de'>Deutsch</rdf:li></rdf:Alt></dc:description>";
    let packet = synth::xmp_packet(&["old"]);
    let at = packet.find("<dc:subject>").unwrap();
    [&packet[..at], description, &packet[at..]].concat()
}

/// IPTC has no place in a HEIC (SPEC.md §6.5). A field whose only tag is
/// `IPTC:Caption-Abstract`, FPT's Caption field, reads and writes `XMP-dc:Description` there in the default
/// language, and the other languages stay; one with an XMP tag as well reads and writes its XMP tag. The review says
/// so. A line break that the caption holds and letters other than ASCII are kept, and IPTC's limit of 2,000 bytes
/// does not hold. A field with another IPTC tag is refused. Everything but the packet stays.
#[test]
fn a_field_that_writes_the_iptc_caption_writes_the_xmp_description_in_a_heic() {
    if !common::writes_here("HEIC") {
        return;
    }
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let like = |id: &str, tags: &[&str]| {
        let mut field = fields.iter().find(|field| field.id == "caption").unwrap().clone();
        (field.id, field.label) = (id.to_string(), id.to_string());
        field.tags = tags.iter().map(|tag| (*tag).to_string()).collect();
        field
    };
    let more = [
        like("iptc", &["IPTC:Caption-Abstract"]),
        like("both", &["XMP-dc:Description", "IPTC:Caption-Abstract"]),
        like("headline", &["IPTC:Caption-Abstract", "XMP-photoshop:Headline"]),
        like("iptc-headline", &["IPTC:Caption-Abstract", "IPTC:Headline"]),
        like("object-name", &["IPTC:ObjectName"]),
    ];
    fields.extend(more);
    lab.engine.set_fields(fields);
    let packet = packet_with_a_description();
    let source = heic::phone(2, 2, Some(packet.as_bytes())).bytes();
    let path = photo(&lab, "a.heic", &source);
    let committed = |lab: &Lab| matches!(lab.write().files[0].1, FileOutcome::Committed { .. });
    let now = |name: &str| description_of(&std::fs::read(&path).unwrap(), name);
    let german = Some("Deutsch".to_string());
    assert_eq!(
        lab.field(&path, "iptc"),
        "line one\nline two, ø",
        "the field shows the XMP description"
    );
    assert_eq!(lab.field(&path, "headline"), "", "the field shows its XMP tag");

    lab.stage_field(&path, "iptc", "+++and ☃");
    assert_eq!(
        reviewed(&lab),
        (vec!["XMP-dc:Description".to_string()], CAPTION.to_vec())
    );
    assert!(committed(&lab));
    let appended = "line one\nline two, ø and ☃";
    assert_eq!(now("Description").as_deref(), Some(appended));
    assert_eq!(now("Description-de"), german, "the other language stays");
    assert_eq!(
        (lab.field(&path, "iptc"), lab.keywords(&path)),
        (appended.into(), "old;".into())
    );

    // IPTC's limit of 2,000 bytes for a caption is not that of XMP.
    let long = "ø".repeat(1100);
    let staged = lab.stage_field(&path, "iptc", &long);
    assert_eq!(staged.staged.len(), 1, "{:?}", staged.not_staged);
    assert!(committed(&lab));
    assert_eq!(now("Description"), Some(long));

    lab.stage_field(&path, "both", "Ærlig, snø ☃");
    assert_eq!(
        reviewed(&lab),
        (vec!["XMP-dc:Description".to_string()], CAPTION.to_vec())
    );
    assert!(committed(&lab));
    assert_eq!(lab.field(&path, "iptc"), "Ærlig, snø ☃");

    lab.stage_field(&path, "headline", "A headline");
    assert_eq!(
        reviewed(&lab),
        (vec!["XMP-photoshop:Headline".to_string()], CAPTION.to_vec())
    );
    assert!(committed(&lab));
    assert_eq!(
        (lab.field(&path, "headline"), lab.field(&path, "iptc")),
        ("A headline".into(), "Ærlig, snø ☃".into())
    );

    // A cleared caption takes out the default language alone.
    lab.stage_field(&path, "iptc", "");
    assert_eq!(
        reviewed(&lab),
        (vec!["XMP-dc:Description".to_string()], CAPTION.to_vec())
    );
    assert!(committed(&lab));
    assert_eq!((now("Description"), now("Description-de")), (None, german));

    let before = std::fs::read(&path).unwrap();
    for field in ["iptc-headline", "object-name"] {
        refused_at_staging(&lab, &path, field);
    }
    assert!(
        heic::without_packet(&before) == heic::without_packet(&source),
        "only the packet changed"
    );
}

/// A field with an IPTC tag that has no XMP tag in its place, `IPTC:By-line`, staged for a JPEG and a HEIC together
/// (SPEC.md §6.5, §3.7): the JPEG's edit is staged and written, and the HEIC is named with the reason and stays
/// as it is. The panel of the two shows the field as editable (the JPEG takes it), of the HEIC alone read-only. Below
/// staging, the write still refuses such an edit of a HEIC: the plan, the structure and the backend each do.
#[test]
fn a_field_with_another_iptc_tag_is_staged_for_a_jpeg_and_refused_for_a_heic_beside_it() {
    if !common::writes_here("HEIC") {
        return;
    }
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let mut by_line = fields.iter().find(|field| field.id == "keywords").unwrap().clone();
    (by_line.id, by_line.label) = ("by-line".to_string(), "By-line".to_string());
    by_line.tags = vec!["IPTC:By-line".to_string()];
    fields.push(by_line.clone());
    lab.engine.set_fields(fields);
    let jpeg_bytes = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    let jpeg = photo(&lab, "a.jpg", &jpeg_bytes);
    let source = heic::phone(2, 2, Some(synth::xmp_packet(&["old"]).as_bytes())).bytes();
    let path = photo(&lab, "b.heic", &source);
    let refusal = fasttagger_core::heic::no_place_for_iptc();

    let both = [jpeg.clone(), path.clone()];
    let selection = lab
        .engine
        .view_selection(&both, &|| false, &mut |_| {})
        .unwrap()
        .unwrap();
    let field = selection
        .fields
        .iter()
        .find(|field| field.field_id == "by-line")
        .unwrap();
    assert_eq!(
        (field.read_only.as_ref(), selection.read_only.as_slice()),
        (None, &[][..])
    );
    let alone = lab
        .engine
        .view_selection(&both[1..], &|| false, &mut |_| {})
        .unwrap()
        .unwrap();
    let field = alone.fields.iter().find(|field| field.field_id == "by-line").unwrap();
    assert_eq!(field.read_only.as_ref(), Some(&refusal));

    let staged = lab
        .engine
        .stage(&StageRequest {
            files: both.to_vec(),
            field_id: "by-line".to_string(),
            text: "Ann; Bo".to_string(),
        })
        .unwrap();
    let staged_for: Vec<&str> = staged.staged.iter().map(|op| op.path.as_str()).collect();
    assert_eq!(staged_for, [jpeg.to_string_lossy()], "{:?}", staged.not_staged);
    let named = (path.to_string_lossy().into_owned(), Reason::Refused(refusal.clone()));
    assert_eq!(staged.not_staged, [named]);
    let report = lab.write();
    assert_eq!(report.files.len(), 1, "{report:?}");
    assert!(matches!(report.files[0].1, FileOutcome::Committed { .. }), "{report:?}");
    assert_eq!(lab.field(&jpeg, "by-line"), "Ann; Bo;");
    assert!(std::fs::read(&path).unwrap() == source);

    // The write's own refusals, each without the one before it.
    let operation = PlannedOperation {
        id: "1".to_string(),
        field_id: by_line.id.clone(),
        field_fingerprint: by_line.fingerprint(),
        action: plan::parse_entry("Cy", by_line.kind()).unwrap(),
    };
    let facts = commit::examine(&NativeBackend, &path).unwrap();
    let planned = plan::plan_for(&facts, std::slice::from_ref(&by_line), std::slice::from_ref(&operation));
    assert_eq!(planned.state, PlanState::Refused(refusal.clone()));
    assert_eq!(facts.structure.refusal_for(&[Container::Iptc]), Some(refusal));
    assert_eq!(facts.structure.refusal_for(&[Container::Xmp]), None);
    let of_jpeg = commit::examine(&NativeBackend, &jpeg).unwrap();
    let planned = plan::plan_for(&of_jpeg, std::slice::from_ref(&by_line), &[operation]);
    assert_eq!(planned.state, PlanState::Change);
    assert!(planned.footprint.containers.contains(&Container::Iptc));
    let backend = NativeBackend.capabilities(&source, &planned.footprint).unwrap_err();
    assert!(
        backend.message.contains("a HEIC file has no place for IPTC tags"),
        "{}",
        backend.message
    );
}

/// The three fields that FPT's users edit, with the tags of FPT 4.3's new installation (Caption
/// `IPTC:Caption-Abstract`, Keywords `IPTC:Keywords`, Title `XMP:Title`), tag a folder of JPEGs, PNGs and HEICs in
/// one pass (SPEC.md §6.5): IPTC and the XMP title in the JPEGs and the PNG, the XMP
/// description, keywords and title in the HEICs, which the review says for each HEIC alone. Each photo is verified
/// after its write, a HEIC keeps every byte but its packet, and each comes back byte for byte.
#[test]
fn a_folder_of_jpegs_pngs_and_heics_is_tagged_in_one_pass_with_fpts_fields() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new().with_fpt_fields();
    let jpeg = synth::jpeg(&synth::JpegSpec {
        segments: vec![common::iptc(&["river"])],
        ..synth::JpegSpec::default()
    })
    .unwrap();
    let packet = synth::xmp_packet(&["river"]);
    let paths = [
        photo(&lab, "IMG_1.jpg", &jpeg),
        photo(&lab, "IMG_2.jpg", &synth::jpeg(&synth::JpegSpec::default()).unwrap()),
        photo(&lab, "IMG_3.png", &synth::png(&synth::PngSpec::default()).unwrap()),
        photo(&lab, "IMG_4.HEIC", &heic::phone(2, 2, Some(packet.as_bytes())).bytes()),
        photo(&lab, "IMG_5.heic", &heic::photo(None)),
        photo(&lab, "IMG_6.heif", &rich()[0].1),
    ];
    let read = || -> Vec<Vec<u8>> { paths.iter().map(|path| std::fs::read(path).unwrap()).collect() };
    let originals = read();
    let held = || -> Vec<String> { paths.iter().map(|path| lab.keywords(path)).collect() };
    assert_eq!(held(), ["river;", "", "", "river;", "", "old; river;"]);
    let (caption, title) = ("Ved elva, ø ☃", "Tittel ☃");
    for (field, text) in [("keywords", "+++glacier"), ("caption", caption), ("title", title)] {
        let staged = lab
            .engine
            .stage(&StageRequest {
                files: paths.to_vec(),
                field_id: field.to_string(),
                text: text.to_string(),
            })
            .unwrap();
        assert_eq!(
            (staged.staged.len(), staged.not_staged.len()),
            (6, 0),
            "{field}: {staged:?}"
        );
    }

    let review = lab.engine.review().unwrap();
    assert_eq!(review.plans.len(), 6);
    for plan in &review.plans {
        let is_heic = !plan.path.ends_with(".jpg") && !plan.path.ends_with(".png");
        let mut tags: Vec<String> = plan.footprint.effects.iter().map(|e| e.tag.to_string()).collect();
        tags.sort();
        // In the order of the text.
        let (expected, says): (&[&str], _) = if is_heic {
            let tags = &["XMP-dc:Description", "XMP-dc:Subject", "XMP-dc:Title"];
            (tags, vec![plan::CAPTION_IN_XMP, plan::KEYWORDS_IN_XMP])
        } else {
            (&["IPTC:Caption-Abstract", "IPTC:Keywords", "XMP-dc:Title"], vec![])
        };
        let expected: Vec<String> = expected.iter().map(|tag| tag.to_string()).collect();
        assert_eq!(
            (plan.state.clone(), tags),
            (PlanState::Change, expected),
            "{}",
            plan.path
        );
        let mut said = said_in_xmp(&plan.footprint);
        said.sort();
        assert_eq!(said, says, "{}: {:?}", plan.path, plan.footprint.side_effects);
    }
    let written = lab.write();
    let committed = |outcome: &FileOutcome| matches!(outcome, FileOutcome::Committed { .. });
    assert!(
        written.files.len() == 6 && written.files.iter().all(|(_, outcome)| committed(outcome)),
        "{written:?}"
    );
    let both = "river; glacier;";
    assert_eq!(
        held(),
        [both, "glacier;", "glacier;", both, "glacier;", "old; river; glacier;"]
    );
    for path in &paths {
        let shown = (lab.field(path, "caption"), lab.field(path, "title"));
        assert_eq!(shown, (caption.into(), title.into()), "{}", path.display());
    }
    for (path, (before, after)) in paths.iter().zip(originals.iter().zip(read())) {
        let read = native::read(&after).unwrap();
        let has = |group: &str, name: &str| read.first(&TagId::new(group, name)).is_some();
        let iptc = [has("IPTC", "Keywords"), has("IPTC", "Caption-Abstract")];
        let xmp = [has("XMP-dc", "Subject"), has("XMP-dc", "Description")];
        assert!(has("XMP-dc", "Title"), "{}", path.display());
        if path.extension().is_some_and(|e| e != "jpg" && e != "png") {
            assert!(iptc == [false; 2] && xmp == [true; 2], "{}", path.display());
            assert!(
                heic::without_packet(&after) == heic::without_packet(before),
                "{}",
                path.display()
            );
        } else {
            assert!(iptc == [true; 2] && xmp == [false; 2], "{}: IPTC alone", path.display());
        }
    }
    assert_eq!(restore_all(&lab), 6);
    assert!(read() == originals, "each original comes back byte for byte");
}

#[test]
fn a_file_whose_name_says_another_format_is_shown_and_not_edited() {
    let lab = Lab::new();
    let jpeg = synth::jpeg(&synth::JpegSpec {
        segments: vec![common::xmp(&["old"])],
        ..Default::default()
    })
    .unwrap();
    for (name, bytes, said) in [
        (
            "a.heic",
            jpeg,
            "its name says that it is a HEIC file, and it is a JPEG file",
        ),
        (
            "b.JPG",
            heic::photo(Some(heic::xmp(2, &["old"]))),
            "its name says that it is a JPEG file, and it is a HEIC file",
        ),
        (
            "c.png",
            heic::photo(Some(heic::xmp(2, &["old"]))),
            "its name says that it is a PNG file, and it is a HEIC file",
        ),
    ] {
        let path = photo(&lab, name, &bytes);
        let view = lab.engine.view(&path).unwrap();
        assert_eq!(view.text("keywords"), "old;", "{name}");
        let refusal = view.read_only.expect(name);
        assert!(refusal.message.contains(said), "{}", refusal.message);
    }
    // Another picture in the same container, and one without tables.
    for brands in [
        vec![b"avif", b"mif1", b"avif"],
        vec![b"mif1", b"mif1"],
        vec![b"mif3", b"mif3"],
    ] {
        let layout = Layout {
            brands,
            ..Layout::simple(vec![], vec![])
        };
        let path = photo(&lab, "d.heic", &layout.bytes());
        assert!(lab.engine.view(&path).is_err());
    }
}

#[test]
fn what_an_edit_may_make_wrong_is_announced_before_the_write() {
    if !common::writes_here("HEIC") {
        return;
    }
    const SIGNED: &str = "content credentials";
    const BOX: &str = "a box of an unknown kind holds a number";
    const ITEM: &str = "an item of an unknown kind holds a number";
    const NOTE: &str = "the maker note of its EXIF block holds a number";
    let lab = Lab::new();
    let top = |bytes: Vec<u8>| {
        let mut layout = Layout::simple(vec![], vec![]);
        layout.top.push(Top::Bytes(bytes));
        layout.bytes()
    };
    // The place of the picture in the layouts below, as it is without an unknown part that holds it.
    let place_of_the_picture = |bytes: &[u8]| heic::taken_apart(bytes).items[&1].pieces[0].0 as u32;
    let holding = |make: &dyn Fn(&[u8]) -> Vec<u8>, little: bool| {
        let place = place_of_the_picture(&make(&[0; 24]));
        let number = if little {
            place.to_le_bytes()
        } else {
            place.to_be_bytes()
        };
        make(&[&[0x80; 10][..], &number, &[0x80; 10]].concat())
    };
    let in_a_box = |content: &[u8]| top(heic::boxed(b"Wxyz", content));
    let in_tables = |content: &[u8]| {
        let mut layout = Layout::simple(vec![], vec![]);
        layout.extra.push(heic::boxed(b"Wxyz", content));
        layout.bytes()
    };
    let in_an_item = |content: &[u8]| Layout::simple(vec![Item::new(2, b"abcd", content)], vec![]).bytes();
    let in_a_note =
        |content: &[u8]| Layout::simple(vec![heic::exif_with_note(2, content)], vec![(b"cdsc", 2, vec![1])]).bytes();
    let cases: Vec<(&str, Vec<u8>, &[&str])> = vec![
        ("plain", heic::photo(None), &[]),
        ("phone", heic::phone(2, 2, None).bytes(), &[]),
        ("credentials", top(heic::credentials()), &[SIGNED]),
        ("motion", top(heic::motion_part()), &[]),
        ("unknown box", in_a_box(&[0x80; 24]), &[]),
        ("number in a box", holding(&in_a_box, false), &[BOX]),
        ("number in a box, little", holding(&in_a_box, true), &[BOX]),
        ("number in the tables", holding(&in_tables, true), &[BOX]),
        ("unknown item", in_an_item(&[0x80; 24]), &[]),
        ("number in an item", holding(&in_an_item, false), &[ITEM]),
        ("note", in_a_note(&[0x80; 24]), &[]),
        ("number in a note", holding(&in_a_note, false), &[NOTE]),
        ("zeros", in_a_box(&[0; 24]), &[]),
    ];
    for (name, bytes, said) in cases {
        let path = photo(&lab, &format!("{name}.heic"), &bytes);
        lab.stage(&path, "one; two");
        let review = lab.engine.review().unwrap();
        let risks = &review.plans[0].footprint.risks;
        assert_eq!(risks.len(), said.len(), "{name}: {risks:?}");
        for (risk, said) in risks.iter().zip(said) {
            assert!(risk.contains(said), "{name}: {risk}");
        }
        assert!(
            matches!(lab.write().files[0].1, FileOutcome::Committed { .. }),
            "{name}"
        );
        let after = std::fs::read(&path).unwrap();
        assert!(heic::without_packet(&after) == heic::without_packet(&bytes), "{name}");
    }
    // Behind a packet that is there, what is in front of it does not move.
    let packet_last = |content: &[u8]| {
        let mut layout = Layout::simple(vec![heic::xmp(2, &["old"])], vec![(b"cdsc", 2, vec![1])]);
        layout.extra.push(heic::boxed(b"Wxyz", content));
        layout.bytes()
    };
    let path = photo(&lab, "in front.heic", &holding(&packet_last, false));
    lab.stage(&path, "one; two");
    let risks = lab.engine.review().unwrap().plans[0].footprint.risks.clone();
    assert_eq!(risks, Vec::<String>::new());
}

/// The film of a motion photo must be the last thing in the file, and Samsung's part behind it (SPEC.md §10.8).
#[test]
fn the_parts_of_a_motion_photo_stay_last_and_as_they_are() {
    if !common::writes_here("HEIC") {
        return;
    }
    let lab = Lab::new();
    for name in ["heic-motion", "heic-samsung", "heic-motion-samsung"] {
        let source = heic::all()
            .into_iter()
            .find(|profile| profile.name == name)
            .unwrap()
            .bytes;
        let path = photo(&lab, &format!("{name}.heic"), &source);
        assert!(matches!(lab.tag(&path, "one"), FileOutcome::Committed { .. }));
        let written = std::fs::read(&path).unwrap();
        let tail = |bytes: &[u8]| {
            let boxes = heic::boxes_of(bytes, 0, bytes.len());
            let at = boxes
                .iter()
                .find(|(kind, ..)| matches!(kind, b"mpvd" | b"sefd"))
                .unwrap()
                .1;
            bytes[at..].to_vec()
        };
        assert!(tail(&written) == tail(&source), "{name}");
    }
}

// ---------------------------------------------------------------------------------------------
// Reading

/// A packet that is there and cannot be read is never taken for none, and no second one is made beside it.
#[test]
fn a_packet_that_cannot_be_read_is_never_taken_for_none() {
    let lab = Lab::new();
    let old = synth::xmp_packet(&["old"]);
    let utf16: Vec<u8> = old.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (name, unreadable) in [
        ("no markup", heic::packet(2, b"no markup at all")),
        ("cut", heic::packet(2, &old.as_bytes()[..old.len() - 40])),
        ("utf-16", heic::packet(2, &[b"\xff\xfe", &utf16[..]].concat())),
        (
            "no zlib",
            Item {
                coding: Some("deflate"),
                ..heic::packet(2, b"no zlib data")
            },
        ),
        (
            "bytes behind it",
            Item {
                coding: Some("deflate"),
                ..heic::packet(2, &[heic::compressed(old.as_bytes()), b"more".to_vec()].concat())
            },
        ),
        (
            "gzip",
            Item {
                coding: Some("gzip"),
                ..heic::packet(2, old.as_bytes())
            },
        ),
        (
            "protected",
            Item {
                protection: 1,
                ..heic::packet(2, old.as_bytes())
            },
        ),
        (
            "no place",
            Item {
                data: None,
                ..heic::packet(2, b"")
            },
        ),
    ] {
        let bytes = heic::photo(Some(unreadable));
        let path = photo(&lab, &format!("{name}.heic"), &bytes);
        let shown = lab.engine.all_metadata(&path).unwrap();
        assert!(
            shown.iter().any(|row| row.tag == "NotDecoded" && row.group == "XMP"),
            "{name}: {shown:?}"
        );
        for field in ["keywords", "title"] {
            refused(&lab, &path, field);
            assert!(std::fs::read(&path).unwrap() == bytes, "{name}");
        }
    }
}

/// Tables that cannot be read say nothing about the packet and the EXIF block: both are not decoded, and a picture
/// of which the file ends too early is one that cannot be read to its end.
#[test]
fn what_damaged_tables_hold_is_unknown_and_not_none() {
    for (name, bytes, _) in heic::unverifiable() {
        if [
            "heic-without-tables",
            "heic-two-metadata-boxes",
            "heic-table-twice",
            "heic-item-twice",
        ]
        .contains(&name)
        {
            let read = native::read(&bytes).unwrap();
            for family in ["XMP", "EXIF"] {
                assert!(read.not_decoded(family).is_some(), "{name}: {family}");
            }
        }
    }
    // The packet is the last thing of the file, which ends in it.
    let whole = heic::photo(Some(heic::xmp(2, &["old"])));
    let read = native::read(&whole[..whole.len() - 3]).unwrap();
    assert!(read.not_decoded("XMP").is_some_and(|why| why.contains("it is cut off")));
}

/// Items and boxes that are not read are one entry each, with kind and size (SPEC.md §3.3), and the parts of the
/// picture are not named.
#[test]
fn everything_else_is_named_with_its_kind_and_size() {
    let mut layout = heic::tone_mapped(vec![
        (heic::xmp(7, &["old"]).hidden(), vec![3, 5]),
        (heic::packet(8, b"0123456789").hidden(), vec![4]),
    ]);
    layout.items.push(heic::coded(9, 5));
    layout.references.push((b"thmb", 9, vec![3]));
    layout.items.push(Item {
        mime: "application/json",
        ..Item::new(10, b"mime", b"{}")
    });
    let profile = heic::boxed(b"colr", &[&b"prof"[..], &[1; 30]].concat());
    layout.items[2].properties.push(profile);
    layout.top.push(Top::Bytes(heic::credentials()));
    layout.top.push(Top::Bytes(heic::motion_part()));
    let read = native::read(&layout.bytes()).unwrap();
    let named: Vec<(String, String)> = read
        .occurrences
        .iter()
        .filter(|o| o.tag.group == "HEIF")
        .map(|o| match &o.value {
            MetadataValue::Unsupported(what) => (o.tag.name.clone(), what.clone()),
            other => unreachable!("{other:?}"),
        })
        .collect();
    let names: Vec<&str> = named.iter().map(|(name, _)| name.as_str()).collect();
    let expected = [
        "AuxiliaryImage",
        "tmap",
        "XMP",
        "Thumbnail",
        "mime",
        "ICC_Profile",
        "JUMBF",
        "mpvd",
    ];
    assert_eq!(names, expected);
    assert_eq!(named[1].1, "present, not decoded, 62 bytes");
    assert_eq!(named[2].1, "present, not decoded, 10 bytes");
    assert_eq!(named[5].1, "present, not decoded, 30 bytes");
}

/// The places that an EXIF block gives count from the start of the file, and follow the block through a write.
#[test]
fn the_place_of_an_embedded_thumbnail_follows_the_exif_block() {
    let source = heic::all()
        .into_iter()
        .find(|p| p.name == "heic-exif-thumbnail")
        .unwrap()
        .bytes;
    let made = made(source, "subject", "new").unwrap();
    let place = |bytes: &[u8]| -> usize {
        let read = native::read(bytes).unwrap();
        match &read.first(&TagId::new("IFD1", "ThumbnailOffset")).unwrap().value {
            MetadataValue::Scalar(number) => number.parse().unwrap(),
            other => unreachable!("{other:?}"),
        }
    };
    let (before, after) = (place(&made.source), place(&made.new));
    assert!(after > before);
    for (bytes, at) in [(&made.source, before), (&made.new, after)] {
        assert_eq!(bytes[at..at + 2], [0xff, 0xd8], "the thumbnail is there");
    }
}

/// What the search index reads of a HEIC gives the tags that the whole file gives: of every beginning of the file,
/// and with any byte of it changed.
#[test]
fn the_tags_are_those_of_the_whole_file_without_its_picture() {
    let mut layout = heic::phone(1, 2, Some(synth::xmp_packet(&["old"]).as_bytes()));
    layout.order = vec![5, 1, 2, 4, 6];
    layout.top.push(Top::Film(1, false, true));
    layout.top.push(Top::Bytes(heic::motion_part()));
    let whole = layout.bytes();
    let tags = |bytes: &[u8]| {
        let found = native::read(bytes).unwrap().occurrences;
        // Without the kinds and sizes of what holds no tag, as what lies behind the end.
        found.into_iter().filter(|o| o.family0 != "File").collect::<Vec<_>>()
    };
    let kept_of = |bytes: &[u8]| native_heic::without_picture(Cursor::new(bytes)).unwrap();
    let same = |bytes: &[u8], what: &str| match kept_of(bytes) {
        Some(kept) => assert!(kept.len() == bytes.len() && tags(&kept) == tags(bytes), "{what}"),
        None => assert!(!matches!(Structure::of(bytes), Structure::Heic(_)), "{what}"),
    };
    let kept = kept_of(&whole).unwrap();
    assert_eq!(
        tags(&whole).len(),
        3,
        "the EXIF orientation, the keywords and the rotation of the picture"
    );
    let tile = heic::taken_apart(&whole).items[&1].pieces[0];
    assert!(
        kept[tile.0..tile.0 + tile.1].iter().all(|byte| *byte == 0),
        "no picture is read"
    );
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
    assert!(native_heic::without_picture(&mut other).unwrap().is_none());
    assert_eq!(other.position(), 0);
}

/// Every profile is read whole, and as a HEIC.
#[test]
fn every_profile_is_read_to_its_last_byte() {
    for profile in heic::all() {
        let structure = Structure::of(&profile.bytes);
        assert!(matches!(structure, Structure::Heic(_)), "{}", profile.name);
        let read = native::read(&profile.bytes).unwrap();
        if profile.name.starts_with("heic-") {
            assert!(
                read.occurrences.iter().all(|o| o.tag.name != "NotDecoded"),
                "{}: {:?}",
                profile.name,
                read.occurrences
            );
        }
    }
}
