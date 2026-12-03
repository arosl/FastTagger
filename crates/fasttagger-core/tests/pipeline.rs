//! The core pipeline end to end, through a real backend on synthetic JPEGs (SPEC.md §9,
//! §17.2): read → stage → prepare → verify → commit → read back. The backend is the
//! product's here, and the oracle in `oracle_backend.rs`.

mod common;

use common::oracle::{Lane, Priority};
use common::profiles::{self, preview, samsung_trailer, spec_with};
use common::{Lab, Rest, listed_images, long_ago, modified, prepared_by, prepared_edit, set_modified};
use fasttagger_core::ErrorKind;
use fasttagger_core::commit::{self, BackendDiagnostics, FileOutcome, MetadataBackend, PrepareRequest, Reading};
use fasttagger_core::engine::Engine;
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::jpeg;
use fasttagger_core::model::{ConflictCode, MetadataValue, Refusal, RefusalCode, Result, Snapshot, TagId};
use fasttagger_core::native::{Container, Edit, Edited, Edits, MetadataSegment};
use fasttagger_core::plan::{self, DigestState, FieldDefinition, Footprint};
use fasttagger_core::store::TxState;
use fasttagger_core::{iptc, synth, xmp};
use md5::{Digest, Md5};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Whether a test of writes can run in the place for photos. Where a volume refuses every write by its folder
/// check (macOS exFAT through FSKit), it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("PIPELINE")
}

fn xmp(keywords: &[&str]) -> Vec<u8> {
    synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap()
}

fn iptc(keywords: &[&str]) -> Vec<u8> {
    synth::iptc_segment(keywords).unwrap()
}

fn committed(outcome: &FileOutcome) -> (String, String) {
    match outcome {
        FileOutcome::Committed {
            transaction_id,
            backup_id,
        } => (transaction_id.clone(), backup_id.clone()),
        other => unreachable!("expected a committed write, got {other:?}"),
    }
}

fn refusal_code(outcome: &FileOutcome) -> RefusalCode {
    match outcome {
        FileOutcome::Refused(refusal) => refusal.code,
        other => unreachable!("expected a refusal, got {other:?}"),
    }
}

/// Every file below the photo folder with its content hash: to show that nothing was touched.
fn tree(folder: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let sha = sha256_file(&path).unwrap().0;
                found.push((path, sha));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn staging_persists_the_intent_and_leaves_the_jpeg_byte_identical() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["river"]), iptc(&["river"])]);
    let before = std::fs::read(&photo).unwrap();
    let modified = std::fs::metadata(&photo).unwrap().modified().unwrap();
    let files_before = tree(&lab.photos());

    let report = lab.stage(&photo, "+++delta; øy");
    assert_eq!(report.staged.len(), 1);
    assert_eq!(
        report.staged[0].expected,
        fasttagger_core::model::FieldValue::List(vec!["river".into(), "delta".into(), "øy".into()])
    );

    // The photo is exactly as it was, and nothing appeared next to it.
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    assert_eq!(std::fs::metadata(&photo).unwrap().modified().unwrap(), modified);
    assert_eq!(tree(&lab.photos()), files_before);
    // What the panel reads from disk is still the old value.
    assert_eq!(lab.keywords(&photo), "river;");

    // The intent is in SQLite: another engine on the same data folder (a restart, or a second
    // process) sees it.
    let again = common::engine(&lab.data_dir());
    let pending = again.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, report.staged[0].id);
    assert_eq!(pending[0].source.sha256, sha256_file(&photo).unwrap().0);

    // The review is read-only too.
    let review = lab.engine.review().unwrap();
    assert_eq!((review.impact.will_change, review.impact.no_op), (1, 0));
    assert_eq!(
        review.impact.targets.keys().collect::<Vec<_>>(),
        ["IPTC:Keywords", "XMP-dc:Subject"]
    );
    assert!(review.free_bytes.unwrap() > review.impact.peak_bytes());
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    assert_eq!(tree(&lab.photos()), files_before);
}

#[test]
fn a_write_prepares_verifies_commits_and_reads_back() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let profiles: Vec<(&str, Vec<Vec<u8>>, &str)> = vec![
        ("plain.jpg", vec![], "delta; øy ☃;"),
        ("xmp.jpg", vec![xmp(&["river"])], "river; delta; øy ☃;"),
        ("iptc.jpg", vec![iptc(&["river"])], "river; delta; øy ☃;"),
        (
            "both.JPG",
            vec![xmp(&["river"]), iptc(&["river"])],
            "river; delta; øy ☃;",
        ),
    ];
    for (name, segments, expected) in profiles {
        let photo = lab.photo(name, segments);
        let original = std::fs::read(&photo).unwrap();
        let source_structure = jpeg::inspect(&original);
        set_modified(&photo, long_ago());

        let started = std::time::SystemTime::now();
        let (transaction_id, backup_id) = committed(&lab.tag(&photo, "+++delta; øy ☃"));
        let finished = std::time::SystemTime::now();
        assert_eq!(lab.keywords(&photo), expected, "{name}");

        // The image data is untouched, byte for byte, and decodes to the same pixels.
        let now = std::fs::read(&photo).unwrap();
        assert_ne!(now, original);
        assert_eq!(
            jpeg::inspect(&now).decoding_sha256,
            source_structure.decoding_sha256,
            "{name}"
        );
        let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().unwrap();
        assert!(pixels(&now) == pixels(&original), "{name}: the picture changed");
        // The file's time is the time of the write, as with FPT, and the journal has it. FAT keeps
        // the time in steps, so there it may be a little before the start or after the end.
        let time = modified(&photo);
        assert!(
            common::written_between(&photo, started, finished),
            "{name}: {time:?} not in {started:?}..{finished:?}"
        );

        // The original is retained, exactly, and the journal tells the whole story.
        let backup = lab.engine.store().backup(&backup_id).unwrap().unwrap();
        assert_eq!(std::fs::read(&backup.backup_path).unwrap(), original, "{name}");
        assert_eq!(modified(Path::new(&backup.backup_path)), long_ago(), "{name}");
        assert_eq!(backup.state, "retained");
        assert_eq!(
            backup.committed_sha256.as_deref(),
            Some(sha256_file(&photo).unwrap().0.as_str())
        );
        assert!(
            backup
                .backup_path
                .ends_with(if name.ends_with("JPG") { ".JPG" } else { ".jpg" }),
            "the extension is kept"
        );
        let record = lab.engine.store().transaction(&transaction_id).unwrap().unwrap();
        assert_eq!(record.state, TxState::Committed);
        let since_1970 = time.duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(record.written_ns, i64::try_from(since_1970.as_nanos()).ok(), "{name}");
        let states: Vec<String> = lab
            .engine
            .store()
            .transaction_events(&transaction_id)
            .unwrap()
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        let expected = common::events_to_the_commit(&["PREPARING", "PREPARED", "COMMITTING"]);
        assert_eq!(states, expected, "{name}");
        assert_eq!(record.api_backup_removed_ms.is_some(), cfg!(windows), "{name}");
        // Nothing is pending any more, and the staging folder is gone.
        assert!(lab.engine.pending().unwrap().is_empty());
        assert!(!Path::new(&record.staging_dir).exists());
    }
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
}

#[test]
fn replace_remove_and_clear_work_per_file() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a", "b", "c"]), iptc(&["a", "b", "c"])]);
    committed(&lab.tag(&photo, "---b"));
    assert_eq!(lab.keywords(&photo), "a; c;");
    committed(&lab.tag(&photo, "z; a"));
    assert_eq!(lab.keywords(&photo), "z; a;");
    // Clearing removes the keywords from both places; the emptied XMP packet and IPTC block go.
    committed(&lab.tag(&photo, ""));
    assert_eq!(lab.keywords(&photo), "");
    let structure = jpeg::inspect(&std::fs::read(&photo).unwrap());
    assert!(!structure.has(jpeg::SegmentClass::Xmp) && !structure.has_iptc());
    // Three writes, three retained originals in three batches.
    let originals = lab.photos().join(".fasttagger").join("originals");
    assert_eq!(common::names(&originals).len(), 3);
}

#[test]
fn several_operations_on_one_file_are_one_write() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    lab.stage(&photo, "+++b");
    lab.stage(&photo, "+++c");
    lab.stage(&photo, "---a");
    assert_eq!(lab.engine.pending().unwrap().len(), 3);
    let report = lab.write();
    assert_eq!(report.files.len(), 1, "one transaction for the file");
    committed(&report.files[0].1);
    assert_eq!(lab.keywords(&photo), "b; c;");
    let originals = lab
        .photos()
        .join(".fasttagger")
        .join("originals")
        .join(&report.batch_id);
    assert_eq!(common::names(&originals).len(), 1, "one retained original");
}

#[test]
fn an_edit_that_changes_nothing_is_not_staged_and_not_written() {
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a", "b"])]);
    // Removing what is not there, or setting what is there, stages nothing.
    assert!(lab.stage(&photo, "---zzz").staged.is_empty());
    assert_eq!(lab.stage(&photo, "a; b").unchanged.len(), 1);
    // Two operations that cancel out are staged, and the write finds nothing to do: no
    // transaction, no backup, and the operations leave the pending list.
    lab.stage(&photo, "+++c");
    lab.stage(&photo, "---c");
    let before = tree(&lab.photos());
    let report = lab.write();
    assert_eq!(report.files[0].1, FileOutcome::NoOp);
    assert_eq!(tree(&lab.photos()), before);
    assert!(lab.engine.pending().unwrap().is_empty());
}

#[test]
fn an_iptc_block_that_declares_utf8_without_an_envelope_version_is_written() {
    if !writes_here() {
        return;
    }
    // The shape of a real file of the corpus: an envelope record with only the character set
    // (1:90 = UTF-8), no envelope version (1:0). ExifTool adds the version when it rewrites the
    // block; that is a known side effect, not a change outside the edit.
    let lab = Lab::new();
    let mut iim = vec![0x1c, 0x01, 0x5a, 0x00, 0x03, 0x1b, 0x25, 0x47];
    iim.extend_from_slice(&[0x1c, 0x02, 0x00, 0x00, 0x02, 0x00, 0x04]);
    for keyword in ["blåbær", "øy"] {
        iim.extend_from_slice(&[0x1c, 0x02, 0x19, 0x00, keyword.len() as u8]);
        iim.extend_from_slice(keyword.as_bytes());
    }
    let mut payload = b"Photoshop 3.0\0".to_vec();
    payload.extend_from_slice(&synth::photoshop_resource(0x0404, &iim).unwrap());
    let photo = lab.photo("declared.jpg", vec![synth::segment(0xed, &payload).unwrap()]);
    assert_eq!(lab.keywords(&photo), "blåbær; øy;");
    committed(&lab.tag(&photo, "+++fjell ☃"));
    assert_eq!(lab.keywords(&photo), "blåbær; øy; fjell ☃;");
    let structure = jpeg::inspect(&std::fs::read(&photo).unwrap());
    assert_eq!(structure.iptc_text(), Some(jpeg::IptcText::DeclaredUtf8));
}

/// Two edits that leave a photo as they should are written, and the review says what
/// comes with them. The last tag of the IPTC application record is removed, also where the envelope
/// or another record stays.
#[test]
fn the_last_tag_of_the_application_record_is_removed_beside_other_iptc_datasets() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let fields = [fields_with("IPTC:Keywords"), fields_with("MWG:Keywords")];
    for (profile, envelope_stays) in [
        ("iptc-declared-utf8", true),
        ("iptc-utf8-without-envelope-version", true),
        ("digest-matching-declared-utf8", true),
        ("iptc-envelope", true),
        ("iptc", false),
        ("digest-matching", false),
    ] {
        // The native writer removes a block that has nothing but its UTF-8 declaration and versions;
        // the oracle keeps it.
        let says_something = profile == "iptc-envelope";
        let envelope_stays = envelope_stays && (!common::NATIVE || says_something);
        for fields in &fields {
            let case = format!("{profile}, {}", fields[0].tags[0]);
            lab.engine.set_fields(fields.clone());
            let photo = lab.photos().join(format!("{profile}-{}.jpg", &fields[0].tags[0][..3]));
            std::fs::write(&photo, profiles::named(profile)).unwrap();
            let staged = lab.stage_field(&photo, "tag", "");
            assert_eq!(staged.staged.len(), 1, "{case}: {:?}", staged.not_staged);
            // What the review says is what the product's writer does.
            let notes = lab.engine.review().unwrap().plans[0].footprint.side_effects.clone();
            let removed = notes
                .iter()
                .any(|n| n == "The IPTC block is removed with its last tag.");
            assert_eq!(removed, !says_something, "{case}: {notes:?}");
            committed(&lab.write().files[0].1);
            assert_eq!(lab.field(&photo, "tag"), "", "{case}");
            let structure = jpeg::inspect(&std::fs::read(&photo).unwrap());
            assert_eq!(structure.has_iptc(), envelope_stays, "{case}");
        }
    }
}

/// The other of the two: an IPTC tag on its own where the digest matches. The digest stays as it
/// is, so it no longer matches. An edit through `MWG:Keywords` renews it.
#[test]
fn an_iptc_tag_on_its_own_is_written_where_the_digest_matches_and_leaves_the_digest() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    for (tag, renews) in [("IPTC:City", false), ("IPTC:Keywords", false), ("MWG:Keywords", true)] {
        lab.engine.set_fields(fields_with(tag));
        for profile in ["digest-matching", "digest-matching-declared-utf8"] {
            let case = format!("{tag} on {profile}");
            let photo = lab.photos().join(format!("{profile}-{}.jpg", tag.replace(':', "-")));
            std::fs::write(&photo, profiles::named(profile)).unwrap();
            let digests = |photo: &Path| {
                let facts = commit::examine(lab.engine.backend(), photo).unwrap();
                let digest = facts.snapshot.first(&TagId::new("Photoshop", "IPTCDigest")).cloned();
                (facts.profile.digest, digest.unwrap().value)
            };
            let before = digests(&photo);
            assert_eq!(before.0, DigestState::Matching, "{case}");
            let staged = lab.stage_field(&photo, "tag", "new");
            assert_eq!(staged.staged.len(), 1, "{case}: {:?}", staged.not_staged);
            let notes = lab.engine.review().unwrap().plans[0].footprint.side_effects.clone();
            let note = if renews {
                "The IPTC digest is renewed."
            } else {
                "The IPTC digest stays as it is and no longer matches"
            };
            assert!(notes.iter().any(|n| n.contains(note)), "{case}: {notes:?}");
            committed(&lab.write().files[0].1);
            assert!(lab.field(&photo, "tag").starts_with("new"), "{case}");
            let after = digests(&photo);
            if renews {
                assert_eq!(after.0, DigestState::Matching, "{case}");
                assert_ne!(after.1, before.1, "{case}");
            } else {
                assert_eq!(after, (DigestState::Stale, before.1), "{case}");
            }
            // A second edit finds it stale and leaves it so.
            if !renews {
                assert_eq!(lab.stage_field(&photo, "tag", "newer").staged.len(), 1, "{case}");
                committed(&lab.write().files[0].1);
                assert_eq!(digests(&photo), after, "{case}");
            }
        }
    }
}

/// One field with one tag.
fn fields_with(tag: &str) -> Vec<FieldDefinition> {
    vec![FieldDefinition {
        id: "tag".to_string(),
        label: "Tag".to_string(),
        tags: vec![tag.to_string()],
        ..plan::default_fields().remove(0)
    }]
}

type Dataset<'a> = (u8, u8, &'a [u8]);

/// The datasets of a photo's IPTC block, but the versions of its records.
fn datasets_but_versions(photo: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
    let mut found = profiles::datasets_of(photo);
    found.retain(|(_, number, _)| *number != 0);
    found
}

/// Edits of photos whose IPTC text is not UTF-8 that are written (SPEC.md §10.5): the
/// datasets, the keywords of the XMP packet, the edited tag with its number and what is typed, what
/// the tag holds then, and the declaration of the block then.
type CodedEdit<'a> = (
    &'a [Dataset<'a>],
    &'a [&'a str],
    (&'a str, u8),
    &'a str,
    &'a [&'a [u8]],
    Option<&'a [u8]>,
);

