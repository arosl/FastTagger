//! Tests on the private corpus of real user files (SPEC.md §17.8).
//!
//! All corpus scenarios run inside one test, in order, so that the file hashes can be checked
//! before the first and again after the last. Without `FASTTAGGER_CORPUS` the test prints
//! `CORPUS NOT_RUN` and does nothing: that is not a pass of anything that needs the corpus.
//!
//! Output names fixture IDs and hashes only.

mod common;

use common::corpus::{Availability, Corpus};
use common::oracle::{self, Oracle};
use fasttagger_core::thumbs;

/// A scenario and its name. It panics when it fails, and it returns why it could not run here,
/// if so: that is not a pass.
type Scenario = (&'static str, fn(&Corpus) -> Option<String>);

const SCENARIOS: &[Scenario] = &[
    (
        "the corpus has the three photo sets and the keyword lists",
        sets_are_complete,
    ),
    (
        "no tracked file of the main repository is a corpus file or holds an excerpt of a keyword list",
        nothing_private_is_tracked,
    ),
    (
        "disposable copies are listed by the folder indexer",
        copies_are_browsable,
    ),
    (
        "every real photo is written and verified, or refused with its reason and left untouched",
        real_photos_are_written_or_refused,
    ),
    (
        "the same edit by the oracle moves everything that ours moves, on every real photo",
        the_oracle_keeps_no_more_than_ours,
    ),
    (
        "every corpus photo passes the identity check of the native JPEG container",
        photos_pass_the_identity_check,
    ),
    (
        "every real keyword list is compiled, and its expansion is deterministic",
        real_keyword_lists_compile,
    ),
    (
        "the settings exports of the FPT runs are imported, and the imported Title field and abbreviation work as in FPT",
        settings_exports_are_imported,
    ),
    (
        "every keyword golden of FPT is read and chosen as FPT did, but for the named differences",
        the_keyword_goldens_of_fpt,
    ),
    (
        "every step of the FPT runs, done in FastTagger, leaves the tags that FPT left, but for the named rules, or is refused",
        the_steps_of_fpt_are_repeated,
    ),
    (
        "a write that failed in FPT, and FPT's writes of PNGs and HEICs, done in FastTagger as their rows say",
        the_failed_and_other_format_steps_of_fpt,
    ),
    ("FPT's rotations are done in FastTagger as in FPT", the_rotations_of_fpt),
];

/// The settings exports of the FPT 4.3 reference runs: the run, and the SHA-256 of its export.
/// Run J's is the users' settings: a new installation with one keyword list of their own.
const EXPORTS: [(&str, &str); 4] = [
    (
        "fpt43-runA",
        "d8dfefb5efdb6e9a9f72350cce2659f129c44b0372f5bcc361532f55f8512610",
    ),
    (
        "fpt43-runB",
        "a2939258429f86ee529b4a51fa0cbe851ced5089ecf5f58ad520e354782ac4f6",
    ),
    (
        "fpt43-runC",
        "88768f44e2fc213d8b8647588b06464a0419930b6dfc2ff4ca230c3fae377eae",
    ),
    (
        USERS_SETTINGS,
        "63eeede71be5e17ba55d6d4a6398249d7681fc587100bb0968ecf16cab3c65b0",
    ),
];

/// The run whose export is the users' settings, and the corpus fixture of its keyword list.
const USERS_SETTINGS: &str = "fpt43-runJ";
const USERS_LIST: &str = "fpt43-runJ-keywords";

/// The same of the runs D and E. Run E began with the settings of run D.
const EXPORT_OF_D_AND_E: &str = "34e9c1b052888fafe489feb0ee8b0fa822f355b2358ffe207d6ccd7a5bdaa3e3";

/// The SHA-256 of the description of the reference runs.
const RUNS: &str = "61acf20b688c78266c3ed7d1088213e911a65bd6071d08f7c02c8fc94e96e74e";

/// A difference of FastTagger's keyword compiler or chooser from the goldens of FPT.
struct GoldenDifference {
    /// The rows of the classification record (SPEC.md §3.1) that decide it.
    rows: &'static [&'static str],
    why: &'static str,
    /// The goldens whose tree differs, and those whose chosen values differ: the ends of their IDs.
    tree: &'static [&'static str],
    values: &'static [&'static str],
}

/// The differences from the keyword goldens that are allowed (SPEC.md §7.1).
const GOLDEN_DIFFERENCES: &[GoldenDifference] = &[
    GoldenDifference {
        rows: &["A9"],
        why: "FPT reads a file up to a line that is indented too far; FastTagger reads on, with a note",
        tree: &["f1-07", "f1-08", "f1-10", "f4-10"],
        values: &[],
    },
    GoldenDifference {
        rows: &["A12"],
        why: "FPT keeps a byte-order mark and reads everything as UTF-8; FastTagger reads the file's encoding",
        tree: &["f1-15"],
        values: &["f1-15"],
    },
    GoldenDifference {
        rows: &["A13", "A20", "A21"],
        why: "FPT splits a name at | and ;, writes a tab, and drops quotation marks; FastTagger refuses the first three and keeps the marks",
        tree: &[
            "f1-11", "f1-12", "f3-16", "f4-01", "f4-02", "f4-03", "f4-04", "f4-05", "f4-14",
        ],
        values: &["f1-11", "f1-12", "f4-01", "f4-02", "f4-03", "f4-04", "f4-05", "f4-14"],
    },
    GoldenDifference {
        rows: &["A16"],
        why: "FPT shows the same path twice as two entries; FastTagger merges them, so one click is for both",
        tree: &["f1-13", "f1-14", "f3-12", "f3-13", "f3-14", "f4-06"],
        values: &["f1-13", "f1-14", "f3-12", "f3-13"],
    },
    GoldenDifference {
        rows: &["A18", "A22"],
        why: "FPT has synonyms anywhere and a box for a category; FastTagger reports the first, and a category has no box",
        tree: &["f1-16", "f5-01", "f5-02", "f5-03", "f5-04", "f5-05", "f5-06", "f5-07"],
        values: &["f1-16", "f2-13", "f2-14", "f2-15", "f5-01", "f5-02", "f5-06", "f5-07"],
    },
    GoldenDifference {
        rows: &["B6", "B7", "B12"],
        why: "FPT leaves parents that are not ticked out of a path, and writes synonyms of ticked keywords only, behind the branch",
        tree: &[],
        values: &[
            "f2-01", "f2-03", "f2-04", "f2-06", "f2-07", "f2-08", "f2-09", "f2-11", "f2-16", "f3-05", "f3-14", "f4-06",
            "f5-04", "f5-05",
        ],
    },
    GoldenDifference {
        rows: &["B14", "B15", "B16"],
        why: "FPT writes the whole field again from its ticks; in FastTagger only what was touched changes",
        tree: &[],
        values: &[
            "f3-01", "f3-02", "f3-03", "f3-04", "f3-07", "f3-08", "f3-09", "f3-10", "f3-15", "f3-16",
        ],
    },
];

#[test]
fn corpus_suite() {
    let corpus = match common::corpus::open() {
        Availability::NotRun(reason) => {
            common::report(&format!("CORPUS NOT_RUN: {reason}"));
            return;
        }
        Availability::Ready(corpus) => corpus,
    };
    let mut failed = Vec::new();
    let mut not_run = 0;
    for (name, scenario) in SCENARIOS {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scenario(&corpus)));
        let word = match &outcome {
            Ok(None) => "ok".to_string(),
            Ok(Some(why)) => format!("NOT_RUN ({why})"),
            Err(_) => "FAILED".to_string(),
        };
        common::report(&format!("CORPUS SCENARIO {word}: {name}"));
        match outcome {
            Ok(None) => {}
            Ok(Some(_)) => not_run += 1,
            Err(_) => failed.push(*name),
        }
    }
    // No scenario may have touched an original (SPEC.md §17.8).
    corpus.verify_files("after the suite").unwrap();
    common::report(&format!(
        "CORPUS RUN: commit {} manifest {} fixtures {} scenarios {} failed {} not run {not_run}",
        corpus.commit,
        corpus.manifest_sha256,
        corpus.fixtures.len(),
        SCENARIOS.len(),
        failed.len()
    ));
    assert!(failed.is_empty(), "corpus scenarios failed: {failed:?}");
}

fn sets_are_complete(corpus: &Corpus) -> Option<String> {
    assert_eq!(corpus.in_folder("user/photos").len(), 10);
    assert_eq!(corpus.in_folder("user/photos-untagged").len(), 10);
    assert_eq!(corpus.in_folder("user/photos-no-iptc").len(), 10);
    assert!(!corpus.in_folder("user/keyword-lists").is_empty());
    assert!(!corpus.in_folder("user/keyword-lists/history").is_empty());
    for derived in corpus
        .in_folder("user/photos-untagged")
        .into_iter()
        .chain(corpus.in_folder("user/photos-no-iptc"))
    {
        let origin = derived
            .derived_from
            .as_deref()
            .expect("a derived photo names its origin");
        assert!(
            corpus.by_id(origin).is_some(),
            "{} names an origin that the corpus does not have",
            derived.id
        );
        assert!(
            derived.image_data_sha256.is_some(),
            "{} records its image-data hash",
            derived.id
        );
    }
    None
}

fn copies_are_browsable(corpus: &Corpus) -> Option<String> {
    let dir = tempfile::tempdir().unwrap();
    for fixture in corpus.in_folder("user/photos") {
        corpus.disposable_copy(fixture, dir.path()).unwrap();
    }
    let listing = thumbs::list_folder(dir.path()).unwrap();
    assert_eq!(listing.entries.len(), 10);
    assert!(
        listing
            .entries
            .iter()
            .all(|e| e.browse_only.is_none() && !e.sidecar_hint)
    );
    None
}

