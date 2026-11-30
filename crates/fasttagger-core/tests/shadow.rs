//! The shadow comparison (SPEC.md §10.10, §17.2): its runs, and the proof that
//! it notices what it must notice. What is compared, and how, is in `common/shadow.rs`.
//!
//! The subjects of the runs are the native backend, the XMP packet reader on its own, and the
//! oracle itself (a second ExifTool, in processes of its own). The proof uses backends that tamper
//! with the oracle's work. Each run writes one `SHADOW …` line and its counts into the log.
//! `NOT_RUN` is not a pass.

mod common;

use common::corpus::Availability;
use common::oracle::{self, ExifToolBackend, Oracle};
use common::shadow::{
    self, Case, Edit, Finding, Kind, RULES, ReadOnly, Refused, Report, Rule, Scope, Shadow, Step, Verdict, What,
    compare, in_stored_order,
};
use common::{profiles, report};
use fasttagger_core::commit::{BackendDiagnostics, MetadataBackend, PrepareRequest, Reading, examine};
use fasttagger_core::model::{Error, ErrorKind, MetadataValue, NOT_DECODED, Result, Snapshot, TagId, TagOccurrence};
use fasttagger_core::native::{self, Container, Edited, MetadataSegment, NativeBackend};
use fasttagger_core::plan::{DigestState, Effect, FOOTPRINT_VERSION, Footprint, PHYSICAL_TAGS, PhysicalTag, TagKind};
use fasttagger_core::xmp::Packet;
use fasttagger_core::{iptc, jpeg, synth, xmp};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// The runs

/// A run: the reads and the writes, or why it could not run here.
struct Run {
    reads: Verdict,
    writes: Verdict,
}

impl Run {
    fn not_run(reason: &str) -> Run {
        Run {
            reads: Verdict::NotRun(reason.to_string()),
            writes: Verdict::NotRun(reason.to_string()),
        }
    }

    /// Writes the result into the log, and fails the test for anything but a pass or `NOT_RUN`.
    fn settle(&self, what: &str) {
        report(&format!("SHADOW READS {what} {}", self.reads));
        report(&format!("SHADOW WRITES {what} {}", self.writes));
        for verdict in [&self.reads, &self.writes] {
            assert!(
                verdict.is_pass() || verdict.ran().is_none(),
                "the shadow comparison ({what}) found differences: {verdict}"
            );
        }
    }
}

/// Whom a run holds against the oracle.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    /// The oracle itself: no rule may be needed.
    Oracle,
    /// The native backend.
    Native,
}

impl Who {
    fn shadow<'a>(self, oracle: &'a ExifToolBackend, subject: &'a dyn MetadataBackend) -> Shadow<'a> {
        let itself = self == Who::Oracle;
        Shadow {
            oracle,
            subject,
            subject_numbers_copies: itself,
            scope: if itself { Scope::Everything } else { DECODED },
            rules: if itself { &[] } else { RULES },
        }
    }

    /// The subject, with a second oracle.
    fn subject(self, second: ExifToolBackend) -> Box<dyn MetadataBackend> {
        match self {
            Who::Oracle => Box::new(second),
            Who::Native => Box::new(NativeBackend),
        }
    }
}

/// What the native backend decodes: every standard tag, and the IPTC digest. Every other structure
/// of a file it lists with its kind and its size (SPEC.md §3.3).
const DECODED: Scope<'static> = Scope::Only(&["EXIF", "IPTC", "XMP", shadow::IPTC_DIGEST]);

fn bytes_of(file: &Path) -> Result<Vec<u8>> {
    std::fs::read(file).map_err(|e| Error::io("reading", file, &e))
}

/// The profiles on which every IPTC tag is written alone by the native code: IPTC absent, without
/// a digest, with a matching and a stale one, and each coding of its text; blocks with more in
/// them; and two blocks (`profiles::two_blocks`, SPEC.md §10.5).
const IPTC_PROFILES: [&str; 26] = [
    "iptc-two-blocks.jpg",
    "iptc-two-blocks-digest-of-second.jpg",
    "iptc-two-blocks-without-digest.jpg",
    "iptc-two-blocks-captions.jpg",
    "iptc-two-blocks-undeclared.jpg",
    "iptc-two-segments.jpg",
    "iptc-two-lists.jpg",
    "plain",
    "xmp",
    "iptc",
    "digest-matching",
    "digest-matching-declared-utf8",
    "digest-stale",
    "iptc-undeclared-utf8",
    "iptc-declared-utf8",
    "iptc-utf8-without-envelope-version",
    "iptc-8-bit",
    "iptc-8-bit-text",
    "iptc-8-bit-and-xmp",
    "iptc-declared-latin-1",
    "iptc-other-character-set",
    "iptc-fields",
    "iptc-other-records",
    "iptc-envelope",
    "iptc-preview",
    "photoshop-without-iptc",
];

/// A subject against the oracle on every synthetic profile.
fn synthetic(who: Who, oracle: Oracle, subject: Oracle) -> Run {
    let (oracle, subject) = match (oracle, subject) {
        (Oracle::Ready(oracle), Oracle::Ready(subject)) => (oracle, who.subject(subject)),
        (Oracle::NotRun(reason), _) | (_, Oracle::NotRun(reason)) => return Run::not_run(&reason),
    };
    let dir = tempfile::tempdir().unwrap();
    let mut cases = shadow::synthetic_cases(dir.path());
    if who == Who::Native {
        cases.push(shadow::written_by(&oracle, dir.path()));
        // What the oracle does not read the same each time: it cannot be held against itself.
        cases.extend(shadow::cases_of(profiles::unsteady(), dir.path()));
    }
    let shadow = who.shadow(&oracle, &*subject);
    let edits_of = |label: &str| {
        // There is no plan without a reading that is the same each time.
        if profiles::unsteady().iter().any(|profile| profile.name == label) {
            return Vec::new();
        }
        let mut edits = shadow::common_edits();
        if who == Who::Oracle && profiles::BASE.contains(&label) {
            edits.extend(shadow::single_tag_edits());
        }
        if who == Who::Native && IPTC_PROFILES.contains(&label) {
            edits.extend(shadow::single_edits_of("IPTC"));
        }
        let has_xmp = label.starts_with("xmp") || label == shadow::BY_THE_ORACLE;
        if who == Who::Native && (has_xmp || profiles::BASE.contains(&label)) {
            edits.extend(shadow::single_edits_of("XMP"));
            edits.push(shadow::markup_edit());
        }
        edits
    };
    Run {
        reads: Verdict::Ran(Box::new(shadow.reads(&cases))),
        writes: Verdict::Ran(Box::new(shadow.writes(&cases, &edits_of))),
    }
}