const OLD_KEYWORD: Dataset<'static> = (2, 25, b"bl\xe5b\xe6r");
const HILL: Dataset<'static> = (2, 25, b"fjell");
const OLD_TITLE: Dataset<'static> = (2, 5, b"t\xeetle");
const OLD_CAPTION: Dataset<'static> = (2, 120, b"caf\xe9");
const APPLICATION: Dataset<'static> = (2, 0, &[0, 4]);
const LATIN_1: Dataset<'static> = (1, 90, b"\x1b-A");
const LATIN_1_AS_G2: Dataset<'static> = (1, 90, b"\x1b.A");
const LATIN_2: Dataset<'static> = (1, 90, b"\x1b-B");
const UTF8: &[u8] = b"\x1b%G";
const OLD_BLOCK: &[Dataset<'static>] = &[APPLICATION, OLD_TITLE, OLD_KEYWORD, HILL, OLD_CAPTION];

const CODED_EDITS: &[CodedEdit<'static>] = &[
    // An older code page, and other text of it that stays: ASCII, and what the tag holds.
    (
        OLD_BLOCK,
        &[],
        ("IPTC:Keywords", 25),
        "+++new",
        &[b"bl\xe5b\xe6r", b"fjell", b"new"],
        None,
    ),
    (
        OLD_BLOCK,
        &[],
        ("IPTC:Keywords", 25),
        "---fjell",
        &[b"bl\xe5b\xe6r"],
        None,
    ),
    (OLD_BLOCK, &[], ("IPTC:Keywords", 25), "---blåbær", &[b"fjell"], None),
    (
        OLD_BLOCK,
        &[],
        ("IPTC:Keywords", 25),
        "new; blåbær",
        &[b"new", b"bl\xe5b\xe6r"],
        None,
    ),
    (OLD_BLOCK, &[], ("IPTC:Keywords", 25), "", &[], None),
    (
        OLD_BLOCK,
        &[],
        ("IPTC:Caption-Abstract", 120),
        "plain",
        &[b"plain"],
        None,
    ),
    (OLD_BLOCK, &[], ("IPTC:Caption-Abstract", 120), "", &[], None),
    (OLD_BLOCK, &[], ("IPTC:City", 90), "Oslo", &[b"Oslo"], None),
    (
        OLD_BLOCK,
        &[],
        ("MWG:Keywords", 25),
        "one; two",
        &[b"one", b"two"],
        None,
    ),
    (
        OLD_BLOCK,
        &["blåbær", "fjell"],
        ("MWG:Keywords", 25),
        "+++new",
        &[b"bl\xe5b\xe6r", b"fjell", b"new"],
        None,
    ),
    (
        OLD_BLOCK,
        &["blåbær", "fjell"],
        ("MWG:Keywords", 25),
        "---fjell",
        &[b"bl\xe5b\xe6r"],
        None,
    ),
    (
        &[HILL, OLD_CAPTION],
        &[],
        ("MWG:Keywords", 25),
        "+++new",
        &[b"fjell", b"new"],
        None,
    ),
    // Nothing of it stays, or XMP says what it is: the block declares UTF-8.
    (
        &[OLD_KEYWORD],
        &[],
        ("IPTC:Keywords", 25),
        "ørret; ☃",
        &["ørret".as_bytes(), "☃".as_bytes()],
        Some(UTF8),
    ),
    (
        &[APPLICATION, OLD_KEYWORD, HILL],
        &[],
        ("IPTC:Keywords", 25),
        "fjell",
        &[b"fjell"],
        Some(UTF8),
    ),
    (
        &[OLD_CAPTION, HILL],
        &[],
        ("IPTC:Caption-Abstract", 120),
        "né",
        &["né".as_bytes()],
        Some(UTF8),
    ),
    (
        &[OLD_KEYWORD, HILL],
        &["blåbær", "fjell"],
        ("MWG:Keywords", 25),
        "+++ørret",
        &["blåbær".as_bytes(), b"fjell", "ørret".as_bytes()],
        Some(UTF8),
    ),
    // ISO 8859-1 takes what it holds, and the declaration stays.
    (
        &[LATIN_1, APPLICATION, OLD_KEYWORD, OLD_CAPTION],
        &[],
        ("MWG:Keywords", 25),
        "+++ørret; new",
        &[b"bl\xe5b\xe6r", b"\xf8rret", b"new"],
        Some(b"\x1b-A"),
    ),
    (
        &[LATIN_1_AS_G2, OLD_KEYWORD],
        &[],
        ("IPTC:Keywords", 25),
        "né",
        &[b"n\xe9"],
        Some(b"\x1b.A"),
    ),
    (
        &[LATIN_1, OLD_KEYWORD, OLD_CAPTION],
        &[],
        ("MWG:Keywords", 25),
        "",
        &[],
        Some(b"\x1b-A"),
    ),
    // Of another declared set, ASCII.
    (
        &[LATIN_2, HILL, OLD_CAPTION],
        &[],
        ("MWG:Keywords", 25),
        "+++new",
        &[b"fjell", b"new"],
        Some(b"\x1b-B"),
    ),
    (
        &[LATIN_2, OLD_KEYWORD, OLD_CAPTION],
        &[],
        ("IPTC:Keywords", 25),
        "new",
        &[b"new"],
        Some(b"\x1b-B"),
    ),
    (
        &[LATIN_2, HILL, OLD_CAPTION],
        &[],
        ("IPTC:Caption-Abstract", 120),
        "",
        &[],
        Some(b"\x1b-B"),
    ),
];

/// Edits that stay refused: the datasets, the keywords of the XMP packet, the edited tag, what is typed,
/// and words of the reason.
type RefusedCodedEdit<'a> = (&'a [Dataset<'a>], &'a [&'a str], &'a str, &'a str, &'a str);

const REFUSED_CODED_EDITS: &[RefusedCodedEdit<'static>] = &[
    (
        OLD_BLOCK,
        &[],
        "IPTC:Keywords",
        "+++ørret",
        "an older 8-bit code page that the photo does not name",
    ),
    (
        OLD_BLOCK,
        &[],
        "IPTC:Keywords",
        "blåbær; ☃",
        "an older 8-bit code page that the photo does not name",
    ),
    (
        OLD_BLOCK,
        &[],
        "IPTC:Caption-Abstract",
        "né",
        "an older 8-bit code page that the photo does not name",
    ),
    (
        OLD_BLOCK,
        &["blåbær"],
        "MWG:Keywords",
        "+++ørret",
        "an older 8-bit code page that the photo does not name",
    ),
    (
        &[OLD_KEYWORD],
        &[],
        "IPTC:Keywords",
        "+++ørret",
        "an older 8-bit code page that the photo does not name",
    ),
    (
        &[OLD_KEYWORD],
        &[],
        "MWG:Keywords",
        "+++new",
        "is how FastTagger shows a text of its IPTC block",
    ),
    (
        OLD_BLOCK,
        &[],
        "MWG:Keywords",
        "---fjell",
        "is how FastTagger shows a text of its IPTC block",
    ),
    // The text that stays, and is UTF-8, would be read as such when the other goes.
    (
        &[OLD_KEYWORD, (2, 120, "é".as_bytes())],
        &[],
        "IPTC:Keywords",
        "new",
        "would be read in another character set",
    ),
    (
        &[LATIN_1, OLD_KEYWORD],
        &[],
        "MWG:Keywords",
        "+++☃",
        "ISO 8859-1, which cannot hold",
    ),
    (
        &[LATIN_1_AS_G2, (2, 25, b"\x80")],
        &[],
        "MWG:Keywords",
        "+++new",
        "is how FastTagger shows",
    ),
    (
        &[LATIN_2, HILL],
        &[],
        "MWG:Keywords",
        "+++ø",
        "a character set that FastTagger does not write",
    ),
    (
        &[LATIN_2, OLD_KEYWORD],
        &[],
        "IPTC:Keywords",
        "+++new",
        "text in a character set other than UTF-8",
    ),
    (
        &[(1, 90, b"\x1b(J"), HILL],
        &[],
        "IPTC:Keywords",
        "+++new",
        "a plain letter may be another character",
    ),
    (
        &[(1, 90, b"\x1b$B"), HILL],
        &[],
        "IPTC:City",
        "Oslo",
        "a plain letter may be another character",
    ),
    (
        &[(1, 90, b""), HILL],
        &[],
        "IPTC:Keywords",
        "",
        "a plain letter may be another character",
    ),
    (
        &[(1, 90, UTF8), LATIN_1, HILL],
        &[],
        "IPTC:City",
        "Oslo",
        "a plain letter may be another character",
    ),
];

fn coded_photo(datasets: &[Dataset<'_>], subject: &[&str]) -> Vec<u8> {
    coded_photo_behind(&[], datasets, subject)
}

/// The same with these segments in front of the one with the block.
fn coded_photo_behind(front: &[Vec<u8>], datasets: &[Dataset<'_>], subject: &[&str]) -> Vec<u8> {
    let mut segments = [front, &[profiles::iptc_of(datasets)]].concat();
    segments.extend((!subject.is_empty()).then(|| xmp(subject)));
    profiles::photo(segments)
}

/// SPEC.md §6.2, §10.5: an edit of IPTC text that is not UTF-8 leaves every other dataset and
/// the declaration byte for byte, and writes no character that is a guess. It goes through the whole
/// transaction, and the retained original brings the photo back. The block may be in the second of two
/// lists of image resources; the oracle makes a second block there.
#[test]
fn iptc_text_in_another_coding_is_written_where_nothing_is_a_guess() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let lists_of = |photo: &[u8]| jpeg::inspect(photo).photoshop.len();
    // Whether the digest of the photo is that of its block.
    let digest_matches = |photo: &[u8]| {
        let read = fasttagger_core::native::read(photo).unwrap();
        let of = |group, name| read.first(&TagId::new(group, name)).map(|o| o.value.clone());
        of("Photoshop", "IPTCDigest") == of("File", "CurrentIPTCDigest")
    };
    let edits = CODED_EDITS.iter().flat_map(|edit| [(false, edit), (true, edit)]);
    let edits = edits.filter(|(apart, _)| common::NATIVE || !apart);
    for (n, (apart, (datasets, subject, (tag, number), entry, after, declared))) in edits.enumerate() {
        let what = format!("{n}: {tag} {entry:?} apart: {apart}");
        let photo = lab.photos().join(format!("{n}.jpg"));
        // The other list has the digest of the block, and stays in its place.
        let other: [(u16, &[u8]); 2] = [
            (0x03ed, b"0123456789abcdef"),
            (0x0425, &Md5::digest(profiles::iim(datasets))),
        ];
        let mut front = profiles::photoshop_split(&other, &[]);
        front.push(synth::segment(0xfe, b"between").unwrap());
        let original = coded_photo_behind(if apart { &front } else { &[] }, datasets, subject);
        assert_eq!(lists_of(&original), if apart { 2 } else { 1 }, "{what}");
        std::fs::write(&photo, &original).unwrap();
        lab.engine.set_fields(fields_with(tag));
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{what}");
        let staged = lab.stage_field(&photo, "tag", entry);
        assert_eq!(staged.staged.len(), 1, "{what}: {:?}", staged.not_staged);
        let review = lab.engine.review().unwrap();
        assert_eq!(review.impact.will_change, 1, "{what}: {:?}", review.plans[0].state);
        // The review says it when the block comes to declare UTF-8, or keeps what it is.
        let notes = review.plans[0].footprint.side_effects.concat();
        let was = datasets.iter().find(|d| d.0 == 1).map(|d| d.2);
        let says = |words: &str| notes.contains(words);
        assert_eq!(
            says("gets the declaration that its text is UTF-8"),
            was != *declared,
            "{what}"
        );
        assert_eq!(
            says("keeps its old text in an 8-bit code page"),
            declared.is_none(),
            "{what}"
        );
        assert_eq!(
            says("keeps the character set that it declares"),
            was.is_some(),
            "{what}"
        );
        committed(&lab.write().files.remove(0).1);

        let written = std::fs::read(&photo).unwrap();
        let found = datasets_but_versions(&written);
        let of_tag: Vec<&[u8]> = found
            .iter()
            .filter(|d| (d.0, d.1) == (2, *number))
            .map(|d| &d.2[..])
            .collect();
        assert_eq!(of_tag, *after, "{what}");
        let is_outside = |record: u8, dataset: u8| dataset != 0 && (record, dataset) != (2, *number) && record != 1;
        let kept: Vec<(u8, u8, Vec<u8>)> = datasets
            .iter()
            .filter(|d| is_outside(d.0, d.1))
            .map(|d| (d.0, d.1, d.2.to_vec()))
            .collect();
        let outside: Vec<_> = found.iter().filter(|d| is_outside(d.0, d.1)).cloned().collect();
        assert_eq!(outside, kept, "{what}");
        let declares: Vec<&[u8]> = found.iter().filter(|d| d.0 == 1).map(|d| &d.2[..]).collect();
        // The oracle adds no declaration that it is not asked for.
        let expected = if common::NATIVE { *declared } else { was };
        assert_eq!(declares, expected.into_iter().collect::<Vec<_>>(), "{what}");
        if apart {
            assert_eq!(lists_of(&written), 2, "{what}");
            assert!(digest_matches(&original), "{what}");
            assert_eq!(digest_matches(&written), tag.starts_with("MWG:"), "{what}");
        }
        // Nothing to do a second time, and the original comes back.
        assert_eq!(lab.stage_field(&photo, "tag", entry).staged.len(), 0, "{what}");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{what}");
        assert!(
            std::fs::read(&photo).unwrap() == original,
            "{what}: not restored exactly"
        );
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{what}");
    }

    for (n, (datasets, subject, tag, entry, words)) in REFUSED_CODED_EDITS.iter().enumerate() {
        let what = format!("refused {n}: {tag} {entry:?}");
        // Text that is not decoded: the oracle shows question marks in its place.
        if words.contains("text in a character set") && !common::NATIVE {
            continue;
        }
        // What only the native writer knows; the oracle's file is refused after it was made.
        let of_the_writer = words.contains("would be read");
        let photo = lab.photos().join(format!("refused-{n}.jpg"));
        let original = coded_photo(datasets, subject);
        std::fs::write(&photo, &original).unwrap();
        lab.engine.set_fields(fields_with(tag));
        let staged = lab.stage_field(&photo, "tag", entry);
        let message = match staged.not_staged.first() {
            Some((_, why)) => format!("{why:?}"),
            None => {
                let review = lab.engine.review().unwrap();
                let changes = usize::from(of_the_writer && !common::NATIVE);
                assert_eq!(review.impact.will_change, changes, "{what}");
                let outcome = lab.write().files.remove(0).1;
                if changes == 0 {
                    assert_eq!(refusal_code(&outcome), RefusalCode::UnsupportedProfile, "{what}");
                }
                format!("{outcome:?}")
            }
        };
        assert!(
            message.contains(words) || (of_the_writer && !common::NATIVE),
            "{what}: {message}"
        );
        assert!(std::fs::read(&photo).unwrap() == original, "{what}: not untouched");
        let left: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&left).unwrap();
    }
}

/// What ExifTool does with IPTC text that is not UTF-8, measured (docs/COMPATIBILITY.md "IPTC text in
/// another coding"): it writes such a block, keeps every other dataset and the declaration, and writes
/// a new value in the character set of its option, whatever the block is in. And of the edits that
/// FastTagger makes: our result keeps at least what its result keeps.
#[test]
fn what_the_oracle_does_with_iptc_text_in_another_coding() {
    if !writes_here() {
        return;
    }
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("IPTC text in another coding") else {
        return;
    };
    let mut lab = Lab::new();
    let made = std::cell::Cell::new(0);
    // The datasets of what the oracle makes, without the versions of the records, and what it says.
    let edit_by = |oracle: &common::oracle::ExifToolBackend, source: &[u8], args: &[&str]| {
        let n = made.replace(made.get() + 1);
        let (photo, out) = (
            lab.dir.path().join(format!("{n}.jpg")),
            lab.dir.path().join(format!("{n}.out.jpg")),
        );
        std::fs::write(&photo, source).unwrap();
        let mut all: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let paths = ["-o", out.to_str().unwrap(), photo.to_str().unwrap()];
        all.extend(paths.map(str::to_string));
        let answer = oracle
            .supervisor()
            .run(Lane::Prepare, Priority::Verification, all)
            .unwrap();
        let bytes = std::fs::read(&out).unwrap_or_else(|e| unreachable!("{args:?}: {e} {}", answer.stderr));
        (bytes, answer.stderr)
    };
    let edit = |source: &[u8], args: &[&str]| {
        let (bytes, said) = edit_by(&oracle, source, args);
        (datasets_but_versions(&bytes), said)
    };
    let owned = |list: &[Dataset<'_>]| -> Vec<(u8, u8, Vec<u8>)> {
        let list = list.iter().filter(|d| d.1 != 0);
        list.map(|d| (d.0, d.1, d.2.to_vec())).collect()
    };
    let mut compared = 0;
    let declarations: [Option<&[u8]>; 9] = [
        None,
        Some(b"\x1b-A"),
        Some(b"\x1b.A"),
        Some(b"\x1b-B"),
        Some(b"\x1b(B"),
        Some(b"\x1b(J"),
        Some(b"\x1b$B"),
        Some(b"junk"),
        Some(b""),
    ];
    let keyword = |value: &'static [u8]| (2, 25, value);
    for declared in declarations {
        let front = declared.map(|value| (1, 90, value));
        let with = |datasets: &[Dataset<'static>]| -> Vec<Dataset<'static>> {
            front.into_iter().chain(datasets.iter().copied()).collect()
        };
        let source = coded_photo(&with(OLD_BLOCK), &[]);
        // A new value: ASCII as it is; any other in the character set of the option, and what that does
        // not have is a question mark, with a warning. Everything else is the same.
        let (utf8, latin) = (["-charset", "iptc=utf8"], ["-charset", "iptc=latin"]);
        let values: [(&[&str], &str, &'static [u8], bool); 6] = [
            (&utf8, "new", b"new", false),
            (&latin, "new", b"new", false),
            (&utf8, "ørret", "ørret".as_bytes(), false),
            (&latin, "ørret", b"\xf8rret", false),
            (&utf8, "☃", "☃".as_bytes(), false),
            (&latin, "☃", b"?", true),
        ];
        for (option, value, stored, warns) in values {
            let add = format!("-IPTC:Keywords+={value}");
            let (found, said) = edit(&source, &[option, &[add.as_str()]].concat());
            let expected = [OLD_BLOCK, &[keyword(stored)]].concat();
            assert_eq!(found, owned(&with(&expected)), "{declared:?} {option:?} {value}");
            let warning = "Some character(s) could not be encoded in Latin";
            assert_eq!(said.contains(warning), warns, "{declared:?} {value}: {said}");
            let text = format!("-IPTC:Caption-Abstract={value}");
            let (found, _) = edit(&source, &[option, &[text.as_str()]].concat());
            let expected = [&OLD_BLOCK[..4], &[(2, 120, stored)]].concat();
            assert_eq!(found, owned(&with(&expected)), "{declared:?} {option:?} {value}");
            compared += 2;
        }
        // A value that is taken out is found by what the option makes of its bytes.
        let without_old = [APPLICATION, OLD_TITLE, HILL, OLD_CAPTION];
        let (found, _) = edit(&source, &[latin[0], latin[1], "-IPTC:Keywords-=blåbær"]);
        assert_eq!(found, owned(&with(&without_old)), "{declared:?}");
        let (found, _) = edit(&source, &[utf8[0], utf8[1], "-IPTC:Keywords-=blåbær"]);
        assert_eq!(found, owned(&with(OLD_BLOCK)), "{declared:?}");
        let (found, _) = edit(&source, &[utf8[0], utf8[1], "-IPTC:Caption-Abstract="]);
        assert_eq!(found, owned(&with(&OLD_BLOCK[..4])), "{declared:?}");
        // FPT's setting (each write of FPT sets it): the block declares UTF-8, and the old bytes stay,
        // which are none.
        let as_fpt = [utf8[0], utf8[1], "-codedcharacterset=utf8", "-IPTC:Keywords+=new"];
        let (found, _) = edit(&source, &as_fpt);
        let expected = [&[(1, 90, UTF8)], OLD_BLOCK, &[keyword(b"new")]].concat();
        assert_eq!(found, owned(&expected), "{declared:?}");
        compared += 4;
        // The composite: a keyword more goes to XMP alone there, without the old ones, so a reader of the
        // MWG rules sees only the new one.
        let mwg = common::oracle_for("its MWG module").expect("the oracle is there");
        let (bytes, _) = edit_by(
            &mwg,
            &source,
            &["-charset", "iptc=latin", "-use", "MWG", "-MWG:Keywords+=new"],
        );
        let read = fasttagger_core::native::read(&bytes).unwrap_or_else(|e| unreachable!("{}", e.message));
        let of = |tag: TagId| read.first(&tag).map(|o| o.value.clone());
        let only_new = MetadataValue::OrderedList(vec!["new".to_string()]);
        assert_eq!(of(TagId::new("XMP-dc", "Subject")), Some(only_new), "{declared:?}");
        assert_eq!(
            of(TagId::new("Photoshop", "IPTCDigest")),
            of(TagId::new("File", "CurrentIPTCDigest"))
        );
    }

    // Each edit that FastTagger makes of an IPTC tag alone, made by the oracle: what its result holds, and
    // nothing of its own adding, ours holds too, byte for byte, unless it is a guess (a value that is not
    // ASCII in a block that does not say what it is).
    for (n, (datasets, subject, (tag, _), entry, _, declared)) in CODED_EDITS.iter().enumerate() {
        let Some(name) = tag.strip_prefix("IPTC:") else {
            continue;
        };
        let source = coded_photo(datasets, subject);
        let values = |list: &str, sign: &str| -> Vec<String> {
            let items = list.split("; ").filter(|item| !item.is_empty() || sign == "=");
            items.map(|item| format!("-IPTC:{name}{sign}{item}")).collect()
        };
        let asked = match (entry.strip_prefix("+++"), entry.strip_prefix("---")) {
            (Some(list), _) => values(list, "+="),
            (_, Some(list)) => values(list, "-="),
            _ => values(entry, "="),
        };
        let charset = match declared {
            Some(UTF8) => "iptc=utf8",
            _ => "iptc=latin",
        };
        let mut args = vec!["-charset", charset];
        args.extend(asked.iter().map(String::as_str));
        let (theirs, _) = edit(&source, &args);
        let photo = lab.photos().join(format!("ours-{n}.jpg"));
        std::fs::write(&photo, &source).unwrap();
        lab.engine.set_fields(fields_with(tag));
        assert_eq!(lab.stage_field(&photo, "tag", entry).staged.len(), 1);
        committed(&lab.write().files.remove(0).1);
        let mut ours = datasets_but_versions(&std::fs::read(&photo).unwrap());
        for dataset in &theirs {
            let at = ours.iter().position(|d| d == dataset);
            let at = at.unwrap_or_else(|| unreachable!("{n}: {tag} {entry:?}: {dataset:?} is not in {ours:?}"));
            ours.remove(at);
        }
        // Only the declaration is more than the oracle has.
        ours.retain(|d| (d.0, d.1, &d.2[..]) != (1, 90, UTF8));
        assert_eq!(ours, [], "{n}: {tag} {entry:?}");
        compared += 1;
    }
    common::report(&format!(
        "ORACLE IPTC CODINGS: {compared} edits of blocks in another coding, as docs/COMPATIBILITY.md says"
    ));
}

#[test]
fn old_8_bit_iptc_text_is_shown_and_stays_as_it_is() {
    if !writes_here() {
        return;
    }
    // An IPTC block without a declared character set whose bytes are not UTF-8 (an older code
    // page). ExifTool would turn those bytes into question marks on a rewrite, silently.
    let lab = Lab::new();
    let photo = lab.photo("legacy.jpg", vec![profiles::iptc_of(&[APPLICATION, OLD_KEYWORD])]);
    let before = std::fs::read(&photo).unwrap();
    // It is shown as Windows Latin 1 text, the likeliest reading, which goes to no other tag.
    assert_eq!(lab.keywords(&photo), "blåbær;");
    let outcome = lab.tag(&photo, "+++new");
    let FileOutcome::Refused(refusal) = &outcome else {
        unreachable!("{outcome:?}")
    };
    assert_eq!(refusal.code, RefusalCode::UnsupportedProfile);
    assert!(
        refusal
            .message
            .contains("\"blåbær\" is how FastTagger shows a text of its IPTC block"),
        "{}",
        refusal.message
    );
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
    lab.engine.discard(&ids).unwrap();

    // An edit of the XMP leaves that block alone, and what is read back of it is the same: the
    // prepared file is read by the same rule as the photo.
    assert_eq!(lab.stage_field(&photo, "title", "A title").staged.len(), 1);
    committed(&lab.write().files.remove(0).1);
    assert_eq!(lab.field(&photo, "title"), "A title");
    let photoshop = |bytes: &[u8]| {
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let of_class = |s: &jpeg::Segment| s.class == jpeg::SegmentClass::PhotoshopIrb;
        segments.filter(of_class).map(|s| s.sha256).collect::<Vec<_>>()
    };
    assert_eq!(photoshop(&std::fs::read(&photo).unwrap()), photoshop(&before));
}

#[test]
fn names_and_folders_with_awkward_characters_are_written_in_place() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let mut made = 0;
    for folder in [
        "sp ace",
        "ünï cødé ☃",
        "100% done",
        "a%db %f.%e",
        "-dash",
        "#hash",
        // Windows allows no double quote in a name, and FAT32 and exFAT allow none on any system.
        if cfg!(windows) { "quote's" } else { "quote'\"s" },
        "amp&dollar$HOME",
        "brace{ready1}",
    ] {
        let dir = lab.photos().join(folder);
        let case = format!("a folder named {folder}");
        if !common::made_here("PIPELINE", &case, std::fs::create_dir(&dir).map_err(|e| e.to_string())) {
            continue;
        }
        made += 1;
        for name in ["ünï cødé ☃.jpg", "#1 100%.jpg", "-o.jpg", "a=b;c.jpg"] {
            let photo = dir.join(name);
            std::fs::write(&photo, synth::jpeg(&synth::JpegSpec::default()).unwrap()).unwrap();
            committed(&lab.tag(&photo, "one; two"));
            assert_eq!(lab.keywords(&photo), "one; two;", "{folder}/{name}");
        }
        // Exactly the four photos and FastTagger's own folder: nothing was created elsewhere.
        // What the replace on Windows keeps next to each photo is removed by the write (SPEC.md §9.4).
        // A folder may list an accented letter in the other of its two ways, in one letter or with
        // the mark after it, than the name was given in (macOS's exFAT): the names
        // are compared in one way, and a second file under the other way is still a name too many.
        let composed = |names: Vec<String>| -> Vec<String> {
            use unicode_normalization::UnicodeNormalization;
            names.iter().map(|name| name.nfc().collect()).collect()
        };
        assert_eq!(
            composed(common::names(&dir)),
            ["#1 100%.jpg", "-o.jpg", ".fasttagger", "a=b;c.jpg", "ünï cødé ☃.jpg"],
            "{folder}"
        );
    }
    assert_eq!(
        common::names(&lab.photos()).len(),
        made,
        "no stray folder next to the ones made"
    );
}

/// The browser gives a photo by the names that its folders list. macOS's exFAT (FSKit) lists an
/// accented letter with its mark after it, also where the name was given in one letter, and removes an
/// entry only by the name in single letters. A photo written by its listed names is replaced
/// in its place, with no second entry under the other form of its name, and the folders of the test go
/// afterwards. SPEC.md §9.4, §17.3.
#[test]
fn a_photo_is_written_by_the_names_that_its_folders_list() {
    use unicode_normalization::UnicodeNormalization;
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let given = "\u{fc}n\u{ef} c\u{f8}d\u{e9} \u{2603}";
    let folder = lab.photos().join(given);
    std::fs::create_dir(&folder).unwrap();
    let photo = folder.join(format!("{given}.jpg"));
    std::fs::write(&photo, synth::jpeg(&synth::JpegSpec::default()).unwrap()).unwrap();
    let listed = |dir: &Path| -> std::path::PathBuf {
        let [name] = common::names(dir).try_into().unwrap();
        dir.join(name)
    };
    let listed_photo = listed(&listed(&lab.photos()));
    committed(&lab.tag(&listed_photo, "one; two"));
    assert_eq!(lab.keywords(&listed_photo), "one; two;");
    assert_eq!(lab.keywords(&photo), "one; two;");
    let composed = |names: Vec<String>| -> Vec<String> { names.iter().map(|name| name.nfc().collect()).collect() };
    assert_eq!(
        composed(common::names(&folder)),
        [".fasttagger".to_string(), format!("{given}.jpg")]
    );
    assert_eq!(composed(common::names(&lab.photos())), [given]);
    common::report(&format!(
        "PIPELINE RUN: a photo written by the names that its folders list ({})",
        if listed_photo == photo {
            "listed as given"
        } else {
            "listed in another form than given"
        }
    ));
    lab.shut_down().remove();
}

#[test]
fn names_beyond_the_basic_plane_of_unicode_are_written_in_place() {
    if !writes_here() {
        return;
    }
    // A folder and a photo with a character that Windows stores as two units (a surrogate
    // pair), as an emoji is.
    let lab = Lab::new();
    let dir = lab.photos().join("palm 🌴 beach");
    std::fs::create_dir(&dir).unwrap();
    let photo = dir.join("🌴 1.jpg");
    std::fs::write(&photo, synth::jpeg(&synth::JpegSpec::default()).unwrap()).unwrap();
    assert_eq!(lab.keywords(&photo), "");
    committed(&lab.tag(&photo, "one; two"));
    assert_eq!(lab.keywords(&photo), "one; two;");
}

/// SPEC.md §6.2 and §17.2: data after the end of the image that the inspector
/// understands survives a write byte for byte, and what refers to it still finds it. Every
/// entry of the index of further images leads to the same picture, a Samsung trailer is still
/// the end of the file, and the retained original brings everything back.
#[test]
fn understood_data_after_the_image_survives_a_write_and_is_still_found() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().unwrap();
    for (name, original, further) in profiles::understood_trailers() {
        let photo = lab.photos().join(name);
        std::fs::write(&photo, &original).unwrap();
        let before = jpeg::inspect(&original);
        let first_before = original.len() - before.trailer_length as usize;
        assert!(before.trailer_length > 0, "{name}");
        assert_eq!(
            listed_images(&original),
            further,
            "{name}: the index leads to its images"
        );
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name}");

        committed(&lab.tag(&photo, "+++delta"));
        assert!(lab.keywords(&photo).contains("delta"), "{name}");

        let written = std::fs::read(&photo).unwrap();
        let after = jpeg::inspect(&written);
        let first_after = written.len() - after.trailer_length as usize;
        // The first image grew, so everything after it is at another place now...
        assert_ne!(first_after, first_before, "{name}: the data after the image moved");
        // ...and is what it was, byte for byte.
        assert!(
            written[first_after..] == original[first_before..],
            "{name}: the data after the image changed"
        );
        // Each entry of the index leads to its picture, and the picture decodes.
        let found = listed_images(&written);
        assert!(found == further, "{name}: the index leads elsewhere after the write");
        for (image, expected) in found.iter().zip(&further) {
            assert!(pixels(image) == pixels(expected), "{name}: a further picture changed");
        }
        // The inspector, which shares nothing with the writer, reads the same structure.
        assert_eq!(after.trailer, before.trailer, "{name}");
        assert_eq!(after.mpf, before.mpf, "{name}");
        assert_eq!(after.refusal(), None, "{name}");
        if name.starts_with("phone") {
            assert!(
                written.ends_with(&samsung_trailer()),
                "{name}: the trailer is the end of the file"
            );
        }
        if name == "action.jpg" {
            // The camera's settings segment is in the written file as it was, at another place.
            let settings = synth::gopro_segment("Photo Global Settings").unwrap();
            let place = |bytes: &[u8]| bytes.windows(settings.len()).position(|window| window == settings);
            assert!(place(&original).is_some(), "{name}");
            assert!(
                place(&written).is_some() && place(&written) != place(&original),
                "{name}: the settings segment is not what and where it should be"
            );
        }
        assert!(
            pixels(&written) == pixels(&original),
            "{name}: the first picture changed"
        );

        // The retained original brings the photo back exactly.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert!(
            std::fs::read(&photo).unwrap() == original,
            "{name}: not restored exactly"
        );
    }
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
}