/// SPEC.md §17.5 "public artifacts are checked to contain no private user files": no tracked file has the
/// content of a corpus file, and no tracked text holds three consecutive lines of a keyword list.
fn nothing_private_is_tracked(corpus: &Corpus) -> Option<String> {
    let root = common::repository_root();
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output();
    let Ok(listed) = listed else {
        // A test machine without git (the Windows run): what is tracked cannot be asked there.
        // The development machine checks it at the same revision.
        return Some("git is not installed here, so the tracked files are not known".to_string());
    };
    assert!(listed.status.success(), "the main repository is a git checkout");
    let tracked: Vec<String> = listed
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();

    let hashes: std::collections::HashSet<&str> = corpus.fixtures.iter().map(|f| f.sha256.as_str()).collect();
    let mut excerpts = std::collections::HashSet::new();
    let lists = corpus
        .in_folder("user/keyword-lists")
        .into_iter()
        .chain(corpus.in_folder("user/keyword-lists/history"));
    for list in lists {
        let text = String::from_utf8_lossy(&corpus.read(list).unwrap()).into_owned();
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for window in lines.windows(3) {
            // Three short generic words in a row are not evidence of a copy.
            if window.iter().map(|l| l.len()).sum::<usize>() >= 24 {
                excerpts.insert(window.join("\n"));
            }
        }
    }

    for path in &tracked {
        let file = root.join(path);
        let Ok(bytes) = std::fs::read(&file) else { continue };
        let (sha256, _) = fasttagger_core::fsops::sha256_file(&file).unwrap();
        assert!(
            !hashes.contains(sha256.as_str()),
            "the tracked file {path} is a corpus file"
        );
        let Ok(text) = String::from_utf8(bytes) else { continue };
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        for window in lines.windows(3) {
            assert!(
                !excerpts.contains(&window.join("\n")),
                "the tracked file {path} holds an excerpt of a keyword list"
            );
        }
    }
    None
}

/// SPEC.md §10.4 "Identity check first" on real files, FPT-edited ones among them: every photo of the
/// corpus, encoded again without a change, gives its bytes back.
fn photos_pass_the_identity_check(corpus: &Corpus) -> Option<String> {
    use fasttagger_core::native::{Container, Edits};
    let dir = tempfile::tempdir().unwrap();
    let mut photos = 0;
    for fixture in &corpus.fixtures {
        let copy = corpus.disposable_copy(fixture, dir.path()).unwrap();
        let bytes = std::fs::read(copy).unwrap();
        if !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            continue;
        }
        photos += 1;
        let container = match Container::parse(&bytes) {
            Ok(container) => container,
            Err(refusal) => {
                unreachable!("{}: refused: {}", fixture.id, refusal.message)
            }
        };
        assert!(
            container.with(&Edits::default()).unwrap() == bytes,
            "{}: not the same bytes",
            fixture.id
        );
    }
    common::report(&format!(
        "CORPUS IDENTITY: {photos} of {photos} photos come out byte for byte"
    ));
    assert!(photos >= 30, "the corpus has its three photo sets");
    None
}

/// SPEC.md §7, §17.1 on real lists: every keyword list of the corpus, the history included, is
/// parsed and built into a library, alone and all together. Only counts are printed.
fn real_keyword_lists_compile(corpus: &Corpus) -> Option<String> {
    use fasttagger_core::keywords::{self, Library, Options};
    let lists: Vec<_> = corpus
        .in_folder("user/keyword-lists")
        .into_iter()
        .chain(corpus.in_folder("user/keyword-lists/history"))
        .collect();
    let all = Options {
        parents: true,
        categories: true,
        synonyms: true,
    };
    let (mut lines, mut errors, mut notes, mut deepest) = (0, 0, 0, 0);
    let mut parsed = Vec::new();
    for list in &lists {
        // The fixture ID stands for the file's name: no private name leaves the corpus.
        let file = keywords::parse(&list.id, &corpus.read(list).unwrap());
        assert!(!file.lines.is_empty(), "{}: no keyword was read", list.id);
        lines += file.lines.len();
        errors += file.diagnostics.iter().filter(|d| d.error).count();
        notes += file.diagnostics.iter().filter(|d| !d.error).count();
        let library = Library::build(std::slice::from_ref(&file));
        deepest = library
            .nodes
            .iter()
            .map(|node| node.depth)
            .max()
            .unwrap_or(0)
            .max(deepest);
        // Everything that can be chosen expands, twice the same, to values that can be written.
        let chosen: Vec<usize> = (0..library.nodes.len())
            .filter(|node| library.can_choose(*node))
            .collect();
        let once = keywords::expand(&library, &chosen, all);
        assert!(
            once == keywords::expand(&library, &chosen, all),
            "{}: not deterministic",
            list.id
        );
        assert!(
            once.flat.iter().all(|value| !value.contains(['|', ';', '\n'])),
            "{}",
            list.id
        );
        assert_eq!(
            keywords::flatten(&once.hierarchical).len(),
            once.flat.len(),
            "{}",
            list.id
        );
        parsed.push(file);
    }
    // All of them as one library: the same entry in several files is one entry.
    let together = Library::build(&parsed);
    assert!(together.nodes.len() <= lines);
    assert!(
        together == Library::build(&parsed),
        "the merged library is not deterministic"
    );
    common::report(&format!(
        "CORPUS KEYWORDS: {} lists, {lines} lines, {errors} located errors, {notes} notes, deepest level {deepest}, {} entries when merged",
        lists.len(),
        together.nodes.len()
    ));
    None
}

/// What the inspector says the data after the end of a photo's image is: kinds and lengths,
/// nothing of the content.
fn trailing_data(structure: &fasttagger_core::jpeg::JpegStructure) -> String {
    use fasttagger_core::jpeg::TrailerKind;
    if structure.trailer.is_empty() {
        return "no data after the end of the image".to_string();
    }
    let listed = |index: usize| structure.mpf.iter().any(|entry| entry.item == Some(index));
    let parts: Vec<String> = structure
        .trailer
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let kind = match item.kind {
                TrailerKind::Image if listed(index) => "an image that the index (MPF) lists",
                TrailerKind::Image => "an image that no index lists",
                TrailerKind::SamsungTrailer => "a Samsung trailer",
                TrailerKind::Unknown => "data that is not recognised",
            };
            format!("{kind}, {} bytes", item.length)
        })
        .collect();
    format!("after the end of the image: {}", parts.join("; "))
}

/// SPEC.md §6.1: what ExifTool writes, FastTagger writes where its result is no more harmful. On a
/// disposable copy of each photo, the same edit by the oracle moves everything that ours moves, and
/// keeps every segment and the data after the image as ours does.
fn the_oracle_keeps_no_more_than_ours(corpus: &Corpus) -> Option<String> {
    use common::{Rest, prepared_by};
    use fasttagger_core::native::NativeBackend;
    let oracle = match oracle::find() {
        Oracle::NotRun(reason) => return Some(reason),
        Oracle::Ready(oracle) => oracle,
    };
    let lab = common::Lab::new();
    let fields = lab.engine.fields().to_vec();
    let (mut compared, mut refused) = (0, 0);
    let sets = ["user/photos", "user/photos-untagged", "user/photos-no-iptc"];
    for fixture in sets.iter().flat_map(|set| corpus.in_folder(set)) {
        let dir = lab.photos().join(&fixture.id);
        std::fs::create_dir(&dir).unwrap();
        let bytes = corpus.read(fixture).unwrap();
        let Some(ours) = prepared_by(&NativeBackend, &NativeBackend, &fields, &dir, "ours", &bytes) else {
            refused += 1;
            continue;
        };
        let theirs = prepared_by(&oracle, &NativeBackend, &fields, &dir, "theirs", &bytes).expect("the same plan");
        let (ours, theirs) = (
            ours.expect("a plan that is accepted is prepared"),
            theirs.expect("the oracle writes it"),
        );
        let mine = Rest::of(&bytes, &ours).expect("ours changes no other segment");
        let other = Rest::of(&bytes, &theirs).expect("the oracle changes no other segment");
        assert_eq!(
            mine.moved_more_than(&other),
            [],
            "{}: what the oracle leaves in its place",
            fixture.id
        );
        assert!(
            mine.trailer == other.trailer,
            "{}: the data after the image",
            fixture.id
        );
        compared += 1;
    }
    common::report(&format!(
        "CORPUS KEEPS: {compared} edits of real photos held against the oracle's, nothing that it leaves in its place moves with ours; {refused} refused by the plan"
    ));
    assert!(compared > 0);
    None
}

/// SPEC.md §17.2 on real files: each photo of the three sets goes through the whole pipeline on
/// a disposable copy. A photo is either committed (then the keyword is there, the retained
/// original is the fixture byte for byte, and the picture decodes to the same pixels) or
/// refused before anything is written (then the copy is the fixture byte for byte). Nothing
/// else is acceptable. The share of editable photos is printed for the Gate E report.
///
/// For a photo with data after the end of its image: a committed write kept that
/// data byte for byte, and every entry of the index of further images leads to the same
/// picture as before (no photo of the corpus has an index that an edit makes lead elsewhere).
///
/// All of that with the oracle too, which was the prototype's backend (SPEC.md §17.2):
/// the share that FastTagger can write is not below the oracle's, and every photo that only one of
/// the two writes is listed with the reason.
fn real_photos_are_written_or_refused(corpus: &Corpus) -> Option<String> {
    let native = write_every_photo(corpus, &common::Lab::new(), "");
    let writes = |outcomes: &[(String, Option<String>)]| outcomes.iter().filter(|(_, why)| why.is_none()).count();
    match oracle::find() {
        Oracle::NotRun(reason) => common::report(&format!("CORPUS WRITE SHARE, both backends NOT_RUN: {reason}")),
        Oracle::Ready(oracle) => {
            let oracle = write_every_photo(corpus, &common::Lab::with_backend(Box::new(oracle)), " oracle");
            let mut one_sided = 0;
            for ((id, oracle), (same, native)) in oracle.iter().zip(&native) {
                assert_eq!(id, same);
                let (only, reason) = match (oracle, native) {
                    (None, Some(reason)) => ("the oracle", reason),
                    (Some(reason), None) => ("the native backend", reason),
                    _ => continue,
                };
                one_sided += 1;
                common::report(&format!(
                    "CORPUS WRITE {id}: only {only} writes it; the other refuses it: {reason}"
                ));
            }
            common::report(&format!(
                "CORPUS WRITE SHARE, both backends: oracle {} of {}, native {} of {}, {one_sided} photos that only one of them writes",
                writes(&oracle),
                oracle.len(),
                writes(&native),
                native.len()
            ));
            assert!(
                writes(&native) >= writes(&oracle),
                "the native backend writes fewer photos"
            );
        }
    }

    // The share that the gate file reports for this corpus is the share that was just measured.
    let share = format!("{} of {}", writes(&native), native.len());
    let dev = common::dev_folder("the share of the corpus that the gate file reports")?;
    let gates: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dev.join("acceptance").join("gates.json")).unwrap()).unwrap();
    let recorded = &gates["corpus"];
    assert_eq!(
        recorded["commit"], corpus.commit,
        "the gate record reports another corpus"
    );
    for reported in [
        &recorded["real_photos_safely_editable"],
        &gates["gates"]["E"]["reported"]["real_user_jpegs_safely_editable"],
    ] {
        assert!(
            reported.as_str().is_some_and(|text| text.starts_with(&share)),
            "the gate record reports {reported}, the corpus run gives {share}"
        );
    }
    None
}