/// A subject against the oracle on a disposable copy of every photo of the corpus.
fn on_the_corpus(who: Who, oracle: Oracle, subject: Oracle, corpus: Availability) -> Run {
    let corpus = match corpus {
        Availability::NotRun(reason) => return Run::not_run(&reason),
        Availability::Ready(corpus) => corpus,
    };
    let (oracle, subject) = match (oracle, subject) {
        (Oracle::Ready(oracle), Oracle::Ready(subject)) => (oracle, who.subject(subject)),
        (Oracle::NotRun(reason), _) | (_, Oracle::NotRun(reason)) => return Run::not_run(&reason),
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::corpus_cases(&corpus, dir.path());
    let shadow = who.shadow(&oracle, &*subject);
    let run = Run {
        reads: Verdict::Ran(Box::new(shadow.reads(&cases))),
        writes: Verdict::Ran(Box::new(shadow.writes(&cases, &|_| shadow::common_edits()))),
    };
    // No run may have touched an original (SPEC.md §17.8).
    corpus.verify_files("after the comparison").unwrap();
    run
}

#[test]
fn the_oracle_agrees_with_itself_on_every_synthetic_profile() {
    let run = synthetic(Who::Oracle, oracle::find(), oracle::find());
    run.settle("synthetic");
    let (Some(reads), Some(writes)) = (run.reads.ran(), run.writes.ran()) else {
        return;
    };
    // Every profile was read, or is one that nobody can read; and every edit came to something.
    let profiles = profiles::all().len();
    assert_eq!(reads.files, profiles, "{reads}");
    assert!(reads.refused_by_both.is_empty(), "{reads}");
    assert!(writes.edits > 150 && !writes.refused_by_plan.is_empty(), "{writes}");
    assert!(reads.one_sided.is_empty() && writes.one_sided.is_empty(), "{writes}");
    assert!(reads.allowed.is_empty() && writes.allowed.is_empty(), "{writes}");
    // ExifTool rewrites whole packets, and is judged by the footprint alone.
    assert_eq!(writes.inside, 0, "{writes}");
}

#[test]
fn the_native_code_reads_and_writes_what_the_oracle_does_on_every_synthetic_profile() {
    let run = synthetic(Who::Native, oracle::find(), oracle::find());
    run.settle("native, synthetic");
    let (Some(reads), Some(writes)) = (run.reads.ran(), run.writes.ran()) else {
        return;
    };
    // The record of the run holds the list of the allowed differences (SPEC.md §17.2).
    for rule in RULES {
        report(&format!(
            "SHADOW RULE {} (fixture {}): {}",
            rule.name, rule.fixture, rule.why
        ));
    }
    // Every profile was read: what cannot be read of one is named in its place.
    assert!(
        reads.one_sided.is_empty() && reads.refused_by_both.is_empty(),
        "{reads}"
    );
    assert!(writes.edits > 600 && reads.compared["IPTC"] > 100, "{reads} {writes}");
    assert!(reads.compared["EXIF"] > 50 && reads.compared["XMP"] > 100, "{reads}");
    // Every file that the native code prepared was compared inside its containers too.
    assert_eq!(writes.inside, writes.edits, "{writes}");
    // A rule that its own fixture does not need is not needed at all. (The EXIF blocks that are
    // assembled in `exif.rs` are the fixtures of rules that the run there needs.)
    let mut idle = shadow::idle_rules(RULES, &[reads, writes]);
    idle.retain(|name| !name.starts_with("exif-") || *name == "exif-damaged-block");
    assert_eq!(idle, Vec::<&str>::new());
}

/// How the names of the rules of the XMP editor start.
const XMP_EDIT: &str = "xmp-edit-";

#[test]
fn the_native_code_reads_and_writes_what_the_oracle_does_on_every_corpus_photo() {
    let run = on_the_corpus(Who::Native, oracle::find(), oracle::find(), common::corpus::open());
    run.settle("native, corpus");
    if let Some(writes) = run.writes.ran() {
        assert!(writes.inside == writes.edits && writes.edits > 0, "{writes}");
    }
}

#[test]
fn the_oracle_agrees_with_itself_on_every_corpus_photo() {
    let run = on_the_corpus(Who::Oracle, oracle::find(), oracle::find(), common::corpus::open());
    run.settle("corpus");
}

/// How many IPTC blocks the inspector and the native reader both judged, each time the same. What
/// the native reader refuses, the inspector refuses to edit. A block that the inspector did not
/// read must be refused by the native reader too.
fn blocks_judged_alike(cases: &[Case]) -> usize {
    let mut judged = 0;
    for (index, case) in cases.iter().enumerate() {
        let name = format!("case {index} {}", case.label);
        let bytes = bytes_of(&case.path).unwrap();
        let structure = jpeg::inspect(&bytes);
        // Of each block, where there are several (SPEC.md §10.5).
        let native = Container::parse(&bytes).and_then(|c| {
            let lists = c.contents(MetadataSegment::Photoshop)?;
            iptc::codings(&lists.iter().map(|list| &**list).collect::<Vec<_>>())
        });
        match native {
            Err(_) => assert!(structure.refusal_for(&[jpeg::Container::Iptc]).is_some(), "{name}"),
            Ok(native) => {
                let inspected = structure.iptc_texts().into_iter();
                let expected: Vec<iptc::Coding> = inspected
                    .map(|text| match text {
                        jpeg::IptcText::DeclaredUtf8 => iptc::Coding::DeclaredUtf8,
                        jpeg::IptcText::Ascii | jpeg::IptcText::UndeclaredUtf8 => iptc::Coding::UndeclaredUtf8,
                        jpeg::IptcText::Legacy8Bit => iptc::Coding::Undeclared8Bit,
                        jpeg::IptcText::DeclaredLatin1 => iptc::Coding::DeclaredLatin1,
                        jpeg::IptcText::DeclaredOther => iptc::Coding::DeclaredOther,
                        jpeg::IptcText::DeclaredUnknown => iptc::Coding::DeclaredUnknown,
                    })
                    .collect();
                assert_eq!(native, expected, "{name}");
                judged += native.len();
            }
        }
    }
    judged
}

#[test]
fn the_inspector_judges_the_text_of_every_synthetic_iptc_block_as_the_native_reader_does() {
    let dir = tempfile::tempdir().unwrap();
    assert!(blocks_judged_alike(&shadow::synthetic_cases(dir.path())) > 20);
}

#[test]
fn the_inspector_judges_the_text_of_every_corpus_iptc_block_as_the_native_reader_does() {
    let corpus = match common::corpus::open() {
        Availability::Ready(corpus) => corpus,
        Availability::NotRun(reason) => return report(&format!("IPTC CODING corpus NOT_RUN: {reason}")),
    };
    let dir = tempfile::tempdir().unwrap();
    let judged = blocks_judged_alike(&shadow::corpus_cases(&corpus, dir.path()));
    report(&format!("IPTC CODING corpus: {judged} blocks, all judged alike"));
    assert!(judged > 0);
    corpus.verify_files("after the comparison").unwrap();
}

/// The packet of every XMP segment of a file, in the order of the file.
fn packets(path: &Path) -> Result<Vec<Packet>> {
    const IDENTIFIER: usize = 4 + "http://ns.adobe.com/xap/1.0/\0".len();
    let bytes = bytes_of(path)?;
    let segments = jpeg::inspect(&bytes).segments.into_iter();
    segments
        .filter(|segment| segment.class == jpeg::SegmentClass::Xmp)
        .map(|segment| {
            let (start, length) = (segment.offset as usize, segment.length as usize);
            let packet = bytes.get(start + IDENTIFIER..start + length).unwrap_or(&[]);
            Packet::parse(packet).map_err(|e| Error::new(ErrorKind::Backend, e.to_string()))
        })
        .collect()
}

#[test]
fn the_packets_of_the_corpus_can_be_read() {
    let corpus = match common::corpus::open() {
        Availability::Ready(corpus) => corpus,
        Availability::NotRun(reason) => {
            return common::report(&format!("XMP packets of the corpus NOT_RUN: {reason}"));
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = shadow::corpus_cases(&corpus, dir.path());
    let read: Vec<Packet> = cases.iter().flat_map(|case| packets(&case.path).unwrap()).collect();
    common::report(&format!(
        "XMP packets of the corpus: {}, of which the reader knows every byte: {}",
        read.len(),
        read.iter().filter(|packet| packet.is_editable()).count()
    ));
    assert!(!read.is_empty());
    corpus.verify_files("after the reading").unwrap();
}

/// A rule lets a container be unread in certain profiles. In each of them an entry must say that it
/// is there, with its reason: an unreadable container is never read as an empty one (SPEC.md §10.2).
#[test]
fn a_container_that_a_rule_lets_be_unread_is_named() {
    let said = |profile: &str| -> Vec<String> {
        let read = native::read(&profiles::named(profile)).unwrap();
        let entries = read.occurrences.iter().filter(|o| o.tag.name == NOT_DECODED);
        entries
            .map(|o| match &o.value {
                MetadataValue::Unsupported(what) if what.contains(" bytes: ") => o.family0.clone(),
                other => unreachable!("{profile}: {other:?}"),
            })
            .collect()
    };
    for profile in shadow::UNREAD_PACKETS {
        assert_eq!(said(profile), ["XMP"], "{profile}");
    }
    for profile in shadow::UNREAD_CONTAINERS {
        assert_eq!(said(profile), ["Photoshop"], "{profile}");
    }
    for (profile, ..) in profiles::incomplete_extended_xmp() {
        assert_eq!(said(profile), ["XMP"], "{profile}");
    }
    assert_eq!(said("exif-damaged"), ["EXIF"]);
    // No other profile has such an entry.
    let named = |name: &str| {
        shadow::UNREAD_PACKETS.contains(&name)
            || shadow::UNREAD_CONTAINERS.contains(&name)
            || shadow::is_incomplete_extended(name)
            || name == "exif-damaged"
    };
    for profile in profiles::all().iter().filter(|profile| !named(profile.name)) {
        assert_eq!(said(profile.name), Vec::<String>::new(), "{}", profile.name);
    }
}

/// The footprint of an edit of one tag.
fn of_one_tag(tag: &PhysicalTag, value: Option<Vec<String>>) -> Footprint {
    Footprint {
        version: FOOTPRINT_VERSION,
        effects: vec![Effect {
            tag: tag.id(),
            container: tag.container,
            kind: tag.kind,
            value,
            before: None,
            fields: Vec::new(),
        }],
        notes: Vec::new(),
        renew_digest: false,
        declare_utf8: false,
        empties_application_record: false,
        outdates_digest: false,
        containers: vec![tag.container],
        side_effects: Vec::new(),
        risks: Vec::new(),
    }
}

/// What a packet consists of besides the properties with this local name in Dublin Core, Lightroom,
/// Photoshop or XMP's own namespace, which hold everything that FastTagger writes.
fn besides(packet: &[u8], local: &str) -> Vec<u8> {
    let read = Packet::parse(packet).expect("a packet that can be read");
    let spaces = [
        "http://purl.org/dc/elements/1.1/",
        "http://ns.adobe.com/lightroom/1.0/",
        "http://ns.adobe.com/photoshop/1.0/",
        "http://ns.adobe.com/xap/1.0/",
    ];
    let is_it = |piece: &&xmp::Piece| match piece.kind {
        xmp::PieceKind::Property(n) => {
            let name = &read.properties[n].name;
            name.local == local && spaces.contains(&name.namespace.as_str())
        }
        _ => false,
    };
    let kept = read.pieces.iter().filter(|piece| !is_it(piece));
    kept.flat_map(|piece| packet[piece.range.clone()].to_vec()).collect()
}

/// Every tag set, replaced, set back and removed in every packet of the corpus: no byte outside of
/// the property changes. The messages name tags and hold no values.
#[test]
fn the_native_xmp_editor_keeps_every_other_byte_of_every_corpus_packet() {
    let corpus = match common::corpus::open() {
        Availability::Ready(corpus) => corpus,
        Availability::NotRun(reason) => {
            return report(&format!("XMP EDITS corpus NOT_RUN: {reason}"));
        }
    };
    let (mut packets, mut edits, mut returned, mut refused, mut compared) = (0, 0, 0, 0, 0);
    for fixture in corpus.photos() {
        let bytes = corpus.read(fixture).expect("a photo of the corpus");
        let Ok(container) = Container::parse(&bytes) else {
            continue;
        };
        let Ok(Some(packet)) = container.content(MetadataSegment::Xmp) else {
            continue;
        };
        let packet = &*packet;
        packets += 1;
        let read = Packet::parse(packet).expect("a packet that can be read").snapshot("");
        for tag in PHYSICAL_TAGS.iter().filter(|tag| tag.family0 == "XMP") {
            let local = match tag.name {
                "City" | "Country" | "Headline" | "Rating" => tag.name.to_string(),
                name => name[..1].to_ascii_lowercase() + &name[1..],
            };
            let held = match read.first(&tag.id()).map(|o| &o.value) {
                Some(MetadataValue::Scalar(text)) => Some(vec![text.clone()]),
                Some(MetadataValue::OrderedList(items)) => Some(items.clone()),
                _ => None,
            };
            // A list gets one value more, so its items are not touched; a text is replaced.
            let mut new = held.clone().filter(|_| tag.kind == TagKind::List).unwrap_or_default();
            new.push("Blåbær & <snø> ☃".to_string());
            for value in [Some(new), None] {
                let set = value.is_some();
                let footprint = of_one_tag(tag, value);
                let edited = match xmp::edit(Some(packet), &footprint) {
                    Ok(edited) => edited,
                    Err(_) => {
                        refused += 1;
                        continue;
                    }
                };
                // What the transaction compares, on a small picture with the packet (SPEC.md
                // §9.3). What it finds names tags and holds no values.
                let after = match &edited {
                    Edited::Unchanged => Some(packet),
                    Edited::Content(edited) => Some(edited.as_slice()),
                    Edited::Removed => None,
                };
                let (source, prepared) = (picture_with(Some(packet)), picture_with(after));
                let found = jpeg::compare_inside(
                    (&jpeg::inspect(&source), &source),
                    (&jpeg::inspect(&prepared), &prepared),
                    &footprint,
                );
                assert_eq!(found, Vec::<String>::new(), "{}", tag.id());
                compared += 1;
                let Edited::Content(edited) = edited else {
                    assert!(!set, "{}: nothing changed", tag.id());
                    continue;
                };
                edits += 1;
                assert!(
                    besides(&edited, &local) == besides(packet, &local),
                    "{}: other bytes changed",
                    tag.id()
                );
                if set {
                    let back = xmp::edit(Some(&edited), &of_one_tag(tag, held.clone()));
                    let first = matches!(&back, Ok(Edited::Content(back)) if back == packet);
                    // A text that is written with references comes back with FastTagger's own.
                    let plain = held
                        .iter()
                        .flatten()
                        .all(|text| !text.contains(['&', '<', '>', '"', '\'']));
                    let exact = tag.kind == TagKind::List || plain;
                    assert!(first || !exact, "{}: not the first bytes", tag.id());
                    returned += usize::from(first);
                }
            }
        }
    }
    corpus.verify_files("after the edits").unwrap();
    report(&format!(
        "XMP EDITS corpus RUN: {packets} packets, {edits} edits, {returned} set back to the first bytes, {refused} refused, {compared} results passed the comparison inside the packet"
    ));
    assert!(packets > 0 && edits > 0 && returned > 0 && compared >= edits);
}

/// A small picture with this XMP packet.
fn picture_with(packet: Option<&[u8]>) -> Vec<u8> {
    let segment = |packet: &[u8]| synth::segment(0xe1, &[b"http://ns.adobe.com/xap/1.0/\0", packet].concat()).unwrap();
    synth::jpeg(&synth::JpegSpec {
        segments: packet.map(segment).into_iter().collect(),
        ..Default::default()
    })
    .unwrap()
}

/// The rule for the toolkit note allows nothing but the oracle's signature on the oracle's side.
#[test]
fn the_rule_of_the_toolkit_note_allows_no_other_difference() {
    let note = |text: &str| occurrence("XMP", "XMP-x", "XMPToolkit", MetadataValue::Scalar(text.to_string()));
    let allowed = |step: Step, oracle: Vec<TagOccurrence>, subject: Vec<TagOccurrence>| {
        let (oracle, subject) = (snapshot(oracle), snapshot(subject));
        let mismatches = compare(&oracle, &subject, Scope::Everything);
        assert!(!mismatches.is_empty());
        mismatches.into_iter().all(|mismatch| {
            let what = What::Tag(mismatch);
            let finding = Finding {
                profile: "",
                step,
                what,
            };
            let mut rules = RULES.iter().filter(|rule| rule.name.starts_with(XMP_EDIT));
            rules.any(|rule| (rule.allows)(&finding))
        })
    };
    let signed = || vec![note("Image::ExifTool 13.64")];
    assert!(allowed(Step::Prepared, signed(), vec![note("Another toolkit")]));
    assert!(allowed(Step::Prepared, signed(), vec![]));
    assert!(!allowed(Step::Read, signed(), vec![]));
    assert!(!allowed(Step::Prepared, vec![], vec![note("Another toolkit")]));
    assert!(!allowed(Step::Prepared, vec![note("Another toolkit")], vec![]));
    assert!(!allowed(Step::Prepared, signed(), vec![note("a"), note("b")]));
    assert!(!allowed(
        Step::Prepared,
        vec![xmp("Title", text("Image::ExifTool"))],
        vec![]
    ));
}

/// What the rules of the XMP reader must not allow, on a photo of the corpus: anything but the
/// same value in another form.
#[test]
fn the_rules_of_the_xmp_reader_allow_no_other_value() {
    let allowed = |oracle: Vec<TagOccurrence>, subject: Vec<TagOccurrence>| {
        let (oracle, subject) = (snapshot(oracle), snapshot(subject));
        let mismatches = compare(&oracle, &subject, Scope::Everything);
        assert!(!mismatches.is_empty());
        mismatches.into_iter().all(|mismatch| {
            let finding = Finding {
                profile: "",
                step: Step::Read,
                what: What::Tag(mismatch),
            };
            let mut rules = RULES.iter().filter(|rule| rule.name.starts_with("xmp-"));
            rules.any(|rule| (rule.allows)(&finding))
        })
    };
    let one = |name: &str, a: MetadataValue, b: MetadataValue| allowed(vec![xmp(name, a)], vec![xmp(name, b)]);
    let binary = || MetadataValue::Unsupported("binary data, 5 bytes".to_string());
    let items = || vec![xmp("Subject", list(&["a"])), xmp("Subject", list(&["b", "c"]))];
    // The same value in the other form.
    for (a, b) in [
        (text("2024:01:02 03:04:05+01:00"), text("2024-01-02T03:04:05+01:00")),
        (text("2024:01"), text("2024-01")),
        (text("0.004"), text("1/250")),
        (text("-10.5083333333333"), text("10,30,30W")),
        (text("24 undef"), text("24/1 0/0")),
        (text("a\r\nb"), text("a\nb")),
        (text("a\tb"), text("a b")),
        (text(" \n"), list(&[])),
        (text(""), structure("{}")),
        (binary(), text("aGVsbG8=")),
        (
            structure(r#"[{"When":"2024:01:02","Parts":""}]"#),
            structure(r#"[{"When":"2024-01-02","Parts":[]}]"#),
        ),
    ] {
        assert!(one("Tag", a.clone(), b.clone()), "{a:?} {b:?}");
    }
    assert!(one("ApertureValue", text("4"), text("4/1")));
    assert!(allowed(vec![xmp("Subject", list(&["a", "c"]))], items()));
    // Another value.
    for (a, b) in [
        (text("2024:01:02 03:04:05"), text("2024-01-02T03:04:06")),
        (text("2024:01:02"), text("2024-01")),
        (text("2024-01-02"), text("2024:01:02")),
        (text("0.0041"), text("1/250")),
        (text("1 2"), text("1/1")),
        (text("10.5083333333333"), text("10,30,30W")),
        (text("0"), text("0/0")),
        (text(" a"), text("a")),
        (text("a\n"), text("a")),
        (text("a b"), text("a  b")),
        (text("a"), list(&[])),
        (list(&["a"]), list(&[])),
        (list(&[]), text("")),
        (text("a"), list(&["a"])),
        (text("a"), MetadataValue::Unsupported("a form, 5 bytes".to_string())),
        (binary(), text("aGVsbG8gd29ybGQ=")),
        (
            structure(r#"{"When":"2024:01:02","Name":"a"}"#),
            structure(r#"{"When":"2024-01-02","Name":"b"}"#),
        ),
        (structure(r#"{"A":"1","B":"2"}"#), structure(r#"{"A":"1"}"#)),
    ] {
        assert!(!one("Tag", a.clone(), b.clone()), "{a:?} {b:?}");
    }
    assert!(!one("FNumber", text("4"), text("2/1")), "only an APEX value is a power");
    assert!(!allowed(vec![xmp("Subject", list(&["a", "x"]))], items()));
    assert!(!allowed(items(), vec![xmp("Subject", list(&["a", "b", "c"]))]));
    assert!(!allowed(vec![xmp("Title", text("a"))], vec![]));
    assert!(!allowed(vec![], vec![xmp("Title", text("a"))]));
    // A rule for XMP says nothing of another family.
    let iptc = |value: &str| vec![occurrence("IPTC", "IPTC", "DateCreated", text(value))];
    assert!(!allowed(iptc("2024:01:02"), iptc("2024-01-02")));
}

#[test]
fn without_the_oracle_or_the_corpus_nothing_runs_and_nothing_passes() {
    let empty = tempfile::tempdir().unwrap();
    let absent = || oracle::find_in(&empty.path().join("no-such-runtime"));
    let nowhere = || common::corpus::open_at(None);
    let runs = [
        synthetic(Who::Oracle, absent(), absent()),
        synthetic(Who::Native, absent(), absent()),
        on_the_corpus(Who::Oracle, absent(), absent(), nowhere()),
        on_the_corpus(Who::Native, absent(), absent(), nowhere()),
        on_the_corpus(Who::Oracle, oracle::find(), oracle::find(), nowhere()),
    ];
    for run in runs {
        for verdict in [run.reads, run.writes] {
            assert!(!verdict.is_pass() && verdict.ran().is_none());
            assert!(verdict.to_string().starts_with("NOT_RUN: "), "{verdict}");
        }
    }
    // With a corpus and no oracle.
    if let Availability::Ready(corpus) = common::corpus::open() {
        let run = on_the_corpus(Who::Oracle, absent(), absent(), Availability::Ready(corpus));
        assert!(run.reads.ran().is_none() && run.writes.ran().is_none());
        assert!(!run.reads.is_pass() && !run.writes.is_pass());
    }
}

// ---------------------------------------------------------------------------------------------
// The comparison of two snapshots, without any file

fn occurrence(family0: &str, group: &str, name: &str, value: MetadataValue) -> TagOccurrence {
    TagOccurrence {
        family0: family0.to_string(),
        tag: TagId::new(group, name),
        copy: 0,
        path: "JPEG-APP1-XMP".to_string(),
        value,
        note_of: None,
    }
}

fn xmp(name: &str, value: MetadataValue) -> TagOccurrence {
    occurrence("XMP", "XMP-dc", name, value)
}

fn text(value: &str) -> MetadataValue {
    MetadataValue::Scalar(value.to_string())
}

fn list(items: &[&str]) -> MetadataValue {
    MetadataValue::OrderedList(items.iter().map(|i| i.to_string()).collect())
}

fn structure(json: &str) -> MetadataValue {
    MetadataValue::Structured(json.to_string())
}

fn snapshot(occurrences: Vec<TagOccurrence>) -> Snapshot {
    Snapshot { occurrences }
}

/// The kinds of what differs between two snapshots, with the tags.
fn kinds(oracle: &Snapshot, subject: &Snapshot) -> Vec<(String, Kind)> {
    compare(oracle, subject, Scope::Everything)
        .iter()
        .map(|m| (format!("{}:{}", m.group, m.name), m.kind))
        .collect()
}

#[test]
fn each_kind_of_difference_between_two_snapshots_is_named() {
    let pair = |a: Vec<MetadataValue>, b: Vec<MetadataValue>| {
        let of = |values: Vec<MetadataValue>| snapshot(values.into_iter().map(|v| xmp("Tag", v)).collect());
        let found = kinds(&of(a), &of(b));
        assert!(found.len() <= 1, "{found:?}");
        found.first().map(|(_, kind)| *kind)
    };
    let same = [
        text("a"),
        text(""),
        list(&["a", "b"]),
        list(&[]),
        structure(r#"{"a":"1","b":["x"]}"#),
        MetadataValue::Unsupported("binary data, 5 bytes".into()),
    ];
    for value in same {
        assert_eq!(pair(vec![value.clone()], vec![value]), None);
    }
    // The parts of a structure have no order.
    let parts = vec![structure(r#"{"a":"1","b":"2"}"#)];
    assert_eq!(pair(parts.clone(), vec![structure(r#"{"b":"2","a":"1"}"#)]), None);

    let cases = [
        (vec![text("a")], vec![], Kind::Removed),
        (vec![], vec![text("a")], Kind::Added),
        // Occurrences of one tag: one fewer, one more, the same ones in another order.
        (vec![text("a"), text("a")], vec![text("a")], Kind::Removed),
        (vec![text("a")], vec![text("a"), text("b")], Kind::Added),
        (vec![text("a"), text("b")], vec![text("b"), text("a")], Kind::Order),
        (vec![text("a"), text("b")], vec![text("a"), text("c")], Kind::Value),
        // Equal counts of different values are not "the same items".
        (
            vec![text("a"), text("a"), text("b")],
            vec![text("a"), text("b"), text("b")],
            Kind::Value,
        ),
        (vec![text("a")], vec![text("b")], Kind::Value),
        (vec![text("a ")], vec![text("a")], Kind::Value),
        (vec![list(&["a", "b"])], vec![list(&["b", "a"])], Kind::Order),
        (vec![list(&["a", "b"])], vec![list(&["a"])], Kind::Value),
        (vec![list(&["a", "a", "b"])], vec![list(&["a", "b", "b"])], Kind::Value),
        // List or text is never a matter of the number of items.
        (vec![list(&["a"])], vec![text("a")], Kind::Structure),
        (vec![list(&[])], vec![text("")], Kind::Structure),
        (
            vec![text("x")],
            vec![MetadataValue::Unsupported("binary data, 1 bytes".into())],
            Kind::Structure,
        ),
        (parts.clone(), vec![structure(r#"{"a":"1","b":"3"}"#)], Kind::Value),
        (parts.clone(), vec![structure(r#"{"a":"1"}"#)], Kind::Structure),
        (parts.clone(), vec![structure(r#"{"a":"1","c":"2"}"#)], Kind::Structure),
        (parts, vec![structure(r#"{"a":"1","b":["2"]}"#)], Kind::Structure),
        (
            vec![structure(r#"[{"a":"1"},{"a":"2"}]"#)],
            vec![structure(r#"[{"a":"2"},{"a":"1"}]"#)],
            Kind::Order,
        ),
        (
            vec![structure(r#"[{"a":"1"}]"#)],
            vec![structure(r#"[{"a":"1"},{"a":"2"}]"#)],
            Kind::Structure,
        ),
        (
            vec![MetadataValue::Unsupported("binary data, 5 bytes".into())],
            vec![MetadataValue::Unsupported("binary data, 6 bytes".into())],
            Kind::Value,
        ),
    ];
    for (a, b, expected) in cases {
        assert_eq!(pair(a.clone(), b.clone()), Some(expected), "{a:?} {b:?}");
    }
}

#[test]
fn tags_are_the_same_only_in_the_same_group_at_the_same_place_under_the_same_name() {
    let one = snapshot(vec![xmp("Title", text("a"))]);
    let mut others = vec![
        snapshot(vec![xmp("title", text("a"))]),
        snapshot(vec![occurrence("XMP", "XMP-own", "Title", text("a"))]),
        snapshot(vec![occurrence("IPTC", "XMP-dc", "Title", text("a"))]),
    ];
    let mut elsewhere = one.clone();
    elsewhere.occurrences[0].path = "JPEG-APP1-Other".to_string();
    others.push(elsewhere);
    for other in others {
        let found: Vec<Kind> = kinds(&one, &other).into_iter().map(|(_, kind)| kind).collect();
        assert!(
            found.contains(&Kind::Removed) && found.contains(&Kind::Added),
            "{found:?}"
        );
    }
    // The number of a copy counts over all groups; it is not compared.
    let mut numbered = one.clone();
    numbered.occurrences[0].copy = 3;
    assert!(kinds(&one, &numbered).is_empty());
}

#[test]
fn a_family_outside_the_scope_is_left_out_and_a_derived_value_always() {
    let everything = snapshot(vec![
        occurrence("XMP", "XMP-dc", "Title", text("a")),
        occurrence("IPTC", "IPTC", "City", text("a")),
        occurrence("EXIF", "IFD0", "Make", text("a")),
        occurrence("MakerNotes", "Canon", "Model", text("a")),
        occurrence("Photoshop", "Photoshop", "IPTCDigest", text("a")),
        occurrence("File", "File", "CurrentIPTCDigest", text("a")),
        occurrence("Composite", "Composite", "ImageSize", text("a")),
        occurrence("ExifTool", "ExifTool", "Warning", text("a")),
        occurrence("File", "System", "FileName", text("a")),
    ]);
    let nothing = snapshot(Vec::new());
    let families = |scope: Scope<'_>| {
        let mut found: Vec<String> = compare(&everything, &nothing, scope)
            .iter()
            .map(|m| m.family.to_string())
            .collect();
        found.dedup();
        found
    };
    assert_eq!(families(Scope::Only(&["XMP"])), ["XMP"]);
    assert_eq!(
        families(Scope::Only(&["IPTC", shadow::IPTC_DIGEST])),
        ["IPTC", "IPTC digest"]
    );
    assert_eq!(
        families(Scope::Everything),
        ["EXIF", "IPTC", "IPTC digest", "MakerNotes", "XMP"]
    );
    assert_eq!(shadow::STANDARD, ["EXIF", "IPTC", "XMP"]);
}

// ---------------------------------------------------------------------------------------------
// What the oracle's answers are like, pinned because the comparison rests on it

fn oracle_or_report(what: &str) -> Option<ExifToolBackend> {
    common::oracle_for(&format!("the proof of the shadow comparison: {what}"))
}

fn file(dir: &Path, profile: &str) -> PathBuf {
    let path = dir.join(format!("{}.jpg", profile.trim_end_matches(".jpg")));
    std::fs::write(&path, profiles::named(profile)).unwrap();
    path
}

fn read(oracle: &ExifToolBackend, path: &Path) -> Snapshot {
    in_stored_order(oracle.read(&Reading::of(path).unwrap()).unwrap())
}

fn values(snapshot: &Snapshot, group: &str, name: &str) -> Vec<MetadataValue> {
    let tag = TagId::new(group, name);
    snapshot.all(&tag).map(|o| o.value.clone()).collect()
}

#[test]
fn the_oracle_numbers_the_occurrences_of_a_tag_in_their_order_and_leaves_the_last_bare() {
    let Some(oracle) = oracle_or_report("the order of occurrences") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cities: Vec<MetadataValue> = (0..13).map(|n| text(&format!("City number {n}"))).collect();
    let iptc = read(&oracle, &file(dir.path(), "iptc-doubled-text"));
    assert_eq!(
        values(&iptc, "IPTC", "City"),
        cities,
        "more than ten: not by their text"
    );
    assert_eq!(values(&iptc, "IPTC", "Keywords"), [list(&["second", "first"])]);
    let xmp = read(&oracle, &file(dir.path(), "xmp-doubled-property"));
    assert_eq!(values(&xmp, "XMP-photoshop", "City"), ["One", "Two", "Three"].map(text));
    for name in ["exif-little-endian", "exif-big-endian"] {
        let exif = read(&oracle, &file(dir.path(), name));
        assert_eq!(
            values(&exif, "IFD0", "Make"),
            ["First maker", "Second maker"].map(text),
            "{name}"
        );
        assert_eq!(values(&exif, "IFD1", "Make"), [text("Maker of the preview")], "{name}");
        assert!(exif.has_family("EXIF") && !values(&exif, "GPS", "GPSLatitude").is_empty());
    }
}

#[test]
fn the_profiles_are_what_their_names_say() {
    let Some(oracle) = oracle_or_report("the profiles") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let digest = |name: &str| {
        let facts = examine(&oracle, &file(dir.path(), name)).unwrap();
        facts.profile.digest
    };
    assert_eq!(digest("digest-matching"), DigestState::Matching);
    assert_eq!(digest("digest-matching-declared-utf8"), DigestState::Matching);
    assert_eq!(digest("digest-stale"), DigestState::Stale);
    assert_eq!(digest("iptc"), DigestState::Absent);
    // Of several digests, the last is the one that the oracle's reader takes.
    let several = [profiles::digests_in_one_list(), profiles::digests_in_several_lists()];
    for (profile, _) in several.concat() {
        let expected = match profile.contains("-first") || profile.contains("-stale") {
            true => DigestState::Stale,
            false => DigestState::Matching,
        };
        assert_eq!(digest(profile), expected, "{profile}");
    }
    // The inspector reads the coding of the text, and the oracle's and its views agree that the
    // files with structures hold structures.
    let coding = |name: &str| jpeg::inspect(&profiles::named(name)).iptc_text();
    assert_eq!(coding("iptc-declared-utf8"), Some(jpeg::IptcText::DeclaredUtf8));
    assert_eq!(coding("iptc-undeclared-utf8"), Some(jpeg::IptcText::UndeclaredUtf8));
    for name in ["iptc-8-bit", "iptc-8-bit-text", "iptc-8-bit-and-xmp"] {
        assert_eq!(coding(name), Some(jpeg::IptcText::Legacy8Bit));
    }
    assert_eq!(coding("iptc-declared-latin-1"), Some(jpeg::IptcText::DeclaredLatin1));
    assert_eq!(coding("iptc-other-character-set"), Some(jpeg::IptcText::DeclaredOther));
    assert_eq!(
        coding("iptc-unknown-character-set"),
        Some(jpeg::IptcText::DeclaredUnknown)
    );
    let structures = read(&oracle, &file(dir.path(), "xmp-structures"));
    let is_structure = |o: &TagOccurrence| matches!(o.value, MetadataValue::Structured(_));
    assert!(structures.occurrences.iter().any(is_structure));
    // Names are unique: they are what rules and reports name.
    let mut names: Vec<&str> = profiles::all().iter().map(|p| p.name).collect();
    names.sort_unstable();
    let all = names.len();
    names.dedup();
    assert_eq!(names.len(), all);
}

/// The read-only profiles that no test of the inspector names by its own words, and what it says of
/// those that are so for an IPTC edit only, or not at all.
#[test]
fn the_doubled_segments_are_refused_as_such() {
    use jpeg::Container::{Iptc, Xmp};
    // Two IPTC blocks are written, each with the edit (SPEC.md §10.5), where the text of each is UTF-8.
    for profile in ["photoshop-doubled-segment", "iptc-doubled-block"] {
        let structure = jpeg::inspect(&profiles::named(profile));
        assert_eq!(structure.iptc_texts().len(), 2, "{profile}");
        assert_eq!(structure.refusal_for(&[Xmp, Iptc]), None, "{profile}");
    }
    let profile = "photoshop-split-unpadded";
    let words = "it has Photoshop segments that do not hold one list of image resources together";
    let structure = jpeg::inspect(&profiles::named(profile));
    assert_eq!(structure.refusal_for(&[Xmp]), None, "{profile}");
    let refusal = structure.refusal_for(&[Xmp, Iptc]).expect(profile);
    assert!(refusal.message.contains(words), "{profile}: {}", refusal.message);
    assert!(structure.has_iptc(), "{profile}");
    // A list that is split between, or inside, its resources is one, and refused for nothing.
    for (profile, bytes) in profiles::split_lists() {
        let structure = jpeg::inspect(&bytes);
        assert!(
            structure.has_split_photoshop(true, false) && structure.has_iptc(),
            "{profile}"
        );
        assert_eq!(structure.refusal_for(&[Xmp, Iptc]), None, "{profile}");
    }
    // Several lists are refused for nothing either.
    for (profile, bytes) in profiles::lists_apart() {
        let structure = jpeg::inspect(&bytes);
        assert!(
            structure.photoshop.len() > 1 && !structure.photoshop_misfit,
            "{profile}"
        );
        assert_eq!(structure.refusal_for(&[Xmp, Iptc]), None, "{profile}");
        let has_block = profile != "photoshop-apart-without-iptc.jpg";
        assert_eq!(structure.has_iptc(), has_block, "{profile}");
        assert_eq!(structure.iptc_text().is_some(), has_block, "{profile}");
        let is_split = profile == "photoshop-apart-split.jpg";
        assert_eq!(structure.has_split_photoshop(true, true), is_split, "{profile}");
    }
    // Nor are several digests, in one list or in several.
    let in_one = profiles::digests_in_one_list();
    for (profile, bytes) in [in_one.clone(), profiles::digests_in_several_lists()].concat() {
        let structure = jpeg::inspect(&bytes);
        assert_eq!(structure.refusal_for(&[Xmp, Iptc]), None, "{profile}");
        let lists = structure.photoshop.iter().filter(|list| list.has_digest).count();
        let is_in_one = in_one.iter().any(|(name, _)| *name == profile);
        assert_eq!(lists == 1, is_in_one, "{profile}");
        let is_split = profile.contains("-split");
        assert_eq!(structure.has_split_photoshop(false, true), is_split, "{profile}");
    }
    // Nor is one that is too long for one segment, or becomes it.
    for (profile, bytes) in profiles::long_lists() {
        let structure = jpeg::inspect(&bytes);
        assert_eq!(
            structure.has_split_photoshop(true, true),
            profile != "photoshop-full.jpg",
            "{profile}"
        );
        assert!(
            structure.has_iptc() && structure.is_photoshop_too_long_with(10, true, false),
            "{profile}"
        );
        assert_eq!(structure.refusal_for(&[Xmp, Iptc]), None, "{profile}");
    }
    for profile in [
        "exif-doubled-segment",
        "content-credentials",
        "photoshop-split-without-iptc.jpg",
    ] {
        let structure = jpeg::inspect(&profiles::named(profile));
        assert_eq!(structure.refusal_for(&[Xmp]), None, "{profile}");
    }
    for (profile, words) in [
        ("xmp-doubled-segment", "more than one XMP segment"),
        (
            "photoshop-split-misfit",
            "not fully understood (the Photoshop segment is not a list of resources)",
        ),
        (
            "photoshop-cut-apart",
            "not fully understood (the Photoshop segment is not a list of resources)",
        ),
        (
            "photoshop-damaged",
            "not fully understood (the Photoshop segment is not a list of resources)",
        ),
        ("cut-off", "not fully understood"),
        ("afcp.jpg", "an AFCP trailer"),
    ] {
        let refusal = jpeg::inspect(&profiles::named(profile)).refusal().expect(profile);
        assert!(refusal.message.contains(words), "{profile}: {}", refusal.message);
    }
}

// ---------------------------------------------------------------------------------------------
// Tampered reads

/// One change to a snapshot, of one kind.
type Change = fn(&mut Vec<TagOccurrence>);

fn at<'a>(all: &'a mut [TagOccurrence], group: &str, name: &str) -> &'a mut TagOccurrence {
    let tag = TagId::new(group, name);
    all.iter_mut().find(|o| o.tag == tag).expect("the tag is there")
}

/// Runs the comparison of the reads over one profile with a subject whose snapshot is changed.
fn tampered_read(oracle: &ExifToolBackend, profile: &'static str, change: Change, scope: Scope<'_>) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let cases = [Case {
        label: profile,
        path: file(dir.path(), profile),
    }];
    let subject = ReadOnly {
        name: "a tampered reading",
        read: |reading: &Reading| {
            let mut snapshot = oracle.read(reading)?;
            change(&mut snapshot.occurrences);
            Ok(snapshot)
        },
    };
    Shadow {
        oracle,
        subject: &subject,
        subject_numbers_copies: true,
        scope,
        rules: &[],
    }
    .reads(&cases)
}

/// The profiles of these tests hold one family each, and a run must meet what it compares.
const NO_OTHER_FAMILY: &str = "was never met";

fn found(report: &Report) -> Vec<String> {
    let names = report.differences.keys();
    names.filter(|name| !name.contains(NO_OTHER_FAMILY)).cloned().collect()
}

#[test]
fn every_kind_of_tampering_with_a_read_is_reported_by_the_tag() {
    let Some(oracle) = oracle_or_report("tampered reads") else {
        return;
    };
    let cases: Vec<(&'static str, Change, &str)> = vec![
        ("xmp-fields", |_| {}, ""),
        (
            "xmp-fields",
            |all| all.retain(|o| o.tag.name != "Country"),
            "read: XMP-photoshop:Country: an occurrence is missing",
        ),
        (
            "iptc-doubled-text",
            |all| {
                let cities = |o: &TagOccurrence| o.tag.name == "City" && o.copy == 4;
                all.retain(|o| !cities(o));
            },
            "read: IPTC:City: an occurrence is missing",
        ),
        (
            "iptc-doubled-text",
            |all| {
                for o in all.iter_mut().filter(|o| o.tag.name == "City") {
                    o.copy = match o.copy {
                        2 => 3,
                        3 => 2,
                        other => other,
                    };
                }
            },
            "read: IPTC:City: the order differs",
        ),
        (
            "xmp-fields",
            |all| {
                if let MetadataValue::OrderedList(items) = &mut at(all, "XMP-dc", "Creator").value {
                    items.reverse();
                }
            },
            "read: XMP-dc:Creator: the order differs",
        ),
        (
            "xmp-text",
            |all| {
                let city = at(all, "XMP-photoshop", "City");
                city.value = text("Oslo");
            },
            "read: XMP-photoshop:City: a value differs",
        ),
        (
            "xmp-fields",
            |all| {
                if let MetadataValue::OrderedList(items) = &mut at(all, "XMP-dc", "Subject").value {
                    items.pop();
                }
            },
            "read: XMP-dc:Subject: a value differs",
        ),
        (
            "exif-big-endian",
            |all| at(all, "IFD0", "XResolution").value = text("301"),
            "read: IFD0:XResolution: a value differs",
        ),
        (
            "plain",
            |all| {
                let mut added = occurrence("IPTC", "IPTC", "City", text("Oslo"));
                added.path = "JPEG-APP13-Photoshop-IPTC".to_string();
                all.push(added);
            },
            "read: IPTC:City: an occurrence was added",
        ),
        (
            "iptc-fields",
            |all| at(all, "IPTC", "Keywords").value = text("one; two"),
            "read: IPTC:Keywords: the structure differs",
        ),
        (
            "xmp-structures",
            |all| {
                let region = all
                    .iter_mut()
                    .find(|o| matches!(o.value, MetadataValue::Structured(_)))
                    .unwrap();
                if let MetadataValue::Structured(json) = &mut region.value {
                    *json = json.replace("\"Type\"", "\"Kind\"");
                }
            },
            "read: XMP-mwg-rs:RegionInfo: the structure differs",
        ),
    ];
    for (profile, change, expected) in cases {
        let report = tampered_read(&oracle, profile, change, Scope::Everything);
        assert_eq!(report.files, 1);
        let expected: Vec<&str> = Some(expected).filter(|e| !e.is_empty()).into_iter().collect();
        assert_eq!(found(&report), expected, "{profile}");
        for (name, tally) in report.differences.iter().filter(|(n, _)| !n.contains(NO_OTHER_FAMILY)) {
            assert_eq!((tally.count, tally.profiles.len()), (1, 1), "{name}");
            assert!(tally.profiles.contains(profile), "{name}");
        }
    }
}

#[test]
fn a_family_without_a_reader_is_left_out_by_name_and_a_reader_that_reads_nothing_fails() {
    let Some(oracle) = oracle_or_report("the scope") else {
        return;
    };
    let only_iptc: Change = |all| all.retain(|o| o.family0 == "IPTC");
    // A reader of IPTC alone, on a file that holds XMP too: XMP is named as left out.
    let report = tampered_read(&oracle, "both", only_iptc, Scope::Only(&["IPTC"]));
    assert!(report.passes(), "{report}");
    assert_eq!(report.left_out["XMP"].1, 0);
    assert!(report.left_out["XMP"].0 > 0);
    assert!(
        report.to_string().contains("left out by name (oracle/subject): ") && report.to_string().contains("XMP "),
        "{report}"
    );
    // The same reader, held against everything: all that it does not read is a difference.
    let report = tampered_read(&oracle, "both", only_iptc, Scope::Everything);
    assert!(!report.passes());
    assert!(
        report
            .differences
            .contains_key("read: XMP-dc:Subject: an occurrence is missing")
    );
    // A family that was asked for and never met does not look as if it had been compared, and
    // neither does a family whose name is misspelt.
    for family in ["EXIF", "Xmp"] {
        let scope = [family];
        let report = tampered_read(&oracle, "both", |_| {}, Scope::Only(&scope));
        assert!(!report.passes(), "{report}");
        assert_eq!(report.differences.len(), 1);
    }
    assert!(!Report::default().passes(), "a run that compared nothing is not a pass");
}

#[test]
fn a_file_that_only_one_of_the_two_reads_is_listed() {
    let Some(oracle) = oracle_or_report("one-sided refusals") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        Case {
            label: "both",
            path: file(dir.path(), "both"),
        },
        Case {
            label: "xmp-cut-off",
            path: file(dir.path(), "xmp-cut-off"),
        },
    ];
    let strict = ReadOnly {
        name: "a strict reader",
        read: |reading: &Reading| {
            if reading.path.ends_with("xmp-cut-off.jpg") {
                return Err(Error::new(ErrorKind::Backend, "not well-formed: /secret/path"));
            }
            oracle.read(reading)
        },
    };
    let run = |oracle: &dyn MetadataBackend, subject: &dyn MetadataBackend, rules: &[Rule]| {
        Shadow {
            oracle,
            subject,
            subject_numbers_copies: true,
            scope: Scope::Only(&["IPTC", "XMP"]),
            rules,
        }
        .reads(&cases)
    };
    let line = "read: only the oracle accepts it, the subject refuses it (Backend)";
    let report = run(&oracle, &strict, &[]);
    assert!(!report.passes());
    assert_eq!(report.files, 1);
    assert_eq!(report.one_sided[line].count, 1);
    assert!(report.one_sided[line].profiles.contains("xmp-cut-off"));
    assert!(report.differences.contains_key(line));
    assert!(!report.to_string().contains("secret"), "{report}");
    // The other way round, as if the oracle were the strict one.
    let other = run(&strict, &oracle, &[]);
    let reverse = "read: only the subject accepts it, the oracle refuses it (Backend)";
    assert_eq!(other.one_sided[reverse].count, 1);
    // Refused by both: no difference, and counted.
    let both = run(&strict, &strict, &[]);
    assert!(both.passes(), "{both}");
    assert_eq!(both.refused_by_both["read: Backend"].count, 1);
    assert!(both.one_sided.is_empty());

    // A rule allows it by name, and it is listed all the same.
    let rules = [Rule {
        name: "cut-off-packet",
        why: "a packet that is not well-formed is refused",
        fixture: "xmp-cut-off",
        allows: |finding| {
            let refuses = matches!(
                finding.what,
                What::OneSided {
                    oracle_accepts: true,
                    refusal: Refused::Error(ErrorKind::Backend),
                    ..
                }
            );
            finding.step == Step::Read && refuses
        },
    }];
    let report = run(&oracle, &strict, &rules);
    assert!(report.passes(), "{report}");
    assert_eq!(report.allowed["cut-off-packet"].count, 1);
    assert_eq!(report.one_sided[line].count, 1);
    assert_eq!(shadow::idle_rules(&rules, &[&report]), Vec::<&str>::new());
    // Where nothing needs it, the rule is idle: that fails the run of the synthetic profiles.
    let without = run(&oracle, &oracle, &rules);
    assert!(without.passes());
    assert_eq!(shadow::idle_rules(&rules, &[&without]), ["cut-off-packet"]);
}

#[test]
fn a_rule_allows_what_it_names_and_nothing_else() {
    let rule = Rule {
        name: "single-item",
        why: "the oracle shows a list of one item as a text",
        fixture: "iptc",
        allows: |finding| {
            let What::Tag(m) = &finding.what else { return false };
            matches!(
                (m.oracle.as_slice(), m.subject.as_slice()),
                ([MetadataValue::Scalar(one)], [MetadataValue::OrderedList(items)]) if items == std::slice::from_ref(one)
            )
        },
    };
    let allowed = |a: MetadataValue, b: MetadataValue| {
        let (a, b) = (snapshot(vec![xmp("Tag", a)]), snapshot(vec![xmp("Tag", b)]));
        let mismatches = compare(&a, &b, Scope::Everything);
        assert_eq!(mismatches.len(), 1);
        mismatches.into_iter().all(|mismatch| {
            (rule.allows)(&Finding {
                profile: "iptc",
                step: Step::Read,
                what: What::Tag(mismatch),
            })
        })
    };
    assert!(allowed(text("a"), list(&["a"])));
    assert!(!allowed(text("a"), list(&["b"])));
    assert!(!allowed(text("a"), list(&["a", "b"])));
    assert!(!allowed(list(&["a"]), text("a")));
}

/// The rules of the list that allow a difference between two readings of one tag.
fn rules_for(
    step: Step,
    name: &'static str,
    oracle: Vec<MetadataValue>,
    subject: Vec<MetadataValue>,
) -> Vec<&'static str> {
    let of = |values: Vec<MetadataValue>| {
        let family = if name.ends_with("Digest") { "Photoshop" } else { "IPTC" };
        snapshot(
            values
                .into_iter()
                .map(|v| occurrence(family, family, name, v))
                .collect(),
        )
    };
    let (oracle, subject) = (of(oracle), of(subject));
    let mismatches = compare(&oracle, &subject, Scope::Everything);
    assert_eq!(mismatches.len(), 1);
    let what = What::Tag(mismatches.into_iter().next().unwrap());
    let finding = Finding {
        profile: "",
        step,
        what,
    };
    let allowing = RULES.iter().filter(|rule| (rule.allows)(&finding));
    allowing.map(|rule| rule.name).collect()
}

#[test]
fn the_iptc_rules_allow_no_lost_and_no_changed_value() {
    let no = Vec::<&str>::new;
    let undecoded = |what: &str| MetadataValue::Unsupported(what.to_string());
    for step in [Step::Read, Step::Prepared] {
        let rules = |name, oracle, subject| rules_for(step, name, oracle, subject);
        for name in ["Keywords", "DateCreated", "City", "SubFile"] {
            // A value that differs, is missing, or is there too often; another order; another kind.
            assert_eq!(rules(name, vec![text("a")], vec![text("b")]), no());
            assert_eq!(rules(name, vec![text("a")], vec![list(&["b"])]), no());
            assert_eq!(rules(name, vec![text("a")], vec![list(&["a", "b"])]), no());
            assert_eq!(rules(name, vec![list(&["a", "b"])], vec![list(&["b", "a"])]), no());
            assert_eq!(rules(name, vec![list(&["a"])], vec![text("a")]), no());
            assert_eq!(rules(name, vec![text("a")], vec![]), no());
            assert_eq!(rules(name, vec![], vec![text("a")]), no());
            assert_eq!(rules(name, vec![text("a")], vec![text("a"), text("a")]), no());
        }
        // Text that the oracle decodes is decoded.
        let given_up = vec![undecoded("text that is not UTF-8, 1 bytes")];
        assert_eq!(rules("City", vec![text("a")], given_up), no());
        assert_eq!(
            rules("IPTC_ApplicationRecord_254", vec![text("a")], vec![text("b")]),
            no()
        );
        // A number and a date are still the stored ones.
        assert_eq!(
            rules("DateCreated", vec![text("2024:01:02")], vec![text("20240103")]),
            no()
        );
        assert_eq!(rules("City", vec![text("12:00")], vec![text("1200")]), no());
    }
    // Nothing but the declaration of UTF-8 and the versions may come and go in a prepared file.
    let prepared = |name, oracle, subject| rules_for(Step::Prepared, name, oracle, subject);
    assert_eq!(prepared("CodedCharacterSet", vec![], vec![text("\u{1b}-A")]), no());
    assert_eq!(prepared("EnvelopeRecordVersion", vec![], vec![text("2")]), no());
    assert_eq!(prepared("ApplicationRecordVersion", vec![text("4")], vec![]), no());
    assert_eq!(prepared("IPTCDigest", vec![], vec![text("00")]), no());
}

// ---------------------------------------------------------------------------------------------
// Tampered writes

/// A backend that prepares what the oracle prepares, and then does something else on purpose.
struct Tamper {
    real: ExifToolBackend,
    mode: &'static str,
}

fn replaced(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = bytes
        .windows(from.len())
        .position(|w| w == from)
        .expect("the bytes are there");
    let mut changed = bytes.to_vec();
    changed.splice(at..at + from.len(), to.iter().copied());
    changed
}

impl MetadataBackend for Tamper {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        self.real.read(reading)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let output = request.output();
        match self.mode {
            "refuse" => return Err(Error::new(ErrorKind::InvalidInput, "refused: /secret/path")),
            "copy" => {
                std::fs::copy(request.source, &output).unwrap();
                return Ok(());
            }
            "nothing" => return Ok(()),
            _ => self.real.prepare(request)?,
        }
        let bytes = std::fs::read(&output).unwrap();
        let changed = match self.mode {
            // The planned keyword, spelled otherwise, at the same length.
            "value" => replaced(&bytes, b"delta", b"delts"),
            // Two list items in the other order.
            "order" => {
                let bytes = replaced(&bytes, b"<rdf:li>old<", b"<rdf:li>xxx<");
                let bytes = replaced(&bytes, b"<rdf:li>two<", b"<rdf:li>old<");
                replaced(&bytes, b"<rdf:li>xxx<", b"<rdf:li>two<")
            }
            // A tag outside the footprint (the JFIF density).
            "unrelated" => {
                let mut bytes = bytes;
                let at = bytes.windows(5).position(|w| w == b"JFIF\0").unwrap() + 9;
                bytes[at] = 72;
                bytes
            }
            // A comment segment that nobody asked for.
            "extra" => {
                let mut bytes = bytes;
                bytes.splice(2..2, synth::segment(0xfe, b"injected").unwrap());
                bytes
            }
            // The picture.
            "pixel" => {
                let mut bytes = bytes;
                let at = bytes.len() - 10;
                bytes[at] ^= 1;
                bytes
            }
            "unreadable" => b"not a picture".to_vec(),
            "source" => {
                let mut source = std::fs::read(request.source).unwrap();
                source.push(0);
                std::fs::write(request.source, source).unwrap();
                bytes
            }
            "litter" => {
                std::fs::write(output.with_file_name("left-behind"), b"x").unwrap();
                bytes
            }
            _ => bytes,
        };
        std::fs::write(&output, changed).unwrap();
        Ok(())
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        self.real.rewrites_whole_packets()
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        self.real.diagnostics()
    }
}

fn tampered_write(oracle: &ExifToolBackend, tamper: &Tamper) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let cases = [Case {
        label: "both",
        path: file(dir.path(), "both"),
    }];
    let before = std::fs::read(&cases[0].path).unwrap();
    let report = Shadow {
        oracle,
        subject: tamper,
        subject_numbers_copies: true,
        scope: Scope::Everything,
        rules: &[],
    }
    .writes(&cases, &|_| vec![Edit::one("keywords", "+++delta")]);
    assert_eq!(std::fs::read(&cases[0].path).unwrap(), before);
    report
}

#[test]
fn every_kind_of_tampering_with_a_prepared_file_is_reported() {
    let Some(oracle) = oracle_or_report("tampered writes") else {
        return;
    };
    let Oracle::Ready(real) = oracle::find() else {
        return;
    };
    let mut tamper = Tamper { real, mode: "" };
    let cases: [(&str, &[&str]); 11] = [
        ("honest", &[]),
        (
            "value",
            &[
                "prepared files: XMP-dc:Subject: a value differs",
                "the subject's prepared file: the tag XMP-dc:Subject does not hold the planned value",
            ],
        ),
        (
            "order",
            &[
                "prepared files: XMP-dc:Subject: the order differs",
                "the subject's prepared file: the tag XMP-dc:Subject does not hold the planned value",
            ],
        ),
        (
            "unrelated",
            &[
                "prepared files: JFIF:XResolution: a value differs",
                "the subject's prepared file: the tag JFIF:JFIF:XResolution changed outside the edit",
                "the subject's prepared file: the picture data or a decoding table changed",
            ],
        ),
        (
            "extra",
            &[
                "prepared files: File:Comment: an occurrence was added",
                "the subject's prepared file: a segment outside the edit was changed, added, removed or reordered",
                "the subject's prepared file: the tag File:File:Comment changed outside the edit",
            ],
        ),
        // The oracle does not see the picture; the inspector does.
        (
            "pixel",
            &["the subject's prepared file: the picture data or a decoding table changed"],
        ),
        (
            "copy",
            &[
                "prepared files: IPTC:Keywords: a value differs",
                "prepared files: XMP-dc:Subject: a value differs",
                "the subject's prepared file: the tag IPTC:Keywords does not hold the planned value",
                "the subject's prepared file: the tag XMP-dc:Subject does not hold the planned value",
            ],
        ),
        (
            "refuse",
            &["prepared files: only the oracle accepts it, the subject refuses it (InvalidInput)"],
        ),
        (
            "nothing",
            &["prepared files: only the oracle accepts it, the subject refuses it (Io)"],
        ),
        ("source", &["the subject's prepared file: the source changed"]),
        (
            "litter",
            &["the subject's prepared file: files other than the prepared one are in the staging folder"],
        ),
    ];
    for (mode, expected) in cases {
        tamper.mode = mode;
        let report = tampered_write(&oracle, &tamper);
        let differences = found(&report);
        for line in expected {
            assert!(
                differences.iter().any(|d| d == line),
                "{mode}: {line} is not in {differences:?}"
            );
        }
        assert_eq!(differences.is_empty(), expected.is_empty(), "{mode}: {differences:?}");
        assert!(!report.to_string().contains("secret"), "{report}");
        let refused = matches!(mode, "refuse" | "nothing");
        assert_eq!(report.edits, usize::from(!refused), "{mode}");
        assert_eq!(report.one_sided.len(), usize::from(refused), "{mode}");
    }
    // A file that the oracle cannot read is found as such, with everything else.
    tamper.mode = "unreadable";
    assert!(!tampered_write(&oracle, &tamper).passes());
    // Where both refuse, nothing was compared: no difference in the files, and not a pass.
    tamper.mode = "refuse";
    let Oracle::Ready(real) = oracle::find() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = [Case {
        label: "both",
        path: file(dir.path(), "both"),
    }];
    let other = Tamper { real, mode: "refuse" };
    let report = Shadow {
        oracle: &other,
        subject: &tamper,
        subject_numbers_copies: true,
        scope: Scope::Everything,
        rules: &[],
    }
    .writes(&cases, &|_| vec![Edit::one("keywords", "+++delta")]);
    assert_eq!(report.refused_by_both["prepare: InvalidInput"].count, 1);
    assert_eq!(report.edits, 0);
    assert!(found(&report).is_empty() && !report.passes());
}

// ---------------------------------------------------------------------------------------------
// Reports say nothing of what is in a photo

#[test]
fn a_report_names_tags_and_counts_and_never_a_value_or_a_file() {
    let Some(oracle) = oracle_or_report("what reports say") else {
        return;
    };
    const SECRET: &str = "Zorblax";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{SECRET}.jpg"));
    let photo = synth::jpeg(&synth::JpegSpec {
        segments: vec![common::xmp(&[SECRET, "two"]), common::iptc(&[SECRET])],
        ..Default::default()
    })
    .unwrap();
    std::fs::write(&path, photo).unwrap();
    // As a photo of the corpus: without a label.
    let cases = [Case { label: "", path }];
    let subject = ReadOnly {
        name: "a tampered reading",
        read: |reading: &Reading| {
            let mut snapshot = oracle.read(reading)?;
            for o in &mut snapshot.occurrences {
                o.value = text(&format!("{SECRET} changed"));
            }
            Ok(snapshot)
        },
    };
    let failing = ReadOnly {
        name: "a failing reading",
        read: |reading: &Reading| {
            let path = &reading.path;
            Err(Error::new(ErrorKind::Backend, format!("{SECRET} {}", path.display())).at(path))
        },
    };
    let run = |subject: &dyn MetadataBackend| {
        let shadow = Shadow {
            oracle: &oracle,
            subject,
            subject_numbers_copies: true,
            scope: Scope::Everything,
            rules: &[],
        };
        let reads = shadow.reads(&cases);
        let writes = shadow.writes(&cases, &|_| vec![Edit::one("keywords", &format!("+++{SECRET} too"))]);
        [reads, writes]
    };
    for (subject, name) in [(&subject as &dyn MetadataBackend, "tampered"), (&failing, "failing")] {
        for report in run(subject) {
            assert!(!report.passes(), "{name}");
            let verdict = Verdict::Ran(Box::new(report));
            for said in [verdict.to_string(), format!("{verdict:?}")] {
                assert!(!said.contains(SECRET), "{name}");
                assert!(!said.contains(".jpg"), "{name}");
            }
        }
    }
}