/// SPEC.md §6.1: a camera segment that may move survives a write byte for
/// byte and in its order, and so does everything else; the retained original brings the photo back.
#[test]
fn a_camera_segment_that_may_move_survives_a_write_with_everything_else() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().unwrap();
    // Every segment that the edit does not change, with its place.
    let kept = |bytes: &[u8]| -> Vec<(u64, Vec<u8>)> {
        let structure = jpeg::inspect(bytes);
        let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
        let segments = structure.segments.iter().filter(|s| !edited.contains(&s.class));
        segments
            .map(|s| {
                (
                    s.offset,
                    bytes[s.offset as usize..(s.offset + s.length) as usize].to_vec(),
                )
            })
            .collect()
    };
    for (name, original) in profiles::movable_segments() {
        let photo = lab.photos().join(name);
        std::fs::write(&photo, &original).unwrap();
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name}");
        committed(&lab.tag(&photo, "+++delta"));
        assert!(lab.keywords(&photo).contains("delta"), "{name}");

        let written = std::fs::read(&photo).unwrap();
        let (before, after) = (jpeg::inspect(&original), jpeg::inspect(&written));
        let contents = |segments: Vec<(u64, Vec<u8>)>| segments.into_iter().map(|(_, bytes)| bytes).collect::<Vec<_>>();
        assert!(
            contents(kept(&original)) == contents(kept(&written)),
            "{name}: a segment outside the edit"
        );
        let places = |s: &jpeg::JpegStructure| -> Vec<u64> {
            let opaque = s.opaque.iter().filter_map(|o| s.segments.get(o.segment));
            opaque.map(|s| s.offset).collect()
        };
        assert!(!places(&before).is_empty(), "{name}");
        assert_ne!(places(&before), places(&after), "{name}: a camera segment moved");
        let tail = |bytes: &[u8], s: &jpeg::JpegStructure| bytes[bytes.len() - s.trailer_length as usize..].to_vec();
        assert!(
            tail(&original, &before) == tail(&written, &after),
            "{name}: the trailer"
        );
        assert!(pixels(&original) == pixels(&written), "{name}: the picture");
        // The file can be edited again: its earlier layout is searched, too.
        committed(&lab.tag(&photo, "+++echo"));

        // The retained original brings back what the last write replaced, exactly.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert!(
            std::fs::read(&photo).unwrap() == written,
            "{name}: not restored exactly"
        );
    }
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
}

/// What the rule about the index rests on. No backend rewrites the index of further images. Each
/// rewrites an XMP packet where it lies, and creates a new one behind the EXIF block. When that place
/// is behind the index, the index then points to the wrong place, although every byte after the
/// image is kept. ExifTool writes such a file, so FastTagger does, and says so before it does
/// (SPEC.md §6.2); what moved is measured in the prepared file, and held against what was announced.
#[test]
fn an_index_that_an_edit_makes_lead_elsewhere_is_announced_and_written_with_everything_else_kept() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let layouts = [
        // An XMP packet behind the index: it is rewritten there.
        ("packet-behind", xmp(&["river"])),
        // An EXIF block behind the index, and no XMP packet yet: it is created behind the block.
        ("block-behind", synth::exif_segment(1, None).unwrap()),
    ];
    for (name, behind_the_index) in layouts {
        let original =
            synth::multi_picture(&spec_with(vec![behind_the_index], vec![]), 0, &[preview(2)], false).unwrap();
        let photo = lab.photos().join(format!("{name}.jpg"));
        std::fs::write(&photo, &original).unwrap();
        assert_eq!(lab.stage(&photo, "+++delta").staged.len(), 1, "{name}");
        let review = lab.engine.review().unwrap();
        let risks = &review.plans[0].footprint.risks;
        assert_eq!(risks.len(), 1, "{name}: {risks:?}");
        assert!(
            risks[0].contains("The index would then point to the wrong place"),
            "{risks:?}"
        );
        assert_eq!((review.impact.will_change, review.impact.at_risk), (1, 1), "{name}");
        committed(&lab.write().files[0].1);

        let written = std::fs::read(&photo).unwrap();
        let (before, after) = (jpeg::inspect(&original), jpeg::inspect(&written));
        // Every byte after the image is kept, and the index too, and yet it does not lead there.
        assert_eq!(after.trailer_sha256, before.trailer_sha256, "{name}");
        assert_eq!(listed_images(&original), [preview(2)], "{name}");
        assert_ne!(listed_images(&written), [preview(2)], "{name}");
        let moves = jpeg::moves(&before, &after);
        assert!(moves.trailer > 0 && moves.images < moves.trailer, "{name}: {moves:?}");
        assert_eq!(moves.trailer, written.len() as i64 - original.len() as i64, "{name}");
        // The retained original brings everything back.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert!(std::fs::read(&photo).unwrap() == original, "{name}");
    }
}

/// The pictures that the places in a photo's EXIF block lead to, as a backend reads them: the bytes at
/// each position with the length that stands next to it.
fn pictures_by(backend: &dyn MetadataBackend, photo: &Path) -> Vec<Vec<u8>> {
    let reading = Reading::of(photo).unwrap();
    let read = backend.read(&reading).unwrap();
    let numbers = |group: &str, name: &str| -> Vec<usize> {
        let tag = TagId::new(group, name);
        let found = read.occurrences.iter().find(|o| o.tag == tag && o.family0 == "EXIF");
        match found.map(|o| &o.value) {
            Some(MetadataValue::Scalar(text)) => text.split(' ').map(|n| n.parse().unwrap()).collect(),
            _ => Vec::new(),
        }
    };
    let mut found = Vec::new();
    for (group, place, length) in [
        ("IFD0", "OtherImageStart", "OtherImageLength"),
        ("IFD1", "ThumbnailOffset", "ThumbnailLength"),
        ("IFD1", "StripOffsets", "StripByteCounts"),
    ] {
        for (at, length) in numbers(group, place).into_iter().zip(numbers(group, length)) {
            found.push(reading.bytes[at..at + length].to_vec());
        }
    }
    found
}

/// Where the one EXIF segment of a photo is, and its bytes.
fn exif_block(photo: &Path) -> (usize, Vec<u8>) {
    let bytes = std::fs::read(photo).unwrap();
    let structure = jpeg::inspect(&bytes);
    let segment = structure
        .segments
        .iter()
        .find(|s| s.class == jpeg::SegmentClass::Exif)
        .expect("an EXIF segment");
    let (at, length) = (segment.offset as usize, segment.length as usize);
    (at, bytes[at..at + length].to_vec())
}

/// SPEC.md §6.1, §9.3: an edit in front of the EXIF block moves the block. The
/// places that the block gives count from its own header, so a thumbnail and the strips of a picture
/// are found again: by the positions that the backend reads, and by the inspector.
#[test]
fn what_an_exif_block_gives_the_place_of_is_found_after_an_edit_that_moves_the_block() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().unwrap();
    for (name, original, pictures) in profiles::movable_exif() {
        let photo = lab.photos().join(format!("{name}.jpg"));
        std::fs::write(&photo, &original).unwrap();
        let backend = lab.engine.backend();
        assert_eq!(pictures_by(backend, &photo), pictures, "{name}");
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name}");
        let first = exif_block(&photo);
        // A packet is created behind the block, wherever that is, so it does not move it.
        let moves = !name.starts_with("exif-behind-a-comment");
        // Longer, longer again, shorter, and nothing left.
        let mut places = vec![first.0];
        for text in ["+++delta", "+++a much longer keyword; and another one", "---delta", ""] {
            committed(&lab.tag(&photo, text));
            let block = exif_block(&photo);
            assert!(block.1 == first.1, "{name}: the bytes of the block changed");
            let moved = Some(&block.0) != places.last();
            assert_eq!(moved, moves, "{name}, {text:?}: {places:?} {}", block.0);
            places.push(block.0);
            // A backend's own reading, and the inspector's.
            assert_eq!(pictures_by(backend, &photo), pictures, "{name}, {text:?}");
            let written = std::fs::read(&photo).unwrap();
            if let Some((at, length)) = jpeg::inspect(&written).exif.unwrap().thumbnail {
                assert!(written[at as usize..(at + length) as usize] == pictures[0], "{name}");
            }
            assert!(pixels(&written) == pixels(&original), "{name}: the picture changed");
        }
        // The block moved in both directions.
        let steps: Vec<bool> = places.windows(2).map(|pair| pair[1] > pair[0]).collect();
        assert_eq!(
            steps.contains(&true) && steps.contains(&false),
            moves,
            "{name}: {places:?}"
        );
        // The retained original of each write brings back what was there.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert_eq!(exif_block(&photo).0, places[3], "{name}");
        assert_eq!(pictures_by(backend, &photo), pictures, "{name}");
    }
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
}

/// A backend that reads one place of the EXIF block of a prepared file otherwise.
struct Misplacing {
    inner: Box<dyn MetadataBackend>,
    tag: &'static str,
    by: i64,
}

impl MetadataBackend for Misplacing {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        let mut snapshot = self.inner.read(reading)?;
        if !reading.path.iter().any(|part| part == commit::WORK_FOLDER) {
            return Ok(snapshot);
        }
        for o in snapshot.occurrences.iter_mut().filter(|o| o.tag.name == self.tag) {
            let MetadataValue::Scalar(text) = &o.value else {
                continue;
            };
            let place: i64 = text.split(' ').next_back().unwrap().parse().unwrap();
            let rest = &text[..text.len() - place.to_string().len()];
            o.value = MetadataValue::Scalar(format!("{rest}{}", place + self.by));
        }
        Ok(snapshot)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        self.inner.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        self.inner.prepare(request)
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        self.inner.rewrites_whole_packets()
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        self.inner.diagnostics()
    }
}

/// The control of the rule: a place that did not move as far as the block is a violation.
#[test]
fn a_place_that_did_not_move_as_far_as_the_exif_block_never_reaches_the_photo() {
    for (profile, tag) in [
        ("exif-behind-xmp", "ThumbnailOffset"),
        ("exif-behind-both", "OtherImageStart"),
        ("exif-behind-both", "StripOffsets"),
    ] {
        let original = profiles::named(profile);
        for by in [0, 1, -1, 12, -200] {
            let backend = Misplacing {
                inner: common::backend(),
                tag,
                by,
            };
            let (_dir, engine, photo) = lab_with(Box::new(backend), &original);
            let outcome = write_one(&engine, &photo);
            if by == 0 {
                committed(&outcome);
                continue;
            }
            assert_eq!(
                refusal_code(&outcome),
                RefusalCode::VerificationFailed,
                "{profile} {by}"
            );
            let FileOutcome::Refused(refusal) = &outcome else {
                unreachable!("{outcome:?}")
            };
            assert!(
                refusal
                    .message
                    .contains(&format!("{tag} does not follow the EXIF block")),
                "{}",
                refusal.message
            );
            assert!(
                std::fs::read(&photo).unwrap() == original,
                "{profile}: the photo is untouched"
            );
        }
    }
}

/// SPEC.md §6.2, §9.3: an EXIF block with a maker note moves only with an edit in front of
/// it, and the review of that edit says so. A container that the edit creates goes behind the
/// block, as with ExifTool, so it does not move it.
#[test]
fn an_exif_block_with_a_maker_note_moves_only_where_the_review_says_so() {
    if !writes_here() {
        return;
    }
    let note = || synth::exif_maker_note_segment(b"a camera's private notes").unwrap();
    let comment = || synth::segment(0xfe, b"a comment").unwrap();
    let cases = [
        ("leading", vec![note()], false),
        ("in front of both", vec![note(), iptc(&["a"]), xmp(&["a"])], false),
        (
            "behind a comment",
            vec![comment(), note(), iptc(&["a"]), xmp(&["a"])],
            false,
        ),
        (
            "behind a comment, no IPTC block",
            vec![comment(), note(), xmp(&["a"])],
            false,
        ),
        ("behind the packet", vec![xmp(&["a"]), note()], true),
        ("behind the IPTC block", vec![iptc(&["a"]), note(), xmp(&["a"])], true),
        ("behind a comment, no packet", vec![comment(), note()], false),
    ];
    let lab = Lab::new();
    for (name, segments, moves) in cases {
        let photo = lab.photo(&format!("{name}.jpg"), segments);
        let original = std::fs::read(&photo).unwrap();
        let block = exif_block(&photo);
        assert_eq!(lab.stage(&photo, "+++delta").staged.len(), 1, "{name}");
        let risks = lab.engine.review().unwrap().plans[0].footprint.risks.clone();
        assert_eq!(
            risks.iter().any(|r| r.contains("has a maker note")),
            moves,
            "{name}: {risks:?}"
        );
        assert_eq!(risks.len(), usize::from(moves), "{name}: {risks:?}");
        committed(&lab.write().files[0].1);
        assert!(lab.keywords(&photo).contains("delta"), "{name}");
        // The bytes of the block are the same, and its place is where it was said to be.
        let after = exif_block(&photo);
        assert!(after.1 == block.1, "{name}: the bytes of the block changed");
        assert_eq!(after.0 != block.0, moves, "{name}");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert!(std::fs::read(&photo).unwrap() == original, "{name}");
    }
}

/// What ExifTool writes, FastTagger writes, where its result is not more harmful than ExifTool's (SPEC.md §6.1),
/// as far as a test can hold it: for every synthetic photo that FastTagger writes, the same edit by
/// ExifTool keeps nothing that FastTagger's result does not keep, and moves everything that it moves;
/// the data after the image is the same in both (what ExifTool changes there, FastTagger refuses).
#[test]
fn nothing_is_kept_by_the_oracle_that_is_not_kept_and_nothing_moves_that_it_leaves() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("what the oracle keeps and moves") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    let fields = lab.engine.fields().to_vec();
    let mut compared = Vec::new();
    let mut cannot = Vec::new();
    let (mut with_fill, mut with_stray, mut with_bare) = (0, 0, 0);
    for profile in profiles::all() {
        let dir = lab.photos().join(profile.name);
        std::fs::create_dir(&dir).unwrap();
        // What the plan or the writer refuses (and the review says so) is not compared.
        let Some(Ok(ours)) = prepared_by(native.as_ref(), native.as_ref(), &fields, &dir, "ours", &profile.bytes)
        else {
            continue;
        };
        let Some(theirs) = prepared_by(&oracle, native.as_ref(), &fields, &dir, "theirs", &profile.bytes) else {
            unreachable!("{}: the plan is the same", profile.name)
        };
        let theirs = match theirs {
            Ok(theirs) => theirs,
            // It warns of several lists of image resources, and its file is there.
            Err(why) if why.contains("Multiple Photoshop records") => {
                std::fs::read(dir.join("staging-theirs").join("prepared.jpg")).unwrap()
            }
            Err(_) => {
                cannot.push(profile.name);
                continue;
            }
        };
        compared.push(profile.name);
        let source = &profile.bytes;
        // Every byte outside the two segments that are edited is the source's: the image data, the other
        // segments, the bytes between them and the data after the image.
        let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
        let others = |bytes: &[u8]| common::without(bytes, &edited);
        assert!(others(source) == others(&ours), "{}: changed a byte", profile.name);
        let mine = Rest::of(source, &ours).unwrap_or_else(|| unreachable!("{}: changed a segment", profile.name));
        // The oracle keeps the stray bytes, and drops the fill bytes.
        let between = |bytes: &[u8], class| {
            let structure = jpeg::inspect(bytes);
            let runs = structure.segments.iter().filter(|s| s.class == class);
            runs.map(|s| s.length).sum::<u64>()
        };
        let (stray, fill) = (jpeg::SegmentClass::Stray, jpeg::SegmentClass::Fill);
        assert_eq!(between(&theirs, fill), 0, "{}", profile.name);
        assert_eq!(between(&theirs, stray), between(source, stray), "{}", profile.name);
        with_fill += usize::from(between(source, fill) > 0);
        with_stray += usize::from(between(source, stray) > 0);
        // Also one between two lists of image resources.
        let is_bare = profile.name == "photoshop-apart-digest-behind.jpg"
            || profiles::bare_markers()
                .iter()
                .any(|(name, _, _)| *name == profile.name);
        with_bare += usize::from(is_bare);
        let is_between = is_bare
            || profiles::bytes_between()
                .iter()
                .any(|(name, _, _)| *name == profile.name);
        let other = Rest::of(source, &theirs);
        assert!(
            !is_between || other.is_some(),
            "{}: the oracle changed it",
            profile.name
        );
        if let Some(other) = other {
            // (A list of segments that is the source's has each marker without contents.)
            let bare = other.segments.iter().filter(|(_, whole, _)| whole.len() == 2).count();
            assert_eq!(bare > 0, is_bare, "{}: {bare}", profile.name);
            let more = mine.moved_more_than(&other);
            assert_eq!(more, [], "{}: what the oracle leaves in its place", profile.name);
        }
        // The data after the image. (Where the oracle changes it, the plan refuses the edit.)
        let tail = &source[source.len() - jpeg::inspect(source).trailer_length as usize..];
        let others = jpeg::inspect(&theirs).trailer_length as usize;
        assert!(mine.trailer == tail, "{}", profile.name);
        assert!(
            theirs[theirs.len() - others..] == *tail,
            "{}: the oracle changed it",
            profile.name
        );
    }
    common::report(&format!(
        "ORACLE KEEPS: {} edits held against the oracle's ({with_fill} with fill bytes, which it drops, {with_stray} with stray bytes and {with_bare} with markers without contents, which it keeps), {} that it did not prepare cleanly {cannot:?}",
        compared.len(),
        cannot.len()
    ));
    assert!(compared.len() > 90, "{compared:?}");
    assert!(with_fill > 4 && with_stray > 10, "{with_fill} {with_stray}");
    assert_eq!(with_bare, profiles::bare_markers().len() + 1);
    // Each one that is lifted is among them, and so is each that FastTagger wrote before.
    let mut expected: Vec<&str> = profiles::lifted().into_iter().map(|(name, _, _)| name).collect();
    expected.extend(profiles::understood_trailers().into_iter().map(|(name, _, _)| name));
    expected.extend(profiles::movable_segments().into_iter().map(|(name, _)| name));
    let missing: Vec<&str> = expected.into_iter().filter(|name| !compared.contains(name)).collect();
    assert_eq!(missing, Vec::<&str>::new());
}