/// Writes a keyword into a copy of every photo of the three sets, in this lab, and checks what
/// became of it. Returns the fixture IDs, each with the reason if it was refused. `who` is said in
/// the lines of the log.
fn write_every_photo(corpus: &Corpus, lab: &common::Lab, who: &str) -> Vec<(String, Option<String>)> {
    use fasttagger_core::commit::FileOutcome;
    use fasttagger_core::fsops::sha256_file;
    use fasttagger_core::jpeg;
    let keyword = "FastTagger corpus test";
    let mut outcomes: Vec<(String, Option<String>)> = Vec::new();
    let mut committed = 0;
    let mut refused = 0;
    let (mut trailing_written, mut trailing_refused) = (0, 0);
    let sets = ["user/photos", "user/photos-untagged", "user/photos-no-iptc"];
    for fixture in sets.iter().flat_map(|set| corpus.in_folder(set)) {
        let photo = corpus.disposable_copy(fixture, &lab.photos()).unwrap();
        let before = jpeg::inspect(&corpus.read(fixture).unwrap());
        let read_only = lab.engine.view(&photo).unwrap().read_only;
        let staged = lab.stage(&photo, &format!("+++{keyword}"));
        assert_eq!(staged.staged.len(), 1, "{}: the edit is staged", fixture.id);
        assert_eq!(
            sha256_file(&photo).unwrap().0,
            fixture.sha256,
            "{}: staging changed the copy",
            fixture.id
        );
        let mut report = lab.write();
        let outcome = report.files.remove(0).1;
        match &outcome {
            FileOutcome::Committed { backup_id, .. } => {
                committed += 1;
                assert!(
                    read_only.is_none(),
                    "{}: a photo the panel calls read-only was written",
                    fixture.id
                );
                let backup = lab.engine.store().backup(backup_id).unwrap().unwrap();
                assert_eq!(
                    sha256_file(std::path::Path::new(&backup.backup_path)).unwrap().0,
                    fixture.sha256,
                    "{}",
                    fixture.id
                );
                assert!(
                    lab.keywords(&photo).contains(keyword),
                    "{}: the keyword is not there",
                    fixture.id
                );
                let original = corpus.read(fixture).unwrap();
                let now = std::fs::read(&photo).unwrap();
                let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().ok();
                assert!(
                    pixels(&original).is_some() && pixels(&now) == pixels(&original),
                    "{}: the picture changed",
                    fixture.id
                );
                let mut kept = String::new();
                if before.trailer_length > 0 {
                    trailing_written += 1;
                    let after = jpeg::inspect(&now);
                    let tail = |bytes: &[u8], s: &jpeg::JpegStructure| {
                        let start = bytes.len() - s.trailer_length as usize;
                        bytes.get(start..).unwrap_or(&[]).to_vec()
                    };
                    assert!(
                        tail(&now, &after) == tail(&original, &before),
                        "{}: the data after the end of the image changed",
                        fixture.id
                    );
                    assert_ne!(
                        now.len() - after.trailer_length as usize,
                        original.len() - before.trailer_length as usize,
                        "{}: the data after the end of the image moved",
                        fixture.id
                    );
                    // The index is followed in the written file, as a reader of it does.
                    let found = common::listed_images(&now);
                    assert!(
                        found == common::listed_images(&original),
                        "{}: the index of further images leads elsewhere after the write",
                        fixture.id
                    );
                    assert!(
                        found.iter().all(|image| pixels(image).is_some()),
                        "{}: a further image does not decode",
                        fixture.id
                    );
                    assert!(
                        after.trailer == before.trailer && after.mpf == before.mpf && after.refusal().is_none(),
                        "{}: the structure after the image is read differently after the write",
                        fixture.id
                    );
                    let through_the_index = match found.len() {
                        0 => String::new(),
                        n => format!(", and the index leads to the same {n} image(s) after the write"),
                    };
                    kept = format!(" ({}; kept byte for byte{through_the_index})", trailing_data(&before));
                }
                common::report(&format!("CORPUS WRITE{who} {}: committed{kept}", fixture.id));
                outcomes.push((fixture.id.clone(), None));
            }
            FileOutcome::Refused(refusal) => {
                refused += 1;
                outcomes.push((fixture.id.clone(), Some(refusal.message.clone())));
                assert_eq!(
                    sha256_file(&photo).unwrap().0,
                    fixture.sha256,
                    "{}: a refused photo changed",
                    fixture.id
                );
                // A refusal's text names structures and tags, never a value or a file name.
                common::report(&format!(
                    "CORPUS WRITE{who} {}: refused ({:?}) {}",
                    fixture.id, refusal.code, refusal.message
                ));
                trailing_refused += usize::from(before.trailer_length > 0);
            }
            other => {
                // The outcome's text may name the copy's path; only its kind is printed.
                let kind = format!("{other:?}");
                unreachable!(
                    "{}: neither committed nor refused: {}",
                    fixture.id,
                    kind.split(['(', '{']).next().unwrap_or("")
                );
            }
        }
        let leftover: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
        lab.engine.discard(&leftover).unwrap();
    }
    common::report(&format!(
        "CORPUS WRITE SHARE{who}: {committed} of {} real photos are safely editable, {refused} are read-only",
        committed + refused
    ));
    common::report(&format!(
        "CORPUS WRITE SHARE WITH DATA AFTER THE IMAGE{who}: {trailing_written} of {} such photos are safely editable, {trailing_refused} are read-only",
        trailing_written + trailing_refused
    ));
    assert!(committed > 0, "no real photo could be edited");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    outcomes
}

/// SPEC.md §3.10: what FPT 4.3 exported is imported with FPT's labels, tags, sizes and
/// database flags, in place of the default fields; and FPT's recorded steps with the Title field
/// and with the abbreviation give the same value with what was imported.
fn settings_exports_are_imported(corpus: &Corpus) -> Option<String> {
    use fasttagger_core::commit::{FileOutcome, Reading};
    use fasttagger_core::import::{self, ImportChoice};
    use fasttagger_core::model::TagId;
    let runs: toml::Value =
        toml::from_str(&String::from_utf8(corpus.run_file(RUNS).unwrap()).unwrap()).expect("the runs are described");
    let dir = tempfile::tempdir().unwrap();
    for (run, sha256) in EXPORTS {
        let export = dir.path().join(format!("{run}.xml"));
        std::fs::write(&export, corpus.run_file(sha256).unwrap()).unwrap();
        let preview = import::preview(&export, None).unwrap();
        assert_eq!(preview.sha256, sha256, "{run}");
        let counts = [
            preview.fields.len(),
            preview.pairs.len(),
            preview.keyword_files.len(),
            preview.abbreviations.len(),
        ];
        let expected = match run {
            "fpt43-runA" => [6, 0, 0, 0],
            USERS_SETTINGS => [6, 0, 1, 0],
            "fpt43-runB" => [7, 1, 1, 0],
            _ => [7, 1, 1, 1],
        };
        assert_eq!(counts, expected, "{run}: what the export holds");
        // The rest is the comment, kept and not used, and the nine settings of the slideshow, which
        // FastTagger can all take.
        assert_eq!(preview.other_entries().len(), 1, "{run}");
        let slideshow: usize = preview.slideshow.iter().map(|setting| setting.keys.len()).sum();
        assert_eq!(slideshow, 9, "{run}");
        assert!(
            preview.slideshow.iter().all(|setting| setting.value.is_some()),
            "{run}: FPT's slideshow settings are values that FastTagger takes"
        );
        assert!(
            preview.keyword_files.iter().all(|list| list.active == Some(true)),
            "{run}"
        );
        // A list that is not there is the only problem that the exports of the runs may have.
        let missing = preview.keyword_files.iter().filter(|list| !list.found).count();
        assert_eq!(preview.problems.len(), missing, "{run}");
        if run == "fpt43-runA" || run == USERS_SETTINGS {
            // What was seen in FPT's own settings window is what the export is read as: the six
            // fields of a new installation in their order (VERIFIED_FPT, SPEC.md §3.1), in the users' too.
            let seen: Vec<&str> = runs["first_start"]["fields_of_a_new_installation"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(toml::Value::as_str)
                .collect();
            let read: Vec<String> = preview
                .fields
                .iter()
                .map(|field| format!("{} = {}", field.label, field.tags.join(", ")))
                .collect();
            assert!(read == seen, "{run}: the fields differ from those seen in FPT");
            assert!(
                preview
                    .fields
                    .iter()
                    .all(|field| field.size.is_empty() && field.in_db == Some(true)),
                "{run}: FPT showed an empty size and a ticked database box for every field"
            );
        }

        // Everything is imported in place of the defaults, with FPT's size and flag kept.
        let mut lab = common::Lab::new();
        let choice = ImportChoice {
            fields: preview
                .fields
                .iter()
                .map(|field| (field.key.clone(), field.label.clone()))
                .collect(),
            replace_fields: true,
            abbreviations: preview.abbreviations.iter().map(|one| one.key.clone()).collect(),
            ..ImportChoice::default()
        };
        let shown = import::changes(&lab.engine, &preview, &choice).unwrap();
        let report = import::apply(&mut lab.engine, &preview, &choice).unwrap();
        assert!(
            shown.compared == report.compared,
            "{run}: what was shown is what was done"
        );
        let lab = lab.restart();
        assert_eq!(lab.engine.fields().len(), preview.fields.len(), "{run}");
        for (field, candidate) in lab.engine.fields().iter().zip(&preview.fields) {
            assert!(
                field.label == candidate.label
                    && field.tags == candidate.tags
                    && field.legacy_size.as_ref() == Some(&candidate.size)
                    && field.legacy_db == candidate.in_db
                    && field.writable().is_ok() == candidate.read_only.is_empty(),
                "{run}: an imported field is not FPT's"
            );
        }
        // The pair is in use where a field has its flat tag: not in run C, whose keyword field
        // has two other tags.
        let pairs = lab
            .engine
            .fields()
            .iter()
            .filter(|field| field.flat_field.is_some())
            .count();
        assert_eq!(pairs, usize::from(run == "fpt43-runB"), "{run}");
        let of_every_kind: usize = counts.iter().sum::<usize>() + preview.slideshow.len();
        assert_eq!(report.compared.len(), of_every_kind, "{run}");
        let kept = preview.entries.len() - preview.fields.len() - preview.abbreviations.len() - pairs;
        assert_eq!(report.inactive.len(), kept, "{run}: nothing is lost");
        let writable = preview.fields.iter().filter(|field| field.read_only.is_empty()).count();
        common::report(&format!(
            "CORPUS IMPORT {run} ({sha256}): {} fields ({writable} writable), {pairs} pair(s) in use, {} abbreviation(s)",
            preview.fields.len(),
            preview.abbreviations.len()
        ));
        // FPT's steps with the Title field of a new installation, whose tag names the family 0
        // group only, and with the abbreviation: the same typed text on the same photos.
        let (of_steps, count, what) = match run {
            "fpt43-runA" => ("fpt43-A2-", 6, "TITLE"),
            "fpt43-runC" => ("fpt43-C5-", 2, "ABBREVIATION"),
            _ => continue,
        };
        if run == "fpt43-runA" {
            assert_eq!(writable, 4, "{run}: XMP:Title is writable too");
        } else {
            assert!(lab.engine.settings().use_abbreviations);
        }
        let steps: Vec<&toml::Value> = runs["fixture"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|step| step["id"].as_str().is_some_and(|id| id.starts_with(of_steps)))
            .collect();
        assert_eq!(steps.len(), count, "{run}: the recorded steps");
        for step in steps {
            let text = |name: &str| step[name].as_str().unwrap();
            let id = text("id");
            let before = text("source_sha256");
            let before = corpus.fixtures.iter().find(|fixture| fixture.sha256 == before).unwrap();
            let after = corpus.by_id(id).unwrap();
            let (_, typed) = text("user_input").split_once('"').unwrap();
            let (typed, _) = typed.rsplit_once('"').unwrap();
            let labelled = |field: &&fasttagger_core::plan::FieldDefinition| field.label == text("field");
            let field = lab.engine.fields().iter().find(labelled).unwrap().id.clone();
            let photo = corpus.disposable_copy(before, &lab.photos()).unwrap();
            let of_fpt = corpus.disposable_copy(after, &lab.photos()).unwrap();
            let staged = lab.stage_field(&photo, &field, typed);
            assert_eq!(staged.staged.len(), 1, "{id}: {}", staged.not_staged.len());
            let outcome = lab.write().files.remove(0).1;
            assert!(
                matches!(outcome, FileOutcome::Committed { .. }),
                "{id}: the edit was not written"
            );
            assert!(
                lab.field(&photo, &field) == lab.field(&of_fpt, &field),
                "{id}: the step gives another value than in FPT"
            );
            if run == "fpt43-runA" {
                // The value is where FPT's write put it: XMP-dc:Title, and no other title of XMP.
                let titles = |photo: &std::path::Path| -> Vec<_> {
                    let all = lab.engine.backend().read(&Reading::of(photo).unwrap());
                    let mut titles: Vec<_> = all.unwrap().occurrences;
                    titles.retain(|o| o.family0 == "XMP" && o.tag.name.starts_with("Title"));
                    titles.into_iter().map(|o| (o.tag, o.value)).collect()
                };
                let (ours, of_fpt) = (titles(&photo), titles(&of_fpt));
                assert!(ours == of_fpt, "{id}: the titles of XMP are not those of FPT");
                assert!(
                    matches!(&ours[..], [(tag, _)] if *tag == TagId::new("XMP-dc", "Title")),
                    "{id}: FPT wrote another tag than XMP-dc:Title"
                );
            }
            assert!(
                lab.field(&photo, &field) != lab.field(&corpus.disposable_copy(before, dir.path()).unwrap(), &field),
                "{id}: the step changes the value"
            );
            common::report(&format!("CORPUS {what} {id}: the value that FPT wrote"));
        }
    }
    the_users_list_is_imported(corpus, &runs);
    None
}

/// SPEC.md §3.10: the users' settings bring their keyword list along. FPT's export names
/// the list by the full path it had on the machine of the export; on the users' machines that is
/// where their list is. Here the list is put in a folder of the test, and the export's path is
/// moved there, and nothing else of the export: the list is found at that path, imported as active,
/// and compiled.
fn the_users_list_is_imported(corpus: &Corpus, runs: &toml::Value) {
    use fasttagger_core::engine::LibraryState;
    use fasttagger_core::import::{self, ImportChoice};
    use fasttagger_core::keywords::{self, Library};
    let run = runs["run"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["id"].as_str() == Some(USERS_SETTINGS))
        .expect("the run of the users' settings is described");
    let text = |name: &str| run[name].as_str().unwrap();
    let (_, sha256) = EXPORTS.iter().find(|(id, _)| *id == USERS_SETTINGS).unwrap();
    assert_eq!(text("export_sha256"), *sha256);
    let list = corpus.by_id(USERS_LIST).expect("the users' keyword list is a fixture");
    assert_eq!(text("keyword_list_sha256"), list.sha256);
    let exported = String::from_utf8(corpus.run_file(sha256).unwrap()).unwrap();

    // The export as it is: the one list it names is the path of the run, with the list's own name.
    let recorded = text("keyword_list_path_in_export");
    let dir = tempfile::tempdir().unwrap();
    let as_it_is = dir.path().join("as-it-is").join("settings.xml");
    std::fs::create_dir(as_it_is.parent().unwrap()).unwrap();
    std::fs::write(&as_it_is, &exported).unwrap();
    let preview = import::preview(&as_it_is, None).unwrap();
    let named: Vec<(&str, Option<bool>)> = preview
        .keyword_files
        .iter()
        .map(|file| (file.written.as_str(), file.active))
        .collect();
    assert_eq!(named, [(recorded, Some(true))], "the list that the users' export names");
    assert_eq!(preview.keyword_files[0].found, std::path::Path::new(recorded).is_file());

    // On the users' machine: the list where the export says it is.
    let place = dir.path().join("users-machine");
    std::fs::create_dir(&place).unwrap();
    let copy = corpus.disposable_copy(list, &place).unwrap();
    let path = copy.to_str().unwrap();
    assert!(!path.contains(['&', '<', '>']), "the path is written into XML as it is");
    let written = |path: &str| format!("<entry key=\"2000000.Keypath\">{path}</entry>");
    assert_eq!(exported.matches(&written(recorded)).count(), 1);
    let export = place.join("settings.xml");
    std::fs::write(&export, exported.replace(&written(recorded), &written(path))).unwrap();
    let preview = import::preview(&export, None).unwrap();
    assert!(preview.problems.is_empty(), "{} problem(s)", preview.problems.len());
    assert_eq!(preview.keyword_files.len(), 1);
    let candidate = &preview.keyword_files[0];
    assert!(
        candidate.found && candidate.active == Some(true) && std::path::Path::new(&candidate.path) == copy,
        "the list is found at the path of the export, and it is active"
    );
    assert!(preview.abbreviations.is_empty() && preview.pairs.is_empty());

    // Imported as the user confirms it: the fields in place of the defaults, the list in use.
    let mut lab = common::Lab::new();
    let choice = ImportChoice {
        keyword_files: vec![candidate.path.clone()],
        fields: preview
            .fields
            .iter()
            .map(|field| (field.key.clone(), field.label.clone()))
            .collect(),
        replace_fields: true,
        ..ImportChoice::default()
    };
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    let lab = lab.restart();
    let labels: Vec<&str> = lab.engine.fields().iter().map(|field| field.label.as_str()).collect();
    let of_export: Vec<&str> = preview.fields.iter().map(|field| field.label.as_str()).collect();
    assert_eq!(labels, of_export, "the users' fields in FPT's order");
    let lists: Vec<(String, bool)> = lab
        .engine
        .keyword_files()
        .into_iter()
        .map(|file| (file.path, file.active))
        .collect();
    assert_eq!(
        lists,
        [(candidate.path.clone(), true)],
        "the users' list is the one in use"
    );
    assert!(lab.engine.settings().abbreviations.is_empty(), "no abbreviation");

    // Compiled from where it is: the same library as the list read on its own.
    let view = lab.engine.library();
    assert!(matches!(view.state, LibraryState::Valid), "the users' list is compiled");
    let file = keywords::parse(USERS_LIST, &corpus.read(list).unwrap());
    assert!(
        file.diagnostics.iter().all(|d| !d.error),
        "the users' list has no error"
    );
    let alone = Library::build(std::slice::from_ref(&file));
    assert!(!alone.nodes.is_empty());
    let shape = |library: &Library| -> Vec<(usize, String)> {
        library
            .nodes
            .iter()
            .map(|node| (node.depth, node.text.clone()))
            .collect()
    };
    assert!(
        shape(&view.library) == shape(&alone),
        "the imported list compiles as the list itself"
    );
    common::report(&format!(
        "CORPUS IMPORT {USERS_SETTINGS} ({sha256}): the users' settings: {} fields in FPT's order, 1 keyword list ({}) found at the export's path and compiled ({} entries), 0 abbreviations",
        labels.len(),
        list.id,
        view.library.nodes.len()
    ));
}

/// SPEC.md §7.1, §17.1, §17.8: each keyword golden is a list (or several), what was clicked in
/// FPT's chooser, and the values that FPT wrote. The list is compiled here, and the same boxes are
/// clicked in FastTagger's chooser. The tree and the values are those of FPT, or the golden is in
/// [`GOLDEN_DIFFERENCES`]; a golden that is there and does not differ fails too. Nothing of a list
/// is printed.
fn the_keyword_goldens_of_fpt(corpus: &Corpus) -> Option<String> {
    use fasttagger_core::keywords::{self, Chooser, Kind, Library, Options};
    use std::collections::BTreeSet;
    let runs: toml::Value =
        toml::from_str(&String::from_utf8(corpus.run_file(RUNS).unwrap()).unwrap()).expect("the runs are described");
    let texts = |value: &toml::Value| -> Vec<String> {
        let items = value.as_array().unwrap().iter();
        items.map(|item| item.as_str().unwrap().to_string()).collect()
    };
    let numbers = |value: &toml::Value| -> Vec<usize> {
        let items = value.as_array().unwrap().iter();
        items.map(|item| item.as_integer().unwrap() as usize).collect()
    };
    let goldens = runs["golden"].as_array().unwrap();
    let mut combinations = BTreeSet::new();
    let (mut tree_differs, mut values_differ) = (BTreeSet::new(), BTreeSet::new());
    for golden in goldens {
        let id = golden["id"].as_str().unwrap();
        let end = id.rsplit_once("-f").map(|(_, end)| format!("f{end}")).unwrap();
        let active = golden["lists_active"].as_array().unwrap().iter();
        let hashes = texts(&golden["lists_sha256"]);
        let mut files = Vec::new();
        for ((list, active), sha256) in texts(&golden["lists"]).iter().zip(active).zip(&hashes) {
            let fixture = corpus.by_id(list).expect("the golden's list is a fixture");
            assert_eq!(&fixture.sha256, sha256, "{id}: the list is the one of the golden");
            if active.as_bool() == Some(true) {
                files.push(keywords::parse(list, &corpus.read(fixture).unwrap()));
            }
        }
        let library = Library::build(&files);
        // A file that FPT calls wrong has a located diagnostic here too.
        if let Some(errors) = golden.get("error_shown") {
            for error in texts(errors) {
                let line = error.split_once(": line ").and_then(|(_, rest)| rest.split_once(','));
                let line: usize = line.unwrap().0.parse().unwrap();
                let located = library.diagnostics.iter().any(|d| d.line == line);
                assert!(located, "{id}: FPT's error in line {line} is not found");
            }
        }

        // The tree, as the golden shows it, and the entry of each row.
        let label = |kind: Kind, text: &str| match kind {
            Kind::Category => format!("[{text}]"),
            Kind::Synonym => format!("{{{text}}}"),
            Kind::Keyword => text.to_string(),
        };
        let mut ours = Vec::new();
        for node in library.in_order() {
            let entry = &library.nodes[node];
            ours.push(format!("{}{}", " ".repeat(entry.depth), label(entry.kind, &entry.text)));
            let below = " ".repeat(entry.depth + 1);
            let synonyms = entry.synonyms.iter();
            ours.extend(synonyms.map(|text| format!("{below}{}", label(Kind::Synonym, text))));
        }
        let mut entries: Vec<Option<usize>> = Vec::new();
        if let Some(rows) = golden.get("rows") {
            let rows = texts(rows);
            if rows != ours {
                tree_differs.insert(end.clone());
            }
            let mut above: Vec<Option<usize>> = Vec::new();
            for row in &rows {
                let name = row.trim_start_matches(' ');
                above.truncate(row.len() - name.len());
                let siblings: &[usize] = match above.last() {
                    None => &library.roots,
                    Some(Some(parent)) => &library.nodes[*parent].children,
                    Some(None) => &[],
                };
                let is_row = |n: &&usize| label(library.nodes[**n].kind, &library.nodes[**n].text) == name;
                let entry = siblings.iter().find(is_row).copied();
                above.push(entry);
                entries.push(entry);
            }
        } else {
            // A whole real list: the rows are the lines of the files.
            for (file, parsed) in files.iter().enumerate() {
                for line in &parsed.lines {
                    let is_line = |n: &usize| library.nodes[*n].sources.contains(&(file, line.line));
                    entries.push((0..library.nodes.len()).find(is_line));
                }
            }
        }

        let hierarchical = golden["field"].as_str() == Some("hierarchical");
        let on: BTreeSet<String> = texts(&golden["options"]).into_iter().collect();
        let options = Options {
            parents: on.contains("Include Parent Keywords"),
            categories: on.contains("Include Parent [Categories]"),
            synonyms: on.contains("Include {Synonyms}"),
        };
        let (held, expected) = match hierarchical {
            true => ("held_hierarchical", "expected_hierarchical"),
            false => ("held_flat", "expected_flat"),
        };
        let mut chooser = Chooser::open(&library, &texts(&golden[held]), hierarchical, options);
        // Two rows of FPT can be one entry here (FastTagger joins a path defined twice): it is clicked once.
        let mut clicked = BTreeSet::new();
        for row in numbers(&golden["rows_clicked"]) {
            if let Some(entry) = entries[row].filter(|entry| clicked.insert(*entry)) {
                chooser.toggle(&library, entry);
            }
        }
        if chooser.values(&library) != texts(&golden[expected]) {
            values_differ.insert(end.clone());
        }
        if end.starts_with("f2-0") && numbers(&golden["rows_clicked"]) == [8, 10] {
            combinations.insert((options.parents, options.categories, options.synonyms));
        }
    }
    assert_eq!(combinations.len(), 8, "one golden has all combinations of the options");
    let named = |of: fn(&GoldenDifference) -> &'static [&'static str]| -> BTreeSet<String> {
        let ends = GOLDEN_DIFFERENCES.iter().flat_map(|difference| of(difference).iter());
        ends.map(|end| end.to_string()).collect()
    };
    common::report(&format!(
        "CORPUS KEYWORD GOLDENS: {} goldens; another tree in {}, other values in {}",
        goldens.len(),
        tree_differs.len(),
        values_differ.len()
    ));
    assert_eq!(tree_differs, named(|difference| difference.tree), "the trees");
    assert_eq!(values_differ, named(|difference| difference.values), "the values");
    None
}