/// What the oracle does with the photos that FastTagger goes on to refuse (SPEC.md §6.1): it
/// corrects, refuses, loses or does not edit. Where it writes one and loses nothing, our result would
/// have to keep as much, and FastTagger's writer does not make one.
#[test]
fn what_is_refused_is_what_the_oracle_refuses_corrects_or_does_not_keep() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("what the oracle does with what is refused") else {
        return;
    };
    let lab = Lab::new();
    // An edit of the packet, and of the IPTC block, as ExifTool is asked for one tag of each.
    let edit = |name: &str, bytes: &[u8], args: &[&str]| -> std::result::Result<Vec<u8>, String> {
        let photo = lab.photos().join(format!("{name}.jpg"));
        std::fs::write(&photo, bytes).unwrap();
        let out = lab.photos().join(format!("{name}-{}.out.jpg", args.len()));
        let mut all: Vec<String> = vec!["-charset".into(), "iptc=utf8".into()];
        all.extend(args.iter().map(|a| a.to_string()));
        all.extend([
            "-o".to_string(),
            out.to_str().unwrap().to_string(),
            photo.to_str().unwrap().to_string(),
        ]);
        let answer = oracle.supervisor().run(Lane::Prepare, Priority::Verification, all);
        let _ = answer.map_err(|e| e.message)?;
        std::fs::read(&out).map_err(|e| e.to_string())
    };
    let xmp_edit = ["-XMP-dc:Subject+=delta"];
    let subjects = |bytes: &[u8]| {
        let read = fasttagger_core::native::read(bytes);
        let snapshot = read.unwrap_or_else(|e| unreachable!("{}", e.message));
        let tag = TagId::new("XMP-dc", "Subject");
        let found = snapshot.occurrences.iter().filter(|o| o.tag == tag);
        found.map(|o| format!("{:?}", o.value)).collect::<Vec<_>>().join(" ")
    };
    // AFCP: the oracle corrects the positions inside, so the trailing data is another one.
    let afcp = profiles::afcp();
    let made = edit("afcp", &afcp, &xmp_edit).unwrap();
    let tail = |bytes: &[u8]| bytes[bytes.len() - jpeg::inspect(bytes).trailer_length as usize..].to_vec();
    assert_ne!(tail(&made), tail(&afcp), "the oracle corrects the AFCP trailer");
    assert_eq!(tail(&made).len(), tail(&afcp).len());
    // And what it makes of one that we would only move is wrong: we keep it as it is, it is not.
    let moved_by = made.len() - afcp.len();
    let record = |bytes: &[u8]| u32::from_be_bytes(tail(bytes)[20..24].try_into().unwrap()) as usize;
    assert_eq!(
        record(&made) - record(&afcp),
        moved_by,
        "the oracle moved the positions with the trailer"
    );
    // More than one XMP packet: an edit of the first that does not take effect where a reader looks.
    let twice = profiles::named("xmp-doubled-segment");
    let made = edit("xmp-doubled", &twice, &xmp_edit).unwrap();
    assert_eq!(subjects(&made), subjects(&twice), "the added keyword is not there");
    // Extended XMP that is not complete: refused, or written with the extended part dropped.
    let mut refused = 0;
    let mut dropped = 0;
    for (name, segments, _) in profiles::incomplete_extended_xmp() {
        let bytes = profiles::photo(segments);
        match edit(name, &bytes, &xmp_edit) {
            Ok(made) => {
                let extended = |bytes: &[u8]| {
                    let is_one = |s: &&jpeg::Segment| s.class == jpeg::SegmentClass::ExtendedXmp;
                    jpeg::inspect(bytes).segments.iter().filter(is_one).count()
                };
                if extended(&bytes) > 0 && extended(&made) < extended(&bytes) {
                    dropped += 1;
                }
            }
            Err(_) => refused += 1,
        }
    }
    assert!(
        refused > 0 && dropped > 0,
        "{refused} refused, {dropped} with the extended part dropped"
    );
    // Photoshop segments that are no list, alone or together, and a list whose first part ends without
    // the padding that its length asks for: refused.
    let iptc_edit = ["-IPTC:Keywords+=delta"];
    for (name, bytes) in [
        ("photoshop-damaged", profiles::named("photoshop-damaged")),
        ("photoshop-split-misfit", profiles::named("photoshop-split-misfit")),
        // A resource that is cut across another segment is none of either list.
        ("photoshop-cut-apart", profiles::named("photoshop-cut-apart")),
        ("photoshop-split-unpadded", profiles::named("photoshop-split-unpadded")),
    ] {
        assert!(edit(name, &bytes, &iptc_edit).is_err(), "{name}");
        let refusal = jpeg::inspect(&bytes).refusal_for(&[jpeg::Container::Iptc]);
        assert!(refusal.is_some(), "{name}");
    }
    // Bytes behind the start of the file that are no marker, a second start of image, and a reserved
    // marker, with or without other bytes behind it: refused.
    let plain = profiles::photo(vec![xmp(&["river"])]);
    let with = |at: usize, run: &[u8]| [&plain[..at], run, &plain[at..]].concat();
    for (name, bytes) in [
        ("stray-behind-the-start", with(2, b"stray")),
        ("second-start", with(20, b"\xff\xd8")),
        ("reserved-marker", with(20, b"\xff\x73stray")),
        ("stray-and-a-reserved-marker", with(20, b"stray\xff\x73stray")),
    ] {
        assert!(jpeg::inspect(&bytes).refusal().is_some(), "{name}");
        assert!(edit(name, &bytes, &xmp_edit).is_err(), "{name}");
    }
    // What it writes, and FastTagger as well. Two IPTC blocks: the keyword goes
    // into both, and a new digest is none of the block that its own reader compares it with.
    let resources = |bytes: &[u8]| -> Vec<Vec<(u16, Vec<u8>)>> {
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let photoshop = segments.filter(|s| s.class == jpeg::SegmentClass::PhotoshopIrb);
        photoshop
            .map(|s| resources_of(&bytes[s.offset as usize + 18..(s.offset + s.length) as usize]))
            .collect()
    };
    let blocks = |bytes: &[u8]| -> Vec<String> {
        let all = resources(bytes).concat().into_iter();
        let blocks = all.filter(|(id, _)| *id == 0x0404);
        let keywords = |block: Vec<u8>| -> String {
            let datasets = datasets_of(&block).into_iter().filter(|d| (d.0, d.1) == (2, 25));
            datasets.map(|d| String::from_utf8(d.2).unwrap() + ";").collect()
        };
        blocks.map(|(_, block)| keywords(block)).collect()
    };
    let twice = profiles::named("photoshop-doubled-segment");
    assert_eq!(blocks(&twice), ["one;", "two;"]);
    let made = edit("twice", &twice, &["-IPTC:Keywords+=delta", "-Photoshop:IPTCDigest=new"]).unwrap();
    assert_eq!(blocks(&made), ["one;delta;", "two;delta;"]);
    assert_eq!(resources(&made).len(), 1, "joined");
    let all = resources(&made).concat();
    let digest = &all.iter().find(|(id, _)| *id == 0x0425).unwrap().1;
    let first = &all.iter().find(|(id, _)| *id == 0x0404).unwrap().1;
    assert_ne!(digest, &digest_of(first));
    // In two lists that another segment lies between, the same. FastTagger writes both, as the oracle
    // does (SPEC.md §10.5; `two_iptc_blocks_are_written_as_the_oracle_writes_them`).
    let apart = profiles::photo(vec![
        iptc(&["one"]),
        synth::segment(0xfe, b"between").unwrap(),
        iptc(&["two"]),
    ]);
    assert_eq!(jpeg::inspect(&apart).refusal_for(&[jpeg::Container::Iptc]), None);
    let made = edit("apart", &apart, &["-IPTC:Keywords+=delta", "-Photoshop:IPTCDigest=new"]).unwrap();
    assert_eq!(blocks(&made), ["one;delta;", "two;delta;"]);
    assert_eq!(resources(&made).len(), 2, "not joined");
    // Two lists of which one has a block: it makes a block in the other. (FastTagger writes such a photo,
    // without the second block: `of_lists_that_lie_apart_...` below.)
    let apart = profiles::named("photoshop-apart.jpg");
    assert_eq!(blocks(&apart), ["river;"]);
    let made = edit("one-block", &apart, &iptc_edit).unwrap();
    assert_eq!(blocks(&made), ["river;delta;", "delta;"]);
    assert_eq!(resources(&made).len(), 2, "not joined");
    // A packet between two lists, the first without its padding: where an edit takes the packet out, the
    // oracle's file has lists that it cannot read itself any more.
    let unpadded = {
        let mut segments = profiles::photoshop_unpadded();
        segments.insert(1, xmp(&["river"]));
        profiles::photo(segments)
    };
    let keywords = |bytes: &[u8]| {
        let path = lab.photos().join("unpadded-read.jpg");
        std::fs::write(&path, bytes).unwrap();
        let read = oracle.read(&Reading::of(&path).unwrap()).unwrap();
        let found = read
            .occurrences
            .iter()
            .filter(|o| o.family0 == "IPTC" && o.tag.name == "Keywords");
        found.count()
    };
    let made = edit("packet-between", &unpadded, &["-XMP-dc:Subject="]).unwrap();
    assert_eq!((keywords(&unpadded), keywords(&made)), (1, 0));
}

/// The contents of a photo's Photoshop segments, in their order.
fn photoshop_contents(bytes: &[u8]) -> Vec<Vec<u8>> {
    let segments = jpeg::inspect(bytes).segments.into_iter();
    segments
        .filter(|s| s.class == jpeg::SegmentClass::PhotoshopIrb)
        .map(|s| bytes[s.offset as usize + 18..(s.offset + s.length) as usize].to_vec())
        .collect()
}

/// The parts of a list of image resources that is cut whenever a segment is full.
fn cut_where_full(list: &[u8]) -> Vec<Vec<u8>> {
    list.chunks(65_519).map(<[u8]>::to_vec).collect()
}

/// A list of image resources that is split over several Photoshop segments directly behind each other
/// is joined as the oracle joins it (SPEC.md §6.1, §10.5): the same edit by both gives one
/// segment in the same place, or as many as hold a long list, with every other resource
/// byte for byte in its order, the same IPTC tags (but the declaration of UTF-8, which the oracle does
/// not make) and a digest where the other has one. This is the wording of SPEC.md §10.5:
/// "read and edited as one list. An edit that changes it stores it where the
/// first of them was, in one segment, or where it does not fit one, in several directly behind each
/// other, each but the last full, as ExifTool does" (the last: `a_long_list_is_cut_where_the_oracle_cuts_it`).
#[test]
fn a_split_list_is_joined_as_the_oracle_joins_it() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("how the oracle joins a split list") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    // The segments in their order: of the edited containers, only which they are.
    let order = |bytes: &[u8]| -> Vec<(u8, jpeg::SegmentClass, String)> {
        let own = |class| matches!(class, jpeg::SegmentClass::Xmp | jpeg::SegmentClass::PhotoshopIrb);
        let segments = jpeg::inspect(bytes).segments.into_iter();
        segments
            .filter(|s| !s.class.is_between())
            .map(|s| (s.marker, s.class, if own(s.class) { String::new() } else { s.sha256 }))
            .collect()
    };
    // What lies between the segments, with the class of the segment in front.
    let between = |bytes: &[u8]| -> Vec<(jpeg::SegmentClass, jpeg::SegmentClass, u64)> {
        let segments = jpeg::inspect(bytes).segments;
        let pairs = segments.windows(2).filter(|pair| pair[1].class.is_between());
        pairs
            .map(|pair| (pair[0].class, pair[1].class, pair[1].length))
            .collect()
    };
    let resources = |bytes: &[u8]| -> Resources {
        let container = Container::parse(bytes).unwrap();
        resources_of(
            &container
                .content(MetadataSegment::Photoshop)
                .unwrap()
                .unwrap_or_default(),
        )
    };
    let others = |bytes: &[u8]| -> Resources {
        let mut all = resources(bytes);
        all.retain(|(id, _)| ![0x0404, 0x0425].contains(id));
        all
    };
    let one = |bytes: &[u8], id: u16| resources(bytes).into_iter().find(|r| r.0 == id).map(|r| r.1);
    // What a photo says in its IPTC block, without what FastTagger declares.
    let datasets = |bytes: &[u8]| -> Datasets {
        let mut all = one(bytes, 0x0404).map(|block| datasets_of(&block)).unwrap_or_default();
        all.retain(|d| d.0 != 1);
        all.sort();
        all
    };
    let mut photos = [profiles::split_lists(), profiles::long_lists()].concat();
    photos.push((
        "photoshop-split-without-iptc.jpg",
        profiles::named("photoshop-split-without-iptc.jpg"),
    ));
    let (mut compared, mut emptied, mut cut) = (0, 0, 0);
    for (name, source) in &photos {
        for (tag, entry) in [
            ("MWG:Keywords", "+++delta"),
            ("MWG:Keywords", "---river"),
            ("MWG:Keywords", "new; words"),
            ("MWG:Keywords", ""),
            ("IPTC:Keywords", "+++delta"),
            ("IPTC:Keywords", "---river; lake"),
            ("IPTC:City", "Oslo"),
        ] {
            let what = format!("{name}: {tag} {entry:?}");
            let field = &fields_with(tag)[0];
            let dir = lab.photos().join(what.replace([':', ' ', '"', ';', '*'], "-"));
            std::fs::create_dir(&dir).unwrap();
            let by = |backend: &dyn MetadataBackend, whose: &str| {
                prepared_edit(backend, native.as_ref(), field, entry, &dir, whose, source)
            };
            // Nothing to do for this photo.
            let Some(ours) = by(native.as_ref(), "ours") else {
                continue;
            };
            let ours = ours.unwrap_or_else(|e| unreachable!("{what}: {e}"));
            let theirs = by(&oracle, "theirs").unwrap();
            let theirs = theirs.unwrap_or_else(|e| unreachable!("{what}: {e}"));
            assert_eq!(order(&ours), order(&theirs), "{what}");
            if *name == "photoshop-split-between.jpg" && one(&ours, 0x040a).is_some() {
                // The stray bytes stay behind the first part, and so do the fill bytes of the parts that
                // go. The oracle puts the stray bytes in front of the list, and drops the fill bytes.
                use jpeg::SegmentClass::{Fill, Jfif, PhotoshopIrb, Stray};
                assert_eq!(between(&ours), [(PhotoshopIrb, Stray, 5), (Stray, Fill, 3)], "{what}");
                assert_eq!(between(&theirs), [(Jfif, Stray, 5)], "{what}");
            }
            assert_eq!(others(&ours), others(source), "{what}");
            assert_eq!(others(&theirs), others(source), "{what}");
            assert_eq!(datasets(&ours), datasets(&theirs), "{what}");
            let digest = |bytes: &[u8]| one(bytes, 0x0425);
            let is_of_its_block = |bytes: &[u8]| digest(bytes) == one(bytes, 0x0404).map(|block| digest_of(&block));
            assert_eq!(digest(&ours).is_some(), digest(&theirs).is_some(), "{what}");
            assert_eq!(is_of_its_block(&ours), is_of_its_block(&theirs), "{what}");
            let (mine, other) = (photoshop_contents(&ours), photoshop_contents(&theirs));
            assert!(other == cut_where_full(&other.concat()), "{what}: the oracle's cuts");
            let expected = match resources(&ours) == resources(source) {
                true => photoshop_contents(source),
                false => cut_where_full(&mine.concat()),
            };
            assert!(mine == expected, "{what}: our cuts");
            cut += usize::from(mine.len() > 1 && mine != photoshop_contents(source));
            compared += 1;
            emptied += usize::from(one(source, 0x0404).is_some() && one(&ours, 0x0404).is_none());
        }
    }
    common::report(&format!(
        "ORACLE JOINS: {compared} edits of split and long lists ({cut} cut where a segment is full), the same resources and the same tags as the oracle's"
    ));
    assert!(compared > 60 && emptied > 8 && cut > 12, "{compared} {emptied} {cut}");
}

/// What the oracle reads of a photo's IPTC blocks: each tag of each block by its group, the digest and the
/// digest of the first block, and whether it says that the digest is not current.
fn blocks_by_the_oracle(oracle: &dyn MetadataBackend, file: &Path) -> Vec<(String, String, MetadataValue)> {
    let read = oracle.read(&Reading::of(file).unwrap()).unwrap();
    let is_digest = |name: &str| name == "IPTCDigest" || name == "CurrentIPTCDigest";
    let not_current = |value: &MetadataValue| matches!(value, MetadataValue::Scalar(text) if text.starts_with("IPTCDigest is not current"));
    let found = read.occurrences.into_iter().filter(|o| {
        o.family0 == "IPTC"
            || is_digest(&o.tag.name)
            || (o.family0 == fasttagger_core::model::NOTES && not_current(&o.value))
    });
    let mut found: Vec<(String, String, MetadataValue)> = found.map(|o| (o.tag.group, o.tag.name, o.value)).collect();
    found.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    found
}

/// Two IPTC blocks in one photo are written as the oracle writes them (SPEC.md §10.5): `+++`, `---`, a replace
/// and a caption give each block its edit, through the whole transaction, and the oracle reads in FastTagger's
/// photo exactly what it reads in its own result of the same edit: the tags of `IPTC` and `IPTC2`, the digest,
/// which is that of the last block, and that it is not current where the blocks differ. The review says that
/// there are two, and what that tells programs that follow the MWG rules; a restore brings the photo back byte
/// for byte.
#[test]
fn two_iptc_blocks_are_written_as_the_oracle_writes_them() {
    if !common::NATIVE || !writes_here() {
        return;
    }
    let Some(oracle) = common::oracle_for("how the oracle writes two IPTC blocks") else {
        return;
    };
    let native = common::backend();
    let mut lab = Lab::new();
    // The panel shows the first block, as FPT shows the first tag; View All Metadata shows each block by its
    // group, as the oracle names them.
    let shown = lab.photos().join("shown.jpg");
    std::fs::write(&shown, profiles::named("iptc-two-blocks.jpg")).unwrap();
    lab.engine.set_fields(fields_with("IPTC:Keywords"));
    assert_eq!(lab.field(&shown, "tag"), "one;");
    let rows = lab.engine.all_metadata(&shown).unwrap();
    let keywords: Vec<(&str, &str)> = rows
        .iter()
        .filter(|row| row.tag == "Keywords")
        .map(|row| (row.group.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(keywords, [("IPTC", "one"), ("IPTC:IPTC2", "två")]);
    let (mut compared, mut renewed, mut emptied) = (0, 0, 0);
    for (profile, tag, entry) in [
        ("iptc-two-blocks.jpg", "IPTC:Keywords", "+++delta"),
        ("iptc-two-blocks.jpg", "IPTC:Keywords", "---one"),
        ("iptc-two-blocks.jpg", "IPTC:Keywords", "a; b ☃"),
        ("iptc-two-blocks.jpg", "IPTC:Caption-Abstract", "a caption ☃"),
        ("iptc-two-blocks.jpg", "MWG:Keywords", "+++delta"),
        ("iptc-two-blocks-digest-of-second.jpg", "MWG:Keywords", "x; y"),
        ("iptc-two-blocks-without-digest.jpg", "MWG:Keywords", "x; y"),
        ("iptc-two-blocks-captions.jpg", "IPTC:Caption-Abstract", "new caption"),
        ("iptc-two-blocks-captions.jpg", "MWG:Keywords", "+++delta"),
        ("iptc-two-blocks-undeclared.jpg", "IPTC:Keywords", "---one; both"),
        ("iptc-two-blocks-undeclared.jpg", "IPTC:Keywords", "+++delta"),
        ("iptc-two-segments.jpg", "IPTC:Keywords", "+++delta"),
    ] {
        let what = format!("{profile}: {tag} {entry:?}");
        let source = profiles::named(profile);
        let fields = fields_with(tag);
        // The oracle's own result.
        let dir = lab.photos().join(format!("theirs-{compared}"));
        std::fs::create_dir(&dir).unwrap();
        let theirs = prepared_edit(&oracle, native.as_ref(), &fields[0], entry, &dir, "theirs", &source);
        let theirs = theirs.unwrap_or_else(|| unreachable!("{what}: an edit")).unwrap();
        let theirs_file = dir.join("theirs-prepared.jpg");
        std::fs::write(&theirs_file, &theirs).unwrap();
        // FastTagger's, through the whole transaction.
        let photo = lab.photos().join(format!("ours-{compared}.jpg"));
        std::fs::write(&photo, &source).unwrap();
        lab.engine.set_fields(fields);
        assert_eq!(lab.stage_field(&photo, "tag", entry).staged.len(), 1, "{what}");
        let review = lab.engine.review().unwrap();
        let said = review.plans[0].footprint.side_effects.join(" ");
        assert!(
            said.contains("The photo has 2 IPTC blocks, and each of them gets the edit"),
            "{what}: {said}"
        );
        let footprint = review.plans[0].footprint.clone();
        committed(&lab.write().files[0].1);
        let ours = blocks_by_the_oracle(&oracle, &photo);
        let mut theirs = blocks_by_the_oracle(&oracle, &theirs_file);
        // The version of a record whose last tag goes stays where the block does (SPEC.md §10.5; the rule
        // `iptc-emptied-record`), and the oracle takes it out: so the first block has another digest.
        let mut alike = ours.clone();
        if footprint.empties_application_record {
            let of_the_version = |(group, name, _): &(String, String, MetadataValue)| {
                (name == "ApplicationRecordVersion" && plan::iptc_block(group).is_some()) || name == "CurrentIPTCDigest"
            };
            alike.retain(|tag| !of_the_version(tag));
            theirs.retain(|tag| !of_the_version(tag));
        }
        // A block that declares nothing declares UTF-8 when its text is edited (SPEC.md §10.5; the rule
        // `iptc-declares-utf8`), and the oracle leaves it undeclared.
        if footprint.declare_utf8 {
            let declares = |(_, name, _): &(String, String, MetadataValue)| {
                ["CodedCharacterSet", "EnvelopeRecordVersion", "CurrentIPTCDigest"].contains(&name.as_str())
            };
            alike.retain(|tag| !declares(tag) || theirs.contains(tag));
            theirs.retain(|tag| !declares(tag) || ours.contains(tag));
        }
        assert_eq!(alike, theirs, "{what}");
        // Where the blocks differ, a renewed digest is none of the first, and the review says what that tells.
        let says = |name: &str| ours.iter().find(|(_, n, _)| n == name).map(|(_, _, v)| v.clone());
        let not_current = ours.iter().any(|(_, n, _)| n == "Warning");
        if footprint.renew_digest {
            renewed += 1;
            assert_eq!(not_current, says("IPTCDigest") != says("CurrentIPTCDigest"), "{what}");
            assert!(
                said.contains("renewed as the digest of the last IPTC block"),
                "{what}: {said}"
            );
            assert!(said.contains("Programs that follow the MWG rules"), "{what}: {said}");
        }
        emptied += usize::from(!ours.iter().any(|(group, _, _)| group == "IPTC2"));
        // And back, byte for byte.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{what}");
        assert!(std::fs::read(&photo).unwrap() == source, "{what}: not restored");
        compared += 1;
    }
    common::report(&format!(
        "ORACLE TWO BLOCKS: {compared} edits of photos with two IPTC blocks read alike in the oracle's result and FastTagger's ({renewed} with a renewed digest, {emptied} where one block went)"
    ));
    assert!(renewed >= 3 && emptied >= 1, "{renewed} {emptied}");
}

/// A list of image resources that does not fit one segment is cut where the oracle cuts it (SPEC.md
/// §10.5). Where the block declares UTF-8 already, both write the same Photoshop segments,
/// byte for byte: at each length around one, two and three full segments, wherever the source is cut.
/// A list that is created is cut by both where a segment is full.
#[test]
fn a_long_list_is_cut_where_the_oracle_cuts_it() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("where the oracle cuts a long list") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    let by = |backend: &dyn MetadataBackend, tag: &str, entry: &str, name: &str, whose: &str, source: &[u8]| {
        let dir = lab.photos().join(name);
        let _ = std::fs::create_dir(&dir);
        let field = &fields_with(tag)[0];
        let made = prepared_edit(backend, native.as_ref(), field, entry, &dir, whose, source);
        let made = made.unwrap_or_else(|| unreachable!("{name}: an edit"));
        made.unwrap_or_else(|e| unreachable!("{name}: {whose}: {e}"))
    };
    let declared = vec![
        (1, 0, vec![0, 4]),
        (1, 90, b"\x1b%G".to_vec()),
        (2, 0, vec![0, 4]),
        (2, 25, b"river".to_vec()),
    ];
    let block = iim(&declared);
    // What the keyword adds, and then the lengths of the two blocks with their heads and padding.
    let grown = (12 + block.len() + 10).next_multiple_of(2);
    let (mut compared, mut in_one) = (0, 0);
    for full in [65_519, 2 * 65_519, 3 * 65_519] {
        for length in full - 3..full + 4 {
            let filler: Vec<u8> = (0..length - grown - 12).map(|n| (n % 251) as u8).collect();
            let resources: [(u16, &[u8]); 2] = [(0x0404, &block), (0x0bb7, &filler)];
            let whole: usize = (12 + block.len()).next_multiple_of(2) + (12 + filler.len()).next_multiple_of(2);
            let every = |size: usize| (1..whole).filter(|at| at % size == 0).collect::<Vec<usize>>();
            let mut sources = vec![every(50_000), every(65_519)];
            sources.dedup();
            for (n, cuts) in sources.into_iter().enumerate() {
                let source = profiles::photo(profiles::photoshop_split(&resources, &cuts));
                let name = format!("{length}-{n}");
                let ours = by(native.as_ref(), "IPTC:Keywords", "+++delta", &name, "ours", &source);
                let theirs = by(&oracle, "IPTC:Keywords", "+++delta", &name, "theirs", &source);
                let (ours, theirs) = (photoshop_contents(&ours), photoshop_contents(&theirs));
                assert_eq!(ours.concat().len(), length.next_multiple_of(2), "{name}");
                assert!(ours == theirs, "{name}: {} and {} segments", ours.len(), theirs.len());
                compared += 1;
                in_one += usize::from(ours.len() == 1);
            }
        }
    }
    // A list that is created, and one that grows from a short one.
    let words: Vec<String> = (0..2500).map(|n| format!("keyword {n:050}")).collect();
    for (name, segments) in [
        ("created", vec![]),
        (
            "grown",
            profiles::photoshop_split(&[(0x0404, &block), (0x040a, &[1])], &[]),
        ),
    ] {
        let source = profiles::photo(segments);
        let words = words.join("; ");
        let ours = by(native.as_ref(), "IPTC:Keywords", &words, name, "ours", &source);
        let theirs = by(&oracle, "IPTC:Keywords", &words, name, "theirs", &source);
        for made in [&ours, &theirs] {
            let contents = photoshop_contents(made);
            assert_eq!(contents.len(), 3, "{name}");
            assert!(contents == cut_where_full(&contents.concat()), "{name}");
        }
        let keywords = |bytes: &[u8]| {
            let resources = resources_of(&photoshop_contents(bytes).concat());
            let (_, block) = resources.into_iter().find(|r| r.0 == 0x0404).unwrap();
            let datasets = datasets_of(&block).into_iter();
            datasets.filter(|d| (d.0, d.1) == (2, 25)).collect::<Vec<_>>()
        };
        assert!(
            keywords(&ours).len() == 2500 && keywords(&ours) == keywords(&theirs),
            "{name}"
        );
        // Both are as many segments in the same places.
        let classes = |bytes: &[u8]| -> Vec<jpeg::SegmentClass> {
            let segments = jpeg::inspect(bytes).segments.into_iter();
            segments.map(|s| s.class).collect()
        };
        assert_eq!(classes(&ours), classes(&theirs), "{name}");
    }
    common::report(&format!(
        "ORACLE CUTS: {compared} edits of long lists, the same Photoshop segments as the oracle's, byte for byte ({in_one} in one segment)"
    ));
    assert!(compared > 35 && in_one > 4 && in_one < compared, "{compared} {in_one}");
}

/// An edit that writes IPTC and changes nothing of a split list leaves it split, through the whole
/// transaction; where only a digest is new, the list is joined, as the oracle joins it (SPEC.md §10.5).
#[test]
fn an_edit_that_changes_nothing_of_a_split_list_leaves_it_split() {
    if !writes_here() {
        return;
    }
    let block = iim(&vec![(2, 0, vec![0, 4]), (2, 25, b"river".to_vec())]);
    let digest = digest_of(&block);
    let lab = Lab::new();
    for (name, with_digest) in [("matching", true), ("absent", false)] {
        let mut resources: Vec<(u16, &[u8])> = vec![(0x03ed, b"0123456789abcdef"), (0x0404, &block)];
        if with_digest {
            resources.push((0x0425, &digest));
        }
        let mut segments = profiles::photoshop_split(&resources, &[20, 50]);
        segments.push(xmp(&["other"]));
        let photo = lab.photo(&format!("{name}.jpg"), segments);
        let photoshop = |bytes: &[u8]| -> Vec<String> {
            let segments = jpeg::inspect(bytes).segments.into_iter();
            let of_class = |s: &jpeg::Segment| s.class == jpeg::SegmentClass::PhotoshopIrb;
            segments.filter(of_class).map(|s| s.sha256).collect()
        };
        let before = photoshop(&std::fs::read(&photo).unwrap());
        assert_eq!(before.len(), 3, "{name}");
        committed(&lab.tag(&photo, "river"));
        assert_eq!(lab.keywords(&photo), "river;", "{name}");
        let after = photoshop(&std::fs::read(&photo).unwrap());
        // The oracle joins it in either case.
        match common::NATIVE && with_digest {
            true => assert_eq!(after, before, "{name}"),
            false => assert_eq!(after.len(), 1, "{name}"),
        }
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert_eq!(photoshop(&std::fs::read(&photo).unwrap()), before, "{name}");
    }
}

/// What a list that an edit makes longer than FastTagger reads is refused for, and not for what else
/// (SPEC.md §10.2: the bound of the reader is 2 MiB).
#[test]
fn a_list_that_becomes_longer_than_is_read_is_refused_for_its_iptc_block_only() {
    if !writes_here() {
        return;
    }
    if !common::NATIVE {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photos().join("long.jpg");
    let block = iim(&vec![(2, 0, vec![0, 4]), (2, 25, b"river".to_vec())]);
    let filler = vec![7; 2 * 1024 * 1024 - 2 * 12 - block.len().next_multiple_of(2)];
    let cuts: Vec<usize> = (1..33).map(|n| n * 65_000).collect();
    let resources: [(u16, &[u8]); 2] = [(0x0404, &block), (0x0bb7, &filler)];
    let original = profiles::photo(profiles::photoshop_split(&resources, &cuts));
    std::fs::write(&photo, &original).unwrap();
    assert_eq!(lab.engine.view(&photo).unwrap().read_only, None);
    assert_eq!(lab.keywords(&photo), "river;");
    assert_eq!(lab.stage(&photo, "+++delta").staged.len(), 1);
    assert_eq!(lab.engine.review().unwrap().impact.will_change, 0);
    let outcome = lab.write().files.remove(0).1;
    let FileOutcome::Refused(refusal) = &outcome else {
        unreachable!("{outcome:?}")
    };
    assert_eq!(refusal.code, RefusalCode::InvalidValue);
    assert!(
        refusal.message.contains("together hold at most 2097152"),
        "{}",
        refusal.message
    );
    assert!(std::fs::read(&photo).unwrap() == original);
    let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
    lab.engine.discard(&ids).unwrap();
    // The packet can be edited, and the segments stay as they are.
    assert_eq!(lab.stage_field(&photo, "title", "A title").staged.len(), 1);
    committed(&lab.write().files.remove(0).1);
    assert_eq!(lab.field(&photo, "title"), "A title");
    let photoshop = |bytes: &[u8]| {
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let of_class = |s: &jpeg::Segment| s.class == jpeg::SegmentClass::PhotoshopIrb;
        segments.filter(of_class).map(|s| s.sha256).collect::<Vec<_>>()
    };
    assert_eq!(photoshop(&std::fs::read(&photo).unwrap()), photoshop(&original));
}

/// Of several lists of image resources, which other segments lie between, an edit writes the one with the
/// IPTC block (or the first) as the oracle writes it, and renews the digest where it is (SPEC.md §6.1,
/// §10.5). The oracle writes all of them, with a warning: it makes a second block in the
/// others, and a second digest. What it keeps of the photo is kept here too, with less changed, and its
/// reader reads the one block that is there.
#[test]
fn of_lists_that_lie_apart_the_one_with_the_block_is_written_as_the_oracle_writes_it() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("what the oracle does with lists that lie apart") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    // The segments in their order: of the edited containers, only which they are, and of a list that is
    // split, that it is there.
    let order = |bytes: &[u8]| -> Vec<(u8, jpeg::SegmentClass, String)> {
        let own = |class| matches!(class, jpeg::SegmentClass::Xmp | jpeg::SegmentClass::PhotoshopIrb);
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let mut all: Vec<(u8, jpeg::SegmentClass, String)> = segments
            .filter(|s| !s.class.is_between())
            .map(|s| (s.marker, s.class, if own(s.class) { String::new() } else { s.sha256 }))
            .collect();
        all.dedup_by(|a, b| a == b && a.1 == jpeg::SegmentClass::PhotoshopIrb);
        all
    };
    let lists = |bytes: &[u8]| -> Vec<Resources> {
        let container = Container::parse(bytes).unwrap();
        let lists = container.contents(MetadataSegment::Photoshop).unwrap();
        lists.iter().map(|list| resources_of(list)).collect()
    };
    // The segments of each list.
    let parts = |bytes: &[u8]| -> Vec<Vec<String>> {
        let structure = jpeg::inspect(bytes);
        let hash = |k: &usize| structure.segments[*k].sha256.clone();
        let lists = structure.photoshop.iter();
        lists.map(|list| list.segments.iter().map(hash).collect()).collect()
    };
    let holds = |list: &Resources, id: u16| list.iter().any(|r| r.0 == id);
    let others = |list: &Resources| -> Resources {
        let mut all = list.clone();
        all.retain(|(id, _)| ![0x0404, 0x0425].contains(id));
        all
    };
    let one = |list: &Resources, id: u16| list.iter().find(|r| r.0 == id).map(|r| r.1.clone());
    // What a list says in its IPTC block, without what FastTagger declares.
    let datasets = |list: &Resources| -> Datasets {
        let mut all = one(list, 0x0404).map(|block| datasets_of(&block)).unwrap_or_default();
        all.retain(|d| d.0 != 1);
        all.sort();
        all
    };
    let (mut compared, mut second_blocks, mut notes, mut together) = (0, 0, 0, 0);
    for (name, source) in profiles::lists_apart() {
        for (tag, entry) in [
            ("MWG:Keywords", "+++delta"),
            ("MWG:Keywords", "---river"),
            ("MWG:Keywords", "new; words"),
            ("MWG:Keywords", ""),
            ("IPTC:Keywords", "+++delta"),
            ("IPTC:Keywords", "---river; lake"),
            ("IPTC:City", "Oslo"),
            ("XMP-dc:Subject", "+++delta"),
        ] {
            let what = format!("{name}: {tag} {entry:?}");
            let field = &fields_with(tag)[0];
            let dir = lab.photos().join(what.replace([':', ' ', '"', ';', '*'], "-"));
            std::fs::create_dir(&dir).unwrap();
            let by = |backend: &dyn MetadataBackend, whose: &str| {
                prepared_edit(backend, native.as_ref(), field, entry, &dir, whose, &source)
            };
            // Nothing to do for this photo.
            let Some(ours) = by(native.as_ref(), "ours") else {
                continue;
            };
            let ours = ours.unwrap_or_else(|e| unreachable!("{what}: {e}"));
            let is_of_iptc = !tag.starts_with("XMP");
            // With a warning the oracle's file is not used; it is there.
            let theirs = match by(&oracle, "theirs").unwrap() {
                Ok(theirs) => theirs,
                Err(why) => {
                    assert!(
                        is_of_iptc && why.contains("Multiple Photoshop records"),
                        "{what}: {why}"
                    );
                    std::fs::read(dir.join("staging-theirs").join("prepared.jpg")).unwrap()
                }
            };
            assert_eq!(order(&ours), order(&theirs), "{what}");
            let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
            assert!(
                common::without(&source, &edited) == common::without(&ours, &edited),
                "{what}"
            );
            compared += 1;
            if !is_of_iptc {
                assert_eq!(parts(&ours), parts(&source), "{what}");
                assert_eq!(parts(&theirs), parts(&source), "{what}");
                continue;
            }

            // The lists of the source with what became of them: a list in which nothing is left is gone, and
            // then it is the one with the block, or the one with nothing but the digest.
            // Where the packet between two lists goes, they are one list then, and are compared as one.
            let has_packet = |bytes: &[u8]| jpeg::inspect(bytes).has(jpeg::SegmentClass::Xmp);
            let come_together = name == "photoshop-apart-digest.jpg" && !has_packet(&ours);
            assert!(!come_together || !has_packet(&theirs), "{what}");
            let lists = |bytes: &[u8]| match come_together {
                true => vec![lists(bytes).concat()],
                false => lists(bytes),
            };
            together += usize::from(come_together);
            let before = lists(&source);
            let block_in = before.iter().position(|list| holds(list, 0x0404));
            let digest_in = before.iter().position(|list| holds(list, 0x0425));
            let home = block_in.unwrap_or(0);
            let (our_lists, their_lists) = (lists(&ours), lists(&theirs));
            let is_gone = |list: &Resources| !list.is_empty() && others(list).is_empty();
            let lost = before.len() - our_lists.len();
            let gone: Vec<usize> = (0..before.len()).filter(|n| is_gone(&before[*n])).collect();
            let gone = &gone[..lost];
            let after = |all: &[Resources], n: usize| -> Resources {
                let in_front = gone.iter().filter(|g| **g < n).count();
                if gone.contains(&n) {
                    Vec::new()
                } else {
                    all[n - in_front].clone()
                }
            };
            let our_parts = parts(&ours);
            let renews = tag.starts_with("MWG") && !name.contains("stale");
            let blocks = |all: &[Resources]| all.iter().filter(|list| holds(list, 0x0404)).count();
            assert!(blocks(&our_lists) <= 1, "{what}");
            for n in 0..before.len() {
                let (mine, theirs) = (after(&our_lists, n), after(&their_lists, n));
                assert_eq!(others(&mine), others(&before[n]), "{what}");
                assert_eq!(others(&theirs), others(&before[n]), "{what}");
                if n == home {
                    assert_eq!(datasets(&mine), datasets(&theirs), "{what}");
                    assert_eq!(holds(&mine, 0x0404), holds(&theirs, 0x0404), "{what}");
                    continue;
                }
                assert!(!holds(&mine, 0x0404), "{what}");
                if digest_in != Some(n) || !renews {
                    let in_front = gone.iter().filter(|g| **g < n).count();
                    assert_eq!(our_parts[n - in_front], parts(&source)[n], "{what}: list {n} changed");
                }
                second_blocks += usize::from(holds(&theirs, 0x0404));
            }
            // The digest: renewed where it is, or made beside the block; else as it was.
            let our_digests: Vec<(usize, Vec<u8>)> = (0..before.len())
                .filter_map(|n| Some((n, one(&after(&our_lists, n), 0x0425)?)))
                .collect();
            let block = one(&after(&our_lists, home), 0x0404);
            let expected = match (renews, &block) {
                (true, Some(block)) => vec![(digest_in.unwrap_or(home), digest_of(block))],
                (true, None) if block_in.is_some() => Vec::new(),
                _ => digest_in
                    .and_then(|n| Some((n, one(&before[n], 0x0425)?)))
                    .into_iter()
                    .collect(),
            };
            assert_eq!(our_digests, expected, "{what}");
            // What the oracle reads of our file: one block, and that the digest is not current only where the
            // edit leaves one that was.
            let path = dir.join("ours-read.jpg");
            std::fs::write(&path, &ours).unwrap();
            let read = oracle.read(&Reading::of(&path).unwrap()).unwrap();
            let keywords = TagId::new("IPTC", "Keywords");
            let found: Vec<String> = read
                .occurrences
                .iter()
                .filter(|o| o.tag.name == keywords.name && o.family0 == "IPTC")
                .map(|o| format!("{} {:?}", o.tag.group, o.value))
                .collect();
            let words = datasets(&after(&our_lists, home))
                .iter()
                .filter(|d| (d.0, d.1) == (2, 25))
                .count();
            assert_eq!(found.len(), words.min(1), "{what}: {found:?}");
            assert!(found.iter().all(|f| f.starts_with("IPTC ")), "{what}: {found:?}");
            let is_current = match (our_digests.first(), &block) {
                (Some((_, digest)), Some(block)) => *digest == digest_of(block),
                _ => true,
            };
            let said = read.occurrences.iter().filter(|o| o.tag.name == "Warning");
            let said: Vec<String> = said.map(|o| format!("{:?}", o.value)).collect();
            assert_eq!(
                said.concat().contains("IPTCDigest is not current"),
                !is_current,
                "{what}: {said:?}"
            );
            assert_eq!(said.len(), usize::from(!is_current), "{what}: {said:?}");
            notes += usize::from(!is_current);
        }
    }
    common::report(&format!(
        "ORACLE LISTS: {compared} edits of photos with several lists, the list with the block as the oracle's; it made {second_blocks} second blocks, ours none; {notes} with a digest that is not current, as the plan says"
    ));
    assert!(
        compared > 45 && second_blocks > 20 && notes > 5 && together > 0,
        "{compared} {second_blocks} {notes} {together}"
    );
}

/// Of several digests of the IPTC block, the last of the photo counts, whichever list of image resources it
/// is in and wherever the block is (SPEC.md §5.5): FastTagger shows the keywords that the
/// oracle's MWG module shows, and says the same of the oracle's reading as of its own.
#[test]
fn the_last_of_several_digests_is_the_one_that_exiftools_mwg_module_reads() {
    let (Some(oracle), Some(mwg)) = (
        common::oracle_for("which of several digests it reads"),
        common::oracle_for("which of several digests its MWG module reads"),
    ) else {
        return;
    };
    let lab = Lab::new();
    // The block and two digests in each order, in one list and in two or three.
    let mut layouts: Vec<String> = Vec::new();
    for (first, last) in ["M", "S", "0"]
        .into_iter()
        .flat_map(|f| ["M", "S", "0"].map(|l| (f, l)))
    {
        for [a, b, c] in [["B", first, last], [first, "B", last], [first, last, "B"]] {
            for (one, two) in [("", ""), ("|", ""), ("", "|"), ("|", "|")] {
                layouts.push(format!("{a}{one}{b}{two}{c}"));
            }
        }
    }
    layouts.extend(["SMTB", "MSTB", "xM|yS5B|T|M", "M|B|M|T", "B|5|SM|y"].map(String::from));
    let mut shown = (0, 0);
    for (n, layout) in layouts.iter().enumerate() {
        let photo = lab.photo(
            &format!("{n}.jpg"),
            [vec![xmp(&["x1"])], profiles::digests(layout)].concat(),
        );
        let state = |backend: &dyn MetadataBackend| commit::examine(backend, &photo).unwrap().profile.digest;
        let matches = layout.chars().rfind(|c| "MST50".contains(*c)) == Some('M');
        let expected = if matches {
            DigestState::Matching
        } else {
            DigestState::Stale
        };
        assert_eq!(state(lab.engine.backend()), expected, "{layout}");
        assert_eq!(state(&oracle), expected, "{layout}: the oracle");

        let args = ["-use", "MWG", "-s3", "-MWG:Keywords", photo.to_str().unwrap()];
        let args = args.iter().map(|arg| arg.to_string()).collect();
        let answer = mwg
            .supervisor()
            .run(Lane::Prepare, Priority::Verification, args)
            .unwrap();
        let theirs = String::from_utf8(answer.stdout).unwrap();
        assert_eq!(lab.keywords(&photo), format!("{};", theirs.trim()), "{layout}");
        assert_eq!(theirs.trim(), if matches { "x1" } else { "river" }, "{layout}");
        match matches {
            true => shown.0 += 1,
            false => shown.1 += 1,
        }
    }
    common::report(&format!(
        "ORACLE DIGESTS: the last of several in {} photos, as its MWG module reads them ({} matching)",
        layouts.len(),
        shown.0
    ));
    assert!(shown.0 > 30 && shown.1 > 60, "{shown:?}");
}

/// An edit that renews the digest renews each of several where it is, and any other leaves each as it is
/// (SPEC.md §6.1, §10.5). The oracle's renewal leaves one of those in one list, behind the
/// other resources; its other edits leave them too. Nothing else of the photo is another than the edit of
/// one digest makes it, and the oracle's reader finds a renewed digest current.
#[test]
fn each_of_several_digests_is_renewed_where_the_oracle_leaves_one() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("what it leaves of several digests") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    let lists = |bytes: &[u8]| -> Vec<Resources> {
        let container = Container::parse(bytes).unwrap();
        let lists = container.contents(MetadataSegment::Photoshop).unwrap();
        lists.iter().map(|list| resources_of(list)).collect()
    };
    fn of(resources: &Resources, id: u16) -> Vec<Vec<u8>> {
        let found = resources.iter().filter(|(of, _)| *of == id);
        found.map(|(_, data)| data.clone()).collect()
    }
    let others = |resources: &Resources| -> Resources {
        let mut all = resources.clone();
        all.retain(|(id, _)| ![0x0404, 0x0425].contains(id));
        all
    };
    // What a block says, without what FastTagger declares.
    let datasets = |blocks: &[Vec<u8>]| -> Datasets {
        let mut all: Datasets = blocks.iter().flat_map(|block| datasets_of(block)).collect();
        all.retain(|d| d.0 != 1);
        all.sort();
        all
    };
    let mut photos: Vec<(&str, Vec<u8>, bool)> = Vec::new();
    for (is_one, set) in [
        (true, profiles::digests_in_one_list()),
        (false, profiles::digests_in_several_lists()),
    ] {
        photos.extend(set.into_iter().map(|(name, bytes)| (name, bytes, is_one)));
    }
    let (mut renewed, mut left, mut gone, mut two_blocks) = (0, 0, 0, 0);
    for (name, source, in_one_list) in &photos {
        let examined = |bytes: &[u8], backend: &dyn MetadataBackend| {
            let photo = lab.photos().join("examined.jpg");
            std::fs::write(&photo, bytes).unwrap();
            commit::examine(backend, &photo).unwrap()
        };
        let state = examined(source, native.as_ref()).profile.digest;
        for (tag, entry) in [
            ("MWG:Keywords", "+++delta"),
            ("MWG:Keywords", "new; words"),
            ("MWG:Keywords", "river"),
            ("MWG:Keywords", ""),
            ("IPTC:Keywords", "+++delta"),
            ("IPTC:Keywords", ""),
            ("IPTC:City", "Oslo"),
            ("XMP-dc:Subject", "+++delta"),
        ] {
            let what = format!("{name}: {tag} {entry:?}");
            let field = &fields_with(tag)[0];
            let dir = lab.photos().join(what.replace([':', ' ', '"', ';', '*'], "-"));
            std::fs::create_dir(&dir).unwrap();
            let by = |backend: &dyn MetadataBackend, whose: &str| {
                prepared_edit(backend, native.as_ref(), field, entry, &dir, whose, source)
            };
            // Nothing to do for this photo: it shows these keywords already.
            let Some(ours) = by(native.as_ref(), "ours") else {
                assert_eq!((entry, state), ("river", DigestState::Stale), "{what}");
                continue;
            };
            let ours = ours.unwrap_or_else(|e| unreachable!("{what}: {e}"));
            // Of several lists it makes a block in each, with a warning, and its file is there.
            let theirs = by(&oracle, "theirs").unwrap().unwrap_or_else(|why| {
                let is_of_iptc = !tag.starts_with("XMP");
                let is_expected = is_of_iptc && !in_one_list && why.contains("Multiple Photoshop records");
                assert!(is_expected, "{what}: {why}");
                std::fs::read(dir.join("staging-theirs").join("prepared.jpg")).unwrap()
            });
            let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
            assert!(
                common::without(source, &edited) == common::without(&ours, &edited),
                "{what}"
            );

            let (before, after) = (lists(source), lists(&ours));
            let (all_before, all_after, theirs) = (before.concat(), after.concat(), lists(&theirs).concat());
            let block = of(&all_after, 0x0404);
            let renews = tag.starts_with("MWG") && state == DigestState::Matching;
            // Each resource is where it was, and in its list; but the block that goes with its last tag, and
            // with it its digests where the edit renews them.
            let stays = |id: u16| match id {
                0x0404 => !block.is_empty(),
                0x0425 => !block.is_empty() || !renews,
                _ => true,
            };
            let of_digest = |data: &Vec<u8>| match (renews, block.first()) {
                (true, Some(block)) => digest_of(block),
                _ => data.clone(),
            };
            let expected = |list: &Resources| -> Resources {
                let kept = list.iter().filter(|(id, _)| stays(*id));
                kept.map(|(id, data)| match *id {
                    0x0404 => (*id, block[0].clone()),
                    0x0425 => (*id, of_digest(data)),
                    _ => (*id, data.clone()),
                })
                .collect()
            };
            assert_eq!(all_after, expected(&all_before), "{what}");
            let expected: Vec<Resources> = before.iter().map(expected).filter(|list| !list.is_empty()).collect();
            // Where the packet between two lists goes, they come together.
            let come_together = after.len() < expected.len();
            assert!(come_together || after == expected, "{what}");
            let has_packet = |bytes: &[u8]| jpeg::inspect(bytes).has(jpeg::SegmentClass::Xmp);
            assert!(!come_together || (has_packet(source) && !has_packet(&ours)), "{what}");

            // The oracle's result: the same block, and the digests as they were, or one.
            let their_blocks = of(&theirs, 0x0404);
            assert_eq!(others(&theirs), others(&all_before), "{what}");
            let (digests_before, their_digests) = (of(&all_before, 0x0425), of(&theirs, 0x0425));
            if *in_one_list {
                assert_eq!(datasets(&their_blocks), datasets(&block), "{what}");
                match (renews, their_blocks.first()) {
                    (true, Some(block)) => {
                        assert_eq!(theirs.last(), Some(&(0x0425, digest_of(block))), "{what}");
                        assert_eq!(their_digests.len(), 1, "{what}");
                    }
                    (true, None) => assert!(their_digests.is_empty(), "{what}"),
                    (false, _) => assert_eq!(their_digests, digests_before, "{what}"),
                }
            } else if renews && !block.is_empty() {
                // One in each list that a block was made in, and of the one that is there then: none that the
                // photo had before.
                let is_one = |digest: &Vec<u8>| their_blocks.iter().any(|block| digest_of(block) == *digest);
                assert!(their_digests.iter().all(is_one), "{what}");
                two_blocks += usize::from(their_blocks.len() > 1);
            } else if !renews {
                assert_eq!(their_digests, digests_before, "{what}");
            }

            // What the oracle reads of our file.
            let read = examined(&ours, &oracle);
            let digest = TagId::new("Photoshop", "IPTCDigest");
            assert_eq!(
                read.snapshot.all(&digest).count(),
                of(&all_after, 0x0425).len(),
                "{what}"
            );
            assert_eq!(
                read.profile.digest,
                examined(&ours, native.as_ref()).profile.digest,
                "{what}"
            );
            let warns = read.snapshot.occurrences.iter().any(|o| {
                let is_note = o.tag.name == "Warning";
                is_note && format!("{:?}", o.value).contains("IPTCDigest is not current")
            });
            match (renews, block.is_empty()) {
                (true, false) => {
                    assert_eq!(read.profile.digest, DigestState::Matching, "{what}");
                    assert!(!warns, "{what}");
                    renewed += 1;
                }
                (true, true) => {
                    assert_eq!(read.profile.digest, DigestState::Absent, "{what}");
                    gone += 1;
                }
                (false, _) => left += 1,
            }
        }
    }
    common::report(&format!(
        "ORACLE DIGESTS RENEWED: {renewed} edits that renew each of several digests, {gone} that take them out with their block, {left} that leave them; the oracle made {two_blocks} files with two blocks"
    ));
    assert!(
        renewed > 30 && gone > 8 && left > 80 && two_blocks > 8,
        "{renewed} {gone} {left} {two_blocks}"
    );
}