/// SPEC.md §3.6 "Tags written", §17.2, Gate E: every recorded write of the FPT 4.3 runs, done in
/// FastTagger on a copy of the photo before it, leaves the photo that FPT left, tag by tag, but for
/// the named rules of `common/fpt.rs`, or is refused, as that file lists with the reason. With the
/// native backend, and with the oracle as the writer; both photos of each pair are read by the
/// oracle.
fn the_steps_of_fpt_are_repeated(corpus: &Corpus) -> Option<String> {
    use common::fpt;
    let oracle = match oracle::find() {
        Oracle::NotRun(reason) => return Some(reason),
        Oracle::Ready(oracle) => oracle,
    };
    let runs: toml::Value =
        toml::from_str(&String::from_utf8(corpus.run_file(RUNS).unwrap()).unwrap()).expect("the runs are described");
    let of_the_lists = EXPORTS.map(|(id, export)| fpt::Run {
        id,
        export,
        list: "kw-cindaq-keywords",
    });
    let of_the_choosers = ["fpt43-runD", "fpt43-runE"].map(|id| fpt::Run {
        id,
        export: EXPORT_OF_D_AND_E,
        list: "fpt-input-chooser-list",
    });
    // Run G began with a new installation, whose fields are those of run A's export.
    let of_a_new_installation = fpt::Run {
        id: "fpt43-runG",
        export: EXPORTS[0].1,
        list: "",
    };
    let compared: Vec<fpt::Run> = of_the_lists
        .into_iter()
        .chain(of_the_choosers)
        .chain([of_a_new_installation])
        .collect();
    let all = runs["fixture"].as_array().unwrap();
    // Every recorded write of the corpus, whatever its run: one of another run is not compared, and
    // fails below. (The other steps are imports of settings: `settings_exports_are_imported`.)
    let recorded: Vec<&str> = all
        .iter()
        .filter(|step| fpt::is_write(step))
        .map(|step| step["id"].as_str().unwrap())
        .collect();
    let of_oracle = || {
        let writer = common::oracle_for("its writes").expect("the oracle is there");
        common::Lab::with_backend(Box::new(writer))
    };
    let writers: [(&str, &dyn Fn() -> common::Lab); 2] = [(fpt::ORACLE, &of_oracle), (fpt::NATIVE, &common::Lab::new)];
    let mut problems = Vec::new();
    for (writer, lab) in writers {
        let (cases, refused) = fpt::cases(corpus, &oracle, &runs, &compared, lab);
        // Each recorded write is there, once: compared, or refused with the reason.
        let of_cases = cases.iter().map(|case| case.id.as_str());
        let done: std::collections::BTreeSet<&str> = of_cases.chain(refused.iter().map(|one| one.id)).collect();
        assert_eq!(done.len(), cases.len() + refused.len(), "each write once");
        let missing: Vec<&&str> = recorded.iter().filter(|id| !done.contains(**id)).collect();
        assert!(missing.is_empty(), "neither compared nor refused: {missing:?}");
        assert_eq!(done.len(), recorded.len());
        assert_eq!(refused.len(), fpt::NOT_COMPARED.len(), "a write that is not recorded");
        for one in &refused {
            common::report(&format!(
                "CORPUS FPT {writer} {}: NOT COMPARABLE ({}): {}",
                one.id,
                one.rows.join(", "),
                one.why
            ));
        }
        let beside_a_sidecar = cases.iter().filter(|case| case.sidecar).count();
        assert_eq!(beside_a_sidecar, 1, "the photo of the runs with a sidecar (D17)");
        problems.extend(fpt::compare(&cases, writer));
        let mut tried = 0;
        for case in &cases {
            let (of_case, missed) = fpt::unnoticed(case);
            tried += of_case;
            problems.extend(missed.into_iter().map(|what| format!("unnoticed: {what}")));
        }
        common::report(&format!(
            "CORPUS FPT {writer} control: {tried} damaged photos, each compared with the photo that FPT left"
        ));
        assert!(tried > 1000, "the control tried something");
    }
    assert!(
        problems.is_empty(),
        "what FastTagger writes is not what FPT wrote: {problems:#?}"
    );
    None
}

/// The fields that run H imported: a file written by hand for FPT's Import Settings.
const FIELDS_OF_RUN_H: &str = "e937c6962cf00d0090060b454e0fc839d7d33c22c258dd2df13628eb77e38e1f";

/// The tags that the fields of runs G and H write, as the oracle reads them.
const TAGS_OF_THE_FIELDS: [(&str, &str); 5] = [
    ("XMP-dc", "Subject"),
    ("XMP-dc", "Title"),
    ("XMP-dc", "Description"),
    ("IPTC", "Keywords"),
    ("IPTC", "Caption-Abstract"),
];

/// SPEC.md §3.6, §17.2, Gate E: the recorded steps of FPT that
/// `the_steps_of_fpt_are_repeated` does not repeat, but rotations, each done in FastTagger as its row
/// of the classification record says.
///
/// - `failed_write`: FPT tried the write, it failed, and the photo stayed as it was. FastTagger
///   refuses the same write of a write-protected copy, and the edit stays pending.
/// - `other_format` (SPEC.md §6.5): the same entry in the same field of run H, on a copy of the PNG or
///   HEIC before, written by FastTagger. The oracle reads the tags of the fields in both photos, and
///   they are the same. Where FPT's write of an IPTC tag to a HEIC failed: FastTagger writes
///   `IPTC:Keywords` there as XMP keywords and `IPTC:Caption-Abstract` as the XMP description
///   (an INTENTIONAL_DIFFERENCE), and refuses another IPTC tag. Where chunks and
///   boxes lie is not compared here: the shadow comparison measures it.
fn the_failed_and_other_format_steps_of_fpt(corpus: &Corpus) -> Option<String> {
    use common::fpt;
    use fasttagger_core::commit::{FileOutcome, MetadataBackend, Reading};
    use fasttagger_core::engine::StageRequest;
    use fasttagger_core::model::{Reason, RefusalCode};
    use std::path::{Path, PathBuf};
    let oracle = match oracle::find() {
        Oracle::NotRun(reason) => return Some(reason),
        Oracle::Ready(oracle) => oracle,
    };
    let runs: toml::Value =
        toml::from_str(&String::from_utf8(corpus.run_file(RUNS).unwrap()).unwrap()).expect("the runs are described");
    let all = runs["fixture"].as_array().unwrap();
    let of_kind = |kind: &str| -> Vec<&toml::Value> {
        all.iter()
            .filter(|step| step.get("kind").and_then(toml::Value::as_str) == Some(kind))
            .collect()
    };
    let text = |step: &toml::Value, name: &str| {
        step[name]
            .as_str()
            .unwrap_or_else(|| unreachable!("{name}"))
            .to_string()
    };
    let (failed, others) = (of_kind("failed_write"), of_kind("other_format"));
    assert_eq!([failed.len(), others.len()], [1, 14], "the steps of runs G and H");
    let tags_of = |photo: &Path| -> Vec<(String, String, String)> {
        let snapshot = oracle.read(&Reading::of(photo).unwrap()).unwrap();
        let mut tags: Vec<(String, String, String)> = snapshot
            .occurrences
            .into_iter()
            .filter(|o| TAGS_OF_THE_FIELDS.contains(&(o.tag.group.as_str(), o.tag.name.as_str())))
            .map(|o| (o.tag.group, o.tag.name, format!("{:?}", o.value)))
            .collect();
        tags.sort();
        tags
    };
    let names = |tags: &[(String, String, String)]| -> Vec<String> {
        tags.iter().map(|(group, name, _)| format!("{group}:{name}")).collect()
    };
    let fixture_of = |sha256: &str| {
        corpus
            .fixtures
            .iter()
            .find(|f| f.sha256 == sha256)
            .expect("the photo is in the corpus")
    };
    let sha256_of = |photo: &Path| fasttagger_core::fsops::sha256_file(photo).unwrap().0;

    // A write that failed in FPT: the photo was made read-only after its Change.
    let lab = fpt::configured(
        corpus,
        common::Lab::new(),
        &fpt::Run {
            id: "fpt43-runG",
            export: EXPORTS[0].1,
            list: "",
        },
    );
    // Each photo stays write-protected until the lab's end: a refused edit stays pending, and the
    // next write takes it again.
    let mut write_protected = Vec::new();
    for step in &failed {
        let id = text(step, "id");
        assert_eq!(
            text(step, "expected_sha256"),
            text(step, "source_sha256"),
            "{id}: FPT left the photo"
        );
        let folder = lab.photos().join(&id);
        std::fs::create_dir(&folder).unwrap();
        let photo = corpus
            .disposable_copy(fixture_of(&text(step, "source_sha256")), &folder)
            .unwrap();
        let field = lab
            .engine
            .fields()
            .iter()
            .find(|f| f.label == text(step, "field"))
            .unwrap()
            .id
            .clone();
        let staged = lab.stage_field(&photo, &field, &fpt::typed_entry(step));
        assert_eq!(staged.staged.len(), 1, "{id}: the edit is staged");
        // macOS's exFAT keeps no permissions: there the photo is locked instead (its locked flag).
        let protected = common::write_protect(&photo);
        if !common::made_here(
            "CORPUS",
            &format!("FPT FAILED WRITE {id}: a write-protected photo"),
            protected.as_ref().map(|_| ()).map_err(Clone::clone),
        ) {
            continue;
        }
        write_protected.extend(protected.ok());
        let outcome = lab.write().files.remove(0).1;
        assert!(
            matches!(&outcome, FileOutcome::Refused(refusal) if refusal.code == RefusalCode::NotWritable),
            "{id}: the write of a write-protected photo is refused"
        );
        assert_eq!(
            lab.engine.pending().unwrap().len(),
            1,
            "{id}: the edit stays pending (D4)"
        );
        assert_eq!(
            sha256_of(&photo),
            text(step, "source_sha256"),
            "{id}: the photo is left"
        );
        common::report(&format!(
            "CORPUS FPT FAILED WRITE {id}: refused as write-protected, the edit stays pending"
        ));
    }

    // PNG and HEIC: the same entry in the same field.
    let lab = fpt::configured(
        corpus,
        common::Lab::new(),
        &fpt::Run {
            id: "fpt43-runH",
            export: FIELDS_OF_RUN_H,
            list: "",
        },
    );
    let mut same = 0;
    for step in &others {
        let id = text(step, "id");
        let folder = lab.photos().join(&id);
        std::fs::create_dir(&folder).unwrap();
        let photo = corpus
            .disposable_copy(fixture_of(&text(step, "source_sha256")), &folder)
            .unwrap();
        let of_fpt: PathBuf = {
            let folder = lab.dir.path().join("of-fpt").join(&id);
            std::fs::create_dir_all(&folder).unwrap();
            corpus
                .disposable_copy(fixture_of(&text(step, "expected_sha256")), &folder)
                .unwrap()
        };
        let field = lab
            .engine
            .fields()
            .iter()
            .find(|f| f.label == text(step, "field"))
            .unwrap()
            .clone();
        let typed = fpt::typed_entry(step);
        let report = lab
            .engine
            .stage(&StageRequest {
                files: vec![photo.clone()],
                field_id: field.id.clone(),
                text: typed.clone(),
            })
            .expect("staging persists");
        let error_on_write = step.get("error_on_write").and_then(toml::Value::as_bool) == Some(true);
        if error_on_write {
            assert_eq!(
                text(step, "expected_sha256"),
                text(step, "source_sha256"),
                "{id}: FPT left the photo"
            );
        }
        match (error_on_write, text(step, "field_tags").as_str()) {
            (true, "IPTC:Keywords") => {
                // D30: written as XMP keywords, where FPT's write failed.
                assert_eq!(report.staged.len(), 1, "{id}: the edit is staged");
                let outcome = lab.write().files.remove(0).1;
                assert!(
                    matches!(outcome, FileOutcome::Committed { .. }),
                    "{id}: the edit is written"
                );
                use fasttagger_core::model::MetadataValue;
                let items: Vec<String> = typed
                    .split(';')
                    .map(str::trim)
                    .filter(|i| !i.is_empty())
                    .map(str::to_string)
                    .collect();
                let mut subjects = vec![format!("{:?}", MetadataValue::OrderedList(items.clone()))];
                if let [one] = items.as_slice() {
                    subjects.push(format!("{:?}", MetadataValue::Scalar(one.clone())));
                }
                let ours = tags_of(&photo);
                assert!(
                    ours.iter()
                        .any(|(group, name, value)| group == "XMP-dc" && name == "Subject" && subjects.contains(value))
                        && !ours.iter().any(|(group, _, _)| group == "IPTC"),
                    "{id}: FastTagger writes XMP keywords in the HEIC (D30): {:?}",
                    names(&ours)
                );
                common::report(&format!(
                    "CORPUS FPT OTHER FORMAT {id}: Error on write in FPT, XMP keywords in FastTagger (D30)"
                ));
            }
            (true, "IPTC:Caption-Abstract") => {
                // D30 (SPEC.md §6.5): written as the XMP description, where FPT's write failed.
                assert_eq!(report.staged.len(), 1, "{id}: the edit is staged");
                let outcome = lab.write().files.remove(0).1;
                assert!(
                    matches!(outcome, FileOutcome::Committed { .. }),
                    "{id}: the edit is written"
                );
                let ours = tags_of(&photo);
                let described = |(group, name, value): &(String, String, String)| {
                    group == "XMP-dc" && name == "Description" && value.contains(typed.as_str())
                };
                assert!(
                    ours.iter().any(described) && !ours.iter().any(|(group, _, _)| group == "IPTC"),
                    "{id}: FastTagger writes the XMP description in the HEIC (D30): {:?}",
                    names(&ours)
                );
                common::report(&format!(
                    "CORPUS FPT OTHER FORMAT {id}: Error on write in FPT, XMP description in FastTagger (D30)"
                ));
            }
            (true, _) => {
                // Another IPTC tag in a HEIC: refused when it is staged or when its write is planned,
                // and the photo stays, as FPT's write failed.
                if report.staged.is_empty() {
                    assert!(
                        matches!(report.not_staged.as_slice(), [(_, Reason::Refused(_))]),
                        "{id}: the edit is refused"
                    );
                } else {
                    let outcome = lab.write().files.remove(0).1;
                    assert!(matches!(outcome, FileOutcome::Refused(_)), "{id}: the write is refused");
                    let left: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
                    lab.engine.discard(&left).unwrap();
                }
                assert_eq!(
                    sha256_of(&photo),
                    text(step, "source_sha256"),
                    "{id}: the photo is left"
                );
                common::report(&format!(
                    "CORPUS FPT OTHER FORMAT {id}: Error on write in FPT, refused in FastTagger (D30)"
                ));
            }
            (false, _) => {
                assert_eq!(
                    report.staged.len(),
                    1,
                    "{id}: the edit is staged: {:?}",
                    report.not_staged.len()
                );
                let outcome = lab.write().files.remove(0).1;
                assert!(
                    matches!(outcome, FileOutcome::Committed { .. }),
                    "{id}: the edit is written"
                );
                let (ours, of_fpt) = (tags_of(&photo), tags_of(&of_fpt));
                assert!(
                    ours == of_fpt,
                    "{id}: the tags of the fields differ from FPT's: ours {:?}, FPT's {:?}",
                    names(&ours),
                    names(&of_fpt)
                );
                same += 1;
                common::report(&format!(
                    "CORPUS FPT OTHER FORMAT {id}: the tags of the fields are FPT's"
                ));
            }
        }
    }
    assert_eq!(same, 12, "the PNG and HEIC writes that both programs make");
    None
}