/// Where a new container goes is where the oracle puts it, in any order of the other segments: then
/// an edit moves nothing that the oracle would leave in its place (SPEC.md §6.2).
#[test]
fn a_new_container_goes_where_the_oracle_puts_it() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("where a new container goes") else {
        return;
    };
    let native = common::backend();
    let lab = Lab::new();
    let fields = lab.engine.fields().to_vec();
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let pool: Vec<Vec<u8>> = vec![
        seg(0xe0, b"JFXX\0\x10abc"),
        seg(0xe0, b"AVI1\0\0\0"),
        synth::exif_segment(6, None).unwrap(),
        synth::exif_maker_note_segment(b"a note").unwrap(),
        seg(0xe2, b"ICC_PROFILE\0\x01\x01profile"),
        seg(0xfe, b"a comment"),
        seg(0xe5, b"camera-private-data"),
        seg(0xee, b"Adobe\0\x64\0\0\0\0\x01"),
        seg(0xe7, b"MAKER\0stuff"),
        xmp(&["river"]),
        iptc(&["river"]),
    ];
    // A list of image resources in three segments, which the edit joins; a long one, which it cuts in
    // two; and one that fills its segment, which the edit cuts in two as well.
    let (river, other) = (b"\x1c\x02\x19\0\x05river", b"0123456789abcdef");
    let of =
        |filler: &[u8], cuts: &[usize]| profiles::photoshop_split(&[(0x03ed, filler), (0x0404, river)], cuts).concat();
    let lists = [
        of(other, &[5, 33]),
        of(&[7; 80_000], &[5, 40_000]),
        of(&[7; 65_518 - 2 * 12 - 10], &[]),
    ];
    let mut random = common::Random(0x5eed_0000_0000_0007);
    let (mut compared, mut with_between, mut with_bare, mut with_split, mut with_long) = (0, 0, 0, 0, 0);
    for case in 0..240 {
        let mut chosen: Vec<Vec<u8>> = Vec::new();
        for segment in &pool {
            if random.chance(45) {
                let is_list = segment == pool.last().unwrap();
                let list = random.pick(&lists);
                chosen.push(if is_list && random.chance(60) { list } else { segment }.clone());
            }
        }
        let is_split = chosen.contains(&lists[0]);
        let mut chosen = random.shuffled(&chosen);
        chosen.truncate(7);
        // A second EXIF block, at times.
        if random.chance(20) {
            let at = random.below(chosen.len() + 1);
            chosen.insert(at, synth::exif_segment(1, None).unwrap());
        }
        // Bytes and markers without contents between the segments, in two of three cases.
        const BARE: [&[u8]; 6] = [
            b"\xff\0",
            b"\xff\x01",
            b"\xff\xd3",
            b"\xff\x01stray",
            b"stray\xff\0",
            b"\xff\xff\xd3\xff",
        ];
        let (mut between, mut bare) = (0, 0);
        for segment in chosen.iter_mut().filter(|_| case % 3 > 0) {
            if random.chance(45) {
                let run: &[u8] = match case % 3 {
                    1 => random.pick(&[&b"stray"[..], b"\0\0", b"\xff", b"\xff\xff\xff", b"stray\xff\xff"]),
                    _ => random.pick(&BARE),
                };
                segment.extend_from_slice(run);
                (between, bare) = (1, usize::from(case % 3 == 2));
            }
        }
        let mut bytes = synth::jpeg(&synth::JpegSpec {
            jfif: random.chance(80),
            ..spec_with(chosen, vec![])
        })
        .unwrap();
        // Directly behind the start, and behind JFIF, where a file has it.
        if case % 3 == 2 && random.chance(40) {
            bytes.splice(2..2, random.pick(&BARE[..4]).iter().copied());
            (between, bare) = (1, 1);
        }
        if case % 3 == 2 && bytes[2..4] == [0xff, 0xe0] && random.chance(40) {
            let behind = jpeg::inspect(&bytes).segments[1].offset as usize;
            bytes.splice(behind..behind, random.pick(&BARE).iter().copied());
            (between, bare) = (1, 1);
        }
        let dir = lab.photos().join(format!("case-{case}"));
        std::fs::create_dir(&dir).unwrap();
        let Some(ours) = prepared_by(native.as_ref(), native.as_ref(), &fields, &dir, "ours", &bytes) else {
            continue;
        };
        let Some(theirs) = prepared_by(&oracle, native.as_ref(), &fields, &dir, "theirs", &bytes) else {
            unreachable!("the plan is the same");
        };
        let (ours, theirs) = (ours.unwrap(), theirs.unwrap_or_else(|e| unreachable!("{case}: {e}")));
        let order = |bytes: &[u8]| -> Vec<(u8, jpeg::SegmentClass, String)> {
            let structure = jpeg::inspect(bytes);
            // The contents of a container are not the same, and the oracle drops fill bytes.
            let segments = structure
                .segments
                .iter()
                .filter(|s| s.class != jpeg::SegmentClass::Fill);
            segments
                .map(|s| {
                    let own = matches!(s.class, jpeg::SegmentClass::Xmp | jpeg::SegmentClass::PhotoshopIrb);
                    (s.marker, s.class, if own { String::new() } else { s.sha256.clone() })
                })
                .collect()
        };
        assert_eq!(order(&ours), order(&theirs), "case {case}: {:?}", order(&bytes));
        compared += 1;
        with_between += between;
        with_bare += bare;
        // (Where more were chosen than are taken, the list may have gone again.)
        with_split += usize::from(is_split && jpeg::inspect(&bytes).has_split_photoshop(true, true));
        with_long += usize::from(photoshop_contents(&ours).len() > 1);
    }
    common::report(&format!(
        "ORACLE PLACES: {compared} random orders of segments ({with_between} with bytes between them, {with_bare} of these with markers without contents; {with_split} with a list of image resources that is joined, {with_long} with one that is cut), the same places as the oracle's"
    ));
    assert!(
        compared > 140 && with_between > 80 && with_bare > 40 && with_split > 12 && with_long > 24,
        "{compared} {with_between} {with_bare} {with_split} {with_long}"
    );
}

/// The same where the packet goes in the edit that makes the IPTC block: the place is told by
/// the source, with the packet in it.
#[test]
fn a_new_iptc_segment_goes_where_the_oracle_puts_it_also_where_the_packet_goes() {
    if !common::NATIVE {
        return;
    }
    let Some(oracle) = common::oracle_for("where a new segment goes when the packet goes") else {
        return;
    };
    let lab = Lab::new();
    let seg = |marker, payload: &[u8]| synth::segment(marker, payload).unwrap();
    let pool: Vec<Vec<u8>> = vec![
        seg(0xe0, b"JFXX\0\x10abc"),
        seg(0xe0, b"JFXX\0\x13def"),
        seg(0xe0, b"AVI1\0\0\0"),
        synth::exif_segment(6, None).unwrap(),
        seg(0xfe, b"a comment"),
        seg(0xe5, b"camera-private-data"),
        seg(0xed, b"Adobe_CM\0\x01"),
    ];
    let content = content_of(&[(0x0404, b"\x1c\x02\0\0\x02\0\x04\x1c\x02\x19\0\x05delta".to_vec())]);
    let edits = Edits {
        xmp: Edit::Remove,
        photoshop: &[Edit::Set(&content)],
        ..Edits::default()
    };
    let order = |bytes: &[u8]| -> Vec<(u8, jpeg::SegmentClass, String)> {
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let own = jpeg::SegmentClass::PhotoshopIrb;
        segments
            .filter(|s| !s.class.is_between())
            .map(|s| (s.marker, s.class, if s.class == own { String::new() } else { s.sha256 }))
            .collect()
    };
    let mut random = common::Random(0x5eed_0000_0000_0009);
    let (mut compared, mut elsewhere) = (0, 0);
    for case in 0..90 {
        let mut chosen: Vec<Vec<u8>> = pool.iter().filter(|_| random.chance(50)).cloned().collect();
        chosen.push(xmp(&["river"]));
        let mut chosen = random.shuffled(&chosen);
        if case % 3 == 0 {
            let at = random.below(chosen.len());
            let run: &[u8] = random.pick(&[&b"stray"[..], b"\xff\xff", b"\xff\x01"]);
            chosen[at].extend_from_slice(run);
        }
        let bytes = profiles::photo(chosen);
        let ours = Container::parse(&bytes).unwrap().with(&edits).unwrap();
        let (photo, out) = (
            lab.photos().join(format!("{case}.jpg")),
            lab.photos().join(format!("{case}-out.jpg")),
        );
        std::fs::write(&photo, &bytes).unwrap();
        let args = ["-XMP:all=", "-IPTC:Keywords=delta", "-o"]
            .map(String::from)
            .into_iter();
        let args = args.chain([&out, &photo].map(|path| path.to_str().unwrap().to_string()));
        let _ = oracle
            .supervisor()
            .run(Lane::Prepare, Priority::Verification, args.collect());
        let theirs = std::fs::read(&out).unwrap();
        assert_eq!(order(&ours), order(&theirs), "{case}: {:?}", order(&bytes));
        let changed = [jpeg::Container::Xmp, jpeg::Container::Iptc];
        let found = jpeg::compare(&jpeg::inspect(&bytes), &jpeg::inspect(&ours), &changed);
        assert_eq!(found, Vec::<String>::new(), "{case}: {:?}", order(&bytes));
        compared += 1;
        // Where the place would be another one without the packet.
        let without = common::without(&bytes, &[jpeg::SegmentClass::Xmp]);
        let alone = Edits {
            photoshop: edits.photoshop,
            ..Edits::default()
        };
        let other = Container::parse(&without).unwrap().with(&alone).unwrap();
        elsewhere += usize::from(order(&other) != order(&ours));
    }
    common::report(&format!(
        "ORACLE PLACES: {compared} random orders of segments in which the packet goes and an IPTC block is made, the same places as the oracle's ({elsewhere} where it would be another without the packet)"
    ));
    assert!(compared == 90 && elsewhere > 5, "{compared} {elsewhere}");
}

/// SPEC.md §6.1: what ExifTool writes, FastTagger writes: the edit leaves the picture,
/// every segment outside the edit and all data after the image byte for byte, the review says what may be made
/// wrong, and the retained original brings the photo back.
#[test]
fn what_is_lifted_is_announced_and_written_with_everything_else_kept() {
    if !writes_here() {
        return;
    }
    let (both, xmp_alone) = (Lab::new(), Lab::new().with_xmp_keywords());
    // Whether the list of image resources, split or not, is the segments that it was.
    let photoshop = |bytes: &[u8]| -> Vec<String> {
        let segments = jpeg::inspect(bytes).segments.into_iter();
        let of_class = |s: &jpeg::Segment| s.class == jpeg::SegmentClass::PhotoshopIrb;
        segments.filter(of_class).map(|s| s.sha256).collect()
    };
    // The decoder does not take every marker without contents (no TEM), so they are left out for it (and compared below).
    let pixels = |bytes: &[u8]| {
        let mut left = bytes.to_vec();
        let segments = jpeg::inspect(bytes).segments;
        for bare in segments.iter().filter(|s| !s.class.is_between() && s.length == 2).rev() {
            left.drain(bare.offset as usize..bare.offset as usize + 2);
        }
        jpeg_decoder::Decoder::new(left.as_slice()).decode().unwrap()
    };
    let of = |bytes: &[u8]| -> Vec<(u8, Vec<u8>)> {
        let structure = jpeg::inspect(bytes);
        // The bytes between the segments are compared below: those around a part that goes come together.
        let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
        let is_kept = |s: &&jpeg::Segment| !edited.contains(&s.class) && !s.class.is_between();
        let all = structure.segments.iter().filter(is_kept);
        all.map(|s| {
            let whole = &bytes[s.offset as usize..(s.offset + s.length) as usize];
            (s.marker, whole.to_vec())
        })
        .collect()
    };
    let (mut written_with_fill, mut written_long) = (0, 0);
    for (name, original, words) in profiles::lifted() {
        let has_fill = jpeg::inspect(&original).has(jpeg::SegmentClass::Fill);
        let lists = jpeg::inspect(&original).photoshop.len();
        // The oracle drops fill bytes, and the check of its file says so. Of several lists it makes a block
        // in each, with a warning.
        if (has_fill || lists > 1) && !common::NATIVE {
            continue;
        }
        written_with_fill += usize::from(has_fill);
        // An edit of the packet alone leaves the segments of a list that is split as they are, and so each of
        // several lists.
        let is_split = jpeg::inspect(&original).has_split_photoshop(true, true);
        if is_split || lists > 1 {
            let photo = xmp_alone.photos().join(name);
            std::fs::write(&photo, &original).unwrap();
            assert_eq!(xmp_alone.stage(&photo, "+++delta").staged.len(), 1, "{name}");
            let said = xmp_alone.engine.review().unwrap().plans[0]
                .footprint
                .side_effects
                .concat();
            assert!(
                !said.contains("is joined") && !said.contains("may not fit"),
                "{name}: {said}"
            );
            committed(&xmp_alone.write().files[0].1);
            let written = std::fs::read(&photo).unwrap();
            assert_eq!(photoshop(&written), photoshop(&original), "{name}");
            assert!(of(&original) == of(&written), "{name}: a segment outside the edit");
            assert!(xmp_alone.keywords(&photo).contains("delta"), "{name}");
        }
        let lab = &both;
        let photo = lab.photos().join(name);
        std::fs::write(&photo, &original).unwrap();
        assert_eq!(lab.engine.view(&photo).unwrap().read_only, None, "{name}");
        assert_eq!(lab.stage(&photo, "+++delta").staged.len(), 1, "{name}");
        let review = lab.engine.review().unwrap();
        assert_eq!(review.impact.will_change, 1, "{name}: {:?}", review.plans[0].state);
        let risks = &review.plans[0].footprint.risks;
        assert_eq!(risks.is_empty(), words.is_empty(), "{name}: {risks:?}");
        // Several segments may have the same to say, and it is said once.
        let once: std::collections::HashSet<&String> = risks.iter().collect();
        assert_eq!(once.len(), risks.len(), "{name}: {risks:?}");
        assert!(
            words.is_empty() || risks.iter().any(|r| r.contains(words)),
            "{name}: {risks:?}"
        );
        assert_eq!(review.impact.at_risk, usize::from(!words.is_empty()), "{name}");
        // The review says that the list is joined, or that one in one segment may be too long, and it is
        // cut where a segment is full.
        let effects = review.plans[0].footprint.side_effects.concat();
        let is_full = name == "photoshop-full.jpg";
        assert_eq!(
            effects.contains("what stays of it is joined"),
            is_split,
            "{name}: {effects}"
        );
        assert_eq!(
            effects.contains("may not fit one segment"),
            is_full,
            "{name}: {effects}"
        );
        committed(&lab.write().files[0].1);
        assert!(lab.keywords(&photo).contains("delta"), "{name}");

        let written = std::fs::read(&photo).unwrap();
        let (before, after) = (jpeg::inspect(&original), jpeg::inspect(&written));
        match lists {
            0 | 1 => {
                let contents = photoshop_contents(&written);
                assert!(contents == cut_where_full(&contents.concat()), "{name}");
                let is_long = profiles::long_lists().iter().any(|(long, _)| *long == name);
                assert_eq!(contents.len() > 1, is_long, "{name}");
                written_long += usize::from(is_long);
            }
            // The lists with a block have one still (each where several have one), one gets one where
            // none had one, and a list without it and without its digest is as it was.
            several => {
                assert_eq!(after.photoshop.len(), several, "{name}");
                let with_block = |s: &jpeg::JpegStructure| s.photoshop.iter().filter(|list| list.has_iptc).count();
                assert_eq!(with_block(&after), with_block(&before).max(1), "{name}");
                let parts = |s: &jpeg::JpegStructure, n: usize| -> Vec<String> {
                    let segments = s.photoshop[n].segments.iter();
                    segments.map(|k| s.segments[*k].sha256.clone()).collect()
                };
                let is_other = |n: &usize| !after.photoshop[*n].has_iptc && !before.photoshop[*n].has_digest;
                for n in (0..several).filter(is_other) {
                    assert_eq!(parts(&before, n), parts(&after, n), "{name}: list {n}");
                }
            }
        }
        assert_eq!(before.decoding_sha256, after.decoding_sha256, "{name}");
        assert!(of(&original) == of(&written), "{name}: a segment outside the edit");
        assert_eq!(
            before.trailer_sha256, after.trailer_sha256,
            "{name}: the data after the image"
        );
        let tail = |bytes: &[u8], s: &jpeg::JpegStructure| bytes[bytes.len() - s.trailer_length as usize..].to_vec();
        assert!(tail(&original, &before) == tail(&written, &after), "{name}");
        assert!(pixels(&original) == pixels(&written), "{name}: the picture");
        // The file can be edited again, and the last original brings back what was there.
        committed(&lab.tag(&photo, "+++echo"));
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{name}");
        assert!(
            std::fs::read(&photo).unwrap() == written,
            "{name}: not restored exactly"
        );
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{name}");
        let left: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&left).unwrap();
        // The bytes between the segments are the same too, and where they were.
        let without =
            |bytes: &[u8]| common::without(bytes, &[jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb]);
        assert!(without(&original) == without(&written), "{name}");
    }
    assert!(written_with_fill > 3 || !common::NATIVE, "{written_with_fill}");
    assert_eq!(written_long, profiles::long_lists().len());
}

/// Includes the keyword of 65 bytes that IPTC cannot hold (an INTENTIONAL_DIFFERENCE
/// from FPT 4.3, which writes it whole; the caption over 2000 bytes is in `fields.rs`).
#[test]
fn unverifiable_files_are_refused_and_stay_untouched() {
    let lab = Lab::new();
    let put = |name: &str, bytes: Vec<u8>| {
        let path = lab.photos().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let mut cases: Vec<(PathBuf, RefusalCode, &str)> = profiles::unverifiable()
        .into_iter()
        .map(|(name, bytes, code, words)| (put(name, bytes), code, words))
        .collect();
    cases.push((
        lab.photo("long.jpg", vec![iptc(&["x"])]),
        RefusalCode::InvalidValue,
        "too long",
    ));
    for (photo, code, words) in cases {
        let before = tree(&lab.photos());
        let text = if code == RefusalCode::InvalidValue {
            "k".repeat(65)
        } else {
            "+++new".to_string()
        };
        // Staging is allowed: the edit stays visible as unsupported (SPEC.md §3.7).
        assert_eq!(lab.stage(&photo, &text).staged.len(), 1, "{}", photo.display());
        let review = lab.engine.review().unwrap();
        assert_eq!(review.impact.will_change, 0, "{}", photo.display());
        let report = lab.write();
        let FileOutcome::Refused(refusal) = &report.files[0].1 else {
            unreachable!("{:?}", report.files[0].1)
        };
        assert_eq!(refusal.code, code);
        assert!(
            refusal.message.contains(words),
            "{}: {}",
            photo.display(),
            refusal.message
        );
        assert_eq!(
            tree(&lab.photos()),
            before,
            "a refused write creates and changes nothing"
        );
        // The intent is kept until the user discards it.
        let pending = lab.engine.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(lab.engine.discard(&[pending[0].id.clone()]).unwrap().discarded, 1);
    }
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
}

/// Complete extended XMP (SPEC.md §10.6): the native backend edits the packet beside it. The oracle
/// would take the extended part into the packet, or write another one, so with it the photo is
/// read-only and stays untouched.
#[test]
fn a_photo_with_complete_extended_xmp_is_edited_only_where_the_extended_part_stays() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    for name in ["extended-xmp", "extended-xmp-parts", "extended-xmp-reordered"] {
        let photo = lab.photos().join(format!("{name}.jpg"));
        std::fs::write(&photo, profiles::named(name)).unwrap();
        let original = std::fs::read(&photo).unwrap();
        assert_eq!(jpeg::inspect(&original).refusal(), None, "{name}");
        let read_only = lab.engine.view(&photo).unwrap().read_only;
        if common::NATIVE {
            assert_eq!(read_only, None, "{name}");
            committed(&lab.tag(&photo, "+++delta"));
            assert_eq!(lab.keywords(&photo), "old; delta;", "{name}");
        } else {
            let shown = read_only.expect(name).message;
            assert!(shown.contains("continues in extended segments"), "{name}: {shown}");
            let before = tree(&lab.photos());
            assert_eq!(
                refusal_code(&lab.tag(&photo, "+++delta")),
                RefusalCode::UnsupportedProfile,
                "{name}"
            );
            assert_eq!(tree(&lab.photos()), before, "{name}");
            let pending = lab.engine.pending().unwrap().remove(0).id;
            lab.engine.discard(&[pending]).unwrap();
        }
    }
}

/// SPEC.md §17.2: decode comparisons before and after a write for every coding the generator
/// makes, with a colour profile that is split over two segments and an EXIF block with an
/// embedded thumbnail. None of these is metadata that a keyword edit may touch.
#[test]
fn every_coding_with_a_split_colour_profile_and_a_thumbnail_decodes_the_same_after_a_write() {
    if !writes_here() {
        return;
    }
    use fasttagger_core::synth::{Coding, JpegSpec};
    use fasttagger_core::thumbs;
    let lab = Lab::new();
    let profile: Vec<u8> = (0..600u32).map(|n| (n * 7 % 251) as u8).collect();
    let icc = |part: u8, data: &[u8]| {
        let mut payload = b"ICC_PROFILE\0".to_vec();
        payload.extend_from_slice(&[part, 2]);
        payload.extend_from_slice(data);
        synth::segment(0xe2, &payload).unwrap()
    };
    let thumbnail = synth::jpeg(&JpegSpec {
        width: 160,
        height: 120,
        seed: 9,
        ..JpegSpec::default()
    })
    .unwrap();
    let exif = synth::exif_segment(1, Some(&thumbnail)).unwrap();
    let (first, second) = (icc(1, &profile[..300]), icc(2, &profile[300..]));
    for (coding, restart_interval) in [
        (Coding::Baseline, 0),
        (Coding::Baseline, 5),
        (Coding::BaselineMultiScan, 0),
        (Coding::Progressive, 0),
        (Coding::Progressive, 3),
    ] {
        let name = format!("{coding:?}-{restart_interval}.jpg");
        let path = lab.photos().join(&name);
        let spec = JpegSpec {
            width: 200,
            height: 152,
            seed: 4,
            coding,
            restart_interval,
            segments: vec![exif.clone(), first.clone(), second.clone(), xmp(&["old"])],
            ..JpegSpec::default()
        };
        std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
        // The whole picture, decoded: the embedded thumbnail is too small for this size.
        let before = thumbs::picture(&path, 4096).unwrap();
        assert!(
            !before.embedded && (before.width, before.height) == (200, 152),
            "{name}"
        );

        let outcome = lab.tag(&path, "+++new");
        assert!(matches!(outcome, FileOutcome::Committed { .. }), "{name}: {outcome:?}");
        assert_eq!(lab.keywords(&path), "old; new;", "{name}");

        let after = thumbs::picture(&path, 4096).unwrap();
        assert!(
            (after.width, after.height) == (200, 152) && after.rgb == before.rgb,
            "{name}: the picture decodes differently after the write"
        );
        // The EXIF block with its thumbnail and both parts of the colour profile are in the
        // file as they were, and in their order.
        let written = std::fs::read(&path).unwrap();
        let at = |part: &[u8]| written.windows(part.len()).position(|window| window == part);
        let places = [at(&exif), at(&first), at(&second)];
        assert!(places.iter().all(Option::is_some), "{name}: {places:?}");
        assert!(places[0] < places[1] && places[1] < places[2], "{name}: {places:?}");
        // The browser still gets its thumbnail from the EXIF block.
        assert!(thumbs::picture(&path, 160).unwrap().embedded, "{name}");
    }
}

#[test]
fn links_sidecars_and_protected_files_are_refused() {
    let lab = Lab::new();

    let sidecar = lab.photo("with-sidecar.jpg", vec![]);
    std::fs::write(lab.photos().join("With-Sidecar.XMP"), b"<x:xmpmeta/>").unwrap();
    // exFAT has no second name for a file and no link, and macOS's exFAT keeps no permissions: those
    // cases cannot be made there.
    let hard = lab.photo("hard.jpg", vec![]);
    let second = std::fs::hard_link(&hard, lab.photos().join("hard-second-name.jpg")).map_err(|e| e.to_string());
    let second = common::made_here("PIPELINE", "a photo with a second name", second);
    let target = lab.photo("target.jpg", vec![]);
    let link = lab.photos().join("link.jpg");
    // A standard account on Windows may not make a symbolic link.
    let linked = match common::symlink_file(&target, &link) {
        Ok(()) => true,
        Err(e) if cfg!(windows) && common::other_place_for_photos().is_none() => {
            common::report(&format!(
                "PIPELINE NOT_RUN: a photo that is a symbolic link (this account may not make one: {e})"
            ));
            false
        }
        Err(e) => common::made_here("PIPELINE", "a photo that is a symbolic link", Err(e.to_string())),
    };
    // Write-protected: no write permission on Unix, the read-only flag on Windows, and on macOS's
    // exFAT, which keeps no permissions, the locked flag.
    let protected = lab.photo("protected.jpg", vec![]);
    let made = common::write_protect(&protected);
    if let Ok(how) = &made {
        common::report(&format!("PIPELINE RUN: a write-protected photo, {}", how.how()));
    }
    let write_protected = common::made_here(
        "PIPELINE",
        "a write-protected photo",
        made.as_ref().map(|_| ()).map_err(Clone::clone),
    );

    let mut cases = vec![(&sidecar, RefusalCode::AssociatedSidecar)];
    if second {
        cases.push((&hard, RefusalCode::NotAPlainFile));
    }
    if write_protected {
        cases.push((&protected, RefusalCode::NotWritable));
    }
    if linked {
        cases.push((&link, RefusalCode::NotAPlainFile));
    }
    for (photo, code) in cases {
        let before = tree(&lab.photos());
        lab.stage(photo, "+++new");
        let report = lab.write();
        assert_eq!(refusal_code(&report.files[0].1), code, "{}", photo.display());
        assert_eq!(tree(&lab.photos()), before);
        let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&ids).unwrap();
    }
    // The panel says so before anyone types.
    assert_eq!(
        lab.engine.view(&sidecar).unwrap().read_only.map(|r| r.code),
        Some(RefusalCode::AssociatedSidecar)
    );
    assert_eq!(lab.engine.view(&target).unwrap().read_only, None);
}

#[test]
fn a_photo_that_changed_after_staging_is_a_conflict_and_is_not_overwritten() {
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    lab.stage(&photo, "+++b");
    // Another program saves the photo.
    let other = synth::jpeg(&synth::JpegSpec {
        seed: 99,
        segments: vec![xmp(&["from elsewhere"])],
        ..Default::default()
    })
    .unwrap();
    std::fs::write(&photo, &other).unwrap();

    let review = lab.engine.review().unwrap();
    assert_eq!((review.impact.conflict, review.impact.will_change), (1, 0));
    let report = lab.write();
    assert!(matches!(&report.files[0].1, FileOutcome::Conflict(c) if c.code == ConflictCode::SourceChanged));
    assert_eq!(
        std::fs::read(&photo).unwrap(),
        other,
        "the other program's version is intact"
    );
    // The intent is still there; a new edit of the changed photo is refused until it is reviewed.
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    let again = lab.stage(&photo, "+++c");
    assert!(again.staged.is_empty() && again.not_staged.len() == 1);
    // A photo that vanished is a conflict as well.
    std::fs::remove_file(&photo).unwrap();
    let review = lab.engine.review().unwrap();
    assert!(
        matches!(&review.plans[0].state, fasttagger_core::plan::PlanState::Conflict(c) if c.code == ConflictCode::SourceMissing)
    );
}

/// A photo whose file is no photo any more: the review refuses it with the reader's reason, the write
/// fails for that photo alone, and the edit and the file stay as they are.
#[test]
fn a_photo_that_cannot_be_read_is_refused_in_the_review_and_not_written() {
    if !writes_here() {
        return;
    }
    // The oracle reads any file, so that there the photo is one that changed.
    if !common::NATIVE {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let other = lab.photo("b.jpg", vec![xmp(&["a"])]);
    lab.stage(&photo, "+++b");
    lab.stage(&other, "+++b");
    let no_photo = b"this is a text, and no picture".to_vec();
    std::fs::write(&photo, &no_photo).unwrap();

    let review = lab.engine.review().unwrap();
    let refused = review.plans.iter().find(|plan| plan.path.ends_with("a.jpg")).unwrap();
    match &refused.state {
        plan::PlanState::Refused(refusal) => {
            assert_eq!(refusal.code, RefusalCode::BackendUnavailable);
            assert!(
                refusal.message.starts_with("This photo could not be read: "),
                "{}",
                refusal.message
            );
        }
        state => unreachable!("{state:?}"),
    }
    assert_eq!((review.impact.will_change, review.impact.unsupported), (1, 1));
    let report = lab.write();
    assert_eq!(
        report.count(|outcome| matches!(outcome, FileOutcome::Committed { .. })),
        1
    );
    let failed = report.files.iter().find(|(path, _)| path.ends_with("a.jpg")).unwrap();
    assert!(matches!(&failed.1, FileOutcome::Failed(_)), "{:?}", failed.1);
    assert_eq!(std::fs::read(&photo).unwrap(), no_photo);
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    assert_eq!(lab.keywords(&other), "a; b;");
    assert!(lab.engine.view(&photo).is_err());
}

/// A backend that does what the real one does and then misbehaves on purpose, to show that the
/// transaction's own verification is what protects a photo. Test code only.
struct Tamper {
    real: Box<dyn MetadataBackend>,
    mode: &'static str,
    calls: AtomicUsize,
}

impl MetadataBackend for Tamper {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        self.real.read(reading)
    }

    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        self.real.capabilities(photo, footprint)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let output = request.output();
        match self.mode {
            // Claims success and writes nothing of what was asked: a plain copy.
            "copy" => std::fs::copy(request.source, &output)
                .map(|_| ())
                .map_err(|e| fasttagger_core::Error::io("copy", &output, &e)),
            "fail" => Err(fasttagger_core::Error::new(
                ErrorKind::Backend,
                "the stand-in backend failed",
            )),
            "fail-once" if call == 1 => {
                // Leaves a partial file behind, as an interrupted writer would.
                std::fs::write(&output, b"partial").unwrap();
                Err(fasttagger_core::Error::new(
                    ErrorKind::Backend,
                    "the stand-in backend was interrupted",
                ))
            }
            _ => {
                self.real.prepare(request)?;
                let mut bytes = std::fs::read(&output).unwrap();
                match self.mode {
                    // One bit of the compressed picture flips.
                    "pixel" => {
                        let at = bytes.len() - 10;
                        bytes[at] ^= 0x01;
                    }
                    // A comment segment appears that nobody asked for.
                    "extra" => {
                        let extra = synth::segment(0xfe, b"injected").unwrap();
                        bytes.splice(2..2, extra);
                    }
                    // A tag outside the footprint is rewritten (the JFIF density).
                    "unrelated" => {
                        let at = bytes.windows(5).position(|w| w == b"JFIF\0").unwrap() + 8;
                        bytes[at + 1] = 72;
                    }
                    // Everything after the first image is dropped, as some programs do.
                    "drop" => {
                        let trailing = jpeg::inspect(&bytes).trailer_length as usize;
                        bytes.truncate(bytes.len() - trailing);
                    }
                    // The index of further images is "corrected" by a byte too much.
                    "index" => {
                        let structure = jpeg::inspect(&bytes);
                        let index = structure.segments.iter().find(|s| s.class == jpeg::SegmentClass::Mpf);
                        // The second entry's place: its last byte (the entries start 50 bytes
                        // behind the index's header).
                        bytes[index.unwrap().offset as usize + 8 + 50 + 16 + 11] ^= 1;
                    }
                    _ => {}
                }
                std::fs::write(&output, bytes).unwrap();
                Ok(())
            }
        }
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        self.real.rewrites_whole_packets()
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        self.real.diagnostics()
    }
}

fn tampering_lab(mode: &'static str) -> (tempfile::TempDir, Engine, PathBuf) {
    let plain = synth::jpeg(&synth::JpegSpec {
        segments: vec![xmp(&["a"]), iptc(&["a"])],
        ..Default::default()
    })
    .unwrap();
    tampering_lab_with(mode, &plain)
}

fn tampering_lab_with(mode: &'static str, bytes: &[u8]) -> (tempfile::TempDir, Engine, PathBuf) {
    let tamper = Tamper {
        real: common::backend(),
        mode,
        calls: AtomicUsize::new(0),
    };
    lab_with(Box::new(tamper), bytes)
}

/// An engine on this backend, and a photo with these bytes.
fn lab_with(backend: Box<dyn MetadataBackend>, bytes: &[u8]) -> (tempfile::TempDir, Engine, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let photos = dir.path().join("photos");
    std::fs::create_dir(&photos).unwrap();
    let engine = Engine::with_backend(&dir.path().join("data"), backend).unwrap();
    let photo = photos.join("a.jpg");
    std::fs::write(&photo, bytes).unwrap();
    (dir, engine, photo)
}

fn write_one(engine: &Engine, photo: &Path) -> FileOutcome {
    use fasttagger_core::engine::StageRequest;
    engine
        .stage(&StageRequest {
            files: vec![photo.to_path_buf()],
            field_id: "keywords".into(),
            text: "+++b".into(),
        })
        .unwrap();
    engine
        .write(&std::sync::atomic::AtomicBool::new(false), &mut |_, _| {})
        .unwrap()
        .files
        .remove(0)
        .1
}

#[test]
fn a_backend_that_reports_success_wrongly_never_reaches_the_photo() {
    for (mode, words) in [
        ("copy", "does not hold the planned value"),
        ("pixel", "picture data or a decoding table changed"),
        ("extra", "outside the edit"),
        ("unrelated", "picture data or a decoding table changed"),
    ] {
        let (dir, engine, photo) = tampering_lab(mode);
        let original = std::fs::read(&photo).unwrap();
        let outcome = write_one(&engine, &photo);
        let FileOutcome::Refused(refusal) = &outcome else {
            unreachable!("{mode}: {outcome:?}")
        };
        assert_eq!(refusal.code, RefusalCode::VerificationFailed, "{mode}");
        assert!(refusal.message.contains(words), "{mode}: {}", refusal.message);
        assert_eq!(
            std::fs::read(&photo).unwrap(),
            original,
            "{mode}: the photo is untouched"
        );
        // No original was retained for a write that did not happen, and the intent is kept.
        assert!(!dir.path().join("photos/.fasttagger/originals").exists(), "{mode}");
        assert_eq!(engine.pending().unwrap().len(), 1, "{mode}");
        assert!(
            engine.store().open_transactions().unwrap().is_empty(),
            "{mode}: the failed transaction is closed"
        );
    }
}

/// The same for the data after the end of the image: a writer that changes a byte of it, drops
/// it, or leaves an index that leads elsewhere never reaches the photo.
#[test]
fn a_backend_that_damages_the_data_after_the_image_never_reaches_the_photo() {
    let source = synth::multi_picture(
        &spec_with(vec![xmp(&["a"]), iptc(&["a"])], samsung_trailer()),
        2,
        &[preview(2)],
        false,
    )
    .unwrap();
    for (mode, words) in [
        ("pixel", "the data after the picture data changed"),
        ("drop", "the data after the picture data changed"),
        ("index", "no longer leads to the same pictures"),
    ] {
        let (dir, engine, photo) = tampering_lab_with(mode, &source);
        let outcome = write_one(&engine, &photo);
        let FileOutcome::Refused(refusal) = &outcome else {
            unreachable!("{mode}: {outcome:?}")
        };
        assert_eq!(refusal.code, RefusalCode::VerificationFailed, "{mode}");
        assert!(refusal.message.contains(words), "{mode}: {}", refusal.message);
        assert!(
            std::fs::read(&photo).unwrap() == source,
            "{mode}: the photo is untouched"
        );
        assert!(!dir.path().join("photos/.fasttagger/originals").exists(), "{mode}");
        assert_eq!(engine.pending().unwrap().len(), 1, "{mode}");
    }
    // The honest writer on the same file commits.
    let (_dir, engine, photo) = tampering_lab_with("honest", &source);
    committed(&write_one(&engine, &photo));
}

/// What a backend that edits containers in place does besides the right edit.
#[derive(Clone, Copy)]
enum Besides {
    Nothing,
    /// In the XMP packet: a text that is in it once, and what takes its place.
    Packet(&'static str, &'static str),
    /// In the list of the image resources.
    Resources(fn(&mut Resources)),
    /// In the datasets of the IPTC block, which then gets its digest.
    Datasets(fn(&mut Datasets)),
}

/// The image resources of a Photoshop segment: ID and data.
type Resources = Vec<(u16, Vec<u8>)>;
/// The datasets of an IPTC block: record, number, value.
type Datasets = Vec<(u8, u8, Vec<u8>)>;

/// A backend that edits the containers in place with the native writers, changes the right tags,
/// and then does something else inside the containers on purpose. Its reads are the real backend's.
/// It says nothing of how it writes. Test code only.
struct InPlace {
    real: Box<dyn MetadataBackend>,
    besides: Besides,
}

/// The same, but it says of itself that it rewrites whole packets, as ExifTool does.
struct SaysItRewrites(InPlace);

fn iim(datasets: &Datasets) -> Vec<u8> {
    let mut out = Vec::new();
    for (record, number, value) in datasets {
        out.extend_from_slice(&[0x1c, *record, *number]);
        out.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
        out.extend_from_slice(value);
    }
    out
}

fn datasets_of(mut block: &[u8]) -> Datasets {
    let mut found = Vec::new();
    while let [0x1c, record, number, high, low, rest @ ..] = block {
        let (value, behind) = rest.split_at(usize::from(u16::from_be_bytes([*high, *low])));
        found.push((*record, *number, value.to_vec()));
        block = behind;
    }
    assert!(block.is_empty());
    found
}

/// The image resources of a content: none of the tests' has a name.
fn resources_of(mut content: &[u8]) -> Resources {
    let mut found = Vec::new();
    while let [b'8', b'B', b'I', b'M', a, b, 0, 0, s0, s1, s2, s3, rest @ ..] = content {
        let size = u32::from_be_bytes([*s0, *s1, *s2, *s3]) as usize;
        found.push((u16::from_be_bytes([*a, *b]), rest[..size].to_vec()));
        // The last one may lack its padding.
        content = &rest[(size + size % 2).min(rest.len())..];
    }
    assert!(content.is_empty());
    found
}

fn content_of(resources: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let encoded = resources
        .iter()
        .map(|(id, data)| synth::photoshop_resource(*id, data).unwrap());
    encoded.collect::<Vec<_>>().concat()
}

fn digest_of(block: &[u8]) -> Vec<u8> {
    Md5::digest(block).to_vec()
}

impl Besides {
    fn to_packet(self, packet: &[u8]) -> Vec<u8> {
        let Besides::Packet(from, to) = self else {
            return packet.to_vec();
        };
        let packet = std::str::from_utf8(packet).unwrap();
        assert_eq!(packet.matches(from).count(), 1, "{from} in {packet}");
        packet.replacen(from, to, 1).into_bytes()
    }

    fn to_content(self, content: &[u8]) -> Vec<u8> {
        let mut resources = resources_of(content);
        match self {
            Besides::Resources(change) => change(&mut resources),
            Besides::Datasets(change) => {
                let block = resources.iter_mut().find(|(id, _)| *id == 0x0404).unwrap();
                let mut datasets = datasets_of(&block.1);
                change(&mut datasets);
                block.1 = iim(&datasets);
                let digest = digest_of(&block.1);
                resources.iter_mut().find(|(id, _)| *id == 0x0425).unwrap().1 = digest;
            }
            Besides::Nothing | Besides::Packet(..) => {}
        }
        content_of(&resources)
    }
}

impl MetadataBackend for InPlace {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        self.real.read(reading)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        let source = std::fs::read(request.source).unwrap();
        let container = Container::parse(&source).unwrap();
        let packet = container.content(MetadataSegment::Xmp).unwrap();
        let content = container.content(MetadataSegment::Photoshop).unwrap();
        let lists: Vec<&[u8]> = content.iter().map(|list| &**list).collect();
        let edited = iptc::edit(&lists, request.footprint).unwrap();
        let (Edited::Content(packet), [Edited::Content(content)]) = (
            xmp::edit(packet.as_deref(), request.footprint).unwrap(),
            edited.as_slice(),
        ) else {
            unreachable!("the edit changes both containers");
        };
        let edits = Edits {
            xmp: Edit::Set(&self.besides.to_packet(&packet)),
            photoshop: &[Edit::Set(&self.besides.to_content(content))],
            ..Edits::default()
        };
        std::fs::write(request.output(), container.with(&edits).unwrap()).unwrap();
        Ok(())
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        self.real.diagnostics()
    }
}

impl MetadataBackend for SaysItRewrites {
    fn read(&self, reading: &Reading) -> Result<Snapshot> {
        self.0.read(reading)
    }

    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()> {
        self.0.prepare(request)
    }

    fn rewrites_whole_packets(&self) -> Option<String> {
        Some(xmp::TOOLKIT.to_string())
    }

    fn diagnostics(&self) -> BackendDiagnostics {
        self.0.diagnostics()
    }
}

/// A photo with an XMP packet and a Photoshop segment that hold much besides the keywords.
fn photo_with_rich_containers() -> Vec<u8> {
    photo_with_descriptions(
        "<rdf:Description rdf:about='' xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:own='http://example.com/own/' xmlns:unused='http://example.com/unused/'>\n   \
        <!-- kept -->\n   \
        <own:note> two  words </own:note>\n   \
        <own:place rdf:parseType='Resource'><rdf:value>here</rdf:value><own:source>map</own:source></own:place>\n   \
        <dc:subject><rdf:Bag><rdf:li xml:lang='de'>river</rdf:li><!-- between --><rdf:li>two</rdf:li></rdf:Bag></dc:subject>\n  \
        </rdf:Description>",
    )
}