/// A difference of a turn in FastTagger from FPT's, allowed by a name on evidence (rows J15, J16
/// of the classification record). It says exactly which tag and which value it allows, and lists
/// the steps that need it.
struct TurnRule {
    name: &'static str,
    /// The rows of the classification record that decide it.
    rows: &'static [&'static str],
    why: &'static str,
    /// The steps of run I that need it: the starts of their IDs.
    steps: &'static [&'static str],
    allows: fn(&common::shadow::Mismatch<'_>) -> bool,
}

/// What the oracle read of a tag at one place: exactly this one text.
fn is_text(values: &[&fasttagger_core::model::MetadataValue], text: &str) -> bool {
    matches!(values, [fasttagger_core::model::MetadataValue::Scalar(found)] if found == text)
}

/// FPT has a tag that FastTagger's photo has not, with this value.
fn fpt_alone(m: &common::shadow::Mismatch<'_>, family: &str, name: &str, value: &str) -> bool {
    m.family == family
        && m.name == name
        && m.kind == common::shadow::Kind::Removed
        && m.subject.is_empty()
        && is_text(&m.oracle, value)
}

/// FastTagger's photo has a tag that FPT's has not (FPT left the photo), with this value.
fn ours_alone(m: &common::shadow::Mismatch<'_>, family: &str, name: &str, value: &str) -> bool {
    m.family == family
        && m.name == name
        && m.kind == common::shadow::Kind::Added
        && m.oracle.is_empty()
        && is_text(&m.subject, value)
}

const NEW_IPTC_BLOCK: &[&str] = &["fpt43-I1-", "fpt43-I3-", "fpt43-I4-", "fpt43-I5-"];