/// A photo with an XMP packet of these descriptions, and with a Photoshop segment that holds much
/// besides the keywords.
fn photo_with_descriptions(descriptions: &str) -> Vec<u8> {
    let packet = format!(
        "<?xpacket begin='\u{feff}' id='W5M0MpCehiHzreSzNTczkc9d'?>\n\
        <x:xmpmeta xmlns:x='adobe:ns:meta/' x:xmptk='Some toolkit'>\n \
        <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\n  \
        {descriptions}\n \
        </rdf:RDF>\n\
        </x:xmpmeta>\n<?xpacket end='w'?>"
    );
    let block = iim(&vec![
        (1, 0, vec![0, 4]),
        (1, 90, b"\x1b%G".to_vec()),
        (2, 0, vec![0, 4]),
        (2, 5, b"Title".to_vec()),
        (2, 25, b"river".to_vec()),
        (2, 25, b"two".to_vec()),
        (2, 120, b"Caption".to_vec()),
        (3, 10, b"42".to_vec()),
    ]);
    let digest = digest_of(&block);
    let resources = [
        (0x03ed, vec![1; 16]),
        (0x0404, block),
        (0x0425, digest),
        (0x040a, vec![1]),
    ];
    let payload = [&b"Photoshop 3.0\0"[..], &content_of(&resources)].concat();
    let segments = vec![
        synth::xmp_segment(&packet).unwrap(),
        synth::segment(0xed, &payload).unwrap(),
    ];
    synth::jpeg(&spec_with(segments, vec![])).unwrap()
}

/// Writes a photo with a backend that does not do exactly what was planned: the write is refused in
/// these words, without a value, and nothing was touched.
fn never_reaches_the_photo(backend: Box<dyn MetadataBackend>, source: &[u8], words: &[&str], what: &str) {
    let (dir, engine, photo) = lab_with(backend, source);
    let outcome = write_one(&engine, &photo);
    let FileOutcome::Refused(refusal) = &outcome else {
        unreachable!("{what}: {outcome:?}")
    };
    assert_eq!(refusal.code, RefusalCode::VerificationFailed, "{what}");
    for words in words {
        assert!(refusal.message.contains(words), "{what}: {}", refusal.message);
    }
    for value in ["river", "Caption", "two  words", "http", "desk", "uuid"] {
        assert!(!refusal.message.contains(value), "{what}: {}", refusal.message);
    }
    assert!(
        std::fs::read(&photo).unwrap() == source,
        "{what}: the photo is untouched"
    );
    assert!(!dir.path().join("photos/.fasttagger/originals").exists(), "{what}");
    assert_eq!(engine.pending().unwrap().len(), 1, "{what}");
    assert!(engine.store().open_transactions().unwrap().is_empty(), "{what}");
}

/// A packet whose description is an empty-element tag that says what it is about: a property is
/// added to it, and what it is about is neither changed nor there once more.
#[test]
fn a_property_is_added_to_a_packet_that_says_what_it_is_about_and_that_stays() {
    const ABOUT: &str = "the tag XMP:XMP-rdf:About changed outside the edit";
    const INSIDE: &str = "the XMP packet changed outside the edited properties";
    let source = photo_with_descriptions(
        "<rdf:Description rdf:about='uuid:one' xmlns:own='http://example.com/own/' own:a='1'/>",
    );
    let backend = |besides| InPlace {
        real: common::backend(),
        besides,
    };
    let abouts = |bytes: &[u8]| bytes.windows(20).filter(|w| w == b"rdf:about='uuid:one'").count();
    assert_eq!(abouts(&source), 1);
    let (_dir, engine, photo) = lab_with(Box::new(backend(Besides::Nothing)), &source);
    committed(&write_one(&engine, &photo));
    assert_eq!(engine.view(&photo).unwrap().text("keywords"), "river; two; b;");
    assert_eq!(abouts(&std::fs::read(&photo).unwrap()), 1);

    let packet = Besides::Packet;
    for (what, besides) in [
        (
            "is about something else",
            packet("rdf:about='uuid:one'", "rdf:about='uuid:two'"),
        ),
        (
            "is about the photo alone",
            packet("rdf:about='uuid:one'", "rdf:about=''"),
        ),
        ("says nothing of it", packet(" rdf:about='uuid:one'", "")),
        (
            "says it once more, and otherwise",
            packet("own:a='1'>", "own:a='1'/><rdf:Description rdf:about='uuid:two'>"),
        ),
    ] {
        never_reaches_the_photo(Box::new(backend(besides)), &source, &[INSIDE, ABOUT], what);
        // The comparison inside the packet is not needed for that: the tag is compared too.
        let alone = SaysItRewrites(backend(besides));
        never_reaches_the_photo(Box::new(alone), &source, &[ABOUT], what);
    }
    // Once more, and the same: the native reader lists it twice, the oracle once. The comparison
    // finds it with both.
    let again = packet("own:a='1'>", "own:a='1'/><rdf:Description rdf:about='uuid:one'>");
    never_reaches_the_photo(Box::new(backend(again)), &source, &[INSIDE], "once more");
    if common::NATIVE {
        let alone = SaysItRewrites(backend(again));
        never_reaches_the_photo(Box::new(alone), &source, &[ABOUT], "once more");
    }
}

/// SPEC.md §9.3 "Inside the rewritten containers": a backend that edits containers in place
/// changes the right tags and does one thing more. Each time that is found, and the photo is
/// untouched.
#[test]
fn a_backend_that_changes_more_inside_its_containers_never_reaches_the_photo() {
    let source = photo_with_rich_containers();
    let backend = |besides| InPlace {
        real: common::backend(),
        besides,
    };
    let lab = |besides| lab_with(Box::new(backend(besides)), &source);

    // The right edit and nothing else is committed.
    let (_dir, engine, photo) = lab(Besides::Nothing);
    committed(&write_one(&engine, &photo));
    assert_eq!(engine.view(&photo).unwrap().text("keywords"), "river; two; b;");
    let written = std::fs::read(&photo).unwrap();
    for kept in [
        &b"<!-- kept -->"[..],
        b"> two  words <",
        b"xmlns:unused=",
        b"Some toolkit",
    ] {
        assert!(written.windows(kept.len()).any(|w| w == kept));
    }

    let packet = Besides::Packet;
    // What it is, what is done, what is found, and whether nothing else of the transaction sees it.
    let cases: [(&str, Besides, &str, bool); 20] = [
        (
            "drops a resource",
            Besides::Resources(|r| drop(r.pop())),
            "the image resource 0x040a of the Photoshop segment changed",
            false,
        ),
        (
            "reorders the resources",
            Besides::Resources(|r| r.swap(0, 1)),
            "of the Photoshop segment changed, moved",
            true,
        ),
        (
            "adds a resource",
            Besides::Resources(|r| r.push((0x0bb7, vec![1, 2]))),
            "the image resource 0x0bb7 of the Photoshop segment changed",
            false,
        ),
        (
            "reorders datasets",
            Besides::Datasets(|d| d.swap(3, 7)),
            "outside the edit changed, moved, or was added or removed",
            true,
        ),
        (
            "changes a dataset of another record",
            Besides::Datasets(|d| d[8].2 = b"43".to_vec()),
            "the IPTC dataset 3:10 outside the edit",
            false,
        ),
        (
            "drops the declaration of the character set",
            Besides::Datasets(|d| d.retain(|d| (d.0, d.1) != (1, 90))),
            "the IPTC dataset 1:90 outside the edit",
            false,
        ),
        (
            "leaves a wrong digest",
            Besides::Resources(|r| r[2].1[0] ^= 1),
            "the IPTC digest is not the digest of the IPTC block",
            false,
        ),
        (
            "drops a comment",
            packet("\n   <!-- kept -->", ""),
            "properties: a comment in rdf:Description",
            true,
        ),
        (
            "drops a comment between the items",
            packet("<!-- between -->", ""),
            "XMP-dc:Subject in the XMP packet: something between the items",
            true,
        ),
        (
            "trims the white space of a value",
            packet("> two  words <", ">two  words<"),
            "properties: the property own:note",
            false,
        ),
        (
            "trims the white space around a property",
            packet("\n   <own:note>", "<own:note>"),
            "properties: the white space or the text in rdf:Description",
            true,
        ),
        (
            "trims the end of the packet",
            packet("</x:xmpmeta>\n", "</x:xmpmeta>"),
            "properties: the white space or the text in the packet",
            true,
        ),
        (
            "drops an unknown namespace",
            packet(" xmlns:unused='http://example.com/unused/'", ""),
            "properties: the namespace declaration xmlns:unused",
            true,
        ),
        (
            "drops a property of an unknown namespace",
            packet("<own:note> two  words </own:note>", ""),
            "properties: the property own:note",
            false,
        ),
        (
            "rebinds a prefix",
            packet("http://example.com/own/", "http://example.com/other/"),
            "properties: the namespace declaration xmlns:own",
            true,
        ),
        (
            "changes a qualifier of an item",
            packet("xml:lang='de'", "xml:lang='en'"),
            "XMP-dc:Subject in the XMP packet: a qualifier",
            false,
        ),
        (
            "changes a qualifier of another property",
            packet("<own:source>map<", "<own:source>desk<"),
            "properties: the property own:place",
            false,
        ),
        (
            "changes the toolkit note",
            packet("Some toolkit", "FastTagger"),
            "properties: the attribute x:xmptk of x:xmpmeta",
            false,
        ),
        (
            "says what the packet is about",
            packet("rdf:about=''", "rdf:about='uuid:one'"),
            "properties: the attribute rdf:about of rdf:Description",
            false,
        ),
        (
            "writes another value",
            packet("<rdf:li>b</rdf:li>", "<rdf:li>B</rdf:li>"),
            "XMP-dc:Subject in the XMP packet: there are not exactly the planned values",
            false,
        ),
    ];
    for (what, besides, words, only_inside) in cases {
        never_reaches_the_photo(Box::new(backend(besides)), &source, &[words], what);
        // The control: without the comparison (as for ExifTool, which rewrites the whole packet)
        // the same file is written. So it is the comparison that finds it, and nothing else.
        if only_inside {
            let (_dir, engine, photo) = lab_with(Box::new(SaysItRewrites(backend(besides))), &source);
            committed(&write_one(&engine, &photo));
        }
    }
}

#[test]
fn a_failed_preparation_is_retried_once_at_a_fresh_path() {
    // Twice failed: PREPARATION_FAILED, the photo untouched, the intent kept.
    let (_dir, engine, photo) = tampering_lab("fail");
    let original = std::fs::read(&photo).unwrap();
    let outcome = write_one(&engine, &photo);
    assert!(
        matches!(&outcome, FileOutcome::Failed(e) if e.kind == ErrorKind::Backend),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    assert_eq!(engine.pending().unwrap().len(), 1);

    // Failed once (with a partial output left behind), then it works: committed from the
    // second, fresh path. The partial file was never a commit candidate.
    let (_dir, engine, photo) = tampering_lab("fail-once");
    let outcome = write_one(&engine, &photo);
    let (transaction_id, _) = committed(&outcome);
    let states: Vec<String> = engine
        .store()
        .transaction_events(&transaction_id)
        .unwrap()
        .into_iter()
        .map(|(s, _)| s)
        .collect();
    assert_eq!(
        states,
        common::events_to_the_commit(&["PREPARING", "PREPARATION_FAILED", "PREPARED", "COMMITTING"])
    );
    assert_eq!(engine.view(&photo).unwrap().text("keywords"), "a; b;");
}

/// Writes `MWG:Keywords` through ExifTool's own MWG module, in a process of its own, into
/// `<folder>/.parity/out.jpg`. `as_fpt` also declares UTF-8, as each command of FPT does: that makes
/// the block in a photo without IPTC (SPEC.md §5.5, §10.5).
fn composite_write(source: &Path, keywords: &[&str], as_fpt: bool) -> Vec<u8> {
    let oracle = common::oracle_for("its MWG module").expect("the oracle is there");
    let supervisor = oracle.supervisor();
    let folder = source.parent().unwrap();
    let work = folder.join(".parity");
    std::fs::create_dir(&work).unwrap();
    let mut args: Vec<String> = ["-charset", "iptc=utf8", "-use", "MWG"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    for (i, keyword) in keywords.iter().enumerate() {
        std::fs::write(work.join(format!("k{i}")), keyword).unwrap();
        args.push(format!("-MWG:Keywords<=%d.parity/k{i}"));
    }
    if as_fpt {
        args.push("-codedcharacterset=utf8".to_string());
    }
    args.extend([
        "-o".to_string(),
        "%d.parity/out.jpg".to_string(),
        source.to_str().unwrap().to_string(),
    ]);
    let response = supervisor.run(Lane::Prepare, Priority::Verification, args).unwrap();
    assert_eq!((response.status, response.stderr.as_str()), (0, ""));
    std::fs::read(work.join("out.jpg")).unwrap()
}

/// What the oracle reads of a file in the tags that the composite is about: its keywords, and
/// whether the digest is the digest of the block.
fn keywords_by_the_oracle(oracle: &dyn MetadataBackend, file: &Path) -> Vec<Vec<MetadataValue>> {
    let read = oracle.read(&Reading::of(file).unwrap()).unwrap();
    let values = |group: &str, name: &str| -> Vec<MetadataValue> {
        let tag = TagId::new(group, name);
        read.all(&tag).map(|o| o.value.clone()).collect()
    };
    let matches = values("Photoshop", "IPTCDigest") == values("File", "CurrentIPTCDigest");
    vec![
        values("XMP-dc", "Subject"),
        values("IPTC", "Keywords"),
        vec![MetadataValue::Scalar(matches.to_string())],
    ]
}

#[test]
fn the_expansion_of_mwg_keywords_is_what_exiftools_mwg_module_writes() {
    if !writes_here() {
        return;
    }
    // The four profiles of SPEC.md §17.1, plus a file without IPTC. Of ExifTool's own backend,
    // FastTagger's physical arguments must give the very bytes that ExifTool's composite gives. The
    // native one edits in place, so its bytes are others: the oracle must read the same in both. A
    // photo without IPTC is written as FPT writes it, where the bytes are FPT's order of datasets.
    let Some(oracle) = common::oracle_for("what its MWG module writes") else {
        return;
    };
    let lab = Lab::new();
    let supervisor = oracle.supervisor();
    let run = |args: Vec<String>| {
        let response = supervisor.run(Lane::Prepare, Priority::Verification, args).unwrap();
        assert_eq!((response.status, response.stderr.as_str()), (0, ""));
    };
    let no_iptc = lab.photo("no-iptc.jpg", vec![xmp(&["x1"])]);
    let no_digest = lab.photo("no-digest.jpg", vec![xmp(&["x1"]), iptc(&["i1"])]);
    let matching = lab.photos().join("matching.jpg");
    run(vec![
        "-Photoshop:IPTCDigest=new".into(),
        "-o".into(),
        matching.to_str().unwrap().into(),
        no_digest.to_str().unwrap().into(),
    ]);
    let stale = lab.photos().join("stale.jpg");
    run(vec![
        "-IPTC:Keywords=changed elsewhere".into(),
        "-o".into(),
        stale.to_str().unwrap().into(),
        matching.to_str().unwrap().into(),
    ]);

    for (photo, shown, renewed) in [
        (&no_iptc, "x1;", true),
        (&no_digest, "x1;", true),
        (&matching, "x1;", true),
        // A stale digest: IPTC was changed last, so its value is the one shown.
        (&stale, "changed elsewhere;", false),
    ] {
        assert_eq!(lab.keywords(photo), shown, "{}", photo.display());
        let creates = photo == &no_iptc;
        let expected = composite_write(photo, &["one", "two ☃"], creates);
        std::fs::remove_dir_all(lab.photos().join(".parity")).unwrap();
        committed(&lab.tag(photo, "one; two ☃"));
        if common::NATIVE || creates {
            let theirs = lab.dir.path().join("theirs.jpg");
            std::fs::write(&theirs, expected).unwrap();
            assert_eq!(
                keywords_by_the_oracle(&oracle, photo),
                keywords_by_the_oracle(&oracle, &theirs),
                "{}",
                photo.display()
            );
        } else {
            assert!(
                std::fs::read(photo).unwrap() == expected,
                "{}: not the bytes of ExifTool's MWG write",
                photo.display()
            );
        }
        // And the digest state is what the plan said it would be.
        let view = jpeg::inspect(&std::fs::read(photo).unwrap());
        assert!(view.has_iptc());
        let facts = fasttagger_core::commit::examine(lab.engine.backend(), photo).unwrap();
        let state = facts.profile.digest;
        assert_eq!(
            state,
            match renewed {
                true => DigestState::Matching,
                false => DigestState::Stale,
            }
        );
    }
}

/// SPEC.md §5.5: keywords on a photo without IPTC make the block, as FPT 4.3 does, with
/// the list that XMP holds, and nothing else changes; the review names it. An edit of an XMP tag
/// makes none. Removing all keywords takes out what the edit made, and a restore brings the photo
/// back byte for byte.
#[test]
fn keywords_on_a_photo_without_iptc_make_the_block_and_nothing_else_changes() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let oracle = common::oracle_for("the keywords in a new IPTC block");
    let kept = |bytes: &[u8]| -> Vec<Vec<u8>> {
        let edited = [jpeg::SegmentClass::Xmp, jpeg::SegmentClass::PhotoshopIrb];
        let structure = jpeg::inspect(bytes);
        let segments = structure.segments.iter().filter(|s| !edited.contains(&s.class));
        let range = |s: &jpeg::Segment| s.offset as usize..(s.offset + s.length) as usize;
        segments.map(|s| bytes[range(s)].to_vec()).collect()
    };
    let no_block = |bytes: &[u8]| !jpeg::inspect(bytes).has_iptc();
    for profile in ["plain", "xmp", "photoshop-without-iptc"] {
        let photo = lab.photos().join(format!("{profile}.jpg"));
        let source = profiles::named(profile);
        std::fs::write(&photo, &source).unwrap();
        assert!(no_block(&source), "{profile}");

        // An edit of an XMP tag alone makes no block.
        lab.engine.set_fields(fields_with("XMP-dc:Title"));
        assert_eq!(lab.stage_field(&photo, "tag", "a title").staged.len(), 1, "{profile}");
        committed(&lab.write().files[0].1);
        assert!(no_block(&std::fs::read(&photo).unwrap()), "{profile}: an XMP edit");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
        assert!(std::fs::read(&photo).unwrap() == source, "{profile}: not restored");

        lab.engine.set_fields(fields_with("MWG:Keywords"));
        assert_eq!(lab.stage_field(&photo, "tag", "one; blåbær ☃").staged.len(), 1);
        let footprint = lab.engine.review().unwrap().plans[0].footprint.clone();
        let targets: Vec<String> = footprint.effects.iter().map(|e| e.tag.to_string()).collect();
        assert_eq!(targets, ["IPTC:Keywords", "XMP-dc:Subject"], "{profile}");
        assert!(
            footprint.side_effects.iter().any(|n| n == "An IPTC block is created."),
            "{profile}: {:?}",
            footprint.side_effects
        );
        committed(&lab.write().files[0].1);
        let written = std::fs::read(&photo).unwrap();
        assert!(kept(&written) == kept(&source), "{profile}: another segment changed");
        let facts = commit::examine(lab.engine.backend(), &photo).unwrap();
        assert_eq!(facts.profile.digest, DigestState::Matching, "{profile}");
        // What another program reads of it.
        if let Some(oracle) = &oracle {
            let items = vec!["one".to_string(), "blåbær ☃".to_string()];
            let list = vec![MetadataValue::OrderedList(items)];
            let matches = vec![MetadataValue::Scalar("true".to_string())];
            assert_eq!(
                keywords_by_the_oracle(oracle, &photo),
                [list.clone(), list, matches],
                "{profile}"
            );
        }

        // The retained original brings the photo back exactly, and the edit makes the same again.
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
        assert!(std::fs::read(&photo).unwrap() == source, "{profile}: not restored");
        assert_eq!(lab.stage_field(&photo, "tag", "one; blåbær ☃").staged.len(), 1);
        committed(&lab.write().files[0].1);
        assert!(std::fs::read(&photo).unwrap() == written, "{profile}: another result");

        // Removing all of them leaves neither list, nor the digest; the native writer takes the
        // block out with its last tag. In a photo without IPTC, a removal makes nothing.
        let left = |photo: &Path| {
            let facts = commit::examine(lab.engine.backend(), photo).unwrap();
            assert!(
                facts.snapshot.first(&TagId::new("IPTC", "Keywords")).is_none(),
                "{profile}"
            );
            assert!(
                facts.snapshot.first(&TagId::new("XMP-dc", "Subject")).is_none(),
                "{profile}"
            );
        };
        assert_eq!(lab.stage_field(&photo, "tag", "").staged.len(), 1, "{profile}");
        committed(&lab.write().files[0].1);
        left(&photo);
        let emptied = std::fs::read(&photo).unwrap();
        assert!(kept(&emptied) == kept(&source), "{profile}");
        if common::NATIVE {
            assert!(no_block(&emptied), "{profile}");
        }
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
        assert!(std::fs::read(&photo).unwrap() == written, "{profile}: not restored");
    }

    let photo = lab.photo("removal.jpg", vec![xmp(&["a"])]);
    assert_eq!(lab.stage_field(&photo, "tag", "").staged.len(), 1);
    committed(&lab.write().files[0].1);
    assert!(no_block(&std::fs::read(&photo).unwrap()));
}

#[test]
fn the_mwg_read_rule_is_what_exiftools_mwg_module_reads() {
    // The same eight situations as the unit test of the rule, read by the real module in a
    // process of its own and by FastTagger.
    let Some(oracle) = common::oracle_for("what its MWG module reads") else {
        return;
    };
    let lab = Lab::new();
    let supervisor = oracle.supervisor();
    let run = |args: Vec<String>| supervisor.run(Lane::Prepare, Priority::Verification, args).unwrap();
    let path = |name: &str| lab.photos().join(name).to_str().unwrap().to_string();
    lab.photo("none.jpg", vec![]);
    lab.photo("x.jpg", vec![xmp(&["x1", "x2"])]);
    lab.photo("i.jpg", vec![iptc(&["i1", "i2"])]);
    lab.photo("xi.jpg", vec![xmp(&["x1", "x2"]), iptc(&["i1", "i2"])]);
    for base in ["i", "xi"] {
        run(vec![
            "-Photoshop:IPTCDigest=new".into(),
            "-o".into(),
            path(&format!("{base}-match.jpg")),
            path(&format!("{base}.jpg")),
        ]);
        run(vec![
            "-IPTC:Keywords=i9".into(),
            "-o".into(),
            path(&format!("{base}-stale.jpg")),
            path(&format!("{base}-match.jpg")),
        ]);
    }
    for name in ["none", "x", "i", "i-match", "i-stale", "xi", "xi-match", "xi-stale"] {
        let file = path(&format!("{name}.jpg"));
        let response = run(vec![
            "-use".into(),
            "MWG".into(),
            "-j".into(),
            "-struct".into(),
            "-api".into(),
            "StructFormat=JSONQ".into(),
            "-MWG:Keywords".into(),
            file.clone(),
        ]);
        let json: serde_json::Value = serde_json::from_slice(&response.stdout).unwrap();
        let theirs: Vec<String> = match &json[0]["Keywords"] {
            serde_json::Value::Array(items) => items.iter().map(|i| i.as_str().unwrap().to_string()).collect(),
            serde_json::Value::String(one) => vec![one.clone()],
            _ => Vec::new(),
        };
        let ours = lab.keywords(Path::new(&file));
        let theirs_shown: String = theirs
            .iter()
            .map(|k| format!("{k}; "))
            .collect::<String>()
            .trim_end()
            .to_string();
        assert_eq!(ours, theirs_shown, "{name}");
    }
}