/// The differences of FastTagger's turns from FPT's that are allowed. Each fixture needs exactly the
/// rules that its differences are allowed by, and no rule is for a fixture that does not need it.
const TURN_RULES: &[TurnRule] = &[
    TurnRule {
        name: "fpt-declares-the-iptc-charset",
        rows: &["J16"],
        why: "FPT writes -iptc:codedcharacterset=ESC % G with every turn, and so makes an IPTC block in a photo that has none; FastTagger changes the orientation and nothing else",
        steps: NEW_IPTC_BLOCK,
        allows: |m| fpt_alone(m, "IPTC", "CodedCharacterSet", "\u{1b}%G"),
    },
    TurnRule {
        name: "fpt-makes-the-iptc-envelope-version",
        rows: &["J16"],
        why: "the block that FPT makes holds the envelope record version (4) beside the character set",
        steps: NEW_IPTC_BLOCK,
        allows: |m| fpt_alone(m, "IPTC", "EnvelopeRecordVersion", "4"),
    },
    TurnRule {
        name: "fpt-block-has-a-digest",
        rows: &["J16"],
        why: "the IPTC block that FPT made is the one that the digest tag of the reader is computed from; FastTagger made no block, so there is none",
        steps: NEW_IPTC_BLOCK,
        allows: |m| {
            m.family == common::shadow::IPTC_DIGEST
                && m.name == "CurrentIPTCDigest"
                && m.kind == common::shadow::Kind::Removed
                && m.subject.is_empty()
                && matches!(m.oracle.as_slice(), [fasttagger_core::model::MetadataValue::Scalar(digest)]
                    if digest.len() == 32 && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        },
    },
    TurnRule {
        name: "exif-new-block-xresolution",
        rows: &["J16"],
        why: "a new EXIF block of FPT's writer holds ExifTool's XResolution (1); FastTagger's new block holds the orientation alone",
        steps: &["fpt43-I4-"],
        allows: |m| fpt_alone(m, "EXIF", "XResolution", "1"),
    },
    TurnRule {
        name: "exif-new-block-yresolution",
        rows: &["J16"],
        why: "the same for YResolution (1)",
        steps: &["fpt43-I4-"],
        allows: |m| fpt_alone(m, "EXIF", "YResolution", "1"),
    },
    TurnRule {
        name: "exif-new-block-resolutionunit",
        rows: &["J16"],
        why: "the same for ResolutionUnit (1, no unit)",
        steps: &["fpt43-I4-"],
        allows: |m| fpt_alone(m, "EXIF", "ResolutionUnit", "1"),
    },
    TurnRule {
        name: "exif-new-block-ycbcrpositioning",
        rows: &["J16"],
        why: "the same for YCbCrPositioning (1)",
        steps: &["fpt43-I4-"],
        allows: |m| fpt_alone(m, "EXIF", "YCbCrPositioning", "1"),
    },
    TurnRule {
        name: "png-is-turned",
        rows: &["J16"],
        why: "FPT refuses a PNG (\"png: This operation is not supported.\") and leaves it; FastTagger turns it, in a new eXIf chunk with the orientation (Right of none: 6)",
        steps: &["fpt43-I7-"],
        allows: |m| ours_alone(m, "EXIF", "Orientation", "6"),
    },
    TurnRule {
        name: "png-exif-chunk-byte-order",
        rows: &["J16"],
        why: "the new eXIf chunk of FastTagger is in Motorola byte order, and the oracle shows that as a tag of the file",
        steps: &["fpt43-I7-"],
        allows: |m| ours_alone(m, "File", "ExifByteOrder", "MM"),
    },
    TurnRule {
        name: "heic-is-turned",
        rows: &["J16"],
        why: "FPT refuses a HEIC (\"heic: This operation is not supported.\") and leaves it; FastTagger turns it by the rotation of its picture (irot), which the oracle reads as QuickTime:Rotation (Right of none: 3 quarters anticlockwise)",
        steps: &["fpt43-I8-"],
        allows: |m| ours_alone(m, "QuickTime", "Rotation", "3"),
    },
];

/// The rules that the differences between FPT's photo and FastTagger's need, and what is wrong: a
/// difference that not exactly one rule of this fixture allows, and a rule of this fixture that
/// nothing needs.
fn judge_turn(
    id: &str,
    fpt: &fasttagger_core::model::Snapshot,
    ours: &fasttagger_core::model::Snapshot,
) -> (std::collections::BTreeSet<&'static str>, Vec<String>) {
    let rules: Vec<&TurnRule> = TURN_RULES
        .iter()
        .filter(|rule| rule.steps.iter().any(|start| id.starts_with(start)))
        .collect();
    let mut used = std::collections::BTreeSet::new();
    let mut problems = Vec::new();
    for m in common::shadow::compare(fpt, ours, common::shadow::Scope::Everything) {
        let names: Vec<&'static str> = rules
            .iter()
            .filter(|rule| (rule.allows)(&m))
            .map(|rule| rule.name)
            .collect();
        if names.len() != 1 {
            problems.push(format!(
                "{id}: {} {}:{}: {}, allowed by {names:?}",
                m.family, m.group, m.name, m.kind
            ));
        }
        used.extend(names);
    }
    for rule in rules.iter().filter(|rule| !used.contains(rule.name)) {
        problems.push(format!("{id}: the rule {} is not needed", rule.name));
    }
    (used, problems)
}

/// The orientation that the oracle reads from IFD0 of a photo, if it holds one.
fn orientation_read(snapshot: &fasttagger_core::model::Snapshot) -> Option<i64> {
    use fasttagger_core::model::MetadataValue;
    let mut found = snapshot
        .occurrences
        .iter()
        .filter(|o| o.tag.group == "IFD0" && o.tag.name == "Orientation");
    let first = found.next()?;
    assert!(found.next().is_none(), "one orientation");
    match &first.value {
        MetadataValue::Scalar(text) => Some(text.parse().expect("the oracle reads the orientation as a number")),
        other => unreachable!("an orientation that is not a number: {other:?}"),
    }
}

/// FPT's Rotate Left and Rotate Right (SPEC.md §3.2), Gate E, rows J14 to J16 of the classification
/// record: the ten rotations of FPT's run I,
/// each done in FastTagger with `Engine::rotate` and Write on a disposable copy of the
/// photo before, and held against the photo that FPT left (the oracle's reading of both):
///
/// - the orientation is FPT's, and the one that the run recorded, in every turn of a JPEG; the
///   picture data is the one before;
/// - every other difference is one of [`TURN_RULES`]: FPT's IPTC block, ExifTool's resolution tags
///   of a new EXIF block, and a PNG and a HEIC that FastTagger turns and FPT refuses;
/// - the HEIC is turned by the rotation of its picture (`irot`), and its coded picture and its
///   EXIF orientation stay;
/// - the control: a turn that goes wrong (another orientation, none, one tag more) is a difference
///   that no rule allows, in every photo.
fn the_rotations_of_fpt(corpus: &Corpus) -> Option<String> {
    use fasttagger_core::commit::{FileOutcome, MetadataBackend, Reading};
    use fasttagger_core::model::{MetadataValue, TagId, TagOccurrence};
    use fasttagger_core::plan::Turn;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    let oracle = match oracle::find() {
        Oracle::NotRun(reason) => return Some(reason),
        Oracle::Ready(oracle) => oracle,
    };
    let assumptions = common::assumptions("the rows that the rules of FPT's rotations cite");
    for rule in TURN_RULES {
        assert!(!rule.why.is_empty(), "{}", rule.name);
        let Some(assumptions) = &assumptions else { continue };
        for row in rule.rows {
            assert!(
                assumptions.lines().any(|line| line.starts_with(&format!("| {row} |"))),
                "{} cites {row}, which the classification record does not have",
                rule.name
            );
        }
    }
    let runs: toml::Value =
        toml::from_str(&String::from_utf8(corpus.run_file(RUNS).unwrap()).unwrap()).expect("the runs are described");
    let rotations: Vec<&toml::Value> = runs["fixture"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| step.get("kind").and_then(toml::Value::as_str) == Some("rotation"))
        .collect();
    assert_eq!(rotations.len(), 10, "the rotations of run I");
    let text = |step: &toml::Value, name: &str| {
        step[name]
            .as_str()
            .unwrap_or_else(|| unreachable!("{name}"))
            .to_string()
    };
    let fixture_of = |sha256: &str| {
        corpus
            .fixtures
            .iter()
            .find(|f| f.sha256 == sha256)
            .expect("the photo is in the corpus")
    };
    let read = |photo: &Path| oracle.read(&Reading::of(photo).unwrap()).unwrap();
    // The picture as it is coded: from the first scan on.
    let picture_of = |photo: &Path| {
        let bytes = std::fs::read(photo).unwrap();
        let scan = fasttagger_core::jpeg::inspect(&bytes)
            .segments
            .iter()
            .find(|s| s.marker == 0xda)
            .map(|s| s.offset as usize)
            .expect("a scan");
        bytes[scan..].to_vec()
    };

    // The rotations of one step of the run are done together, as FPT turned the photos that were selected.
    let mut steps: BTreeMap<String, Vec<&toml::Value>> = BTreeMap::new();
    for rotation in rotations {
        steps.entry(text(rotation, "step")).or_default().push(rotation);
    }
    assert_eq!(steps.len(), 9, "the steps of run I that turn");
    let lab = common::Lab::new();
    let (mut turned, mut damaged_tries) = (0, 0);
    let mut problems: Vec<String> = Vec::new();
    let mut used_rules = std::collections::BTreeSet::new();
    for (name, rows) in &steps {
        let mut photos: Vec<(&toml::Value, PathBuf, PathBuf)> = Vec::new();
        for row in rows {
            let id = text(row, "id");
            let folder = lab.photos().join(&id);
            std::fs::create_dir(&folder).unwrap();
            let photo = corpus
                .disposable_copy(fixture_of(&text(row, "source_sha256")), &folder)
                .unwrap();
            let folder = lab.dir.path().join("of-fpt").join(&id);
            std::fs::create_dir_all(&folder).unwrap();
            let of_fpt = corpus
                .disposable_copy(fixture_of(&text(row, "expected_sha256")), &folder)
                .unwrap();
            photos.push((row, photo, of_fpt));
        }
        let input = text(rows[0], "user_input");
        let turn = match (input.contains("'Rotate Left'"), input.contains("'Rotate Right'")) {
            (true, false) => Turn::Left,
            (false, true) => Turn::Right,
            _ => unreachable!("{name}: the menu item"),
        };
        let files: Vec<PathBuf> = photos.iter().map(|(_, photo, _)| photo.clone()).collect();
        let before: Vec<_> = photos.iter().map(|(_, photo, _)| read(photo)).collect();
        // The coded picture before the turn, of the photos that are JPEGs.
        let pictures_before: Vec<Option<Vec<u8>>> = photos
            .iter()
            .map(|(row, photo, _)| row.get("refused_with").is_none().then(|| picture_of(photo)))
            .collect();
        let report = lab.engine.rotate(&files, turn).unwrap();

        // A photo that FPT refused ("... This operation is not supported.") and left as it was.
        let fpt_refused = rows[0].get("refused_with").is_some();
        // The HEIC, which FastTagger turns by the rotation of its picture (irot).
        let is_heic = text(rows[0], "behaviour").contains("HEIC");
        assert!(!is_heic || rows.len() == 1, "{name}: the HEIC is turned alone");
        assert_eq!(
            report.staged.len(),
            photos.len(),
            "{name}: every photo is staged: {:?}",
            report.not_staged
        );
        let written = lab.write().files;
        assert_eq!(written.len(), photos.len(), "{name}: every photo is written");
        for (_, outcome) in &written {
            assert!(
                matches!(outcome, FileOutcome::Committed { .. }),
                "{name}: the turn is written"
            );
        }
        for (((row, photo, of_fpt), before), picture_before) in photos.iter().zip(before).zip(pictures_before) {
            let id = text(row, "id");
            let (ours, fpt) = (read(photo), read(of_fpt));
            let recorded = |key: &str| row.get(key).and_then(toml::Value::as_integer);
            assert_eq!(
                orientation_read(&before),
                recorded("orientation_before"),
                "{id}: the orientation before"
            );
            if fpt_refused {
                // The PNG and the HEIC: FPT left them.
                assert_eq!(
                    text(row, "expected_sha256"),
                    text(row, "source_sha256"),
                    "{id}: FPT left the photo"
                );
                assert_eq!(orientation_read(&fpt), None, "{id}: FPT left no orientation");
                if is_heic {
                    // A quarter clockwise of a picture without a rotation: three anticlockwise. Its EXIF orientation,
                    // which readers of a HEIC do not go by, and its coded data stay.
                    let rotation = |snapshot: &fasttagger_core::model::Snapshot| -> Vec<MetadataValue> {
                        let tag = TagId::new("QuickTime", "Rotation");
                        snapshot.all(&tag).map(|o| o.value.clone()).collect()
                    };
                    assert_eq!(rotation(&fpt), Vec::<MetadataValue>::new(), "{id}: no rotation before");
                    assert_eq!(turn, Turn::Right, "{id}: run I turns the HEIC right");
                    assert_eq!(rotation(&ours), [MetadataValue::Scalar("3".to_string())], "{id}");
                    assert_eq!(orientation_read(&ours), None, "{id}: no EXIF orientation is written");
                    let data = |photo: &Path| -> Vec<Vec<u8>> {
                        let apart = common::heic::taken_apart(&std::fs::read(photo).unwrap());
                        apart.items.into_values().map(|item| item.data).collect()
                    };
                    assert_eq!(data(photo), data(of_fpt), "{id}: the data of every item stays");
                } else {
                    assert_eq!(
                        orientation_read(&ours),
                        Some(6),
                        "{id}: Right of a photo with no orientation"
                    );
                }
            } else {
                assert_eq!(
                    orientation_read(&fpt),
                    recorded("orientation_after"),
                    "{id}: FPT's orientation is the one recorded"
                );
                assert_eq!(
                    orientation_read(&ours),
                    recorded("orientation_after"),
                    "{id}: FastTagger's orientation is FPT's"
                );
                assert_eq!(picture_of(photo), picture_of(of_fpt), "{id}: the picture data is FPT's");
                assert_eq!(
                    Some(picture_of(photo)),
                    picture_before,
                    "{id}: the picture data is the one before"
                );
            }
            let (used, of_case) = judge_turn(&id, &fpt, &ours);
            problems.extend(of_case);
            used_rules.extend(used.iter().copied());

            // The control: a turn that went wrong is not allowed by any rule.
            if !fpt_refused {
                let mut wrong = vec![
                    ("another orientation", ours.clone()),
                    ("no orientation", ours.clone()),
                    ("one tag more", ours.clone()),
                ];
                let at = ours
                    .occurrences
                    .iter()
                    .position(|o| o.tag.group == "IFD0" && o.tag.name == "Orientation")
                    .expect("an orientation");
                let other = match &ours.occurrences[at].value {
                    MetadataValue::Scalar(text) if text == "1" => "2",
                    _ => "1",
                };
                wrong[0].1.occurrences[at].value = MetadataValue::Scalar(other.to_string());
                wrong[1].1.occurrences.remove(at);
                wrong[2].1.occurrences.push(TagOccurrence {
                    family0: "IPTC".to_string(),
                    tag: TagId::new("IPTC", "Writer-Editor"),
                    copy: 0,
                    path: "JPEG".to_string(),
                    value: MetadataValue::Scalar("another".to_string()),
                    note_of: None,
                });
                for (what, snapshot) in &wrong {
                    damaged_tries += 1;
                    if judge_turn(&id, &fpt, snapshot).1.is_empty() {
                        problems.push(format!("{id}: the control: {what} is not noticed"));
                    }
                }
            }
            common::report(&format!(
                "CORPUS FPT ROTATION {id}: {}{}",
                if fpt_refused && is_heic {
                    "FPT refused the HEIC, FastTagger turned it by the rotation of its picture"
                } else if fpt_refused {
                    "FPT refused the PNG, FastTagger turned it"
                } else {
                    "the orientation is FPT's"
                },
                if used.is_empty() {
                    ", with no other difference".to_string()
                } else {
                    format!(
                        ", with the differences of {}",
                        used.iter().copied().collect::<Vec<_>>().join(", ")
                    )
                }
            ));
            turned += 1;
        }
    }
    assert!(
        problems.is_empty(),
        "the turns differ from FPT's:\n{}",
        problems.join("\n")
    );
    for rule in TURN_RULES {
        assert!(
            used_rules.contains(rule.name),
            "the rule {} is used by no turn",
            rule.name
        );
    }
    assert_eq!(
        turned, 10,
        "the turns of FastTagger: those that FPT makes, and of the PNG and the HEIC that FPT refuses"
    );
    assert_eq!(
        damaged_tries,
        3 * 8,
        "the control tried each damage in each turn of a JPEG"
    );
    None
}

/// Every rule of the comparison with FPT, and every write that is not comparable, cites rows that
/// the classification record has.
#[test]
fn the_rules_of_the_comparison_with_fpt_cite_their_rows() {
    use common::fpt::{NOT_COMPARED, RULES};
    let assumptions = common::assumptions("the_rules_of_the_comparison_with_fpt_cite_their_rows");
    for rule in RULES {
        let fixtures = rule.fixtures(false).len() + rule.fixtures(true).len();
        assert!(fixtures > 0, "no fixture needs the rule {}", rule.name);
    }
    let rules = RULES.iter().map(|rule| (rule.name, rule.rows, rule.why));
    let refused = NOT_COMPARED.iter().map(|one| (one.id, one.rows, one.why));
    let goldens = GOLDEN_DIFFERENCES
        .iter()
        .map(|one| ("a keyword golden", one.rows, one.why));
    for (name, rows, why) in rules.chain(refused).chain(goldens) {
        assert!(!rows.is_empty() && !why.is_empty(), "{name}");
        let Some(assumptions) = &assumptions else { continue };
        for row in rows {
            assert!(
                assumptions.lines().any(|line| line.starts_with(&format!("| {row} |"))),
                "{name} cites {row}, which the classification record does not have"
            );
        }
    }
}
