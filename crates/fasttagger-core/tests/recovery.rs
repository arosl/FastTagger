//! Persistence, failure injection, recovery and restore (SPEC.md §8, §9, §17.3,
//! §17.4), through a real backend on synthetic JPEGs: the product's here, and the oracle in
//! `oracle_backend.rs`.
//!
//! An interruption is produced in two ways. The transaction's failure-injection hook returns an
//! error at a named step: the transaction stops right there, as a crash would, and tidies
//! nothing up. And a second process that runs the same code is killed by the operating system
//! at that step. After each, the tests look at the surviving bytes first and at the recovery
//! classification second.

mod common;

use common::{
    Lab, LabDir, every_name, iptc, long_ago, modified, named, names, set_modified, written_by_this_test, written_since,
    xmp,
};
use fasttagger_core::commit::{
    self, Decision, FileOutcome, FolderCheck, Publishing, Resolution, Retained, RetainedCopy, Step,
};
use fasttagger_core::engine::{Fault, KEEP_ORIGINALS_CHOSEN, PHOTOS_IN_FLIGHT, RemovalReport, Settings, StageRequest};
use fasttagger_core::model::{ConflictCode, RefusalCode};
use fasttagger_core::plan::PlanState;
use fasttagger_core::store::TxState;
use fasttagger_core::{Error, ErrorKind, synth, thumbs};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// A lab with one photo that holds the keyword "old" in XMP and in IPTC, and whose modification
/// time is [`long_ago`].
struct Scene {
    lab: Lab,
    photo: PathBuf,
    /// The photo's bytes before FastTagger wrote anything.
    original: Vec<u8>,
}

fn scene() -> Scene {
    scene_in(Lab::new())
}

/// The scene in this lab.
fn scene_in(lab: Lab) -> Scene {
    let photo = lab.photo("a.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    set_modified(&photo, long_ago());
    let original = read(&photo);
    Scene { lab, photo, original }
}

/// The whole suite runs on the photos that the program says: `png_format.rs` on PNGs, `heic_format.rs` on HEICs.
#[test]
fn the_photos_are_of_the_format_of_this_program() {
    let Scene { photo, original, .. } = scene();
    let (at, start) = match common::FORMAT {
        common::Format::Jpeg => (0, &b"\xff\xd8\xff"[..]),
        common::Format::Png => (0, &b"\x89PNG"[..]),
        common::Format::Heic => (4, &b"ftypheic"[..]),
    };
    assert!(original[at..].starts_with(start));
    let extension = common::FORMAT.extension();
    assert_eq!(photo.extension().and_then(|e| e.to_str()), Some(extension));
}

/// The photo has the time of its version: the original's own, or the time of the write.
fn has_the_time_of(photo: &Path, the_original: bool) -> bool {
    if the_original {
        modified(photo) == long_ago()
    } else {
        written_by_this_test(photo)
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

fn is_committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

/// The photos of a batch whose outcome is not `expected`, each with its outcome: what a failed
/// count of a large batch names, so that a rare failure on another machine says what it was.
fn not_as_expected(
    files: &[(String, FileOutcome)],
    expected: impl Fn(&FileOutcome) -> bool,
) -> Vec<&(String, FileOutcome)> {
    files.iter().filter(|(_, outcome)| !expected(outcome)).collect()
}

fn is_interrupted(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::NeedsRecovery { .. })
}

fn conflict_code(outcome: &FileOutcome) -> Option<ConflictCode> {
    match outcome {
        FileOutcome::Conflict(conflict) => Some(conflict.code),
        _ => None,
    }
}

fn refusal_code(outcome: &FileOutcome) -> Option<RefusalCode> {
    match outcome {
        FileOutcome::Refused(refusal) => Some(refusal.code),
        _ => None,
    }
}

/// Writes everything pending and returns the outcome of the only photo.
fn write_one(lab: &Lab) -> FileOutcome {
    let mut report = lab.write();
    assert_eq!(report.files.len(), 1);
    report.files.remove(0).1
}

/// Whether a test that writes photos can run where the photos of this run are; where every write
/// is refused there, it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("RECOVERY")
}

/// Whether a missing photo is put back there; where the folder has no rename that overwrites
/// nothing, it is reported `NOT_RUN` instead ([`common::puts_back_here`]).
fn puts_back_here() -> bool {
    common::puts_back_here("RECOVERY")
}

/// The transaction stops at `step`, as if the process had died there.
fn stop_at(step: Step) -> Fault {
    Box::new(move |at| {
        if at == step {
            Err(Error::internal(format!("stopped at {step:?} by the test")))
        } else {
            Ok(())
        }
    })
}

/// Whether the replace has happened when a transaction is interrupted at `step`.
fn replaced_at(step: Step) -> bool {
    matches!(
        step,
        Step::Replaced | Step::StagingRemoved | Step::PhotoFlushed | Step::DestinationSynced | Step::CommittedRecorded
    )
}

/// The files in a photo folder that a replace moved aside (Windows; a rename keeps nothing).
fn moved_aside(photos: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(photos)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".fasttagger-api-"))
        .collect();
    found.sort();
    found
}

/// A committed write left nothing that its replace kept (SPEC.md §9.4).
fn nothing_moved_aside(lab: &Lab) {
    assert_eq!(moved_aside(&lab.photos()), Vec::<PathBuf>::new());
}

/// Once a transaction that was interrupted at `step` has been recovered, the photo that a Windows
/// replace kept is gone, on every file system (SPEC.md §9.4): recovery finishes what the write
/// would have done. Only a transaction that the journal already had as committed is not looked at
/// again: there the file stays, complete, until the user has it removed.
fn check_moved_aside(lab: &Lab, replaced: &[u8], step: Step) {
    let found = moved_aside(&lab.photos());
    let left = cfg!(windows) && step == Step::CommittedRecorded;
    assert_eq!(found.len(), usize::from(left), "{step:?}: {found:?}");
    if left {
        assert_eq!(read(&found[0]), replaced, "{step:?}");
        let listed = retained(lab).replaced;
        assert!(
            listed.len() == 1 && listed[0].recorded && !listed[0].needed,
            "{step:?}: {listed:?}"
        );
        let report = remove_replaced(lab, &[listed[0].transaction_id.clone()]);
        assert_eq!((report.removed, report.kept.len()), (1, 0), "{step:?}: {report:?}");
        assert_eq!(report.bytes, replaced.len() as u64, "{step:?}");
        assert!(moved_aside(&lab.photos()).is_empty(), "{step:?}");
    }
    assert_eq!(retained(lab).replaced, [], "{step:?}");
}

/// After a write of "+++new" was interrupted at `step` and the application was started again:
/// the photo is one complete version, recovery classifies it from what is on disk, nothing is
/// replayed, and what happens next is what the user asks for.
fn check_recovered_write(lab: &Lab, photo: &Path, original: &[u8], step: Step) {
    check_recovered_edits(lab, photo, original, step, &[("keywords", "old;", "old; new;")]);
}

/// The same after a write of `edits`, each a field with what it shows before and after the write, one staged
/// operation each.
fn check_recovered_edits(lab: &Lab, photo: &Path, original: &[u8], step: Step, edits: &[(&str, &str, &str)]) {
    let shows = |written: bool| {
        for (field, before, after) in edits {
            let shown = if written { after } else { before };
            assert_eq!(lab.field(photo, field), *shown, "{step:?}: {field}");
        }
    };
    let on_disk = read(photo);
    assert_eq!(on_disk == original, !replaced_at(step), "{step:?}: the surviving bytes");
    let time = modified(photo);
    assert!(has_the_time_of(photo, !replaced_at(step)), "{step:?}: {time:?}");

    let recovered = lab.engine.recover().unwrap();
    if step == Step::CommittedRecorded {
        assert!(recovered.is_empty(), "{step:?}: the journal already said COMMITTED");
    } else {
        assert_eq!(recovered.len(), 1, "{step:?}");
        let expected = if replaced_at(step) {
            (Some(Decision::Finalise), TxState::Committed)
        } else {
            (Some(Decision::BackToPending), TxState::Failed)
        };
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            expected,
            "{step:?}: {}",
            recovered[0].detail
        );
    }
    assert_eq!(read(photo), on_disk, "{step:?}: recovery changed the photo");
    assert_eq!(modified(photo), time, "{step:?}: recovery changed the photo's time");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{step:?}");
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
    assert!(
        lab.engine.recover().unwrap().is_empty(),
        "{step:?}: a second recovery has nothing to do"
    );

    // What was left next to the photo: nothing is removed that could be a version of it.
    check_moved_aside(lab, original, step);
    assert_eq!(read(photo), on_disk, "{step:?}: the photo has nothing to do with it");
    let inventory = lab.engine.inventory(photo.parent().unwrap()).unwrap();
    // A copy made before its record gets one when recovery ends its transaction.
    let shown = lab.engine.retained(photo.parent().unwrap()).unwrap();
    assert_eq!(shown.unrecorded, [], "{step:?}");
    let made = Step::ALL
        .iter()
        .skip_while(|at| **at != Step::BackupCreated)
        .any(|at| *at == step);
    let of_photo = copies_of(&shown)
        .into_iter()
        .filter(|copy| Path::new(&copy.photo) == photo)
        .count();
    assert_eq!(of_photo, usize::from(made), "{step:?}: {shown:?}");
    // The staging folder goes right after the replace, or with the transaction that recovery
    // settles. Where leftovers stay (FAT and exFAT), recovery leaves that one, and nothing else.
    let folder = photo.parent().unwrap();
    if leftovers_stay(folder) {
        let staging = folder.join(".fasttagger").join("staging");
        let left = &inventory.orphan_staging;
        assert!(
            left.len() <= 1
                && left
                    .iter()
                    .all(|left| Path::new(left).parent() == Some(staging.as_path())),
            "{step:?}: {left:?}"
        );
    } else {
        assert_eq!(inventory.orphan_staging, Vec::<String>::new(), "{step:?}");
    }

    if replaced_at(step) {
        // The edit is written exactly once, and the original is retained and can be restored.
        assert!(lab.engine.pending().unwrap().is_empty(), "{step:?}");
        shows(true);
        let kept = lab
            .engine
            .last_write(photo)
            .unwrap()
            .expect("the retained original has its record");
        assert_eq!(read(Path::new(&kept.backup_path)), original, "{step:?}");
        let report = lab.engine.restore_last_write(photo).unwrap();
        assert_eq!(report.restored(), 1, "{step:?}: {:?}", report.files);
        assert_eq!(read(photo), original, "{step:?}");
        assert!(has_the_time_of(photo, true), "{step:?}: {:?}", modified(photo));
    } else {
        // Nothing was replayed. The intent is still pending, and an explicit Write commits it.
        assert_eq!(lab.engine.pending().unwrap().len(), edits.len(), "{step:?}");
        shows(false);
        let outcome = write_one(lab);
        assert!(is_committed(&outcome), "{step:?}: {outcome:?}");
        shows(true);
        assert!(has_the_time_of(photo, false), "{step:?}: {:?}", modified(photo));
    }
}

/// The same for a restore of that write that was interrupted at `step`.
fn check_recovered_restore(lab: &Lab, photo: &Path, original: &[u8], written: &[u8], step: Step) {
    let on_disk = read(photo);
    assert!(
        on_disk == original || on_disk == written,
        "{step:?}: one complete version"
    );
    assert_eq!(on_disk == original, replaced_at(step), "{step:?}: the surviving bytes");
    let time = modified(photo);
    assert!(has_the_time_of(photo, replaced_at(step)), "{step:?}: {time:?}");

    let recovered = lab.engine.recover().unwrap();
    if step == Step::CommittedRecorded {
        assert!(recovered.is_empty(), "{step:?}");
    } else {
        assert_eq!(recovered.len(), 1, "{step:?}");
        assert_eq!(recovered[0].kind, "restore");
        let expected = if replaced_at(step) {
            (Some(Decision::Finalise), TxState::Committed)
        } else {
            (Some(Decision::BackToPending), TxState::Failed)
        };
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            expected,
            "{step:?}: {}",
            recovered[0].detail
        );
    }
    assert_eq!(read(photo), on_disk, "{step:?}: recovery changed the photo");
    assert_eq!(modified(photo), time, "{step:?}: recovery changed the photo's time");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{step:?}");
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
    check_moved_aside(lab, written, step);
    assert_eq!(read(photo), on_disk, "{step:?}: the photo has nothing to do with it");

    if replaced_at(step) {
        // The restore is complete: the write is not in effect any more.
        assert_eq!(lab.keywords(photo), "old;", "{step:?}");
        assert!(lab.engine.last_write(photo).unwrap().is_none(), "{step:?}");
    } else {
        // The write is still in effect, and an explicit Restore completes what was interrupted.
        assert_eq!(lab.keywords(photo), "old; new;", "{step:?}");
        let report = lab.engine.restore_last_write(photo).unwrap();
        assert_eq!(report.restored(), 1, "{step:?}: {:?}", report.files);
        assert_eq!(read(photo), original, "{step:?}");
        assert!(has_the_time_of(photo, true), "{step:?}: {:?}", modified(photo));
    }
}

// ---------------------------------------------------------------------------------------------
// Persistence

#[test]
fn staged_edits_survive_a_restart_unchanged() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    lab.stage(&photo, "+++one");
    lab.stage(&photo, "---old");
    let before = lab.engine.pending().unwrap();
    assert_eq!(before.len(), 2);

    let lab = lab.restart();
    assert!(
        lab.engine.pending().unwrap() == before,
        "the same operations, in the same order"
    );
    assert_eq!(read(&photo), original, "staging and restarting never touch the photo");
    let view = lab.engine.view(&photo).unwrap();
    let keywords = view.field("keywords").unwrap();
    assert_eq!(
        (keywords.text.as_str(), keywords.staged_text.as_deref()),
        ("old;", Some("one;"))
    );
    assert!(lab.engine.recover().unwrap().is_empty());

    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "one;");
    assert!(lab.restart().engine.pending().unwrap().is_empty());
}

#[test]
fn a_cancelled_write_finishes_the_photos_in_flight_and_rolls_nothing_back() {
    if !writes_here() {
        return;
    }
    // More photos than the two done before the cancel and those in flight beside them.
    const PHOTOS: usize = 2 + PHOTOS_IN_FLIGHT + 2;
    let lab = Lab::new();
    let photos: Vec<PathBuf> = (0..PHOTOS)
        .map(|i| lab.photo(&format!("c{i}.jpg"), vec![xmp(&["a"])]))
        .collect();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    let staged = lab
        .engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "+++b".to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), PHOTOS);

    let cancel = AtomicBool::new(false);
    let mut done = 0;
    let report = lab
        .engine
        .write(&cancel, &mut |_, outcome| {
            assert!(is_committed(outcome));
            done += 1;
            if done == 2 {
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .unwrap();
    // SPEC.md §8.10 "Cancel": no photo is started after it, and the photos in flight are finished. It
    // came when the second photo was done, and since the first was done no photo had started: at most
    // PHOTOS_IN_FLIGHT photos after the first had started by then.
    let started = report.files.len();
    assert!(
        (2..=1 + PHOTOS_IN_FLIGHT).contains(&started),
        "{started} photos were started"
    );
    assert_eq!(report.not_started.len(), PHOTOS - started);
    assert!(
        report.files.iter().all(|(_, outcome)| is_committed(outcome)),
        "{report:?}"
    );
    // The first photos, in their order, are written and stay written; the others are untouched.
    for (at, photo) in photos.iter().enumerate() {
        if at < started {
            assert_eq!(lab.keywords(photo), "a; b;", "what was written stays written");
        } else {
            assert_eq!(read(photo), originals[at], "{} was not started", photo.display());
        }
    }

    // Cancel, then restart: the rest is still pending, and nothing needs recovery.
    let lab = lab.restart();
    assert_eq!(lab.engine.pending().unwrap().len(), PHOTOS - started);
    assert!(lab.engine.recover().unwrap().is_empty());
    assert_eq!(lab.write().count(is_committed), PHOTOS - started);
    assert!(photos.iter().all(|photo| lab.keywords(photo) == "a; b;"));
}

/// Whether a failure injection is called on the thread of the photo at `place` in its write.
fn on_photo(place: usize) -> bool {
    std::thread::current().name() == Some(format!("photo {place}").as_str())
}

/// Waits until `flag` is set by another photo in flight, for a quarter of an hour at most: the
/// other side may write several photos with their folder checks on a slow network share, where a
/// minute was too short.
fn wait_for(flag: &(Mutex<bool>, Condvar), what: &str) {
    let (set, changed) = flag;
    let waited = changed
        .wait_timeout_while(set.lock().unwrap(), Duration::from_secs(15 * 60), |set| !*set)
        .unwrap();
    assert!(!waited.1.timed_out(), "{what}");
}

fn set(flag: &(Mutex<bool>, Condvar)) {
    *flag.0.lock().unwrap() = true;
    flag.1.notify_all();
}

/// The photos of a write are in flight together: the second runs its whole transaction while
/// the first waits in the middle of its own. What each became is told in the order of the photos all
/// the same, and nothing is left for recovery.
#[test]
fn the_photos_of_a_write_are_in_flight_together_and_told_in_their_order() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let photos: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"]
        .iter()
        .map(|name| lab.photo(name, vec![xmp(&["old"])]))
        .collect();
    for photo in &photos {
        lab.stage(photo, "+++new");
    }
    // The first photo waits after its verification until the second is committed.
    let committed = Arc::new((Mutex::new(false), Condvar::new()));
    let seen = committed.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::CommittedRecorded && on_photo(1) {
            set(&seen);
        }
        if step == Step::Verified && on_photo(0) {
            wait_for(&seen, "the second photo was committed while the first was in flight");
        }
        Ok(())
    })));
    let mut told = Vec::new();
    let report = lab
        .engine
        .write(&AtomicBool::new(false), &mut |path, outcome| {
            told.push((Path::new(path).file_name().unwrap().to_owned(), is_committed(outcome)));
        })
        .unwrap();
    lab.engine.set_fault(None);
    let expected: Vec<(std::ffi::OsString, bool)> = photos
        .iter()
        .map(|photo| (photo.file_name().unwrap().to_owned(), true))
        .collect();
    assert_eq!(told, expected, "told in the order of the photos");
    let reported: Vec<(std::ffi::OsString, bool)> = report
        .files
        .iter()
        .map(|(path, outcome)| (Path::new(path).file_name().unwrap().to_owned(), is_committed(outcome)))
        .collect();
    assert_eq!(reported, expected, "reported in the order of the photos");
    assert!(photos.iter().all(|photo| lab.keywords(photo) == "old; new;"));
    assert!(lab.engine.recover().unwrap().is_empty());
}

/// A photo whose transaction is interrupted at any step while other photos of the write are in flight
/// beside it: the others are committed, and it is recovered from what is on disk as it is
/// when it is written alone (SPEC.md §17.3). The two others wait at their journal's PREPARING until it
/// has stopped, and then go on.
#[test]
fn a_photo_interrupted_at_any_step_beside_others_in_flight_is_recovered_and_the_others_are_committed() {
    if !writes_here() {
        return;
    }
    for step in Step::ALL {
        let mut lab = Lab::new();
        let photos: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"]
            .iter()
            .map(|name| {
                let photo = lab.photo(name, vec![xmp(&["old"]), iptc(&["old"])]);
                set_modified(&photo, long_ago());
                photo
            })
            .collect();
        let original = read(&photos[1]);
        for photo in &photos {
            lab.stage(photo, "+++new");
        }
        let stopped = Arc::new((Mutex::new(false), Condvar::new()));
        let seen = stopped.clone();
        lab.engine.set_fault(Some(Box::new(move |at| {
            if on_photo(1) && at == step {
                set(&seen);
                return Err(Error::internal(format!("stopped at {step:?} by the test")));
            }
            if !on_photo(1) && at == Step::Recorded {
                wait_for(&seen, &format!("{step:?}: the second photo stopped"));
            }
            Ok(())
        })));
        let report = lab.write();
        let outcomes: Vec<&FileOutcome> = report.files.iter().map(|(_, outcome)| outcome).collect();
        assert!(
            is_committed(outcomes[0]) && is_interrupted(outcomes[1]) && is_committed(outcomes[2]),
            "{step:?}: {outcomes:?}"
        );
        let lab = lab.restart();
        // The others' replaces kept nothing: the second photo's is looked at as when it is alone.
        let second = format!("{}.", photos[1].file_name().unwrap().to_string_lossy());
        for file in moved_aside(&lab.photos()) {
            assert!(
                file.file_name().unwrap().to_string_lossy().starts_with(&second),
                "{step:?}: {}",
                file.display()
            );
        }
        check_recovered_write(&lab, &photos[1], &original, step);
        for photo in [&photos[0], &photos[2]] {
            assert_eq!(lab.keywords(photo), "old; new;", "{step:?}");
            assert!(has_the_time_of(photo, false), "{step:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Failure injection at every step

/// For the record of a run whose photos are not on the tests' own file system: where they are.
#[test]
fn the_photos_are_on_the_file_system_that_the_run_was_told() {
    if let Some(place) = common::other_place_for_photos() {
        let lab = Lab::new();
        let photos = lab.photos();
        assert!(photos.starts_with(&place), "{}", photos.display());
        let system = fasttagger_core::fsops::filesystem(&photos).unwrap();
        let of = system.shared.unwrap_or_else(|| "of this computer alone".to_string());
        common::report(&format!("RECOVERY the photos of this run are on {}: {of}", system.kind));
    }
}

#[test]
fn a_write_interrupted_at_any_step_is_recovered_from_what_is_on_disk() {
    if !writes_here() {
        return;
    }
    for step in Step::ALL {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        lab.engine.set_fault(Some(stop_at(step)));
        let outcome = write_one(&lab);
        assert!(is_interrupted(&outcome), "{step:?}: {outcome:?}");
        let lab = lab.restart();
        check_recovered_write(&lab, &photo, &original, step);
    }
}

/// The same with the Caption and Keywords fields of FPT, `IPTC:Caption-Abstract` and `IPTC:Keywords`, written in
/// one write; in a HEIC they are the XMP description and keywords (SPEC.md §6.5).
#[test]
fn a_write_of_fpts_fields_interrupted_at_any_step_is_recovered_from_what_is_on_disk() {
    if !writes_here() {
        return;
    }
    let caption = "Ved elva, ø ☃";
    for step in Step::ALL {
        let Scene { lab, photo, original } = scene();
        let mut lab = lab.with_fpt_fields();
        assert_eq!(lab.keywords(&photo), "old;", "{step:?}");
        let staged = lab.stage_field(&photo, "caption", caption);
        assert_eq!(staged.staged.len(), 1, "{step:?}: {:?}", staged.not_staged);
        lab.stage(&photo, "+++new");
        lab.engine.set_fault(Some(stop_at(step)));
        let outcome = write_one(&lab);
        assert!(is_interrupted(&outcome), "{step:?}: {outcome:?}");
        let lab = lab.restart().with_fpt_fields();
        let edits = [("keywords", "old;", "old; new;"), ("caption", "", caption)];
        check_recovered_edits(&lab, &photo, &original, step, &edits);
    }
}

#[test]
fn a_restore_interrupted_at_any_step_is_recovered_from_what_is_on_disk() {
    if !writes_here() {
        return;
    }
    for step in Step::ALL {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++new")));
        nothing_moved_aside(&lab);
        let written = read(&photo);
        lab.engine.set_fault(Some(stop_at(step)));
        let report = lab.engine.restore_last_write(&photo).unwrap();
        assert!(is_interrupted(&report.files[0].1), "{step:?}: {:?}", report.files);
        let lab = lab.restart();
        check_recovered_restore(&lab, &photo, &original, &written, step);
    }
}

// ---------------------------------------------------------------------------------------------
// A share that goes away

/// What takes the share of the photos away and gives it back, a program outside the test that the
/// test asks through files in a folder of this computer (`FASTTAGGER_TEST_SHARE_SWITCH`). The test
/// puts `N.away` or `N.back` there, with the step in it; the program answers with `N.away.done` or
/// `N.back.done` (made whole and then renamed), which say what it did. A share that it says is back
/// can be reached again. The share is the one of `FASTTAGGER_TEST_PHOTOS_IN`.
struct ShareSwitch {
    folder: PathBuf,
    asked: usize,
}

impl ShareSwitch {
    fn told() -> Option<ShareSwitch> {
        let folder = std::env::var_os("FASTTAGGER_TEST_SHARE_SWITCH").filter(|folder| !folder.is_empty())?;
        Some(ShareSwitch {
            folder: PathBuf::from(folder),
            asked: 0,
        })
    }

    /// Asks for the share to go `away` or come `back`, and returns what the program says it did.
    fn ask(&mut self, what: &str, step: Step) -> String {
        self.asked += 1;
        let name = format!("{}.{what}", self.asked);
        let asking = self.folder.join(format!("{name}.tmp"));
        std::fs::write(&asking, format!("{step:?}\n")).unwrap();
        std::fs::rename(&asking, self.folder.join(&name)).unwrap();
        let done = self.folder.join(format!("{name}.done"));
        let until = Instant::now() + Duration::from_secs(600);
        loop {
            if let Ok(said) = std::fs::read_to_string(&done) {
                return said.trim().to_string();
            }
            assert!(Instant::now() < until, "{step:?}: nobody answered {name}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Waits until the folder can be listed again: a client finds a share that came back by itself, at
/// the next use or a little later.
fn reachable_again(folder: &Path, step: Step) {
    let until = Instant::now() + Duration::from_secs(300);
    while let Err(e) = std::fs::read_dir(folder) {
        assert!(Instant::now() < until, "{step:?}: the share did not come back: {e}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// SPEC.md §8, §9, §17.3 (§4.2's test list: SMB shares): the share with the photo goes away at a
/// step of a write, the write goes on without it, and the share comes back. What is there then is
/// the old photo or the new one, complete, and what recovery decides it decides from that once the
/// application starts again: a write that it does not finish is pending again, a photo that is gone
/// is put back from its retained copy on request, and nothing is a conflict or lost. A write is not
/// reported as written unless the new photo is there.
#[test]
fn a_share_that_goes_away_during_a_write_leaves_one_version_and_a_reviewed_recovery() {
    let Some(switch) = ShareSwitch::told() else {
        common::report("RECOVERY NOT_RUN: a share that goes away during a write (no FASTTAGGER_TEST_SHARE_SWITCH)");
        return;
    };
    if !writes_here() {
        return;
    }
    let switch = Arc::new(Mutex::new(switch));
    for step in Step::ALL {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let away = Arc::new(Mutex::new(String::new()));
        let (asking, said) = (Arc::clone(&switch), Arc::clone(&away));
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == step {
                *said.lock().unwrap() = asking.lock().unwrap().ask("away", step);
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        let away = away.lock().unwrap().clone();
        assert!(!away.is_empty(), "{step:?}: the write never came to the step");
        let back = switch.lock().unwrap().ask("back", step);
        reachable_again(&lab.photos(), step);

        let lab = lab.restart();
        let recovered = lab.engine.recover().unwrap();
        let decisions: Vec<String> = recovered
            .iter()
            .map(|r| r.decision.map_or("none".to_string(), |d| format!("{d:?}")))
            .collect();
        for r in &recovered {
            assert!(
                matches!(
                    r.decision,
                    Some(Decision::Finalise | Decision::BackToPending | Decision::OfferRestore)
                ),
                "{step:?}: {:?} {:?}: {}",
                r.decision,
                r.state,
                r.detail
            );
        }
        // What waits for the user's decision: a photo that is gone and can be put back. Nothing else:
        // a photo that could not be examined while its share was away is no conflict.
        let items = lab.engine.recovery_items().unwrap();
        assert!(items.len() <= 1, "{step:?}: {outcome:?}: {items:?}");
        let put_back = !photo.exists();
        let mut reviewed = "";
        if let Some(item) = items.first() {
            assert_eq!(Path::new(&item.path), photo, "{step:?}");
            assert!(put_back && item.can_put_back, "{step:?}: {outcome:?}: {item:?}");
            if !puts_back_here() {
                continue;
            }
            lab.engine.resolve(&item.transaction_id, Resolution::PutBack).unwrap();
            reviewed = ", put back on request";
        } else {
            assert!(
                !put_back,
                "{step:?}: {outcome:?}: the photo is gone and nothing says so"
            );
        }
        assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{step:?}");

        let on_disk = read(&photo);
        let written = on_disk != original;
        assert_eq!(
            lab.keywords(&photo),
            if written { "old; new;" } else { "old;" },
            "{step:?}: one complete version"
        );
        assert!(!is_committed(&outcome) || written, "{step:?}: {outcome:?}");
        // What a Windows replace kept of the old photo has its bytes, where it stays: the share went
        // away while it was to be removed, and the journal said COMMITTED before. The user takes it
        // away by hand.
        for file in moved_aside(&lab.photos()) {
            assert_eq!(read(&file), original, "{step:?}");
            std::fs::remove_file(file).unwrap();
        }
        // And then the user goes on: the edit is written once, or the write is undone.
        if written {
            assert!(lab.engine.pending().unwrap().is_empty(), "{step:?}");
            let report = lab.engine.restore_last_write(&photo).unwrap();
            assert_eq!(report.restored(), 1, "{step:?}: {:?}", report.files);
            assert_eq!(read(&photo), original, "{step:?}");
        } else {
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "{step:?}: the intent is kept");
            let again = write_one(&lab);
            assert!(is_committed(&again), "{step:?}: {again:?}");
            assert_eq!(lab.keywords(&photo), "old; new;", "{step:?}");
        }
        let version = format!("the {} photo{reviewed}", if written { "new" } else { "old" });
        common::report(&format!(
            "RECOVERY RUN: the share went away at {step:?} ({away}) and came back ({back}): the write {}, then {version}, recovery {}",
            kind(&outcome),
            if decisions.is_empty() {
                "had nothing to do".to_string()
            } else {
                decisions.join(", ")
            },
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// A second FastTagger process

/// This test binary, started again to run [`second_process`] on the folders of a lab.
struct Other {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
    go: PathBuf,
}

impl Other {
    fn start(lab: &LabDir, action: &str, step: Step) -> Other {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        // The test has the name of its module in front when this file is one of a larger program.
        let module = module_path!().split_once("::").map(|(_, module)| module);
        let test = module.map_or("second_process".to_string(), |module| {
            format!("{module}::second_process")
        });
        command
            .args(["--exact", test.as_str(), "--ignored", "--nocapture"])
            .env("FASTTAGGER_TEST_LAB", lab.path())
            .env("FASTTAGGER_TEST_LAB_PHOTOS", lab.photos())
            .env("FASTTAGGER_TEST_ACTION", action)
            .env("FASTTAGGER_TEST_STEP", format!("{step:?}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            // The head of a process group of its own: only such a process can be asked to end.
            use std::os::windows::process::CommandExt;
            command.creation_flags(common::NEW_PROCESS_GROUP);
        }
        let mut child = command.spawn().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, lines) = std::sync::mpsc::channel();
        let reader = std::thread::Builder::new()
            .name("second-process-output".to_string())
            .spawn(move || {
                for line in std::io::BufReader::new(output).lines().map_while(|line| line.ok()) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
            .unwrap();
        Other {
            child,
            lines,
            reader: Some(reader),
            go: lab.path().join("go"),
        }
    }

    /// Waits for a line that starts with `prefix` and returns the rest of it.
    fn wait_for(&mut self, prefix: &str) -> String {
        let until = Instant::now() + Duration::from_secs(120);
        loop {
            match self.lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    if let Some(rest) = line.strip_prefix(prefix) {
                        return rest.trim().to_string();
                    }
                }
                Err(e) => {
                    let _ = self.child.kill();
                    unreachable!("the second process never said {prefix:?}: {e}");
                }
            }
        }
    }

    /// Ends the process as the operating system does it: no destructor runs, nothing is flushed.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.join();
    }

    /// Asks the process to end, as the system does when the user logs out or shuts it down
    /// (SIGTERM on Unix, a console control event on Windows). FastTagger does not handle the
    /// request: it ends where it is. `false` when no such request reached the process here; it
    /// is then ended by force, and the caller says that the case did not run.
    fn shut_down(mut self) -> bool {
        let asked = common::ask_to_end(self.child.id());
        let until = Instant::now() + Duration::from_secs(if asked { 30 } else { 0 });
        let mut ended = None;
        while ended.is_none() && Instant::now() < until {
            ended = self.child.try_wait().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        let Some(ended) = ended else {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
            self.join();
            return false;
        };
        assert!(!ended.success(), "the process went on after the shutdown request");
        self.join();
        true
    }

    /// Lets the process go on from the step it waits at.
    fn go_on(&self) {
        std::fs::write(&self.go, b"go").unwrap();
    }

    /// Waits for the process to end by itself.
    fn finish(mut self) {
        assert!(self.child.wait().unwrap().success(), "the second process failed");
        self.join();
    }

    fn join(&mut self) {
        if let Some(reader) = self.reader.take() {
            reader.join().unwrap();
        }
    }
}

fn kind(outcome: &FileOutcome) -> String {
    match outcome {
        FileOutcome::Committed { transaction_id, .. } => format!("committed {transaction_id}"),
        FileOutcome::NoOp => "no-op".to_string(),
        FileOutcome::Refused(refusal) => format!("refused {:?}", refusal.code),
        FileOutcome::Conflict(conflict) => format!("conflict {:?}", conflict.code),
        FileOutcome::Failed(e) => format!("failed {}", e.message),
        FileOutcome::NeedsRecovery { .. } => "needs-recovery".to_string(),
    }
}

/// Kills ExifTool processes of this process, by their numbers, and waits until they are dead.
fn kill_exiftool_processes(pids: &[u32]) {
    for pid in pids {
        common::kill_process(*pid);
    }
    // Dead means: gone, or still listed only because its parent has not taken notice yet. Linux
    // says which of the two; elsewhere the kill itself has returned, and a moment is given.
    let listed_as_running = |pid: &u32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            // "pid (name) state ...": the name may hold spaces and brackets.
            .and_then(|stat| Some(stat.rsplit_once(')')?.1.split_whitespace().next()? != "Z"))
            .unwrap_or(false)
    };
    let since = Instant::now();
    while pids.iter().any(listed_as_running) {
        assert!(since.elapsed() < Duration::from_secs(10), "the processes did not die");
        std::thread::sleep(Duration::from_millis(2));
    }
    if !cfg!(target_os = "linux") {
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The body of the second process. Run as an ordinary test it does nothing.
#[test]
#[ignore = "started as a second process by the tests in this file"]
fn second_process() {
    let Some(dir) = std::env::var_os("FASTTAGGER_TEST_LAB").map(PathBuf::from) else {
        return;
    };
    let action = std::env::var("FASTTAGGER_TEST_ACTION").unwrap();
    let wanted = std::env::var("FASTTAGGER_TEST_STEP").unwrap();
    let photos = PathBuf::from(std::env::var_os("FASTTAGGER_TEST_LAB_PHOTOS").unwrap());
    let photo = photos.join(named("a.jpg"));
    let go = dir.join("go");
    let mut engine = common::engine(&dir.join("data"));

    let dies = action == "write-while-exiftool-dies";
    let hits = AtomicUsize::new(0);
    // The photos that a write has in flight beside its first begin when the first one is
    // committed, or when the test lets this process go on: until then it is inside the transaction of
    // its first photo alone, which is where the tests here stop it, kill it or meet it.
    let first_committed = AtomicBool::new(false);
    engine.set_fault(Some(Box::new(move |at| {
        if at == Step::Begun && !on_photo(0) {
            let since = Instant::now();
            while !first_committed.load(Ordering::SeqCst) && !go.exists() {
                if since.elapsed() > Duration::from_secs(120) {
                    return Err(Error::internal("the first photo of the second process did not end"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        if at == Step::CommittedRecorded && on_photo(0) {
            first_committed.store(true, Ordering::SeqCst);
        }
        if format!("{at:?}") != wanted {
            return Ok(());
        }
        if dies {
            // The second photo's preparation meets ExifTool processes that have died.
            if hits.fetch_add(1, Ordering::SeqCst) == 1 {
                let pids = common::oracle::exiftool::running();
                kill_exiftool_processes(&pids);
                println!("KILLED {}", pids.len());
            }
            return Ok(());
        }
        println!("AT {wanted}");
        // Wait here to be killed, or to be told to go on.
        let since = Instant::now();
        while !go.exists() {
            if since.elapsed() > Duration::from_secs(120) {
                return Err(Error::internal("nobody told the second process to go on"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    })));

    let cancel = AtomicBool::new(false);
    let files = match action.as_str() {
        "write" | "write-while-exiftool-dies" => engine.write(&cancel, &mut |_, _| {}).unwrap().files,
        "restore" => engine.restore_last_write(&photo).unwrap().files,
        "recover" => {
            engine.recover().unwrap();
            Vec::new()
        }
        "remove" => {
            let retained = engine.retained(&photos).unwrap();
            let ids: Vec<String> = copies_of(&retained).into_iter().map(|copy| copy.backup_id).collect();
            let report = engine.remove_retained(&ids, &cancel, &mut |_| {}).unwrap();
            println!("REMOVED {} {}", report.removed, report.kept.len());
            Vec::new()
        }
        other => unreachable!("an unknown action: {other}"),
    };
    for (_, outcome) in &files {
        println!("FILE {}", kind(outcome));
    }
    println!("DONE");
}

#[test]
fn a_write_killed_at_any_step_is_recovered_after_a_restart() {
    if !writes_here() {
        return;
    }
    for step in Step::ALL {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        // The application that staged the edit is closed; another one writes and is killed.
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        check_recovered_write(&lab, &photo, &original, step);
    }
}

#[test]
fn a_write_ended_by_a_shutdown_request_at_any_step_is_recovered_after_a_restart() {
    if !writes_here() {
        return;
    }
    // A system that shuts down asks the process to end (SPEC.md §17.4). The process ends in the
    // middle of its transaction; the next start finds what a kill would have left.
    for step in Step::ALL {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));
        if !other.shut_down() {
            common::report("RECOVERY NOT_RUN: the shutdown request (no request to end reaches a process here)");
            return;
        }
        let lab = Lab::reopen(dir);
        check_recovered_write(&lab, &photo, &original, step);
    }
    common::report(&format!(
        "RECOVERY RUN: a shutdown request at each of the {} steps",
        Step::ALL.len()
    ));
}

#[test]
fn what_another_fasttagger_wrote_meanwhile_is_not_written_again() {
    if !writes_here() {
        return;
    }
    // Two windows of one user share the store. Both have every staged edit in their list when
    // "Write Changed Metadata" is pressed in both.
    let mut lab = Lab::new();
    let photos: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"]
        .iter()
        .map(|name| lab.photo(name, vec![xmp(&["old"])]))
        .collect();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    for photo in &photos {
        // A text that is appended twice would show it: "once once".
        assert_eq!(lab.stage_field(photo, "title", "+++once").staged.len(), 1);
    }
    // This window has read its list and is inside the transaction of the first photo when the
    // other window writes everything that it finds staged. The photos that this window has in
    // flight beside the first begin after that.
    let other = Mutex::new(common::engine(&lab.data_dir()));
    let theirs: Arc<Mutex<Vec<String>>> = Arc::default();
    let (said, started) = (theirs.clone(), AtomicBool::new(false));
    let ended = Arc::new((Mutex::new(false), Condvar::new()));
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::Begun && !on_photo(0) {
            wait_for(&ended, "the other window's write ended");
        }
        if step == Step::Recorded && !started.swap(true, Ordering::SeqCst) {
            let report = other.lock().unwrap().write(&AtomicBool::new(false), &mut |_, _| {});
            set(&ended);
            said.lock()
                .unwrap()
                .extend(report?.files.iter().map(|(_, outcome)| kind(outcome)));
        }
        Ok(())
    })));
    let mine: Vec<String> = lab.write().files.iter().map(|(_, outcome)| kind(outcome)).collect();
    lab.engine.set_fault(None);

    // The other window could not have the photo that this one was writing, and wrote the rest.
    let theirs = theirs.lock().unwrap().clone();
    assert_eq!(theirs.len(), 3, "{theirs:?}");
    assert_eq!(theirs[0], "conflict WriterActive");
    assert!(
        theirs[1].starts_with("committed") && theirs[2].starts_with("committed"),
        "{theirs:?}"
    );
    // This window wrote its photo, and found the others done: it writes nothing a second time.
    assert!(mine[0].starts_with("committed"), "{mine:?}");
    assert_eq!(mine[1..], ["no-op", "no-op"], "{mine:?}");
    for photo in &photos {
        assert_eq!(lab.field(photo, "title"), "once");
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    // Each photo was written once: it has one retained original, which is the photo as it was.
    let mut retained: Vec<Vec<u8>> = lab
        .engine
        .store()
        .backup_paths()
        .unwrap()
        .iter()
        .map(|copy| read(Path::new(copy)))
        .collect();
    assert_eq!(retained.len(), 3);
    let mut expected = originals;
    retained.sort();
    expected.sort();
    assert!(retained == expected, "a retained copy is not a photo as it was");
    assert!(lab.engine.recover().unwrap().is_empty());
}

#[test]
fn a_restore_killed_at_any_step_is_recovered_after_a_restart() {
    if !writes_here() {
        return;
    }
    for step in Step::ALL {
        let Scene { lab, photo, original } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++new")));
        nothing_moved_aside(&lab);
        let written = read(&photo);
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "restore", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        check_recovered_restore(&lab, &photo, &original, &written, step);
    }
}

#[test]
fn a_second_process_cannot_write_a_photo_that_another_one_is_writing() {
    if !writes_here() {
        return;
    }
    // Before, during and after the replace.
    for step in [Step::Recorded, Step::Verified, Step::BeforeReplace, Step::Replaced] {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        // The other process (the same store, as two windows of one user have) starts the write
        // and stops inside the transaction, holding the writer lock.
        let mut other = Other::start(&lab.dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));

        let then = read(&photo);
        assert_eq!(then == original, !replaced_at(step));
        let outcome = write_one(&lab);
        assert_eq!(
            conflict_code(&outcome),
            Some(ConflictCode::WriterActive),
            "{step:?}: {outcome:?}"
        );
        assert_eq!(read(&photo), then, "{step:?}: this process touched nothing");
        // Its recovery leaves the other one's open transaction alone.
        let recovered = lab.engine.recover().unwrap();
        assert_eq!(recovered.len(), 1, "{step:?}");
        assert!(recovered[0].decision.is_none(), "{step:?}: {}", recovered[0].detail);
        assert_eq!(read(&photo), then);

        other.go_on();
        assert!(other.wait_for("FILE ").starts_with("committed"), "{step:?}");
        other.finish();
        assert_eq!(lab.keywords(&photo), "old; new;");
        assert!(
            lab.engine.pending().unwrap().is_empty(),
            "the edit was written once, by the other process"
        );
        assert!(lab.engine.recover().unwrap().is_empty());

        // After the replace: an edit staged now starts from the new version.
        assert!(is_committed(&lab.tag(&photo, "+++third")));
        assert_eq!(lab.keywords(&photo), "old; new; third;");
    }
}

/// `path` with its last part in the other case of its letters.
fn in_other_case(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap().to_str().unwrap();
    let other = |c: char| {
        if c.is_lowercase() {
            c.to_uppercase().collect::<String>()
        } else {
            c.to_lowercase().collect()
        }
    };
    path.with_file_name(name.chars().map(other).collect::<String>())
}

/// Whether the file system takes the two paths for one file or folder.
fn is_one_file(path: &Path, other: &Path) -> bool {
    let identity = |path: &Path| {
        fasttagger_core::fsops::identity(path)
            .unwrap()
            .map(|found| (found.volume, found.file))
    };
    identity(path).is_some_and(|found| identity(other) == Some(found))
}

/// The same where the file system ignores the case of letters (SPEC.md §8.7): the two processes
/// have the photo under two spellings, of its folder and of its name.
#[test]
fn a_second_process_cannot_write_a_photo_under_another_spelling_of_its_path() {
    if !writes_here() {
        return;
    }
    for step in [Step::Recorded, Step::Verified, Step::BeforeReplace, Step::Replaced] {
        let Scene { lab, photo, original } = scene();
        let folder = in_other_case(&lab.photos());
        let way = folder.join(in_other_case(&photo).file_name().unwrap());
        if !is_one_file(&photo, &way) {
            common::report("RECOVERY NOT_RUN: two processes with two spellings of a photo (case counts here)");
            return;
        }
        lab.stage(&photo, "+++new");
        let mut other = Other::start(&lab.dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));

        // This edit has the other spelling of the folder in its path, and its own transaction.
        let staged = lab.stage(&way, "+++second").staged;
        assert_eq!(staged.len(), 1, "{step:?}");
        assert_eq!(Path::new(&staged[0].path).parent(), Some(folder.as_path()), "{step:?}");
        let then = read(&photo);
        assert_eq!(then == original, !replaced_at(step));
        let report = lab.write();
        assert_eq!(report.files.len(), 2, "{step:?}: {:?}", report.files);
        for (path, outcome) in &report.files {
            assert_eq!(
                conflict_code(outcome),
                Some(ConflictCode::WriterActive),
                "{step:?}: {path}: {outcome:?}"
            );
        }
        assert_eq!(read(&photo), then, "{step:?}: this process touched nothing");

        other.go_on();
        assert!(other.wait_for("FILE ").starts_with("committed"), "{step:?}");
        other.finish();
        assert_eq!(lab.keywords(&way), "old; new;");

        // The second edit was made of the version that was there. It is written when that is the
        // version of the first one, and never over it.
        let outcome = write_one(&lab);
        if replaced_at(step) {
            // Where Linux had forgotten the photo, this test made it known by its other spelling, and
            // the photo is refused so that it keeps its name (a rename on exFAT in Linux gives it the
            // spelling that Linux remembers).
            if cfg!(target_os = "linux") && refusal_code(&outcome) == Some(RefusalCode::NotWritable) {
                assert!(
                    format!("{outcome:?}").contains(&named("A.JPG")),
                    "{step:?}: {outcome:?}"
                );
                assert_eq!(lab.keywords(&photo), "old; new;");
            } else {
                assert!(is_committed(&outcome), "{step:?}: {outcome:?}");
                assert_eq!(lab.keywords(&photo), "old; new; second;");
            }
        } else {
            assert_eq!(
                conflict_code(&outcome),
                Some(ConflictCode::SourceChanged),
                "{step:?}: {outcome:?}"
            );
            assert_eq!(lab.keywords(&photo), "old; new;");
        }
        assert_eq!(
            listed_photos(&lab.photos()),
            [named("a.jpg")],
            "{step:?}: one photo, with its name"
        );
        assert!(lab.engine.recover().unwrap().is_empty());
    }
    common::report("RECOVERY RUN: two processes with two spellings of a photo write it one after the other");
}

/// SPEC.md §8.7: "Equivalent spellings of a path (for example another letter case on a
/// case-insensitive volume) must resolve to the same lock key". Which spellings are equivalent is
/// the file system's answer. A spelling that is another file there needs nothing.
#[test]
fn a_photo_has_one_writer_whatever_spelling_the_file_system_takes() {
    use fasttagger_core::fsops::{lock_key, lock_writer, spelled};
    let of_names: [(&str, &[&str]); 9] = [
        ("a.jpg", &["A.JPG", "a.JPG", "A.jpg", "a.jpg.", "a.jpg "]),
        ("DSC00001.JPG", &["dsc00001.jpg", "Dsc00001.jpg"]),
        ("1234", &["1234.", "1234 "]),
        // Accented letters, in the other case and in two parts.
        (
            "\u{d6}lbild \u{e9}.jpg",
            &[
                "\u{f6}LBILD \u{c9}.JPG",
                "O\u{308}lbild e\u{301}.jpg",
                "o\u{308}lbild E\u{301}.jpg",
            ],
        ),
        // Letters that have more than one other case, or a longer one.
        ("\u{3c3}.jpg", &["\u{3a3}.jpg", "\u{3c2}.jpg"]),
        ("Key.jpg", &["\u{212a}ey.jpg"]),
        ("Stra\u{df}e.jpg", &["STRASSE.JPG", "strasse.jpg", "STRA\u{1e9e}E.JPG"]),
        // Short names of FAT.
        ("A long name of a photo.jpg", &["ALONGN~1.JPG", "alongn~1.jpg"]),
        ("longnameofphoto.jpg", &["LONGNAME.JPG", "longname.jpg", "LONGNA~1.JPG"]),
    ];
    let mut taken: Vec<String> = Vec::new();
    for (name, others) in of_names {
        let lab = Lab::new();
        let locks = lab.data_dir().join(fasttagger_core::store::LOCK_FOLDER);
        let photo = lab.photo(name, vec![]);
        let key = lock_key(&photo).unwrap();
        // The spelling that the folder lists, which need not be the one the photo was made with:
        // exFAT on macOS lists another way of writing an accented letter.
        let listed: Vec<_> = std::fs::read_dir(lab.photos())
            .unwrap()
            .map(|entry| photo.with_file_name(entry.unwrap().file_name()))
            .filter(|entry| is_one_file(&photo, entry))
            .collect();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(spelled(&photo).unwrap(), listed[0]);
        let folder = in_other_case(&lab.photos());
        let others = others.iter().map(|name| photo.with_file_name(name));
        let ways: Vec<PathBuf> = std::iter::once(photo.clone())
            .chain(others)
            .flat_map(|way| [folder.join(way.file_name().unwrap()), way])
            .filter(|way| *way != photo && is_one_file(&photo, way))
            .collect();
        for way in ways {
            assert_eq!(
                spelled(&way).unwrap().file_name(),
                listed[0].file_name(),
                "{}",
                way.display()
            );
            assert_eq!(lock_key(&way).unwrap(), key, "{}", way.display());
            let held = lab.hold_lock(&photo);
            assert!(
                lock_writer(&locks, &way).unwrap().is_none(),
                "a second writer must wait: {}",
                way.display()
            );
            drop(held);
            taken.push(way.strip_prefix(lab.dir.beside()).unwrap().display().to_string());
        }
        // The folders of this lab go, and nothing of them stays: macOS exFAT (FSKit) kept the photo
        // with the accented name, and its folders with it, when they were dropped. The photo
        // is removed first by the spelling the folder lists, as a removal that lists a folder does,
        // and where that is refused by the one it was made with.
        if let Err(e) = std::fs::remove_file(&listed[0]) {
            let made = std::fs::remove_file(&photo);
            common::report(&format!(
                "RECOVERY RUN: the photo {:?} was not removed by the spelling the folder lists, {:?} ({e}); by the one it was made with: {made:?}",
                photo.file_name().unwrap(),
                listed[0].file_name().unwrap()
            ));
        }
        lab.shut_down().remove();
    }
    if taken.is_empty() {
        common::report("RECOVERY NOT_RUN: one writer for several spellings of a photo (each is another file here)");
        return;
    }
    common::report(&format!(
        "RECOVERY RUN: one writer for several spellings of a photo, the {} that are taken here: {taken:?}",
        taken.len()
    ));
}

/// The names of the photos in a folder, as the folder lists them.
fn listed_photos(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_lowercase().ends_with(&named(".jpg")) && thumbs::is_photo_name(name))
        .collect();
    names.sort();
    names
}

/// Another program has the photo open under a spelling that its folder does not list, and Linux
/// knows the photo by it: a rename on exFAT would write that name. `None` where the photo has no
/// such spelling, or where Linux goes on knowing it by the listed one. (It forgets that one when
/// memory is short. A run on such a mount has somebody who writes 2 to /proc/sys/vm/drop_caches
/// now and then; waiting for it has an end.)
#[cfg(target_os = "linux")]
fn known_in_other_case(photo: &Path) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let way = photo.with_file_name(photo.file_name().unwrap().to_str().unwrap().to_uppercase());
    for _ in 0..50 {
        let open = std::fs::File::open(&way).ok()?;
        let known = std::fs::read_link(format!("/proc/self/fd/{}", open.as_raw_fd())).unwrap();
        if known.file_name() == way.file_name() {
            return Some(open);
        }
        drop(open);
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// SPEC.md §9.4, §9.7, §9.8: a write, a restore and a put-back leave the photo the name that its folder
/// lists, also when another program has used it under another spelling.
#[cfg(target_os = "linux")]
#[test]
fn a_photo_keeps_its_listed_name_when_the_system_knows_it_by_another_spelling() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    let written = read(&photo);
    let Some(open) = known_in_other_case(&photo) else {
        common::report(
            "RECOVERY NOT_RUN: a photo that the system knows by another spelling (it has none here, or the listed one is not forgotten)",
        );
        return;
    };
    let fat = fasttagger_core::fsops::filesystem(&photo).unwrap().kind == "vfat";
    // A write and a restore change the photo, or they say why not and do nothing.
    lab.stage(&photo, "+++more");
    let review = lab.engine.review().unwrap();
    let outcome = write_one(&lab);
    if fat {
        assert_eq!(review.plans[0].state, PlanState::Change);
        assert!(is_committed(&outcome), "{outcome:?}");
    } else {
        assert!(
            matches!(&review.plans[0].state, PlanState::Refused(refusal) if refusal.code == RefusalCode::NotWritable),
            "{:?}",
            review.plans[0].state
        );
        assert_eq!(refusal_code(&outcome), Some(RefusalCode::NotWritable), "{outcome:?}");
        let FileOutcome::Refused(refusal) = &outcome else {
            unreachable!()
        };
        assert!(refusal.message.contains("\"A.JPG\""), "{}", refusal.message);
        assert!(read(&photo) == written, "a refused write touches nothing");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays");
    }
    assert_eq!(listed_photos(&lab.photos()), [named("a.jpg")]);
    let before = read(&photo);
    let report = lab.engine.restore_last_write(&photo).unwrap();
    if fat {
        assert_eq!(report.restored(), 1);
        assert!(read(&photo) == written);
    } else {
        assert_eq!(
            refusal_code(&report.files[0].1),
            Some(RefusalCode::NotWritable),
            "{report:?}"
        );
        assert!(read(&photo) == before);
    }
    assert_eq!(listed_photos(&lab.photos()), [named("a.jpg")]);

    // When the system has forgotten it, the same edit is written, and the name is held from the
    // check to the replace: a program that asks by another spelling then changes nothing.
    drop(open);
    if !fat {
        let forgotten = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            fasttagger_core::fsops::hold_name(&photo).is_ok()
        });
        assert!(forgotten, "the system forgets the other spelling");
        let way = photo.with_file_name(named("A.JPG"));
        lab.engine.set_fault(Some(Box::new(move |at| {
            if Step::ALL.contains(&at) && !replaced_at(at) {
                // Long enough for what is not held to be forgotten in between.
                std::thread::sleep(Duration::from_millis(250));
                assert!(std::fs::metadata(&way).is_ok());
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        assert!(is_committed(&outcome), "{outcome:?}");
        lab.engine.set_fault(None);
        assert_eq!(listed_photos(&lab.photos()), [named("a.jpg")]);
    }

    // A put-back: the photo is missing, and the system is asked for it under the other spelling.
    if !puts_back_here() {
        return;
    }
    lab.stage(&photo, "+++last");
    lab.engine.set_fault(Some(stop_at(Step::BeforeReplace)));
    assert!(is_interrupted(&write_one(&lab)));
    lab.engine.set_fault(None);
    let way = photo.with_file_name(named("A.JPG"));
    let last = read(&photo);
    std::fs::remove_file(&way).unwrap();
    assert!(std::fs::metadata(&way).is_err());
    let recovered = lab.engine.recover().unwrap();
    let id = recovered[0].transaction_id.clone();
    assert!(std::fs::metadata(&way).is_err());
    lab.engine.resolve(&id, Resolution::PutBack).unwrap();
    assert!(read(&photo) == last);
    assert_ne!(last, original);
    assert_eq!(listed_photos(&lab.photos()), [named("a.jpg")]);
    common::report("RECOVERY RUN: a photo that the system knows by another spelling keeps its name");
}

#[test]
fn a_pending_change_of_a_photo_that_another_process_is_writing_is_not_deleted_or_corrected() {
    if !writes_here() {
        return;
    }
    // Before, during and after the replace.
    for step in [Step::Recorded, Step::Verified, Step::BeforeReplace, Step::Replaced] {
        let Scene { lab, photo, .. } = scene();
        let elsewhere = lab.photo("b.jpg", vec![xmp(&["old"])]);
        lab.stage(&photo, "+++new");
        // The other process has only the edits that were there when its write started.
        let mut other = Other::start(&lab.dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));
        lab.stage(&elsewhere, "+++new");
        let pending = lab.engine.pending().unwrap();
        let ids: Vec<String> = pending.iter().map(|op| op.id.clone()).collect();
        assert_eq!(ids.len(), 2);

        // Both are to be corrected. Only the change of the photo that nobody writes is.
        let refused = lab.engine.replace_pending(&ids[0], "+++corrected").unwrap();
        assert!(refused.staged.is_empty(), "{step:?}: {:?}", refused.staged);
        assert!(
            refused.not_staged[0]
                .1
                .message()
                .starts_with("This photo is being written"),
            "{step:?}: {:?}",
            refused.not_staged
        );
        let corrected = lab.engine.replace_pending(&ids[1], "+++corrected").unwrap();
        assert_eq!(corrected.staged.len(), 1);
        let left = lab.engine.pending().unwrap();
        assert_eq!(
            left.iter().map(|op| op.id.as_str()).collect::<Vec<_>>(),
            [ids[0].as_str(), corrected.staged[0].id.as_str()]
        );

        // The same when both are deleted.
        let all: Vec<String> = left.iter().map(|op| op.id.clone()).collect();
        let report = lab.engine.discard(&all).unwrap();
        assert_eq!(report.discarded, 1, "{step:?}");
        assert_eq!(report.not_discarded.len(), 1, "{step:?}: {report:?}");
        assert_eq!(report.not_discarded[0].0, pending[0].path);
        assert!(
            report.not_discarded[0]
                .1
                .message()
                .starts_with("This photo is being written")
        );
        assert_eq!(lab.engine.pending().unwrap().len(), 1);

        // The edit that was not deleted is written, and then it is too late for both.
        other.go_on();
        assert!(other.wait_for("FILE ").starts_with("committed"), "{step:?}");
        other.finish();
        assert_eq!(lab.keywords(&photo), "old; new;");
        assert_eq!(lab.keywords(&elsewhere), "old;");
        let report = lab.engine.discard(&ids).unwrap();
        assert_eq!((report.discarded, report.not_discarded.len()), (0, 0));
        assert!(lab.engine.replace_pending(&ids[0], "+++corrected").is_err());
        assert!(lab.engine.pending().unwrap().is_empty());
        assert!(lab.engine.recover().unwrap().is_empty());
    }
}

#[test]
fn a_change_that_was_deleted_before_the_other_process_comes_to_its_photo_is_not_written() {
    if !writes_here() {
        return;
    }
    // The other process has read the list of both photos' edits and is at the first photo.
    let Scene { lab, photo, .. } = scene();
    let second = lab.photo("b.jpg", vec![xmp(&["old"])]);
    lab.stage(&photo, "+++new");
    let of_second = lab.stage(&second, "+++new").staged[0].id.clone();
    let before = read(&second);
    let mut other = Other::start(&lab.dir, "write", Step::BeforeReplace);
    other.wait_for("AT BeforeReplace");
    assert_eq!(lab.engine.discard(&[of_second]).unwrap().discarded, 1);
    other.go_on();
    assert!(other.wait_for("FILE ").starts_with("committed"));
    assert_eq!(other.wait_for("FILE "), "no-op");
    other.finish();
    assert_eq!(read(&second), before);
    assert!(lab.engine.pending().unwrap().is_empty());
}

#[test]
fn pending_changes_of_photos_whose_folder_is_gone_can_be_deleted() {
    let lab = Lab::new();
    let away = lab.photos().join("away");
    std::fs::create_dir_all(&away).unwrap();
    let photo = lab.photo("away/a.jpg", vec![xmp(&["old"])]);
    let id = lab.stage(&photo, "+++new").staged[0].id.clone();
    std::fs::rename(&away, lab.photos().join("moved")).unwrap();
    let report = lab.engine.discard(&[id]).unwrap();
    assert_eq!((report.discarded, report.not_discarded.len()), (1, 0));
}

/// The writer lock is about the programs of this computer (SPEC.md §8.7), so there is one for a
/// photo on a share too, and what is pending for it can be deleted under it.
#[cfg(target_os = "linux")]
#[test]
fn pending_changes_of_photos_in_a_shared_place_can_be_deleted() {
    let Scene { lab, photo, .. } = scene();
    let mut op = lab.stage(&photo, "+++new").staged[0].clone();
    // /proc stands for the share: Linux does not say that it is of this computer alone.
    op.id = "in-a-shared-place".to_string();
    op.path = "/proc/version".to_string();
    lab.engine.store().stage(&[op.clone()]).unwrap();
    let report = lab.engine.discard(&[op.id]).unwrap();
    assert_eq!((report.discarded, report.not_discarded.len()), (1, 0), "{report:?}");
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
}

/// The ways to a photo that another program may take: the photo's own path and, when the photos are
/// on the network share that the test is told together with the folder that the share is of
/// (`tools/wintest.sh`), the way there on the server itself. What is written that way comes to this
/// program as what another computer writes: from behind the share.
fn ways_to(photo: &Path) -> Vec<PathBuf> {
    let told = std::env::var_os("FASTTAGGER_TEST_SHARE").unwrap_or_default();
    let told: Vec<PathBuf> = std::env::split_paths(&told).collect();
    let mut ways = vec![photo.to_path_buf()];
    if let [share, folder] = told.as_slice()
        && let Ok(inside) = photo.strip_prefix(share)
    {
        ways.push(folder.join(inside));
    }
    ways
}

/// The ways of [`ways_to`], each by its place in the list, and `RUN` for what more than one means.
fn each_way_to_a_photo(what: &str) -> std::ops::Range<usize> {
    let ways = ways_to(&scene().photo).len();
    if ways > 1 {
        common::report(&format!(
            "RECOVERY RUN: {what}, also on the server of the photo's share"
        ));
    }
    0..ways
}

/// SPEC.md §8.7: "Equivalent spellings of a path ... must resolve to the same lock key", also where the
/// photos are on a share, which one computer can reach in several ways.
#[cfg(windows)]
#[test]
fn a_photo_on_a_share_has_one_writer_whatever_way_leads_to_it() {
    use fasttagger_core::fsops::{lock_key, lock_writer};
    let told = std::env::var_os("FASTTAGGER_TEST_SHARE").unwrap_or_default();
    let told: Vec<PathBuf> = std::env::split_paths(&told).collect();
    let [share, folder] = told.as_slice() else {
        common::report("RECOVERY NOT_RUN: one writer for a photo on a share (no FASTTAGGER_TEST_SHARE)");
        return;
    };
    let photos = tempfile::tempdir_in(share).unwrap();
    let photo = photos.path().join("A Photo.jpg");
    std::fs::write(&photo, b"photo").unwrap();
    let inside = photo.strip_prefix(share).unwrap();
    let name = share.file_name().map_or_else(
        || {
            share
                .to_string_lossy()
                .rsplit('\\')
                .next()
                .unwrap_or_default()
                .to_string()
        },
        |name| name.to_string_lossy().into_owned(),
    );
    let computer = std::env::var("COMPUTERNAME").unwrap();
    let ways = [
        PathBuf::from(format!(r"\\127.0.0.1\{name}")).join(inside),
        PathBuf::from(format!(r"\\{computer}\{name}")).join(inside),
        PathBuf::from(format!(r"\\?\UNC\localhost\{name}")).join(inside),
        PathBuf::from(photo.to_string_lossy().to_uppercase()),
        folder.join(inside),
    ];
    let locks = tempfile::tempdir().unwrap();
    let key = lock_key(&photo).unwrap();
    for way in &ways {
        let held = lock_writer(locks.path(), &photo).unwrap().expect("nobody has it");
        assert_eq!(lock_key(way).unwrap(), key, "{}", way.display());
        assert!(
            lock_writer(locks.path(), way).unwrap().is_none(),
            "a second writer must wait: {}",
            way.display()
        );
        drop(held);
    }
    common::report(&format!(
        "RECOVERY RUN: a photo on a share has one writer, whichever of {} ways leads to it",
        ways.len() + 1
    ));
}

#[test]
fn a_writer_that_shares_no_lock_is_stopped_by_the_last_check() {
    if !writes_here() {
        return;
    }
    // Two engines with different data folders do not see each other's writer lock: two user
    // accounts, or two computers on one share (SPEC.md §8.7: an external writer). The last check
    // before the replace is what is left.
    for way in each_way_to_a_photo("a writer that shares no lock") {
        a_second_writer_without_the_lock(way);
    }
}

fn a_second_writer_without_the_lock(way: usize) {
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let mut theirs = common::engine(&lab.dir.path().join("their-data"));
    common::keep_copies(&mut theirs);
    lab.stage(&photo, "+++mine");
    let staged = theirs
        .stage(&StageRequest {
            files: vec![ways_to(&photo).swap_remove(way)],
            field_id: "keywords".to_string(),
            text: "+++theirs".to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), 1);

    // This one has retained its copy and recorded COMMITTING when the other one commits.
    let theirs = Arc::new(Mutex::new(theirs));
    let their_outcome = Arc::new(Mutex::new(None));
    let (writer, seen) = (theirs.clone(), their_outcome.clone());
    lab.engine.set_fault(Some(Box::new(move |at| {
        if at == Step::CommittingRecorded {
            let report = writer.lock().unwrap().write(&AtomicBool::new(false), &mut |_, _| {})?;
            *seen.lock().unwrap() = report.files.into_iter().next().map(|(_, outcome)| outcome);
        }
        Ok(())
    })));
    let mine = write_one(&lab);
    lab.engine.set_fault(None);
    let their_outcome = their_outcome.lock().unwrap().take();
    assert!(their_outcome.as_ref().is_some_and(is_committed), "{their_outcome:?}");
    assert_eq!(conflict_code(&mine), Some(ConflictCode::SourceChanged), "{mine:?}");
    assert_eq!(
        lab.keywords(&photo),
        "old; theirs;",
        "the other writer's version is intact"
    );

    // After the other one's replace: this one's edit is stale, and stays a conflict.
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    assert_eq!(conflict_code(&write_one(&lab)), Some(ConflictCode::SourceChanged));
    assert_eq!(lab.keywords(&photo), "old; theirs;");
    let report = theirs
        .lock()
        .unwrap()
        .restore_last_write(&ways_to(&photo).swap_remove(way))
        .unwrap();
    assert_eq!(report.restored(), 1);
    assert_eq!(read(&photo), original);
}

#[test]
fn exiftool_processes_that_die_fail_one_preparation_which_is_retried() {
    if !writes_here() {
        return;
    }
    if common::NATIVE {
        // No process can die: there is none (native_backend.rs::no_process_is_started).
        return;
    }
    let lab = Lab::new();
    let first = lab.photo("a.jpg", vec![xmp(&["old"])]);
    let second = lab.photo("b.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    lab.engine
        .stage(&StageRequest {
            files: vec![first.clone(), second.clone()],
            field_id: "keywords".to_string(),
            text: "+++new".to_string(),
        })
        .unwrap();
    // In a process of its own, so that only its ExifTool processes are killed: both lanes are
    // running after the first photo, and they die just before the second one is prepared.
    let mut other = Other::start(&lab.dir, "write-while-exiftool-dies", Step::Recorded);
    assert_eq!(other.wait_for("KILLED "), "2", "the read lane and the prepare lane");
    let outcomes = [other.wait_for("FILE "), other.wait_for("FILE ")];
    other.finish();
    assert!(outcomes.iter().all(|o| o.starts_with("committed")), "{outcomes:?}");
    assert_eq!(lab.keywords(&first), "old; new;");
    assert_eq!(lab.keywords(&second), "old; new;");

    // The second photo's journal shows the failed attempt and the retry at a fresh path.
    let id = outcomes[1].trim_start_matches("committed ");
    let states: Vec<String> = lab
        .engine
        .store()
        .transaction_events(id)
        .unwrap()
        .into_iter()
        .map(|(state, _)| state)
        .collect();
    assert_eq!(
        states,
        common::events_to_the_commit(&["PREPARING", "PREPARATION_FAILED", "PREPARED", "COMMITTING"])
    );
    let record = lab.engine.store().transaction(id).unwrap().unwrap();
    let attempt = record.prepared_path.map(PathBuf::from);
    assert_eq!(
        attempt
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str()),
        Some("2"),
        "the second attempt's own folder"
    );
}

// ---------------------------------------------------------------------------------------------
// Changes from outside during a transaction

/// Another program saves a different version of the photo, and returns it. `in_place` is the
/// hard case: the same file, the same size and the modification time put back, so that only
/// the content can tell.
fn save_from_outside(photo: &Path, in_place: bool) -> Vec<u8> {
    let mut bytes = read(photo);
    let at = bytes.windows(3).position(|w| w == b"old").unwrap();
    bytes[at + 2] = b'D';
    if in_place {
        let modified = std::fs::metadata(photo).unwrap().modified().unwrap();
        let mut file = std::fs::OpenOptions::new().write(true).open(photo).unwrap();
        file.write_all(&bytes).unwrap();
        file.set_modified(modified).unwrap();
        file.sync_all().unwrap();
    } else {
        let temporary = photo.with_extension("saving");
        std::fs::write(&temporary, &bytes).unwrap();
        std::fs::rename(&temporary, photo).unwrap();
    }
    bytes
}

#[test]
fn a_change_from_outside_during_the_transaction_is_a_conflict_and_is_never_overwritten() {
    if !writes_here() {
        return;
    }
    // During the preparation, after the verification, while the copy is retained, and after
    // COMMITTING is recorded: each time the other program's save is complete before the last
    // check, so it must win.
    for way in each_way_to_a_photo("a change from outside") {
        a_change_from_outside_wins(way);
    }
}

fn a_change_from_outside_wins(way: usize) {
    let steps = [
        Step::Recorded,
        Step::Prepared,
        Step::PreparedFlushed,
        Step::PreparedRecorded,
        Step::Verified,
        Step::BackupCreated,
        Step::CommittingRecorded,
    ];
    for step in steps {
        for in_place in [false, true] {
            let case = format!("{step:?}, in place: {in_place}, way {way}");
            let Scene {
                mut lab,
                photo,
                original,
            } = scene();
            lab.stage(&photo, "+++new");
            let saved = Arc::new(Mutex::new(Vec::new()));
            let (target, keep) = (ways_to(&photo).swap_remove(way), saved.clone());
            lab.engine.set_fault(Some(Box::new(move |at| {
                if at == step {
                    *keep.lock().unwrap() = save_from_outside(&target, in_place);
                }
                Ok(())
            })));
            let outcome = write_one(&lab);
            let foreign = saved.lock().unwrap().clone();
            assert!(!foreign.is_empty() && foreign != original, "{case}");
            assert_eq!(
                conflict_code(&outcome),
                Some(ConflictCode::SourceChanged),
                "{case}: {outcome:?}"
            );
            assert!(
                read(&photo) == foreign,
                "{case}: the other program's version was overwritten"
            );

            // The intent is kept. So is the evidence: the transaction waits in the Recovery view
            // until the user has seen it.
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "{case}");
            let items = lab.engine.recovery_items().unwrap();
            assert_eq!(items.len(), 1, "{case}");
            assert_eq!(
                (items[0].state, items[0].can_put_back),
                (TxState::Conflict, false),
                "{case}"
            );
            assert!(
                lab.engine.recover().unwrap().is_empty(),
                "{case}: a conflict is not replayed or reopened"
            );
            let resolved = lab
                .engine
                .resolve(&items[0].transaction_id, Resolution::AcceptCurrent)
                .unwrap();
            assert_eq!(resolved.state, TxState::Failed, "{case}");
            assert!(lab.engine.recovery_items().unwrap().is_empty(), "{case}");
            assert!(read(&photo) == foreign, "{case}");
        }
    }
}

#[test]
fn a_sidecar_that_appears_before_the_replace_blocks_it() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    let sidecar = lab.photos().join("a.xmp");

    // Between staging and the write: refused before anything is prepared.
    std::fs::write(&sidecar, b"<x:xmpmeta/>").unwrap();
    let outcome = write_one(&lab);
    assert_eq!(
        refusal_code(&outcome),
        Some(RefusalCode::AssociatedSidecar),
        "{outcome:?}"
    );
    assert_eq!(read(&photo), original);
    std::fs::remove_file(&sidecar).unwrap();

    // During the write: a conflict at the last check.
    for step in [Step::Verified, Step::BackupCreated, Step::CommittingRecorded] {
        let appears = sidecar.clone();
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == step {
                std::fs::write(&appears, b"<x:xmpmeta/>").unwrap();
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        assert_eq!(
            conflict_code(&outcome),
            Some(ConflictCode::SidecarAppeared),
            "{step:?}: {outcome:?}"
        );
        assert_eq!(read(&photo), original, "{step:?}");
        assert_eq!(read(&sidecar), b"<x:xmpmeta/>", "{step:?}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{step:?}");
        std::fs::remove_file(&sidecar).unwrap();
        for item in lab.engine.recovery_items().unwrap() {
            lab.engine
                .resolve(&item.transaction_id, Resolution::AcceptCurrent)
                .unwrap();
        }
    }

    // Without a sidecar the same staged edit is written.
    lab.engine.set_fault(None);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new;");
}

#[test]
fn links_and_renames_during_the_transaction_are_conflicts() {
    if !writes_here() {
        return;
    }
    // A second name for the same file appears.
    if has_no_permissions(&Lab::new().photos()) {
        common::report("RECOVERY NOT_RUN: a second name for the photo (this file system has none)");
    } else if let Some(reported) = common::reports_second_names(
        "RECOVERY",
        "a second name for the photo that appears during the transaction is a conflict",
    ) {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let second = lab.photos().join("second-name.jpg");
        let (from, to) = (photo.clone(), second.clone());
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::Verified {
                std::fs::hard_link(&from, &to).unwrap();
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        if reported {
            assert_eq!(
                conflict_code(&outcome),
                Some(ConflictCode::SourceChanged),
                "{outcome:?}"
            );
            assert!(read(&photo) == original && read(&second) == original);
        } else {
            // A Samba share seen from Windows: the second name cannot be seen, and the
            // write goes on (SPEC.md §4.3). The photo gets its new version
            // under its own name; the other name keeps the old one, and nothing is lost.
            common::report(
                "RECOVERY NOT_RUN: a second name for the photo that appears during the transaction is a conflict: the file system does not report a file's second name here (SPEC.md §4.3)",
            );
            assert!(is_committed(&outcome), "{outcome:?}");
            assert_eq!(lab.keywords(&photo), "old; new;");
            assert!(read(&second) == original, "the other name keeps the old version");
        }
    }
    // The photo is swapped for a symbolic link just before the last check. (A standard account
    // on Windows may not make such a link.)
    let probe = Lab::new().dir;
    std::fs::write(probe.beside().join("target"), b"").unwrap();
    if common::symlink_file(&probe.beside().join("target"), &probe.beside().join("link")).is_err() {
        common::report("RECOVERY NOT_RUN: the swap of the photo for a symbolic link (it cannot be made here)");
    } else {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let target = lab.photo("target.jpg", vec![xmp(&["target"])]);
        let target_bytes = read(&target);
        let moved = lab.photos().join("moved-away.jpg");
        let (from, to, points_to) = (photo.clone(), moved.clone(), target.clone());
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::CommittingRecorded {
                std::fs::rename(&from, &to).unwrap();
                common::symlink_file(&points_to, &from).unwrap();
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        assert_eq!(
            conflict_code(&outcome),
            Some(ConflictCode::SourceChanged),
            "{outcome:?}"
        );
        assert!(std::fs::symlink_metadata(&photo).unwrap().file_type().is_symlink());
        assert!(read(&target) == target_bytes && read(&moved) == original);
    }
    // The photo is renamed away: nothing is created in its place.
    {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let moved = lab.photos().join("renamed.jpg");
        let (from, to) = (photo.clone(), moved.clone());
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::CommittingRecorded {
                std::fs::rename(&from, &to).unwrap();
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        assert_eq!(
            conflict_code(&outcome),
            Some(ConflictCode::SourceChanged),
            "{outcome:?}"
        );
        assert!(!photo.exists());
        assert_eq!(read(&moved), original);
    }
}

#[test]
fn a_retained_copy_that_cannot_be_made_blocks_the_write() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    lab.stage(&photo, "+++new");
    // FastTagger's folder for retained originals cannot be created: a file has its name.
    let work = lab.photos().join(".fasttagger");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("originals"), b"in the way").unwrap();

    let outcome = write_one(&lab);
    assert_eq!(refusal_code(&outcome), Some(RefusalCode::BackupFailed), "{outcome:?}");
    assert_eq!(read(&photo), original);
    assert_eq!(read(&work.join("originals")), b"in the way");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the intent is kept");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.inventory(&lab.photos()).unwrap().orphan_staging.is_empty());
}

/// Takes away, and gives back, the right to create anything in a folder: the permission bits on
/// Unix, an entry in the access control list that denies it to everybody on Windows. `false` where
/// the file system has no such thing.
fn forbid_new_files(folder: &Path, forbid: bool) -> bool {
    if has_no_permissions(folder) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if forbid { 0o555 } else { 0o755 };
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(windows)]
    {
        // WD and AD: no new file and no new folder. S-1-1-0 is "Everyone" in every language.
        let rule: &[&str] = if forbid {
            &["/deny", "*S-1-1-0:(WD,AD)"]
        } else {
            &["/remove:d", "*S-1-1-0"]
        };
        let done = std::process::Command::new("icacls")
            .arg(folder)
            .args(rule)
            .output()
            .unwrap();
        assert!(done.status.success(), "icacls {rule:?}");
    }
    true
}

/// Whether this is a place on a file system that has names, times and flags, and neither
/// permissions nor named streams nor second names for a file.
fn has_no_permissions(place: &Path) -> bool {
    let kind = fasttagger_core::fsops::filesystem(place).unwrap().kind;
    matches!(kind.as_str(), "exFAT" | "exfat" | "vfat")
}

/// Whether FastTagger leaves its leftovers in `folder` ([`fsops::leftovers_stay`]): on FAT and
/// exFAT where the system does not say whether the drive was checked after an interrupted write
/// (macOS and Linux always, Windows where it cannot be asked), and where Windows marks the drive as
/// one to check. There recovery leaves the staging folder of a transaction that it settles, and the
/// explicit clean-up removes nothing and is refused.
///
/// [`fsops::leftovers_stay`]: fasttagger_core::fsops::leftovers_stay
fn leftovers_stay(folder: &Path) -> bool {
    fasttagger_core::fsops::leftovers_stay(folder).unwrap().is_some()
}

/// The explicit clean-up of leftovers in `folder`: how many it removed, or `None` where they stay
/// ([`leftovers_stay`]). Then it was refused with its own code and removed nothing.
fn clean_up(lab: &Lab, folder: &Path) -> Option<usize> {
    let before = lab.engine.inventory(folder).unwrap().orphan_staging;
    match lab.engine.clean_staging(folder) {
        Ok(removed) => {
            assert!(before.is_empty() || !leftovers_stay(folder), "{before:?}");
            Some(removed)
        }
        Err(e) => {
            assert_eq!(e.refusal, Some(RefusalCode::DriveNotChecked), "{e}");
            assert!(leftovers_stay(folder), "{e}");
            let after = lab.engine.inventory(folder).unwrap().orphan_staging;
            assert_eq!(after, before, "the refused clean-up removed nothing");
            None
        }
    }
}

#[test]
fn a_folder_that_cannot_be_written_to_refuses_the_write() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    if !forbid_new_files(&folder, true) {
        common::report("RECOVERY NOT_RUN: the read-only folder case (this file system has no permissions)");
        return;
    }
    if std::fs::write(folder.join("probe"), b"").is_ok() {
        // An administrator can write anywhere, so the folder is not read-only for this process.
        forbid_new_files(&folder, false);
        common::report("RECOVERY NOT_RUN: the read-only folder case (the tests run with administrator rights)");
        return;
    }
    let outcome = write_one(&lab);
    forbid_new_files(&folder, false);
    assert_eq!(refusal_code(&outcome), Some(RefusalCode::NotWritable), "{outcome:?}");
    assert_eq!(read(&photo), original);
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(
        is_committed(&write_one(&lab)),
        "the same edit is written once the folder allows it"
    );
}

/// The files under `folder`, with their sizes: what a write made or left there. Without the
/// AppleDouble companions of the files and folders that are there, which macOS makes and changes
/// itself where it keeps extended attributes in them, and may make some time after their file
/// ([`names`]). A companion whose file is gone is listed.
fn files_under(folder: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for name in names(&next) {
            let path = next.join(name);
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                folders.push(path);
            } else {
                found.push((path, meta.len()));
            }
        }
    }
    found.sort();
    found
}

/// A way to lock a photo against its replace, as a user of this system does it: what it is, what the
/// refusal says, and what locks (`true`) or unlocks (`false`) a photo, which says whether it could.
struct Lock {
    what: &'static str,
    says: &'static str,
    set: fn(&Path, bool) -> bool,
}

/// The locks that are tried on a Mac: Finder's "Locked", append-only, and an access control list that
/// denies deleting the photo (each observed on macOS to make the replace fail).
#[cfg(target_os = "macos")]
fn locks() -> Vec<Lock> {
    fn chflags(flag: &str, photo: &Path) -> bool {
        let done = std::process::Command::new("chflags").arg(flag).arg(photo).status();
        done.is_ok_and(|status| status.success())
    }
    fn deny_delete(photo: &Path, on: bool) -> bool {
        let mut command = std::process::Command::new("chmod");
        if on {
            command.args(["+a", "group:everyone deny delete"]);
        } else {
            command.arg("-N");
        }
        command.arg(photo).status().is_ok_and(|status| status.success())
    }
    vec![
        Lock {
            what: "locked (uchg)",
            says: "is locked",
            set: |photo, on| chflags(if on { "uchg" } else { "nouchg" }, photo),
        },
        Lock {
            what: "append-only (uappnd)",
            says: "append-only",
            set: |photo, on| chflags(if on { "uappnd" } else { "nouappnd" }, photo),
        },
        Lock {
            what: "an access control list that denies deleting it",
            says: "Deleting this photo is denied",
            set: deny_delete,
        },
    ]
}

/// On Linux the flags `immutable` and `append-only` (`chattr +i`, `+a`). Only an administrator may set
/// them, so a test of a standard account reports them `NOT_RUN`.
#[cfg(target_os = "linux")]
fn locks() -> Vec<Lock> {
    use rustix::fs::IFlags;
    fn flag(photo: &Path, flag: IFlags, on: bool) -> bool {
        let Ok(file) = std::fs::File::open(photo) else {
            return false;
        };
        let Ok(flags) = rustix::fs::ioctl_getflags(&file) else {
            return false;
        };
        let wanted = if on { flags | flag } else { flags - flag };
        rustix::fs::ioctl_setflags(&file, wanted).is_ok()
    }
    vec![
        Lock {
            what: "immutable (chattr +i)",
            says: "is locked",
            set: |photo, on| flag(photo, IFlags::IMMUTABLE, on),
        },
        Lock {
            what: "append-only (chattr +a)",
            says: "append-only",
            set: |photo, on| flag(photo, IFlags::APPEND, on),
        },
    ]
}

/// `icacls` with `rule` on `place`; whether it did it. S-1-1-0 is "Everyone" in every language.
#[cfg(windows)]
fn icacls(place: &Path, rule: &[&str]) -> bool {
    let done = std::process::Command::new("icacls").arg(place).args(rule).output();
    done.is_ok_and(|output| output.status.success())
}

/// On Windows the photo denies deleting it, and so does its folder for what is in it. A deny on the
/// photo alone does not stop the replace (the folder's right outweighs it; observed in a Windows VM),
/// and the test of that is [`a_locked_photo_is_refused_before_anything_is_made`] too. The
/// read-only flag is in `pipeline.rs` (`links_sidecars_and_protected_files_are_refused`).
#[cfg(windows)]
fn locks() -> Vec<Lock> {
    fn deny_delete(photo: &Path, on: bool) -> bool {
        let folder = photo.parent().unwrap();
        if on {
            icacls(photo, &["/deny", "*S-1-1-0:(DE)"]) && icacls(folder, &["/deny", "*S-1-1-0:(DC)"])
        } else {
            icacls(photo, &["/remove:d", "*S-1-1-0"]) & icacls(folder, &["/remove:d", "*S-1-1-0"])
        }
    }
    vec![Lock {
        what: "the photo and its folder deny deleting it",
        says: "Deleting this photo is denied",
        set: deny_delete,
    }]
}

#[test]
fn a_locked_photo_is_refused_before_anything_is_made() {
    if !writes_here() {
        return;
    }
    // Found on a Mac: a photo that may not be deleted failed at the replace, after its
    // prepared file and its retained copy had been made. The system says so before: the write is
    // refused with the reason, nothing is made, and the edit stays.
    let Scene { lab, photo, original } = scene();
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    // `icacls` says that it did it also on exFAT, which keeps no access control list.
    if has_no_permissions(&folder) {
        common::report("RECOVERY NOT_RUN: a locked photo (this file system has no permissions)");
        return;
    }
    for lock in locks() {
        let before = files_under(&folder);
        if !(lock.set)(&photo, true) {
            (lock.set)(&photo, false);
            common::report(&format!(
                "RECOVERY NOT_RUN: a photo that is {}: it cannot be made here",
                lock.what
            ));
            continue;
        }
        let outcome = write_one(&lab);
        let after = files_under(&folder);
        assert!((lock.set)(&photo, false), "{}: it cannot be unlocked", lock.what);
        let FileOutcome::Refused(refusal) = &outcome else {
            unreachable!("{}: {outcome:?}", lock.what)
        };
        assert_eq!(
            refusal.code,
            RefusalCode::NotWritable,
            "{}: {}",
            lock.what,
            refusal.message
        );
        assert!(
            refusal.message.contains(lock.says),
            "{}: {}",
            lock.what,
            refusal.message
        );
        assert_eq!(after, before, "{}: nothing is made for the photo", lock.what);
        assert_eq!(read(&photo), original, "{}", lock.what);
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{}: the edit stays", lock.what);
        assert!(lab.engine.recovery_items().unwrap().is_empty(), "{}", lock.what);
        common::report(&format!(
            "RECOVERY RUN: a photo that is {}: {}",
            lock.what, refusal.message
        ));
    }
    assert!(
        is_committed(&write_one(&lab)),
        "the same edit is written once the photo is unlocked"
    );
    // A deny on the photo alone: Windows lets the folder's right to delete what is in it decide, the
    // replace works, and the photo keeps its access control list (the confirmation compares it).
    #[cfg(windows)]
    {
        assert!(icacls(&photo, &["/deny", "*S-1-1-0:(DE)"]));
        let outcome = lab.tag(&photo, "+++more");
        assert!(icacls(&photo, &["/remove:d", "*S-1-1-0"]));
        assert!(is_committed(&outcome), "{outcome:?}");
        assert!(lab.keywords(&photo).ends_with("new; more;"), "{}", lab.keywords(&photo));
    }
}

#[test]
fn a_replace_that_fails_leaves_its_copy_where_the_user_sees_and_removes_it() {
    if !writes_here() {
        return;
    }
    // A replace that fails with the photo as it was: the transaction ends `FAILED`, and the
    // copy that it retained stays, as every retained original does until the user removes it (SPEC.md
    // §8.8: "They are not removed automatically", "Cleanup is explicit"). The user sees it with its
    // batch and can remove it; then nothing of the write is left.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    if !forbid_new_files(&folder, true) {
        common::report("RECOVERY NOT_RUN: a replace that fails (this file system has no permissions)");
        return;
    }
    let refused = std::fs::write(folder.join("probe"), b"").is_err();
    forbid_new_files(&folder, false);
    if !refused {
        common::report("RECOVERY NOT_RUN: a replace that fails (the tests run with administrator rights)");
        return;
    }
    let before = files_under(&folder);
    // Right before the replace the folder takes no new name: the replace fails, and the photo stays.
    let forbid = folder.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::BeforeReplace {
            forbid_new_files(&forbid, true);
        }
        Ok(())
    })));
    let outcome = write_one(&lab);
    lab.engine.set_fault(None);
    forbid_new_files(&folder, false);
    let FileOutcome::Failed(failure) = &outcome else {
        panic!("{outcome:?}");
    };
    // On Windows the replace fails as when a server refuses it for a moment, and the folder's
    // permissions tell that this refusal lasts: the write is not made anew (SPEC.md §9.4).
    #[cfg(windows)]
    assert!(
        failure
            .message
            .contains("the permissions of the photo's folder deny making files in it")
            && !failure.message.contains("anew"),
        "{}",
        failure.message
    );
    common::report(&format!("RECOVERY RUN: a replace that fails: {}", failure.message));
    assert_eq!(read(&photo), original);
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays");
    assert!(lab.engine.recovery_items().unwrap().is_empty());

    let copies = copies(&lab);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(copies[0].bytes, original.len() as u64);
    assert!(!copies[0].needed && !copies[0].photo_missing, "{copies:?}");
    assert!(lab.engine.retained(&folder).unwrap().unrecorded.is_empty());
    let report = remove(&lab, &[copies[0].backup_id.clone()]);
    assert_eq!(report.removed, 1, "{report:?}");
    assert_eq!(files_under(&folder), before, "nothing of the write is left");
    assert!(is_committed(&write_one(&lab)), "the edit is written later");
}

#[test]
fn a_write_that_fails_before_its_copy_is_recorded_leaves_the_copy_where_the_user_sees_and_removes_it() {
    if !writes_here() {
        return;
    }
    // The copy is written and read back whole, and then cannot be given the photo's attributes: the
    // write fails before the journal's COMMITTING records the copy. The photo stays as it was, and
    // the copy stays, as every retained original does (SPEC.md §8.8). It gets its record with the
    // end of the transaction: the user sees it with its batch, it is offered for no restore, and the
    // user can remove it; then nothing of the write is left.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    let before = files_under(&folder);
    lab.engine.set_fault(Some(Box::new(|step| {
        if step == Step::BackupAttributesCall {
            Err(Error::new(
                ErrorKind::Io,
                "the attributes could not be given (the test)",
            ))
        } else {
            Ok(())
        }
    })));
    let report = lab.write();
    lab.engine.set_fault(None);
    let outcome = &report.files[0].1;
    assert_eq!(refusal_code(outcome), Some(RefusalCode::BackupFailed), "{outcome:?}");
    assert_eq!(read(&photo), original);
    assert!(has_the_time_of(&photo, true), "{:?}", modified(&photo));
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays");
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.recover().unwrap().is_empty());

    let shown = retained(&lab);
    assert_eq!(shown.unrecorded, [], "{shown:?}");
    assert_eq!(shown.batches.len(), 1, "{shown:?}");
    assert_eq!(shown.batches[0].batch_id, report.batch_id);
    let copies = copies_of(&shown);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(Path::new(&copies[0].photo), photo);
    assert_eq!(copies[0].bytes, original.len() as u64);
    assert!(!copies[0].needed && !copies[0].photo_missing, "{copies:?}");
    assert_eq!(read(&place_of(&lab, &copies[0].backup_id)), original);
    assert!(lab.engine.last_write(&photo).unwrap().is_none(), "no restore from it");
    assert!(lab.engine.restorable_batch().unwrap().is_none(), "no restore from it");

    let removed = remove(&lab, &[copies[0].backup_id.clone()]);
    assert_eq!(removed.removed, 1, "{removed:?}");
    assert_eq!(files_under(&folder), before, "nothing of the write is left");
    assert!(lab.engine.inventory(&folder).unwrap().orphan_staging.is_empty());
    assert!(is_committed(&write_one(&lab)), "the edit is written later");
    assert_eq!(lab.keywords(&photo), "old; new;");
    assert_eq!(self::copies(&lab).len(), 1, "the write retains one copy");
}

/// Closes a folder to everybody, or opens it again: nothing in it can then be examined.
#[cfg(unix)]
fn close_to_everybody(folder: &Path, closed: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if closed { 0o000 } else { 0o755 };
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A photo that cannot be examined at a check of the write, as when its share has gone away (found
/// on a Samba share from Windows): it did not change as far as anyone can tell, so it
/// is no conflict. The write fails with the reason, the photo is as it was, the edit stays, and nothing
/// waits for a review or a recovery (SPEC.md §8.6, §9.4). Here the photo's folder is closed to
/// everybody at a step, so that the photo's identity cannot be read at the check that comes next: the
/// copy of its attributes to the prepared file (not a refusal that names an attribute), the
/// verification's, the first of the commit, or the last one before the replace. What the write made
/// and could not remove then is listed for the user. The same with the photo's content alone is a case
/// of `a_photo_that_another_program_holds_open_is_refused_or_written_and_nothing_is_lost` (Windows); a
/// photo that is gone at the last check is a conflict (`links_and_renames_during_the_transaction_are_conflicts`).
#[cfg(unix)]
#[test]
fn a_photo_that_cannot_be_examined_during_the_write_fails_it_and_keeps_the_edit() {
    if !writes_here() {
        return;
    }
    {
        let Scene { lab, photo, .. } = scene();
        let folder = lab.photos();
        if has_no_permissions(&folder) {
            common::report("RECOVERY NOT_RUN: a photo that cannot be examined (this file system has no permissions)");
            return;
        }
        close_to_everybody(&folder, true);
        let examined = std::fs::symlink_metadata(&photo).is_ok();
        close_to_everybody(&folder, false);
        if examined {
            common::report(
                "RECOVERY NOT_RUN: a photo that cannot be examined (the tests run with administrator rights)",
            );
            return;
        }
    }
    let steps = [
        Step::Prepared,
        Step::PreparedFlushed,
        Step::PreparedRecorded,
        Step::Verified,
        Step::BackupCreated,
        Step::CommittingRecorded,
    ];
    for step in steps {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let folder = lab.photos();
        let before = files_under(&folder);
        let closing = folder.clone();
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == step {
                close_to_everybody(&closing, true);
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        close_to_everybody(&folder, false);
        let FileOutcome::Failed(e) = &outcome else {
            unreachable!("{step:?}: {outcome:?}")
        };
        assert!(
            e.message
                .starts_with("the photo could not be examined before the replace: examining the file: "),
            "{step:?}: {}",
            e.message
        );
        assert_eq!(read(&photo), original, "{step:?}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{step:?}: the edit stays");
        assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}: no conflict");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{step:?}");
        assert!(lab.engine.recover().unwrap().is_empty(), "{step:?}");

        // The copy retained before the last check stays, as after a replace that fails; the staging
        // folder could not be removed while the folder was closed. Both are listed, and go on request.
        let copies = copies(&lab);
        let retained_before = matches!(step, Step::BackupCreated | Step::CommittingRecorded);
        assert_eq!(copies.len(), usize::from(retained_before), "{step:?}: {copies:?}");
        assert!(
            copies.iter().all(|copy| !copy.needed && !copy.photo_missing),
            "{step:?}: {copies:?}"
        );
        let ids: Vec<String> = copies.into_iter().map(|copy| copy.backup_id).collect();
        assert_eq!(remove(&lab, &ids).removed, ids.len(), "{step:?}");
        let leftovers = lab.engine.inventory(&folder).unwrap().orphan_staging;
        assert_eq!(leftovers.len(), 1, "{step:?}: {leftovers:?}");
        assert_eq!(lab.engine.clean_staging(&folder).unwrap(), 1, "{step:?}");
        assert_eq!(files_under(&folder), before, "{step:?}: nothing of the write is left");

        assert!(is_committed(&write_one(&lab)), "{step:?}: the edit is written later");
        assert_eq!(lab.keywords(&photo), "old; new;", "{step:?}");
        common::report(&format!(
            "RECOVERY RUN: the photo's folder closed at {step:?}: {}",
            e.message
        ));
    }

    // A restore has the same last check.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    let written = read(&photo);
    let closing = lab.photos();
    lab.engine.set_fault(Some(Box::new(move |at| {
        if at == Step::CommittingRecorded {
            close_to_everybody(&closing, true);
        }
        Ok(())
    })));
    let report = lab.engine.restore_last_write(&photo).unwrap();
    lab.engine.set_fault(None);
    close_to_everybody(&lab.photos(), false);
    let outcome = &report.files[0].1;
    assert!(
        matches!(outcome, FileOutcome::Failed(e) if e.message.starts_with("the photo could not be examined before the replace: ")),
        "{outcome:?}"
    );
    assert_eq!(read(&photo), written);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    let again = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(again.restored(), 1, "{:?}", again.files);
    assert_eq!(read(&photo), original);
}

#[test]
fn a_photo_whose_owner_cannot_be_kept_is_not_replaced() {
    // A photo that belongs to another account, in a folder where this account may do
    // everything. The prepared file would be this account's, and a standard account cannot name
    // another owner: the file's ownership cannot be preserved, so the photo stays as it is
    // (SPEC.md §4.4). The test is told such a file (`tools/wintest.sh` has the administrator of
    // the Windows test machine make one); it writes a picture into it, which leaves its owner.
    let Some(photo) = std::env::var_os("FASTTAGGER_TEST_OTHER_OWNER").filter(|file| !file.is_empty()) else {
        common::report("RECOVERY NOT_RUN: a photo of another owner (no FASTTAGGER_TEST_OTHER_OWNER)");
        return;
    };
    let photo = PathBuf::from(photo);
    let lab = Lab::new();
    let bytes = synth::jpeg(&synth::JpegSpec {
        segments: vec![xmp(&["old"])],
        ..Default::default()
    })
    .unwrap();
    std::fs::write(&photo, &bytes).unwrap();
    assert_eq!(lab.keywords(&photo), "old;", "it can be read");
    lab.stage(&photo, "+++new");
    let outcome = write_one(&lab);
    let FileOutcome::Refused(refusal) = &outcome else {
        unreachable!("{outcome:?}")
    };
    assert_eq!(refusal.code, RefusalCode::NotWritable, "{}", refusal.message);
    assert!(refusal.message.contains("the original's owner"), "{}", refusal.message);
    assert_eq!(read(&photo), bytes, "the photo is as it was");
    let folder = photo.parent().unwrap();
    let left: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".fasttagger")
        .collect();
    assert_eq!(left.len(), 1, "nothing is left next to it: {left:?}");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the intent is kept");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.inventory(folder).unwrap().orphan_staging.is_empty());
    common::report("RECOVERY RUN: a photo of another owner is not replaced");
}

// ---------------------------------------------------------------------------------------------
// The folder check (SPEC.md §4.2, §9.6, §17.3 "folder checks")

/// The file that takes the place of a photo in a folder check that is under way.
fn stand_in(folder: &Path) -> PathBuf {
    let found: Vec<String> = names(folder)
        .into_iter()
        .filter(|name| name.starts_with(".fasttagger-check-") && !name.ends_with(".old") && !name.ends_with(".new"))
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    folder.join(&found[0])
}

/// A file of the staging folder of a folder check that is under way.
fn of_the_check(folder: &Path, name: &str) -> PathBuf {
    let staging = folder.join(".fasttagger").join("staging");
    let found: Vec<String> = names(&staging)
        .into_iter()
        .filter(|name| name.starts_with("check-"))
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    staging.join(&found[0]).join(name)
}

fn refusal_of(outcome: &FileOutcome) -> &fasttagger_core::model::Refusal {
    match outcome {
        FileOutcome::Refused(refusal) => refusal,
        other => unreachable!("{other:?}"),
    }
}

/// What a refusal must say: which check it was, and whether it failed or gave no answer.
fn says(check: FolderCheck, failed: bool) -> [&'static str; 2] {
    let what = match check {
        FolderCheck::Attributes => "keeping a photo's attributes",
        FolderCheck::Flush => "forcing a file to the disk",
        FolderCheck::Replace => "replacing a file safely",
        FolderCheck::Publish => "putting a file in its place without overwriting another",
    };
    [
        what,
        if failed {
            "does not work here"
        } else {
            "could not check whether"
        },
    ]
}

#[test]
fn a_folder_check_that_fails_or_gives_no_answer_refuses_the_write_with_its_reason() {
    if !writes_here() {
        return;
    }
    let puts_back = puts_back_here();
    let (mut ran, mut put_back) = (0, 0);
    for check in FolderCheck::ALL {
        for (step, failed) in [(Step::FolderCall(check), true), (Step::FolderLook(check), false)] {
            let Scene {
                mut lab,
                photo,
                original,
            } = scene();
            let refused = |outcome: &FileOutcome, what: &str| {
                let refusal = refusal_of(outcome);
                assert_eq!(refusal.code, RefusalCode::FolderCheck, "{step:?}: {what}");
                let reason = format!("stopped at {step:?} by the test");
                for part in says(check, failed).into_iter().chain([reason.as_str()]) {
                    assert!(refusal.message.contains(part), "{step:?}: {what}: {}", refusal.message);
                }
            };

            // A write: refused, in the review before it as well, and nothing is left behind.
            lab.stage(&photo, "+++new");
            lab.engine.set_fault(Some(stop_at(step)));
            let review = lab.engine.review().unwrap();
            assert!(
                matches!(&review.plans[0].state, PlanState::Refused(refusal) if refusal.code == RefusalCode::FolderCheck),
                "{step:?}: {:?}",
                review.plans[0].state
            );
            assert_eq!(
                (review.impact.will_change, review.impact.unsupported),
                (0, 1),
                "{step:?}"
            );
            let outcome = write_one(&lab);
            refused(&outcome, "the write");
            assert_eq!(read(&photo), original, "{step:?}");
            assert!(has_the_time_of(&photo, true), "{step:?}");
            assert_eq!(
                names(&lab.photos()),
                [named("a.jpg")],
                "{step:?}: nothing is left next to it"
            );
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "{step:?}: the intent is kept");
            assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{step:?}");
            assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
            // The panel shows the reason until the folder is opened again or passes.
            let shown = |lab: &Lab| lab.engine.view(&photo).unwrap().read_only.map(|refusal| refusal.code);
            assert_eq!(shown(&lab), Some(RefusalCode::FolderCheck), "{step:?}");
            lab.engine.forget_folder(&lab.photos());
            assert_eq!(shown(&lab), None, "{step:?}");
            refused(&write_one(&lab), "the next write");

            // Once the folder passes, the same edit is written.
            lab.engine.set_fault(None);
            assert!(is_committed(&write_one(&lab)), "{step:?}");
            assert_eq!(shown(&lab), None, "{step:?}");
            let written = read(&photo);

            // A restore is a write too: once the passed answer's time is over, it is checked again.
            lab.engine.pass_time(commit::FOLDER_CHECK_HOLDS);
            lab.engine.set_fault(Some(stop_at(step)));
            let report = lab.engine.restore_last_write(&photo).unwrap();
            refused(&report.files[0].1, "the restore");
            assert_eq!(read(&photo), written, "{step:?}");

            // And so is putting a missing photo back: nothing is published, and the copy stays.
            ran += 1;
            if !puts_back {
                continue;
            }
            put_back += 1;
            lab.engine.set_fault(Some(stop_at(Step::BeforeReplace)));
            lab.stage(&photo, "+++newer");
            assert!(is_interrupted(&write_one(&lab)), "{step:?}");
            std::fs::remove_file(&photo).unwrap();
            lab.engine.set_fault(Some(stop_at(step)));
            lab.engine.recover().unwrap();
            let item = lab.engine.recovery_items().unwrap().remove(0);
            let e = lab
                .engine
                .resolve(&item.transaction_id, Resolution::PutBack)
                .unwrap_err();
            for part in says(check, failed) {
                assert!(e.message.contains(part), "{step:?}: {}", e.message);
            }
            assert!(!photo.exists(), "{step:?}");
            lab.engine.set_fault(None);
            lab.engine.resolve(&item.transaction_id, Resolution::PutBack).unwrap();
            assert_eq!(read(&photo), written, "{step:?}");
        }
    }
    common::report(&format!(
        "RECOVERY RUN: the folder check, {ran} cases: each of the four checks failing and giving no answer, in a write and a restore, {put_back} of them in a put-back"
    ));
}

/// What `act` does with the hook of the transaction counting the platform calls of the folder check,
/// and stopping at `stop`, and how many calls it counted.
fn with_folder_calls<T>(lab: &mut Lab, stop: Option<Step>, act: impl FnOnce(&Lab) -> T) -> (T, usize) {
    let (done, calls, _) = timed_folder_calls(lab, stop, act);
    (done, calls)
}

/// [`with_folder_calls`], with the time from the folder check's first step to its last one.
fn timed_folder_calls<T>(lab: &mut Lab, stop: Option<Step>, act: impl FnOnce(&Lab) -> T) -> (T, usize, Duration) {
    let calls = Arc::new(AtomicUsize::new(0));
    let span: Arc<Mutex<Option<(Instant, Instant)>>> = Arc::default();
    let (counted, spanned) = (Arc::clone(&calls), Arc::clone(&span));
    lab.engine.set_fault(Some(Box::new(move |at| {
        if matches!(at, Step::FolderCall(_)) {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        if matches!(at, Step::FolderCall(_) | Step::FolderLook(_)) {
            let now = Instant::now();
            let mut span = spanned.lock().unwrap();
            *span = Some((span.map_or(now, |(first, _)| first), now));
        }
        match stop {
            Some(step) if step == at => Err(Error::internal(format!("stopped at {step:?} by the test"))),
            _ => Ok(()),
        }
    })));
    let done = act(lab);
    lab.engine.set_fault(None);
    let span = span
        .lock()
        .unwrap()
        .map_or(Duration::ZERO, |(first, last)| last - first);
    (done, calls.load(Ordering::SeqCst), span)
}

/// SPEC.md §9.6: a passed folder check holds for [`commit::FOLDER_CHECK_HOLDS`] for
/// the same folder, so a later action there makes no check; after that time, in another folder, in a
/// folder that took the place of the checked one, after a write there that failed, in the action
/// after one with a refused write, and after a check that failed, the check is made again.
#[test]
fn a_passed_folder_check_holds_ten_minutes_for_its_folder_and_no_failed_check_is_kept() {
    if !writes_here() {
        return;
    }
    let Scene { mut lab, photo, .. } = scene();
    let holds = commit::FOLDER_CHECK_HOLDS;
    assert_eq!(holds, Duration::from_secs(600));
    let tag = |lab: &mut Lab, text: &str, stop: Option<Step>| {
        lab.stage(&photo, text);
        with_folder_calls(lab, stop, write_one)
    };
    let checked = |(outcome, calls): (FileOutcome, usize), what: &str| {
        assert!(is_committed(&outcome), "{what}: {outcome:?}");
        assert!(calls > 0, "{what}: the folder is checked");
    };
    let not_checked = |(outcome, calls): (FileOutcome, usize), what: &str| {
        assert!(is_committed(&outcome), "{what}: {outcome:?}");
        assert_eq!(calls, 0, "{what}: the folder is not checked again");
    };

    // The first two writes are timed: on a share the second one saves the check's round trips.
    let timed_write = |lab: &mut Lab, text: &str| {
        lab.stage(&photo, text);
        let begun = Instant::now();
        let (outcome, calls, check) = timed_folder_calls(lab, None, write_one);
        ((outcome, calls), begun.elapsed(), check)
    };
    let (first, first_took, check_took) = timed_write(&mut lab, "+++one");
    checked(first, "the first write");
    let (second, second_took, _) = timed_write(&mut lab, "+++two");
    not_checked(second, "a second write at once");
    common::report(&format!(
        "RECOVERY RUN: a passed folder check holds: one photo written in {} ms with the check (the check {} ms), the next one in {} ms without it",
        first_took.as_millis(),
        check_took.as_millis(),
        second_took.as_millis()
    ));
    lab.stage(&photo, "+++three");
    let (review, calls) = with_folder_calls(&mut lab, None, |lab| lab.engine.review().unwrap());
    assert_eq!((review.impact.will_change, calls), (1, 0), "a review");
    not_checked(
        with_folder_calls(&mut lab, None, write_one),
        "the write after the review",
    );
    // Restored by the same pipeline: a restore is a write too.
    let (report, calls) = with_folder_calls(&mut lab, None, |lab| lab.engine.restore_last_write(&photo).unwrap());
    assert!(is_committed(&report.files[0].1), "{:?}", report.files[0].1);
    assert_eq!(calls, 0, "a restore");

    // The time: a minute before its end the answer holds, at its end the folder is checked again.
    lab.engine.pass_time(holds - Duration::from_secs(60));
    not_checked(tag(&mut lab, "+++four", None), "nine minutes later");
    lab.engine.pass_time(Duration::from_secs(60));
    checked(tag(&mut lab, "+++five", None), "ten minutes later");
    not_checked(tag(&mut lab, "+++six", None), "after the new check");

    // Another folder has an answer of its own, and so has a folder that takes the place of one.
    let other = lab.photos().join("other");
    std::fs::create_dir(&other).unwrap();
    let elsewhere = other.join(photo.file_name().unwrap());
    std::fs::copy(&photo, &elsewhere).unwrap();
    lab.stage(&elsewhere, "+++there");
    checked(with_folder_calls(&mut lab, None, write_one), "another folder");
    lab.stage(&elsewhere, "+++there again");
    not_checked(with_folder_calls(&mut lab, None, write_one), "the other folder again");
    std::fs::rename(&other, lab.photos().join("other before")).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::fs::copy(&photo, &elsewhere).unwrap();
    lab.stage(&elsewhere, "+++in the new folder");
    checked(
        with_folder_calls(&mut lab, None, write_one),
        "a new folder of the same name",
    );
    not_checked(tag(&mut lab, "+++seven", None), "the first folder all the while");

    // A write that fails drops the answer: the next one checks.
    let (failed, calls) = tag(&mut lab, "+++eight", Some(Step::Begun));
    assert!(matches!(failed, FileOutcome::Failed(_)), "{failed:?}");
    assert_eq!(calls, 0);
    checked(with_folder_calls(&mut lab, None, write_one), "after a failed write");

    // A write that is refused, where the photo can be write-protected here, keeps the answer for the
    // other photos of its action, and for no later action.
    match common::write_protect(&photo) {
        Ok(protected) => {
            let beside = lab.photo("b.jpg", vec![xmp(&["old"])]);
            lab.stage(&photo, "+++nine");
            lab.stage(&beside, "+++nine");
            let (report, calls) = with_folder_calls(&mut lab, None, |lab| lab.write());
            let how = protected.how();
            drop(protected);
            let mut permissions = std::fs::metadata(&photo).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            std::fs::set_permissions(&photo, permissions).unwrap();
            let outcome_of = |which: &Path| {
                let path = which.to_str().unwrap();
                report
                    .files
                    .iter()
                    .find(|(of, _)| of == path)
                    .map(|(_, outcome)| outcome.clone())
            };
            let refused = outcome_of(&photo).unwrap();
            assert_eq!(
                refusal_code(&refused),
                Some(RefusalCode::NotWritable),
                "{how}: {refused:?}"
            );
            let written = outcome_of(&beside).unwrap();
            assert!(is_committed(&written), "the photo beside it: {written:?}");
            assert_eq!(calls, 0, "the action is not checked again for the refusal");
            checked(
                with_folder_calls(&mut lab, None, write_one),
                "the action after a refused write",
            );
        }
        Err(why) => common::report(&format!(
            "RECOVERY NOT_RUN: a refused write drops the folder's answer (the photo cannot be write-protected here: {why})"
        )),
    }

    // A failed check is not kept: the next write checks again, and is then written.
    lab.engine.pass_time(holds);
    let (refused, calls) = tag(&mut lab, "+++ten", Some(Step::FolderCall(FolderCheck::Replace)));
    assert_eq!(refusal_code(&refused), Some(RefusalCode::FolderCheck), "{refused:?}");
    assert!(calls > 0);
    checked(with_folder_calls(&mut lab, None, write_one), "after a failed check");
    not_checked(tag(&mut lab, "+++eleven", None), "after the check that passed");
}

/// What keeps the rename of one of the folder check's files from working for as long as it is held:
/// on Unix a folder without the permission to write in it, on Windows another handle on the file's
/// named stream, which a Samba share refuses the rename for (Microsoft Defender's scan)
/// and NTFS does not.
enum Blocker {
    #[cfg(unix)]
    Unwritable(PathBuf, std::fs::Permissions),
    #[cfg(windows)]
    StreamOpen(std::fs::File),
}

impl Blocker {
    /// Blocks the rename of `file` out of its folder, or into `folder`. `None` where there is nothing
    /// to hold: a file system without named streams (exFAT on Windows) has no stream to open.
    fn hold(#[allow(unused_variables)] file: &Path, #[allow(unused_variables)] folder: &Path) -> Option<Blocker> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let before = std::fs::metadata(folder).unwrap().permissions();
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555)).unwrap();
            Some(Blocker::Unwritable(folder.to_path_buf(), before))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // As Microsoft Defender opened it: reading, sharing everything (as its file trace showed).
            let mut name = file.as_os_str().to_os_string();
            name.push(":fasttagger-check");
            let held = std::fs::OpenOptions::new().read(true).share_mode(7).open(name);
            held.ok().map(Blocker::StreamOpen)
        }
    }

    fn release(self) {
        match self {
            #[cfg(unix)]
            Blocker::Unwritable(folder, before) => std::fs::set_permissions(folder, before).unwrap(),
            #[cfg(windows)]
            Blocker::StreamOpen(held) => drop(held),
        }
    }

    /// Whether the system refuses the rename of a file while it is held, tried in a folder of its own
    /// in `beside`, on the photos' file system: a file with a named stream, as the folder check makes
    /// its files.
    fn refuses_a_rename(beside: &Path) -> bool {
        let folder = beside.join("rename-held");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("prepared");
        std::fs::write(&file, b"prepared").unwrap();
        #[cfg(windows)]
        {
            let mut name = file.as_os_str().to_os_string();
            name.push(":fasttagger-check");
            // As the folder check writes it, which a file system without streams refuses.
            let _ = std::fs::write(name, b"kept");
        }
        let Some(held) = Blocker::hold(&file, &folder) else {
            return false;
        };
        let renamed = std::fs::rename(&file, folder.join("kept"));
        held.release();
        renamed.is_err()
    }
}

/// SPEC.md §9.6: a replace or a publish of the folder check's own files
/// that the system refuses for a moment is tried again, and the folder is written. On a Samba share
/// Microsoft Defender's scan of a new file's named stream made the server refuse the rename of the
/// file while it read (measured: the folder check refused a folder at its trial files in the first
/// suite run of a session). The test is that program, in a fixed order: at the hook before the
/// replace, and before the publish that must work, it holds what keeps the rename from working,
/// and at the hook before the next try it lets go. A refusal that lasts is still a refusal, and it
/// says how often the call was tried; the next write asks again.
#[test]
fn a_rename_of_the_folder_checks_files_that_is_refused_for_a_moment_is_tried_again() {
    if !writes_here() {
        return;
    }
    #[cfg(unix)]
    if rustix::process::geteuid().is_root() {
        common::report("RECOVERY NOT_RUN: a refused rename of the folder check (root writes in any folder)");
        return;
    }
    // The calls of the hook before each try of the replace and of the publish, and what is held.
    // What is held is let go at the next call of the hook, whatever its step, unless it `lasts`.
    type Held = Arc<Mutex<(usize, usize, Option<Blocker>)>>;
    let fault = |held: &Held, folder: &Path, lasts: bool| -> Fault {
        let (held, folder) = (held.clone(), folder.to_path_buf());
        Box::new(move |at| {
            let mut held = held.lock().unwrap();
            if !lasts && let Some(blocker) = held.2.take() {
                blocker.release();
            }
            // The first publish is the one that must not work, as a file is in the way: the second
            // is held.
            let file = match at {
                Step::FolderCall(FolderCheck::Replace) => {
                    held.0 += 1;
                    (held.0 == 1).then(|| of_the_check(&folder, "prepared"))
                }
                Step::FolderCall(FolderCheck::Publish) => {
                    held.1 += 1;
                    (held.1 == 2).then(|| of_the_check(&folder, "kept"))
                }
                _ => None,
            };
            if let Some(file) = file
                && held.2.is_none()
            {
                held.2 = Blocker::hold(&file, &folder);
            }
            Ok(())
        })
    };

    let Scene { mut lab, photo, .. } = scene();
    let folder = lab.photos();
    let held: Held = Arc::default();
    // Whether what is held keeps a rename from working here is the system's answer, asked apart from
    // the write: on NTFS another handle on a named stream does not, and on macOS exFAT (FSKit) a
    // folder has no permissions. Where it does not, each call is tried once.
    let refused = Blocker::refuses_a_rename(lab.dir.beside());
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(fault(&held, &folder, false)));
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    let (replaces, publishes, left) = std::mem::take(&mut *held.lock().unwrap());
    assert!(left.is_none());
    assert_eq!(
        (replaces, publishes),
        if refused { (2, 3) } else { (1, 2) },
        "refused here: {refused}"
    );
    common::report(&format!(
        "RECOVERY RUN: a refused rename of the folder check's files: {}",
        if refused {
            "the replace and the publish were refused once each, tried again, and the folder was written"
        } else {
            "NOT refused here (what the test holds does not keep this system from the rename: another handle on a named stream on NTFS, a folder without the permission to write on a system without permissions); the folder was written"
        }
    ));
    if !refused {
        return;
    }

    // A refusal that lasts, in a check after the passed answer's time.
    lab.engine.pass_time(commit::FOLDER_CHECK_HOLDS);
    lab.stage(&photo, "+++newer");
    lab.engine.set_fault(Some(fault(&held, &folder, true)));
    let begun = Instant::now();
    let outcome = write_one(&lab);
    let (replaces, _, left) = std::mem::take(&mut *held.lock().unwrap());
    if let Some(blocker) = left {
        blocker.release();
    }
    let refusal = refusal_of(&outcome);
    assert_eq!(refusal.code, RefusalCode::FolderCheck, "{}", refusal.message);
    for part in says(FolderCheck::Replace, true)
        .into_iter()
        .chain(["each of 6 times in"])
    {
        assert!(refusal.message.contains(part), "{}", refusal.message);
    }
    assert_eq!(replaces, 6);
    assert!(begun.elapsed() < Duration::from_secs(30), "{:?}", begun.elapsed());
    // The next write asks again, and the folder passes.
    lab.engine.set_fault(None);
    assert!(is_committed(&write_one(&lab)));
}

/// What is changed by hand in the folder of a check, as a file system that does not do what it says
/// would leave it.
type ByHand = fn(&Path);

/// What macOS says of the rename that overwrites nothing on a NAS over SMB and on exFAT (ENOTSUP),
/// given as the answer of both publishes of the folder check. `changed` is done before the answer
/// of the publish with that number (0 or 1), as a system that says so and changed a file all the
/// same would leave it.
fn no_publish(folder: &Path, changed: Option<(usize, ByHand)>) -> Fault {
    let (folder, calls) = (folder.to_path_buf(), AtomicUsize::new(0));
    Box::new(move |at| {
        if at != Step::FolderCall(FolderCheck::Publish) {
            return Ok(());
        }
        let call = calls.fetch_add(1, Ordering::SeqCst);
        if let Some((when, change)) = changed
            && when == call % 2
        {
            change(&folder);
        }
        Err(Error::new(
            ErrorKind::Unsupported,
            "publishing the file where no file may be overwritten: Operation not supported (os error 45)",
        ))
    })
}

/// SPEC.md §9.6 "Folder check" and §9.8 "Missing-destination recovery": where
/// the system does not have the rename that overwrites nothing, photos are written and restored,
/// and a missing photo is not put back; its retained copy stays as it is, listed, and the record
/// waits in the Recovery view.
#[test]
fn a_folder_without_the_rename_that_overwrites_nothing_is_written_and_puts_back_no_missing_photo() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let other = lab.photo("b.jpg", vec![xmp(&["old"])]);
    let folder = lab.photos();
    let says_why = |message: &str| {
        let parts = ["does not work here", "Operation not supported (os error 45)"];
        assert!(
            message.contains(FolderCheck::Publish.name()) && parts.iter().all(|part| message.contains(part)),
            "{message}"
        );
    };

    // A write: the review counts it as one, and it commits, verified.
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(no_publish(&folder, None)));
    let review = lab.engine.review().unwrap();
    assert!(
        matches!(review.plans[0].state, PlanState::Change),
        "{:?}",
        review.plans[0].state
    );
    assert_eq!((review.impact.will_change, review.impact.unsupported), (1, 0));
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new;");
    assert!(has_the_time_of(&photo, false));

    // The panel says it once for the folder, also for two of its photos, and nothing is read-only.
    let view = lab.engine.view(&photo).unwrap();
    assert!(view.read_only.is_none(), "{:?}", view.read_only);
    let note = view.folder_note.expect("the folder's note");
    says_why(&note);
    assert!(
        note.contains("does not restore a photo that goes missing") && note.contains("Retained Originals"),
        "{note}"
    );
    let selection = lab
        .engine
        .view_selection(&[photo.clone(), other.clone()], &|| false, &mut |_| {})
        .unwrap()
        .unwrap();
    assert_eq!(selection.folder_notes, std::slice::from_ref(&note));
    assert!(selection.read_only.is_empty());
    // A folder that is opened anew has no answer, and so no note, until it is checked again.
    lab.engine.forget_folder(&folder);
    assert_eq!(lab.engine.view(&photo).unwrap().folder_note, None);

    // A restore is a write too.
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(report.restored(), 1, "{report:?}");
    assert_eq!(read(&photo), original);

    // A missing photo is not put back, with the reason, and before anything is made for it.
    lab.engine.set_fault(Some(stop_at(Step::BeforeReplace)));
    lab.stage(&photo, "+++newer");
    assert!(is_interrupted(&write_one(&lab)));
    std::fs::remove_file(&photo).unwrap();
    lab.engine.set_fault(Some(no_publish(&folder, None)));
    lab.engine.recover().unwrap();
    let item = lab.engine.recovery_items().unwrap().remove(0);
    assert!(item.can_put_back, "{item:?}");
    let record = |lab: &Lab| lab.engine.store().transaction(&item.transaction_id).unwrap().unwrap();
    let kept = PathBuf::from(record(&lab).backup_path.unwrap());
    let kept_before = (read(&kept), modified(&kept));
    let staging = folder.join(".fasttagger").join("staging");
    let staged = || if staging.exists() { names(&staging) } else { Vec::new() };
    let left_before = staged();
    let refused = lab
        .engine
        .resolve(&item.transaction_id, Resolution::PutBack)
        .unwrap_err();
    assert_eq!(refused.refusal, Some(RefusalCode::FolderCheck), "{refused:?}");
    says_why(&refused.message);
    assert!(
        refused.message.contains("does not restore a missing photo") && refused.message.contains("Retained Originals"),
        "{}",
        refused.message
    );
    assert!(!photo.exists());
    assert_eq!(
        (read(&kept), modified(&kept)),
        kept_before,
        "the retained copy is untouched"
    );
    assert_eq!(read(&kept), original);
    assert_eq!(staged(), left_before, "nothing was made for the put-back");
    assert_eq!(record(&lab).state, TxState::NeedsRecovery);
    assert_eq!(lab.engine.recovery_items().unwrap().len(), 1, "it still waits");
    let listed = copies(&lab);
    assert!(
        listed
            .iter()
            .any(|copy| Path::new(&copy.photo) == photo && copy.needed && copy.photo_missing),
        "{listed:?}"
    );

    // Where the rename is there, the same put-back is done.
    if !puts_back_here() {
        return;
    }
    lab.engine.set_fault(None);
    lab.engine.resolve(&item.transaction_id, Resolution::PutBack).unwrap();
    assert_eq!(read(&photo), original);
    assert_eq!(read(&kept), original);
    common::report(
        "RECOVERY RUN: a folder without the rename that overwrites nothing: a write, a restore, the note, a refused put-back",
    );
}

/// The content hashes of the files in the folder of one batch's retained originals, by every
/// name that the system lists there, sorted: none where the folder is not there.
fn files_of_batch(lab: &Lab, batch_id: &str) -> Vec<String> {
    let folder = lab.photos().join(commit::WORK_FOLDER).join("originals").join(batch_id);
    if !folder.exists() {
        return Vec::new();
    }
    hashes(names(&folder).into_iter().map(|name| folder.join(name)))
}

/// The content hashes of these files, sorted.
fn hashes(files: impl Iterator<Item = PathBuf>) -> Vec<String> {
    let mut hashes: Vec<String> = files
        .map(|file| fasttagger_core::fsops::sha256_file(&file).expect("the file is read").0)
        .collect();
    hashes.sort();
    hashes
}

/// SPEC.md §8.8 "Retained originals" (never auto-pruned, removed only on request) and §9.7
/// "Restore" (a new transaction; the current file is kept as a recoverable version first, and the
/// prepared file is a copy of the retained original): a Restore batch leaves every retained
/// original of the write where it was, and retains each photo that it replaces in a batch folder of
/// its own (a Mac on a NAS share once listed only 3 of the write's 5). The batch is the one of
/// that run: five photos, Keywords on all, Title and Caption on two. It runs in a folder with the
/// rename that overwrites nothing and in one without it, and the Retained page lists what
/// the folders hold.
#[test]
fn a_batch_restore_leaves_every_retained_original_of_the_write() {
    if !writes_here() {
        return;
    }
    for publishes in [true, false] {
        let mut lab = Lab::new().with_fpt_fields();
        let folder = lab.photos();
        if !publishes {
            lab.engine.set_fault(Some(no_publish(&folder, None)));
        }
        // Each photo has content of its own, so that one copy cannot stand for another.
        let photos: Vec<PathBuf> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|name| lab.photo(&format!("{name}.jpg"), vec![xmp(&[name]), iptc(&[name])]))
            .collect();
        let generated = hashes(photos.iter().cloned());
        lab.engine
            .stage(&StageRequest {
                files: photos.clone(),
                field_id: "keywords".to_string(),
                text: "+++new".to_string(),
            })
            .unwrap();
        for photo in &photos[1..3] {
            assert_eq!(lab.stage_field(photo, "title", "A title").staged.len(), 1);
            assert_eq!(lab.stage_field(photo, "caption", "A caption").staged.len(), 1);
        }
        let write = lab.write();
        assert_eq!(write.count(is_committed), 5, "{:?}", write.files);
        let written = hashes(photos.iter().cloned());
        assert_eq!(files_of_batch(&lab, &write.batch_id), generated);

        let batch = lab
            .engine
            .restorable_batch()
            .unwrap()
            .expect("the write can be restored");
        assert_eq!((batch.batch_id.as_str(), batch.files), (write.batch_id.as_str(), 5));
        let restore = lab
            .engine
            .restore_batch(&write.batch_id, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(restore.restored(), 5, "{:?}", restore.files);
        assert_eq!(hashes(photos.iter().cloned()), generated);

        // The write's retained originals are all still there, byte for byte, and the restore
        // retained the five written versions in its own folder.
        assert_eq!(
            files_of_batch(&lab, &write.batch_id),
            generated,
            "publishes: {publishes}"
        );
        assert_eq!(
            files_of_batch(&lab, &restore.batch_id),
            written,
            "publishes: {publishes}"
        );

        // The Retained page shows both batches with five copies each, each in its place.
        let shown = retained(&lab);
        assert_eq!(shown.unrecorded, []);
        let by_batch: Vec<(String, usize)> = shown
            .batches
            .iter()
            .map(|batch| (batch.batch_id.clone(), batch.copies.len()))
            .collect();
        assert_eq!(
            by_batch,
            [(restore.batch_id.clone(), 5), (write.batch_id.clone(), 5)],
            "publishes: {publishes}"
        );
        for copy in copies_of(&shown) {
            assert!(place_of(&lab, &copy.backup_id).is_file(), "{copy:?}");
        }
        // A start and its reconciliation leave them all.
        let lab = lab.restart();
        assert!(lab.engine.recover().unwrap().is_empty());
        assert_eq!(files_of_batch(&lab, &write.batch_id), generated);
        assert_eq!(files_of_batch(&lab, &restore.batch_id), written);
    }
    common::report(
        "RECOVERY RUN: a batch restore leaves the write's 5 retained originals, with and without the rename that overwrites nothing",
    );
}

/// "A publish that overwrote or touched a file that was there still refuses the write" (SPEC.md
/// §9.6): what the system says does not decide, what is on disk does.
#[test]
fn a_rename_that_says_it_is_not_there_and_changed_a_file_refuses_the_folder() {
    if !writes_here() {
        return;
    }
    let cases: [(&str, usize, ByHand, &str); 3] = [
        (
            "the first publish overwrote the file that was there",
            0,
            |folder| std::fs::write(stand_in(folder), read(&of_the_check(folder, "kept"))).unwrap(),
            "a file that was there was not left alone",
        ),
        (
            "the second publish took the file away",
            1,
            |folder| std::fs::remove_file(of_the_check(folder, "kept")).unwrap(),
            "changed all the same",
        ),
        (
            "the second publish put the file in its new place",
            1,
            |folder| {
                let name = stand_in(folder).file_name().unwrap().to_string_lossy().into_owned();
                std::fs::rename(of_the_check(folder, "kept"), folder.join(format!("{name}.new"))).unwrap();
            },
            "changed all the same",
        ),
    ];
    for (what, when, change, reason) in cases {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let folder = lab.photos();
        lab.engine.set_fault(Some(no_publish(&folder, Some((when, change)))));
        let outcome = write_one(&lab);
        let refusal = refusal_of(&outcome);
        assert_eq!(refusal.code, RefusalCode::FolderCheck, "{what}");
        for part in says(FolderCheck::Publish, true).into_iter().chain([reason]) {
            assert!(refusal.message.contains(part), "{what}: {}", refusal.message);
        }
        assert_eq!(read(&photo), original, "{what}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{what}: the intent is kept");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{what}");
        assert_eq!(names(&folder), [named("a.jpg")], "{what}: nothing is left next to it");
        lab.engine.set_fault(None);
        assert!(is_committed(&write_one(&lab)), "{what}");
    }
}

#[test]
fn the_folder_check_believes_what_is_on_disk_and_not_what_a_call_says() {
    if !writes_here() {
        return;
    }
    // What a file system that does not do what it says would leave behind, made by hand between
    // the call and the look. (The check, what is changed, whether the look still gives an answer.)
    // The check looks twice at the attributes: first at those of a file that the file system made
    // itself, then at those that the check gave a file. Each change here is made at the
    // look whose look it is, the first (0) or the second (1); the other checks look once.
    type Change = fn(&Path);
    let cases: [(FolderCheck, usize, &str, Change, bool); 10] = [
        (
            FolderCheck::Attributes,
            0,
            "a copy of a file's own times has another time",
            |folder| set_modified(&of_the_check(folder, "prepared"), long_ago()),
            true,
        ),
        (
            FolderCheck::Attributes,
            1,
            "a new file has another time than it was given",
            |folder| set_modified(&of_the_check(folder, "prepared"), long_ago()),
            true,
        ),
        (
            FolderCheck::Attributes,
            1,
            "a retained copy has another time than the original",
            // Well away from it, so that FAT's steps of two seconds do not make the two the same.
            |folder| set_modified(&of_the_check(folder, "kept"), long_ago() - Duration::from_secs(60)),
            true,
        ),
        (
            FolderCheck::Flush,
            0,
            "a flushed file is cut short",
            |folder| std::fs::write(of_the_check(folder, "prepared"), b"the new").unwrap(),
            true,
        ),
        (
            FolderCheck::Flush,
            0,
            "a flushed copy is gone",
            |folder| std::fs::remove_file(of_the_check(folder, "kept")).unwrap(),
            true,
        ),
        (
            FolderCheck::Replace,
            0,
            "the replace leaves a mixture",
            |folder| {
                let mut bytes = read(&stand_in(folder));
                bytes.truncate(100);
                std::fs::write(stand_in(folder), bytes).unwrap();
            },
            true,
        ),
        (
            FolderCheck::Replace,
            0,
            "the replace leaves nothing",
            |folder| std::fs::remove_file(stand_in(folder)).unwrap(),
            true,
        ),
        (
            FolderCheck::Replace,
            0,
            "what the replace leaves cannot be read",
            |folder| {
                let place = stand_in(folder);
                std::fs::remove_file(&place).unwrap();
                std::fs::create_dir(place).unwrap();
            },
            false,
        ),
        (
            FolderCheck::Publish,
            0,
            "the publish overwrites a file that is there",
            |folder| {
                let kept = read(&of_the_check(folder, "kept"));
                std::fs::write(stand_in(folder), kept).unwrap();
            },
            true,
        ),
        (
            FolderCheck::Publish,
            0,
            "a refused publish takes the file away all the same",
            |folder| std::fs::remove_file(of_the_check(folder, "kept")).unwrap(),
            true,
        ),
    ];
    for (check, look, what, change, answered) in cases {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let folder = lab.photos();
        let looks = AtomicUsize::new(0);
        lab.engine.set_fault(Some(Box::new({
            let folder = folder.clone();
            move |at| {
                if at == Step::FolderLook(check) && looks.fetch_add(1, Ordering::SeqCst) == look {
                    change(&folder);
                }
                Ok(())
            }
        })));
        let outcome = write_one(&lab);
        let refusal = refusal_of(&outcome);
        assert_eq!(refusal.code, RefusalCode::FolderCheck, "{what}");
        for part in says(check, answered) {
            assert!(refusal.message.contains(part), "{what}: {}", refusal.message);
        }
        assert_eq!(read(&photo), original, "{what}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{what}");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{what}");
        // (The folder that this test made in the place of a file is not the check's to remove.)
        for left in names(&folder).into_iter().filter(|name| *name != named("a.jpg")) {
            assert!(!answered && left.starts_with(".fasttagger-check-"), "{what}: {left}");
            std::fs::remove_dir(folder.join(left)).unwrap();
        }
        lab.engine.set_fault(None);
        assert!(is_committed(&write_one(&lab)), "{what}");
    }
}

/// A file system that keeps more of a file than the system lists: what a photo has there cannot be
/// seen, so it cannot be kept. Where the photos are on such a mount (an SMB share), their
/// folder is refused for what its own files have; elsewhere the file of the check is given what a
/// file on one has from the beginning.
#[cfg(target_os = "linux")]
#[test]
fn a_file_system_that_keeps_more_than_is_listed_refuses_the_folder() {
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let real = fasttagger_core::fsops::unlisted_attribute(&photo).unwrap();
    if real.is_none() && has_no_permissions(&photo) {
        common::report(
            "RECOVERY NOT_RUN: an attribute that is not listed (this file system has no extended attributes)",
        );
        return;
    }
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    let stand_in_needed = real.is_none();
    lab.engine.set_fault(Some(Box::new(move |at| {
        if stand_in_needed && at == Step::FolderCall(FolderCheck::Attributes) {
            let none = rustix::fs::XattrFlags::empty();
            rustix::fs::setxattr(stand_in(&folder), "user.cifs.dosattrib", &[32, 0, 0, 0], none).unwrap();
        }
        Ok(())
    })));
    let outcome = write_one(&lab);
    let refusal = refusal_of(&outcome);
    assert_eq!(refusal.code, RefusalCode::FolderCheck, "{}", refusal.message);
    for part in says(FolderCheck::Attributes, true) {
        assert!(refusal.message.contains(part), "{}", refusal.message);
    }
    assert!(refusal.message.contains("keeps more of a file"), "{}", refusal.message);
    if let Some(name) = &real {
        assert!(refusal.message.contains(name.as_str()), "{}", refusal.message);
        common::report(&format!(
            "RECOVERY RUN: the photos' own file system keeps {name} unlisted"
        ));
    }
    assert_eq!(read(&photo), original);
    assert_eq!(names(&lab.photos()), [named("a.jpg")], "nothing is left next to it");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the intent is kept");
}

/// The attributes that a file system has are kept, and where one of them is not taken by another
/// file, the folder is refused: here a permission that the prepared file does not have.
#[cfg(unix)]
#[test]
fn a_permission_that_a_new_file_does_not_take_refuses_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    // Where the folder check refuses every write, it can refuse for another of its looks: on exFAT
    // through FSKit it refused for the publish, not for the permission (measured on a Mac), and
    // on an SMB mount of Linux for an attribute that is not listed.
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    // Without permissions a file system of Linux keeps the one that is the DOS flag "read-only";
    // macOS's exFAT (FSKit) keeps none, so there no file can differ in them.
    let other = if has_no_permissions(&folder) { 0o555 } else { 0o777 };
    // The permissions of the check's prepared file before and after they are set.
    let modes = Arc::new(Mutex::new(None));
    lab.engine.set_fault(Some(Box::new({
        let modes = modes.clone();
        move |at| {
            if at == Step::FolderLook(FolderCheck::Attributes) {
                let prepared = of_the_check(&folder, "prepared");
                let mode = |file: &Path| std::fs::metadata(file).unwrap().permissions().mode() & 0o7777;
                let before = mode(&prepared);
                std::fs::set_permissions(&prepared, std::fs::Permissions::from_mode(other)).unwrap();
                *modes.lock().unwrap() = Some((before, mode(&prepared)));
            }
            Ok(())
        }
    })));
    let outcome = write_one(&lab);
    let (before, after) = modes.lock().unwrap().expect("the folder check looks at the attributes");
    if before == after {
        // Then the check is right to find nothing, and the write commits.
        assert!(is_committed(&outcome), "{outcome:?}");
        let system = fasttagger_core::fsops::filesystem(&lab.photos()).unwrap();
        common::report(&format!(
            "RECOVERY NOT_RUN: a permission that a new file does not take ({} keeps {after:o} where {other:o} is set)",
            system.kind
        ));
        return;
    }
    let message = &refusal_of(&outcome).message;
    assert!(message.contains("permissions"), "{message}");
    assert_eq!(read(&photo), original);
}

/// A file system that stamps a new file's times with more digits than it keeps of a time that a
/// program sets: macOS's exFAT (FSKit) stamps a creation time in hundredths of a second and keeps
/// a set one in whole seconds. A write copies a photo's own times to its retained copy
/// and compares them, so the folder check must refuse such a folder too, and for the same reason,
/// and not compare a time that it set itself with itself. Here the test is that file
/// system, for the modification time: before the look that follows them, it cuts the times that
/// the check set to whole seconds.
///
/// The test sets its times as `copy_attributes` does, by path on Unix: on a Mac's SMB client a time
/// set through a handle shows stale for a moment, and the creation time that `copy_attributes`
/// read of `set` was not the one that the comparison read after it (measured on a NAS share).
#[test]
fn a_file_system_that_keeps_fewer_digits_of_a_set_time_than_it_stamps_refuses_the_folder() {
    use fasttagger_core::fsops::{Modified, attribute_differences, copy_attributes};
    use std::time::{SystemTime, UNIX_EPOCH};
    fn whole(time: SystemTime) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(time.duration_since(UNIX_EPOCH).unwrap().as_secs())
    }
    fn set_modified(file: &Path, time: SystemTime) {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_OMIT};
            let since = time.duration_since(UNIX_EPOCH).unwrap();
            let times = Timestamps {
                last_access: Timespec {
                    tv_sec: 0,
                    tv_nsec: UTIME_OMIT,
                },
                last_modification: Timespec {
                    tv_sec: since.as_secs() as _,
                    tv_nsec: since.subsec_nanos() as _,
                },
            };
            rustix::fs::utimensat(CWD, file, &times, AtFlags::empty())
                .expect("the file gets another modification time");
        }
        #[cfg(not(unix))]
        common::set_modified(file, time);
    }
    /// Only a time with a fraction: a file system is not asked to set a time that it already has.
    fn cut(file: &Path) {
        let time = modified(file);
        if time != whole(time) {
            set_modified(file, whole(time));
        }
    }
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();

    // What a write finds there: a file's own time, copied and then cut, is another time. A time
    // that a program set and the file system cut is copied and cut to itself, which is all that a
    // check that compares its own times with each other could see.
    let place = tempfile::tempdir_in(lab.photos()).unwrap();
    let (stamped, set, copy) = (place.path().join("a"), place.path().join("b"), place.path().join("c"));
    for file in [&stamped, &set, &copy] {
        std::fs::write(file, b"a file").unwrap();
    }
    if modified(&stamped) == whole(modified(&stamped)) {
        common::report(&format!(
            "RECOVERY NOT_RUN: {}: a new file's own time here has no fraction of a second to lose",
            std::thread::current().name().unwrap_or("fewer digits of a set time")
        ));
        return;
    }
    copy_attributes(&stamped, &copy, Modified::Kept).unwrap();
    cut(&copy);
    assert_eq!(
        attribute_differences(&stamped, &copy, Modified::Kept).unwrap(),
        ["modification time"]
    );
    set_modified(&set, UNIX_EPOCH + Duration::new(1_000_000_001, 123_456_700));
    cut(&set);
    copy_attributes(&set, &copy, Modified::Kept).unwrap();
    cut(&copy);
    assert_eq!(
        attribute_differences(&set, &copy, Modified::Kept).unwrap(),
        Vec::<String>::new()
    );
    drop(place);

    // The check: the first look at the attributes follows the copy of a file's own times.
    lab.stage(&photo, "+++new");
    let folder = lab.photos();
    let looks = Arc::new(AtomicUsize::new(0));
    lab.engine.set_fault(Some(Box::new({
        let looks = looks.clone();
        move |at| {
            if at == Step::FolderLook(FolderCheck::Attributes) && looks.fetch_add(1, Ordering::SeqCst) == 0 {
                cut(&of_the_check(&folder, "prepared"));
            }
            Ok(())
        }
    })));
    let outcome = write_one(&lab);
    let refusal = refusal_of(&outcome);
    assert_eq!(refusal.code, RefusalCode::FolderCheck, "{}", refusal.message);
    for part in says(FolderCheck::Attributes, true)
        .into_iter()
        .chain(["modification time"])
    {
        assert!(refusal.message.contains(part), "{}", refusal.message);
    }
    assert_eq!(looks.load(Ordering::SeqCst), 1, "the check stopped at that look");
    assert_eq!(read(&photo), original);
    assert_eq!(names(&lab.photos()), [named("a.jpg")], "nothing is left next to it");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the intent is kept");

    // Control: where the file system keeps what it is given, the same folder is written.
    lab.engine.set_fault(None);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new;");
}

#[test]
fn the_answer_of_a_folder_check_holds_for_its_own_folder_and_its_own_write() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let other = lab.dir.beside().join("other photos");
    std::fs::create_dir(&other).unwrap();
    let here = [
        lab.photo("a.jpg", vec![xmp(&["old"])]),
        lab.photo("b.jpg", vec![xmp(&["old"])]),
    ];
    let there = other.join(named("c.jpg"));
    std::fs::copy(&here[0], &there).unwrap();
    let original = read(&there);
    for photo in here.iter().chain([&there]) {
        lab.stage(photo, "+++new");
    }
    // The check fails in the second folder only, whose photo comes last.
    let checks = Arc::new(AtomicUsize::new(0));
    let fails = Arc::new(AtomicBool::new(true));
    lab.engine.set_fault(Some(Box::new({
        let (checks, fails, other) = (checks.clone(), fails.clone(), other.clone());
        move |at| {
            if at == Step::FolderCall(FolderCheck::Replace) {
                checks.fetch_add(1, Ordering::SeqCst);
                let in_the_other = names(&other).iter().any(|name| name.starts_with(".fasttagger-check-"));
                if in_the_other && fails.load(Ordering::SeqCst) {
                    return Err(Error::internal("this folder cannot do it"));
                }
            }
            Ok(())
        }
    })));
    let report = lab.write();
    let outcomes: Vec<bool> = report.files.iter().map(|(_, outcome)| is_committed(outcome)).collect();
    assert_eq!(outcomes, [true, true, false]);
    assert_eq!(refusal_code(&report.files[2].1), Some(RefusalCode::FolderCheck));
    assert_eq!(read(&there), original);
    assert_eq!(checks.swap(0, Ordering::SeqCst), 2, "once for each folder");
    assert!(lab.engine.view(&here[0]).unwrap().read_only.is_none());
    assert!(lab.engine.view(&there).unwrap().read_only.is_some());

    // The next write asks again in the folder that did not pass; the one that passed keeps its
    // answer for its time (SPEC.md §9.6).
    lab.stage(&here[0], "+++newer");
    fails.store(false, Ordering::SeqCst);
    let report = lab.write();
    assert_eq!(report.count(is_committed), 2, "{:?}", report.files);
    assert_eq!(checks.swap(0, Ordering::SeqCst), 1, "only the folder that did not pass");
    assert!(lab.engine.view(&there).unwrap().read_only.is_none());

    // After that time, both folders are asked again.
    lab.engine.pass_time(commit::FOLDER_CHECK_HOLDS);
    lab.stage(&here[0], "+++newest");
    lab.stage(&there, "+++newest");
    let report = lab.write();
    assert_eq!(report.count(is_committed), 2, "{:?}", report.files);
    assert_eq!(checks.load(Ordering::SeqCst), 2, "once for each folder");
}

#[test]
fn a_folder_check_that_is_killed_leaves_files_that_the_clean_up_removes() {
    if !writes_here() {
        return;
    }
    for check in FolderCheck::ALL {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", Step::FolderLook(check));
        other.wait_for("AT ");
        other.kill();

        let lab = Lab::reopen(dir);
        assert!(
            lab.engine.recover().unwrap().is_empty(),
            "{check:?}: no transaction had begun"
        );
        assert_eq!(read(&photo), original, "{check:?}");
        assert!(has_the_time_of(&photo, true), "{check:?}");
        // A picture that is named like none of them is nobody's leftover.
        let similar = lab.photos().join(".fasttagger-check-notes.txt");
        std::fs::write(&similar, b"mine").unwrap();
        let left = lab.engine.inventory(&lab.photos()).unwrap().orphan_staging;
        assert!(left.len() >= 2, "{check:?}: {left:?}");
        let removed = clean_up(&lab, &lab.photos());
        if let Some(removed) = removed {
            assert_eq!(removed, left.len(), "{check:?}");
            assert!(lab.engine.inventory(&lab.photos()).unwrap().orphan_staging.is_empty());
        }
        assert_eq!(read(&similar), b"mine", "{check:?}");
        std::fs::remove_file(&similar).unwrap();
        if removed.is_some() {
            assert_eq!(names(&lab.photos()), [".fasttagger", &named("a.jpg")], "{check:?}");
        }
        assert!(is_committed(&write_one(&lab)), "{check:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// AppleDouble companions

/// The start of what macOS keeps of a file's extended attributes on exFAT, FAT and many shares,
/// in a file `._` and its name beside it. Nothing reads a companion, so the start is enough.
const COMPANION: &[u8] = b"\x00\x05\x16\x07\x00\x02\x00\x00Mac OS X        ";

/// Makes a companion, as macOS does, beside every file and folder in `folder` and in the folders
/// in it, FastTagger's own among them, that has none. One that is there stays as it is.
fn make_companions(folder: &Path) {
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if fasttagger_core::fsops::is_apple_double(&name) {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            }
            let mut companion = std::ffi::OsString::from("._");
            companion.push(&name);
            let made = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(next.join(companion));
            if let Ok(mut file) = made {
                file.write_all(COMPANION).unwrap();
            }
        }
    }
}

/// Whether the system itself keeps extended attributes in AppleDouble companions where the photos of
/// `lab` are (macOS on exFAT, FAT and shares without Apple's extensions): a file there that is given
/// one has a companion that nobody else made. Asked beside the photos' folder, in no listing of it.
fn system_keeps_companions(lab: &Lab) -> bool {
    #[cfg(unix)]
    {
        let probe = lab.dir.beside().join("companion-probe");
        std::fs::write(&probe, b"").unwrap();
        let _ = rustix::fs::setxattr(&probe, "user.fasttagger.test", b"kept", rustix::fs::XattrFlags::empty());
        let companion = lab.dir.beside().join("._companion-probe");
        let made = companion.exists();
        std::fs::remove_file(&probe).unwrap();
        // The system takes it along; where it leaves it (FSKit's exFAT did), the test does.
        let _ = std::fs::remove_file(companion);
        made
    }
    #[cfg(windows)]
    {
        let _ = lab;
        false
    }
}

/// SPEC.md §8, §9. Where macOS keeps a file's extended attributes in a companion beside it, the
/// companions are no photos, the folder check, a write and the removal of a retained original
/// leave none of FastTagger's own behind, a photo's companion stays as it is, and the explicit
/// clean-up removes what an interrupted run left (seen on a Mac's exFAT: "removing a
/// leftover working folder: Not a directory" for `staging/._check-<id>`). Where the system does not
/// make them, the test is the system: at every step it makes a companion for each file and folder
/// that has none, and the system takes none along. Where the system makes them (a Mac on exFAT), the
/// test leaves them to it, because there a companion is where the system keeps its file's
/// attributes: one that the test wrote for the photo or for FastTagger's own files would be read as
/// theirs, and is no companion that the system would make (the write was not committed there).
/// Then the photo's companion is the one the system keeps for the photo's attributes, and
/// those stay as they are; the companions of the files and folders that are there are the system's,
/// and only one whose file is gone is FastTagger's leftover.
#[test]
fn apple_double_companions_are_no_photos_and_fasttagger_leaves_none_of_its_own() {
    if !writes_here() {
        return;
    }
    let Scene { mut lab, photo, .. } = scene();
    let photos = lab.photos();
    let keeps = system_keeps_companions(&lab);
    let photo_companion = photos.join(format!("._{}", named("a.jpg")));
    let gone_companion = photos.join(format!("._{}", named("b.jpg")));
    let made_here = if keeps {
        // The photo has an attribute of its own, in the companion that the system keeps for it.
        #[cfg(unix)]
        rustix::fs::setxattr(&photo, "user.fasttagger.test", b"kept", rustix::fs::XattrFlags::empty()).unwrap();
        vec![&gone_companion]
    } else {
        vec![&photo_companion, &gone_companion]
    };
    for companion in made_here.iter().copied() {
        if let Err(error) = std::fs::write(companion, b"the attributes of another computer's photo") {
            // A share with Apple's extensions vetoes every name that starts with `._` (Samba's
            // vfs_fruit, fruit:veto_appledouble, which is on by default): no client can make or see
            // one there, so no companion can exist and there is nothing to test. Only in
            // a place that the run was told; the tests' own disk makes them, or the test fails.
            if common::other_place_for_photos().is_none() {
                panic!("a companion is made on the tests' own disk: {error}");
            }
            // Still, a write commits there and leaves no companion behind.
            lab.stage(&photo, "+++new");
            assert!(is_committed(&write_one(&lab)));
            assert_eq!(lab.keywords(&photo), "old; new;");
            assert!(!companion.exists(), "the refused companion is not there");
            let test = std::thread::current();
            common::report(&format!(
                "RECOVERY NOT_RUN: {}: no AppleDouble companion can be made in the place for photos ({error})",
                test.name().unwrap_or("apple_double_companions")
            ));
            return;
        }
    }
    // The photo, its companion, and one of a photo that is gone; with FastTagger's own folder and
    // its companion, which the system made and keeps while the folder is there.
    let others = [
        named("a.jpg"),
        format!("._{}", named("a.jpg")),
        format!("._{}", named("b.jpg")),
    ];
    // With FastTagger's own folder; and the photo that a Windows replace kept, with the companion
    // that the system made, where it is not removed. Where the system makes them, the
    // companions of what is there are its own and not listed, as the system may make or leave out
    // the one of a folder.
    let expected_with = |own: bool, kept: &[String]| {
        let mut all = others.to_vec();
        if own {
            all.extend([".fasttagger".to_string(), "._.fasttagger".to_string()]);
        }
        all.extend_from_slice(kept);
        if keeps {
            let present = all.clone();
            all.retain(|name| {
                !name
                    .strip_prefix("._")
                    .is_some_and(|of| present.iter().any(|name| name == of))
            });
        }
        all.sort();
        all
    };
    let expected = |own: bool| expected_with(own, &[]);
    let listed_in = |folder: &Path| if keeps { names(folder) } else { every_name(folder) };
    let listed: Vec<String> = thumbs::list_folder(&photos)
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(listed, [named("a.jpg")], "a companion is no photo");

    // The folder check, alone.
    let system = |at: &Path| {
        let at = at.to_path_buf();
        move |_: Step| {
            if !keeps {
                make_companions(&at);
            }
            Ok(())
        }
    };
    commit::check_folder(&photos, &system(&photos)).unwrap();
    assert_eq!(
        listed_in(&photos),
        expected(false),
        "the check leaves no companion of its own"
    );

    // A write.
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(Box::new(system(&photos))));
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "old; new;");
    let kept = retained(&lab);
    // The photo that the replace kept goes with its companion.
    assert!(kept.replaced.is_empty(), "{kept:?}");
    assert_eq!(listed_in(&photos), expected_with(true, &[]));
    assert!(lab.engine.inventory(&photos).unwrap().orphan_staging.is_empty());
    assert_eq!(copies_of(&kept).len(), 1, "a companion is no retained copy: {kept:?}");
    assert!(kept.unrecorded.is_empty(), "{kept:?}");
    // The empty staging folder went with the end of the write.
    let staging = photos.join(".fasttagger").join("staging");
    assert_eq!(names(&photos.join(".fasttagger")), ["originals"]);

    // The removal of the retained original takes its batch folder along, and FastTagger's own
    // folder, which holds nothing else.
    let report = remove(&lab, &every_copy(&lab));
    assert_eq!(report.removed, 1, "{report:?}");
    assert_eq!(listed_in(&photos), expected(false));
    lab.engine.set_fault(None);

    // What an interrupted run leaves, among which the companions of what is gone.
    std::fs::create_dir_all(&staging).unwrap();
    if !keeps {
        make_companions(&photos);
    }
    let check = |id: char| format!("check-{}", id.to_string().repeat(32));
    std::fs::write(staging.join(format!("._{}", check('a'))), COMPANION).unwrap();
    std::fs::create_dir(staging.join(check('b'))).unwrap();
    std::fs::write(staging.join(check('b')).join("prepared"), b"").unwrap();
    if !keeps {
        make_companions(&staging);
    }
    let check_file = format!(".fasttagger-check-{}", "c".repeat(32));
    std::fs::write(photos.join(format!("._{check_file}")), COMPANION).unwrap();
    let left = lab.engine.inventory(&photos).unwrap().orphan_staging;
    let leftovers = [
        photos.join(format!("._{check_file}")),
        staging.join(format!("._{}", check('a'))),
        staging.join(check('b')),
    ];
    assert_eq!(left, leftovers.map(|path| path.to_string_lossy().into_owned()));
    if let Some(removed) = clean_up(&lab, &photos) {
        assert_eq!(removed, 3);
        assert!(listed_in(&staging).is_empty(), "{:?}", every_name(&staging));
        assert_eq!(listed_in(&photos), expected(true));
    }
    for companion in made_here {
        assert_eq!(read(companion), b"the attributes of another computer's photo");
    }
    if !keeps {
        common::report("RECOVERY RUN: AppleDouble companions beside photos and FastTagger's own files");
        return;
    }
    // The photo's attributes, which the system keeps in its companion, are the photo's still.
    #[cfg(unix)]
    {
        let mut value = [0u8; 16];
        let length = rustix::fs::getxattr(&photo, "user.fasttagger.test", &mut value).unwrap();
        assert_eq!(&value[..length], b"kept");
    }
    // A photo whose companion another program wrote, so that this system cannot read the photo's
    // attributes from it: the photo is written, or it is left
    // as it was with its edit, and nothing waits for a recovery.
    let damaged = lab.photo("c.jpg", vec![xmp(&["old"])]);
    let original = read(&damaged);
    std::fs::write(
        photos.join(format!("._{}", named("c.jpg"))),
        b"the attributes of another computer's photo",
    )
    .unwrap();
    lab.stage(&damaged, "+++new");
    let outcome = write_one(&lab);
    let said = match &outcome {
        FileOutcome::Committed { .. } => {
            assert_eq!(lab.keywords(&damaged), "old; new;");
            "written".to_string()
        }
        FileOutcome::Refused(refusal) => {
            assert_eq!(read(&damaged), original);
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays");
            format!("refused ({})", refusal.message)
        }
        FileOutcome::Failed(e) => {
            assert_eq!(read(&damaged), original);
            assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays");
            format!("not written ({})", e.message)
        }
        other => unreachable!("{other:?}"),
    };
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{outcome:?}");
    assert!(
        lab.engine.store().open_transactions().unwrap().is_empty(),
        "{outcome:?}"
    );
    common::report(&format!(
        "RECOVERY RUN: AppleDouble companions that the system makes beside photos and FastTagger's own files; a photo whose companion this system cannot read: {said}"
    ));
}

/// SPEC.md §8.3 "Journal location", §14.1. A share and a drive with exFAT can be written, so a
/// missing check would leave a database there.
#[test]
fn the_store_is_not_kept_on_a_network_share_or_without_permissions() {
    let told = std::env::var_os("FASTTAGGER_TEST_OTHER_VOLUMES").filter(|folders| !folders.is_empty());
    let Some(told) = told else {
        common::report(
            "RECOVERY NOT_RUN: the store on a network share and on exFAT (no FASTTAGGER_TEST_OTHER_VOLUMES)",
        );
        return;
    };
    for volume in std::env::split_paths(&told) {
        let dir = tempfile::tempdir_in(&volume).unwrap();
        let system = fasttagger_core::fsops::filesystem(dir.path()).unwrap();
        let data = dir.path().join("new").join("data");
        let opened = fasttagger_core::store::Store::open(&data);
        if system.kind == "exFAT" {
            assert!(!system.permissions);
        }
        let why = match &system.shared {
            None => (!system.permissions).then(|| "has no permissions".to_string()),
            shared => shared.clone(),
        };
        let answer = match (&why, opened) {
            (None, Ok(_)) => "is kept there".to_string(),
            (Some(why), Err(e)) => {
                assert!(e.message.ends_with(why.as_str()), "{}", e.message);
                assert!(names(dir.path()).is_empty(), "nothing was made there");
                // An existing folder is no different, and the self-test makes nothing there either.
                assert!(fasttagger_core::store::Store::open(dir.path()).is_err());
                let report = fasttagger_core::engine::selftest(dir.path());
                assert!(!report.passed());
                assert!(report.checks.iter().all(|check| check.detail.contains(why.as_str())));
                assert!(names(dir.path()).is_empty(), "nothing was made there");
                format!("is refused ({why})")
            }
            (shared, opened) => panic!("{shared:?}: {:?}", opened.map(|_| ()).map_err(|e| e.message)),
        };
        common::report(&format!("RECOVERY the store on {}: {answer}", system.kind));
    }
}

/// SPEC.md §8, §9 (what may stay after a write), §17.3. macOS's exFAT (FSKit) lists a
/// name with accented letters with each mark after its letter, also where the name was given in
/// single letters, and removes the entry only by the name in single letters: a removal by the names
/// of a listing, as the standard library's removal of a tree is, left the folder there. FastTagger's
/// removal of its own folders ([`fasttagger_core::fsops::remove_tree`], which the tests' temporary
/// folders use too) removes such a tree, by the name given and by the name that the folder lists,
/// and the temporary folder of the test goes with it.
#[test]
fn folders_with_accented_names_are_removed_by_the_names_that_their_folder_lists() {
    use unicode_normalization::UnicodeNormalization;
    // Folders on other file systems than the tests' own; on Linux, memory at the least.
    let told = std::env::var_os("FASTTAGGER_TEST_OTHER_VOLUMES").filter(|folders| !folders.is_empty());
    let known: Vec<PathBuf> = match &told {
        Some(told) => std::env::split_paths(told).collect(),
        None if cfg!(target_os = "linux") => vec![PathBuf::from("/dev/shm")],
        None => Vec::new(),
    };
    if known.is_empty() {
        common::report(
            "RECOVERY NOT_RUN: folders with accented names on other file systems (no FASTTAGGER_TEST_OTHER_VOLUMES)",
        );
    }
    let given = "\u{fc}n\u{ef} c\u{f8}d\u{e9} \u{2603}";
    let composed = |name: &str| -> String { name.nfc().collect() };
    // The names that a folder lists, but for AppleDouble companions.
    let entries = |folder: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| !path.file_name().is_some_and(fasttagger_core::fsops::is_apple_double))
            .collect()
    };
    for volume in known {
        // Removed as the labs' folders are, also where the test fails.
        let lab_dir = LabDir::from(tempfile::tempdir_in(&volume).unwrap());
        let dir = lab_dir.path().to_path_buf();
        let system = fasttagger_core::fsops::filesystem(&dir).unwrap();
        let mut listed_otherwise = false;
        for by_listing in [false, true] {
            let tree = dir.join(if by_listing { "by-listing" } else { "by-name" });
            let accented = tree.join(given);
            std::fs::create_dir_all(accented.join(given)).unwrap();
            std::fs::write(accented.join(format!("{given}.jpg")), b"not a photo").unwrap();
            std::fs::write(accented.join(given).join(format!("{given}.jpg")), b"not a photo").unwrap();
            let [listed] = entries(&tree).try_into().unwrap();
            assert_eq!(composed(&listed.file_name().unwrap().to_string_lossy()), given);
            listed_otherwise |= listed != accented;
            fasttagger_core::fsops::remove_tree(if by_listing { &listed } else { &accented })
                .unwrap_or_else(|e| panic!("{}: {e}, with {:?}", system.kind, every_name(&tree)));
            assert_eq!(entries(&tree), Vec::<PathBuf>::new(), "{}", system.kind);
        }
        // The test's own folder goes too, with everything in it, and nothing of it is left there.
        lab_dir.remove();
        assert!(
            !every_name(&volume).contains(&dir.file_name().unwrap().to_string_lossy().into_owned()),
            "{}",
            system.kind
        );
        common::report(&format!(
            "RECOVERY RUN: folders with accented names removed on {}, by the name given and by the name listed ({})",
            system.kind,
            if listed_otherwise {
                "listed in another form than given"
            } else {
                "listed as given"
            }
        ));
    }
}

#[test]
fn a_folder_is_judged_by_its_checks_and_not_by_the_name_of_its_file_system() {
    // Folders on other file systems than the tests' own. On Linux that is memory; others the test
    // is told (`tools/wintest.sh` makes a network share, which Windows reports as NTFS, and a
    // volume with exFAT).
    let told = std::env::var_os("FASTTAGGER_TEST_OTHER_VOLUMES").filter(|folders| !folders.is_empty());
    let known: Vec<PathBuf> = match &told {
        Some(told) => std::env::split_paths(told).collect(),
        None if cfg!(target_os = "linux") => vec![PathBuf::from("/dev/shm")],
        None => Vec::new(),
    };
    if known.is_empty() {
        common::report("RECOVERY NOT_RUN: other file systems (no FASTTAGGER_TEST_OTHER_VOLUMES)");
    }
    for volume in known {
        let dir = tempfile::tempdir_in(&volume).unwrap();
        let lab = Lab::new();
        let photo = dir.path().join("a.jpg");
        let bytes = synth::jpeg(&synth::JpegSpec {
            segments: vec![xmp(&["old"])],
            ..Default::default()
        })
        .unwrap();
        std::fs::write(&photo, &bytes).unwrap();
        let system = fasttagger_core::fsops::filesystem(dir.path()).unwrap();
        let kind = &system.kind;
        // The four checks alone, for the record.
        let checked = commit::check_folder(dir.path(), &|_| Ok(()));
        let passes = checked.is_ok();
        let four = match checked {
            Ok(Publishing::Works) => "pass".to_string(),
            Ok(Publishing::Unsupported(why)) => format!("pass without the rename that overwrites nothing ({why})"),
            Err(refusal) => format!("do not pass ({})", refusal.message),
        };
        assert_eq!(names(dir.path()), ["a.jpg"], "{kind}: the check leaves nothing behind");

        let view = lab.engine.view(&photo).unwrap();
        assert_eq!(view.text("keywords"), "old;", "{kind}: it can be read");
        assert!(view.read_only.is_none(), "{kind}: {:?}", view.read_only);
        lab.stage(&photo, "+++new");
        assert_eq!(
            matches!(lab.engine.review().unwrap().plans[0].state, PlanState::Change),
            passes,
            "{kind}: the review says what the write will do"
        );
        let outcome = write_one(&lab);
        let answer = match &outcome {
            FileOutcome::Committed { .. } => {
                assert!(passes, "{kind}: {four}");
                assert_eq!(lab.keywords(&photo), "old; new;", "{kind}");
                assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{kind}");
                assert_eq!(read(&photo), bytes, "{kind}");
                "a write and a restore are done".to_string()
            }
            FileOutcome::Refused(refusal) => {
                assert!(!passes, "{kind}: {four}: {}", refusal.message);
                let wanted = [RefusalCode::NotWritable, RefusalCode::FolderCheck];
                assert!(wanted.contains(&refusal.code), "{kind}: {four}: {}", refusal.message);
                assert_eq!(read(&photo), bytes, "{kind}");
                assert_eq!(names(dir.path()), ["a.jpg"], "{kind}: nothing was created next to it");
                assert_eq!(lab.engine.pending().unwrap().len(), 1, "{kind}: the intent is kept");
                format!("a write is refused ({})", refusal.message)
            }
            other => unreachable!("{kind}: {other:?}"),
        };
        // What is known of these. The share is not refused for the programs on other computers
        // that can reach it, and exFAT not for the permissions that it does not have.
        // On Linux exFAT and FAT keep the DOS flags, and NTFS keeps more than can be seen of a file.
        // On macOS, exFAT that FSKit mounts has no rename that overwrites nothing: its
        // photos are written all the same, and only a missing one is not put back.
        let windows_share = cfg!(windows) && system.shared.is_some();
        if matches!(kind.as_str(), "tmpfs" | "exFAT" | "exfat" | "vfat") || windows_share {
            assert!(is_committed(&outcome), "{kind}: {four}: {answer}");
        }
        if cfg!(target_os = "linux") && kind == "ntfs" {
            assert!(!is_committed(&outcome), "{kind}: {answer}");
        }
        let shared = if system.shared.is_some() { ", shared" } else { "" };
        common::report(&format!(
            "RECOVERY RUN: a folder on another file system ({kind}{shared}): the four checks {four}; {answer}"
        ));
    }
}

/// A folder of a synchronisation program is not refused for the programs on other computers that
/// can reach its files. A photo that such a program manages is refused for itself, as
/// before: in a pinned folder of a sync, every new file is one (SPEC.md §4.2, §4.3).
#[cfg(windows)]
#[test]
fn a_photo_that_a_synchronisation_program_manages_is_refused() {
    let Some(root) = std::env::var_os("FASTTAGGER_TEST_SYNC_ROOT").filter(|root| !root.is_empty()) else {
        common::report("RECOVERY NOT_RUN: a photo in a pinned folder of a sync (no FASTTAGGER_TEST_SYNC_ROOT)");
        return;
    };
    let pinned = tempfile::tempdir_in(root).unwrap();
    let marked = std::process::Command::new("attrib")
        .args(["+P", "/D"])
        .arg(pinned.path())
        .output()
        .unwrap();
    assert!(marked.status.success());
    let photo = pinned.path().join("a.jpg");
    let bytes = synth::jpeg(&synth::JpegSpec {
        segments: vec![xmp(&["old"])],
        ..Default::default()
    })
    .unwrap();
    std::fs::write(&photo, &bytes).unwrap();
    let lab = Lab::new();
    lab.stage(&photo, "+++new");
    let review = lab.engine.review().unwrap();
    assert!(
        matches!(&review.plans[0].state, PlanState::Refused(refusal) if refusal.code == RefusalCode::NotAPlainFile),
        "{:?}",
        review.plans[0].state
    );
    assert_eq!(refusal_code(&write_one(&lab)), Some(RefusalCode::NotAPlainFile));
    assert_eq!(read(&photo), bytes);
    assert_eq!(names(pinned.path()), ["a.jpg"], "nothing was created next to it");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the intent is kept");
    common::report("RECOVERY RUN: a photo in a pinned folder of a sync is refused");
}

// ---------------------------------------------------------------------------------------------
// The rows of the recovery table that need a review

/// A write of "+++new" that stopped at `step`, after the application was started again and
/// before it has run its recovery.
fn interrupted_write(step: Step) -> (Lab, PathBuf, Vec<u8>) {
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(stop_at(step)));
    assert!(is_interrupted(&write_one(&lab)));
    (lab.restart(), photo, original)
}

/// SPEC.md §4.1, §8.8, §8.9: on FAT and exFAT, where the system does not say whether the drive was
/// checked after an interrupted write, recovery leaves the staging folder of the transaction that it
/// settles, and the explicit clean-up removes nothing and is refused (macOS and Linux). After a power
/// cut such a leftover can lead to the clusters of a photo, or to another folder's files: in power
/// cuts on Linux, FAT left both kinds of entries. Elsewhere the clean-up removes it.
#[test]
fn leftovers_stay_on_fat_and_exfat_where_the_system_does_not_say_whether_the_drive_was_checked() {
    if !writes_here() {
        return;
    }
    let (lab, photo, original) = interrupted_write(Step::BeforeReplace);
    let folder = photo.parent().unwrap().to_path_buf();
    let kind = fasttagger_core::fsops::filesystem(&folder).unwrap().kind;
    let stays = leftovers_stay(&folder);
    if cfg!(unix) {
        assert_eq!(stays, matches!(kind.as_str(), "vfat" | "exfat" | "msdos"), "{kind}");
    }
    let recovered = lab.engine.recover().unwrap();
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert_eq!(read(&photo), original);
    let left = lab.engine.inventory(&folder).unwrap().orphan_staging;
    assert_eq!(left.len(), usize::from(stays), "{kind}: {left:?}");
    // A leftover that the test makes: the refusal does not depend on what recovery left.
    let staging = folder.join(".fasttagger").join("staging").join("e".repeat(32));
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("prepared.jpg"), &original).unwrap();
    match clean_up(&lab, &folder) {
        Some(removed) => {
            assert!(!stays, "{kind}");
            assert_eq!(removed, 1, "{kind}");
            assert!(!staging.exists());
        }
        None => assert!(staging.join("prepared.jpg").is_file(), "{kind}"),
    }
    assert_eq!(read(&photo), original);
    common::report(&format!(
        "RECOVERY RUN: leftovers on {kind} {}",
        if stays {
            "stay, and the clean-up is refused"
        } else {
            "are removed by the clean-up"
        }
    ));
}

#[test]
fn a_missing_photo_is_put_back_from_its_retained_copy_only_on_request() {
    if !writes_here() {
        return;
    }
    // The copy is retained and COMMITTING is recorded, and then the photo is gone: what a failed
    // replace can leave behind.
    let (lab, photo, original) = interrupted_write(Step::BeforeReplace);
    let modified = std::fs::metadata(&photo).unwrap().modified().unwrap();
    // Linux gives every new file a creation time of its own.
    let created = || cfg!(windows).then(|| std::fs::metadata(&photo).unwrap().created().unwrap());
    let before = created();
    std::fs::remove_file(&photo).unwrap();

    let recovered = lab.engine.recover().unwrap();
    assert_eq!(
        (recovered[0].decision, recovered[0].state),
        (Some(Decision::OfferRestore), TxState::NeedsRecovery)
    );
    assert!(!photo.exists(), "recovery publishes nothing by itself");
    let items = lab.engine.recovery_items().unwrap();
    assert!(items.len() == 1 && items[0].can_put_back);
    let id = items[0].transaction_id.clone();
    let kept = lab
        .engine
        .store()
        .transaction(&id)
        .unwrap()
        .unwrap()
        .backup_path
        .unwrap();

    // A file appears at the photo's place before the user decides: it is never overwritten.
    std::fs::write(&photo, b"something else").unwrap();
    let refused = lab.engine.resolve(&id, Resolution::PutBack).unwrap_err();
    assert!(refused.message.contains("never overwritten"), "{}", refused.message);
    assert_eq!(read(&photo), b"something else");
    assert_eq!(read(Path::new(&kept)), original);
    // Windows gives a file that takes the name of one that was just deleted that one's creation
    // time. The photo has its own again all the same (SPEC.md §9.8: "Verify the published bytes and
    // attributes").
    #[cfg(windows)]
    std::fs::File::options()
        .write(true)
        .open(&photo)
        .and_then(|file| {
            use std::os::windows::fs::FileTimesExt;
            file.set_times(std::fs::FileTimes::new().set_created(long_ago()))
        })
        .unwrap();
    std::fs::remove_file(&photo).unwrap();

    // While another FastTagger works on the photo, the decision is not carried out.
    let other = lab.hold_lock(&photo);
    for resolution in [Resolution::PutBack, Resolution::AcceptCurrent] {
        let busy = lab.engine.resolve(&id, resolution).unwrap_err();
        assert_eq!(busy.kind, ErrorKind::Busy, "{busy:?}");
    }
    assert!(!photo.exists());
    assert_eq!(lab.engine.recovery_items().unwrap().len(), 1, "it still waits");
    drop(other);

    // The reviewed recovery: an exact copy is published; the surviving copy stays where it is.
    if !puts_back_here() {
        return;
    }
    let resolved = lab.engine.resolve(&id, Resolution::PutBack).unwrap();
    assert_eq!(created(), before);
    assert_eq!(
        resolved.state,
        TxState::Failed,
        "nothing was committed: {}",
        resolved.detail
    );
    assert_eq!(read(&photo), original);
    assert_eq!(std::fs::metadata(&photo).unwrap().modified().unwrap(), modified);
    assert_eq!(read(Path::new(&kept)), original);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.recover().unwrap().is_empty());

    // The photo is the version the edit was staged for, so the edit is still pending and an
    // explicit Write commits it.
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new;");
}

#[test]
fn a_missing_photo_without_an_intact_copy_needs_a_review() {
    if !writes_here() {
        return;
    }
    // No copy was retained yet when the transaction stopped, and then the photo is gone.
    let (lab, photo, _) = interrupted_write(Step::Verified);
    std::fs::remove_file(&photo).unwrap();
    let recovered = lab.engine.recover().unwrap();
    assert_eq!(
        (recovered[0].decision, recovered[0].state),
        (Some(Decision::Review), TxState::NeedsRecovery),
        "{}",
        recovered[0].detail
    );
    let items = lab.engine.recovery_items().unwrap();
    assert!(items.len() == 1 && !items[0].can_put_back);
    let id = items[0].transaction_id.clone();
    assert!(lab.engine.resolve(&id, Resolution::PutBack).is_err());
    assert!(!photo.exists());
    let resolved = lab.engine.resolve(&id, Resolution::AcceptCurrent).unwrap();
    assert_eq!(resolved.state, TxState::Failed);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
}

/// The same, while a program that another thread started during the write is not running yet. Until
/// it runs, the child has a copy of each file that was open when it was started, also of the lock
/// file that the write held (Unix); a test on another thread of the same test program can start one
/// at any moment. The lock is free all the same when the write has ended: recovery does not take
/// the photo for one that another FastTagger works on, and decides at once (SPEC.md §8.7, §8.9).
#[cfg(unix)]
#[test]
fn a_program_started_during_a_write_keeps_nothing_of_its_lock() {
    if !writes_here() {
        return;
    }
    let Scene { mut lab, photo, .. } = scene();
    lab.stage(&photo, "+++new");
    let held = Arc::new(Mutex::new(None));
    let holder = Arc::clone(&held);
    lab.engine.set_fault(Some(Box::new(move |at| {
        if at == Step::Verified {
            *holder.lock().unwrap() = Some(HeldStart::begin());
            return Err(Error::internal("stopped at Verified by the test"));
        }
        Ok(())
    })));
    assert!(is_interrupted(&write_one(&lab)));
    let lab = lab.restart();
    let child = held
        .lock()
        .unwrap()
        .take()
        .expect("a program was started during the write");
    let locks = std::fs::canonicalize(lab.data_dir().join(fasttagger_core::store::LOCK_FOLDER)).unwrap();
    if cfg!(target_os = "linux") {
        assert_eq!(
            child.has_open_in(&locks),
            Some(true),
            "the child has a copy of the lock file"
        );
    }
    std::fs::remove_file(&photo).unwrap();
    let recovered = lab.engine.recover().unwrap();
    assert_eq!(
        (recovered[0].decision, recovered[0].state),
        (Some(Decision::Review), TxState::NeedsRecovery),
        "{}",
        recovered[0].detail
    );
    drop(child);
}

/// A program (`true`) that another thread of this process starts, held after the start and before
/// the program runs: the child has then a copy of every file that this process had open, as each
/// child of a Unix process has for a moment. Dropping it lets the program run and waits for its end.
#[cfg(unix)]
struct HeldStart {
    pid: u32,
    go: std::io::PipeWriter,
    started: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl HeldStart {
    /// Starts the child, and returns when it is held.
    #[allow(unsafe_code)]
    fn begin() -> HeldStart {
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;
        let (mut held, held_by_child) = std::io::pipe().unwrap();
        let (go_for_child, go) = std::io::pipe().unwrap();
        let mut command = std::process::Command::new("true");
        // SAFETY: the closure runs in the child between the fork and the program, and makes only calls
        // that may be made there (getpid, and write and read on pipes); it allocates nothing.
        unsafe {
            command.pre_exec(move || {
                (&held_by_child).write_all(&std::process::id().to_ne_bytes())?;
                (&go_for_child).read_exact(&mut [0])
            });
        }
        // `spawn` returns only when the program runs, so another thread waits for it.
        let started = std::thread::spawn(move || {
            let _ = command.spawn().expect("the child starts").wait();
        });
        let mut pid = [0; 4];
        held.read_exact(&mut pid).expect("the child is held before its program");
        HeldStart {
            pid: u32::from_ne_bytes(pid),
            go,
            started: Some(started),
        }
    }

    /// Whether the child has a file in `folder` open; `None` where the system does not say (it is
    /// read in /proc, which Linux has).
    fn has_open_in(&self, folder: &Path) -> Option<bool> {
        let open = std::fs::read_dir(format!("/proc/{}/fd", self.pid)).ok()?;
        Some(
            open.flatten()
                .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|file| file.starts_with(folder))),
        )
    }
}

#[cfg(unix)]
impl Drop for HeldStart {
    fn drop(&mut self) {
        use std::io::Write;
        let _ = (&self.go).write_all(b"g");
        if let Some(started) = self.started.take() {
            let _ = started.join();
        }
    }
}

#[test]
fn a_written_photo_whose_retained_original_is_lost_is_accepted_only_on_request() {
    if !writes_here() {
        return;
    }
    for damage in ["missing", "damaged"] {
        let (lab, photo, _) = interrupted_write(Step::Replaced);
        let written = read(&photo);
        let record = lab.engine.store().open_transactions().unwrap().remove(0);
        let kept = PathBuf::from(record.backup_path.clone().unwrap());
        if damage == "missing" {
            std::fs::remove_file(&kept).unwrap();
        } else {
            std::fs::write(&kept, b"damaged").unwrap();
        }

        let recovered = lab.engine.recover().unwrap();
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            (Some(Decision::RestoreUnavailable), TxState::NeedsRecovery),
            "{damage}"
        );
        assert_eq!(read(&photo), written, "{damage}");
        // Another start finds the same, and does not fill the journal with it.
        let events = lab.engine.store().transaction_events(&record.id).unwrap().len();
        let lab = lab.restart();
        assert_eq!(
            lab.engine.recover().unwrap()[0].decision,
            Some(Decision::RestoreUnavailable)
        );
        assert_eq!(lab.engine.store().transaction_events(&record.id).unwrap().len(), events);

        let items = lab.engine.recovery_items().unwrap();
        assert!(items.len() == 1 && !items[0].can_put_back, "{damage}");
        assert!(lab.engine.resolve(&record.id, Resolution::PutBack).is_err(), "{damage}");
        assert_eq!(
            lab.engine.pending().unwrap().len(),
            1,
            "{damage}: undecided, so still pending"
        );
        let resolved = lab.engine.resolve(&record.id, Resolution::AcceptCurrent).unwrap();
        assert_eq!(resolved.state, TxState::Committed, "{damage}");
        assert!(lab.engine.pending().unwrap().is_empty(), "{damage}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{damage}");
        assert!(
            lab.engine.last_write(&photo).unwrap().is_none(),
            "{damage}: no restore is offered without an intact original"
        );
        assert!(lab.engine.recover().unwrap().is_empty(), "{damage}");
    }
}

/// After a power cut on a file system without a journal, the staging folder can still list the
/// prepared file that the replace moved, on the clusters that the photo has now (seen on exFAT).
/// Recovery finishes the write and leaves that folder, since its removal would free them. A copy
/// of the photo stands for that entry here: the rule does not tell them apart, and need not.
/// Without such an entry the staging folder goes.
#[test]
fn a_prepared_file_still_in_its_staging_folder_after_the_replace_stays_there() {
    if !writes_here() {
        return;
    }
    for (step, listed) in [
        (Step::Replaced, true),
        (Step::StagingRemoved, true),
        (Step::Replaced, false),
    ] {
        let case = format!("{step:?}, listed: {listed}");
        let (lab, photo, _) = interrupted_write(step);
        let written = read(&photo);
        let record = lab.engine.store().open_transactions().unwrap().remove(0);
        let prepared = PathBuf::from(record.prepared_path.clone().unwrap());
        assert!(!prepared.exists(), "{case}: the replace moved it");
        if listed {
            std::fs::create_dir_all(prepared.parent().unwrap()).unwrap();
            std::fs::write(&prepared, &written).unwrap();
        }

        let recovered = lab.engine.recover().unwrap();
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            (Some(Decision::Finalise), TxState::Committed),
            "{case}: {}",
            recovered[0].detail
        );
        assert_eq!(read(&photo), written, "{case}");
        assert_eq!(prepared.exists(), listed, "{case}");
        // It is a leftover, which only the explicit clean-up removes.
        let orphans = lab.engine.inventory(photo.parent().unwrap()).unwrap().orphan_staging;
        // Where leftovers stay (FAT and exFAT), recovery leaves the staging folder in any case.
        let expected = if listed || leftovers_stay(photo.parent().unwrap()) {
            vec![record.staging_dir.clone()]
        } else {
            vec![]
        };
        assert_eq!(orphans, expected, "{case}");
    }
}

#[test]
fn a_written_photo_that_has_not_the_time_of_the_write_needs_a_review() {
    if !writes_here() {
        return;
    }
    // SPEC.md §9.4: what the file system holds of the photo is an invariant of its own. Right
    // after the replace the photo gets its old time back, so the content alone is as it must be:
    // once while the transaction goes on, and once after it was interrupted at that point.
    for interrupted in [false, true] {
        let case = format!("interrupted: {interrupted}");
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let touched = photo.clone();
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::Replaced {
                set_modified(&touched, long_ago());
                if interrupted {
                    return Err(Error::internal("stopped by the test"));
                }
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        let FileOutcome::NeedsRecovery {
            transaction_id,
            message,
        } = &outcome
        else {
            unreachable!("{case}: {outcome:?}")
        };
        assert_eq!(message.contains("modification time"), !interrupted, "{case}: {message}");

        // After a restart the same is found, and the photo is left as it is.
        let written = read(&photo);
        assert_ne!(written, original, "{case}");
        let lab = lab.restart();
        let recovered = lab.engine.recover().unwrap();
        assert_eq!(recovered[0].state, TxState::NeedsRecovery, "{case}");
        assert!(
            recovered[0].detail.contains("modification time"),
            "{case}: {}",
            recovered[0].detail
        );
        assert_eq!((read(&photo), modified(&photo)), (written, long_ago()), "{case}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{case}: undecided");

        // The user accepts it. The original can be restored, as after any write.
        let resolved = lab.engine.resolve(transaction_id, Resolution::AcceptCurrent).unwrap();
        assert_eq!(resolved.state, TxState::Committed, "{case}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{case}");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{case}");
        assert_eq!((read(&photo), modified(&photo)), (original, long_ago()), "{case}");
    }
}

#[test]
fn a_photo_that_is_neither_version_after_a_crash_is_a_conflict_and_everything_is_kept() {
    if !writes_here() {
        return;
    }
    // The crash came before the journal's COMMITTING recorded the copy, or after.
    for step in [Step::BackupCreated, Step::BeforeReplace] {
        let (lab, photo, original) = interrupted_write(step);
        let record = lab.engine.store().open_transactions().unwrap().remove(0);
        let (kept, prepared) = (
            record.backup_path.clone().unwrap(),
            record.prepared_path.clone().unwrap(),
        );
        std::fs::write(&photo, b"saved by another program").unwrap();

        let recovered = lab.engine.recover().unwrap();
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            (Some(Decision::Conflict), TxState::Conflict),
            "{step:?}"
        );
        assert_eq!(read(&photo), b"saved by another program", "{step:?}");
        assert_eq!(
            read(Path::new(&kept)),
            original,
            "{step:?}: the retained copy of the original"
        );
        assert!(Path::new(&prepared).is_file(), "{step:?}: the prepared file");
        assert!(
            lab.engine.inventory(&lab.photos()).unwrap().orphan_staging.is_empty(),
            "{step:?}"
        );
        assert_eq!(
            lab.engine.clean_staging(&lab.photos()).unwrap(),
            0,
            "{step:?}: evidence under review is not cleaned up"
        );
        assert!(copies(&lab).iter().all(|copy| copy.needed), "{step:?}");

        // The user has seen it. The leftover working files can then be removed on request; the
        // retained copy is never removed by itself. It is listed with its batch, and goes on request.
        lab.engine.resolve(&record.id, Resolution::AcceptCurrent).unwrap();
        assert_eq!(read(&photo), b"saved by another program", "{step:?}");
        assert_eq!(
            lab.engine.inventory(&lab.photos()).unwrap().orphan_staging.len(),
            1,
            "{step:?}"
        );
        match clean_up(&lab, &lab.photos()) {
            Some(removed) => {
                assert_eq!(removed, 1, "{step:?}");
                assert!(!Path::new(&prepared).exists(), "{step:?}");
            }
            None => assert!(Path::new(&prepared).is_file(), "{step:?}"),
        }
        assert_eq!(read(Path::new(&kept)), original, "{step:?}");
        let shown = retained(&lab);
        assert_eq!(shown.unrecorded, [], "{step:?}");
        let found = copies_of(&shown);
        assert_eq!(found.len(), 1, "{step:?}: {found:?}");
        assert!(!found[0].needed, "{step:?}: {found:?}");
        assert!(
            lab.engine.last_write(&photo).unwrap().is_none(),
            "{step:?}: no restore from it"
        );
        assert_eq!(remove(&lab, &[found[0].backup_id.clone()]).removed, 1, "{step:?}");
        assert!(!Path::new(&kept).exists(), "{step:?}");
    }
}

#[test]
fn a_replace_backup_is_found_and_recovered_without_any_journal_record() {
    if !writes_here() {
        return;
    }
    // The state on disk that an interrupted Windows replace can leave (SPEC.md §9.4, §17.3): the
    // original under its replace-backup name, nothing at the photo's place, and no record in a
    // fresh store. Built by hand; `ReplaceFileW` itself runs only on Windows.
    let lab = Lab::new();
    let original = synth::jpeg(&synth::JpegSpec {
        segments: vec![xmp(&["kept"])],
        ..Default::default()
    })
    .unwrap();
    let backup = lab
        .photos()
        .join("IMG_0001.JPG.fasttagger-api-0123456789abcdef0123456789abcdef");
    std::fs::write(&backup, &original).unwrap();
    lab.photo("IMG_0002.jpg", vec![]);
    let destination = lab.photos().join("IMG_0001.JPG");

    // The browser's file-type filter does not show it; the scan for interrupted replaces does,
    // with the path it belongs to, read from its name alone.
    assert_eq!(thumbs::list_folder(&lab.photos()).unwrap().entries.len(), 1);
    let inventory = lab.engine.inventory(&lab.photos()).unwrap();
    assert_eq!(inventory.api_backups.len(), 1);
    let found = &inventory.api_backups[0];
    assert_eq!(Path::new(&found.original_path), destination);
    assert!(!found.destination_exists);
    assert!(!destination.exists(), "finding it publishes nothing");

    // A file appears at the destination first: nothing is overwritten, the backup is kept.
    std::fs::write(&destination, b"appeared").unwrap();
    assert!(lab.engine.recover_api_backup(Path::new(&found.backup_path)).is_err());
    assert_eq!(read(&destination), b"appeared");
    assert_eq!(read(&backup), original);
    std::fs::remove_file(&destination).unwrap();

    // While another FastTagger works on the photo, nothing is put back.
    let other = lab.hold_lock(&destination);
    let busy = lab.engine.recover_api_backup(Path::new(&found.backup_path));
    assert_eq!(busy.unwrap_err().kind, ErrorKind::Busy);
    assert!(!destination.exists());
    drop(other);

    // The reviewed recovery into the missing destination: exact bytes, and the backup stays.
    if !puts_back_here() {
        return;
    }
    lab.engine.recover_api_backup(Path::new(&found.backup_path)).unwrap();
    assert_eq!(read(&destination), original);
    assert_eq!(read(&backup), original);
    assert_eq!(thumbs::list_folder(&lab.photos()).unwrap().entries.len(), 2);
    assert!(lab.engine.inventory(&lab.photos()).unwrap().api_backups[0].destination_exists);
}

#[cfg(unix)]
#[test]
fn a_rename_keeps_no_replaced_photo_and_a_file_with_such_a_name_is_never_removed() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    let FileOutcome::Committed { transaction_id, .. } = lab.tag(&photo, "+++new") else {
        unreachable!("the write commits")
    };
    assert!(moved_aside(&lab.photos()).is_empty());
    let record = lab.engine.store().transaction(&transaction_id).unwrap().unwrap();
    assert_eq!((record.api_backup_path, record.api_backup_removed_ms), (None, None));
    // A file that a Windows replace may have left, for example on a disk that came from there. Its
    // name even has the number of a transaction that is known here.
    let aside = lab
        .photos()
        .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
    std::fs::write(&aside, &original).unwrap();
    let listed = retained(&lab).replaced;
    assert!(listed.len() == 1 && !listed[0].recorded, "{listed:?}");
    let report = remove_replaced(&lab, &[transaction_id, "0123456789abcdef0123456789abcdef".to_string()]);
    assert_eq!((report.removed, report.kept.len()), (0, 2), "{report:?}");
    assert_eq!(read(&aside), original);
    assert!(is_committed(&lab.tag(&photo, "+++later")));
    let lab = lab.restart();
    assert!(lab.engine.recover().unwrap().is_empty());
    assert_eq!(read(&aside), original);
}

// ---------------------------------------------------------------------------------------------
// Windows: the replace keeps the replaced photo, and can stop half-way (SPEC.md §9.4, §17.3)
//
// `ReplaceFileW` documents three partial failures. With a name for the replaced file, which
// FastTagger always gives, they leave two states on disk:
//
// - 1175 (`ERROR_UNABLE_TO_REMOVE_REPLACED`) and 1176 (`ERROR_UNABLE_TO_MOVE_REPLACEMENT`): "the
//   replaced and replacement files retain their original file names";
// - 1177 (`ERROR_UNABLE_TO_MOVE_REPLACEMENT_2`): the replacement still has its name, and "the
//   file to be replaced still exists with a different name", the one that was given for it. A
//   call that is interrupted between its two renames leaves the same.
//
// None of them can be asked for. Each state is built on disk at the moment of the call, on
// disposable files, and FastTagger must decide from what is on disk.

/// SPEC.md §8.8, §9.4: committed writes leave no file of FastTagger's beside the photos, on every
/// file system where the run has them (on Windows the tests' own disk, a network share, exFAT, the
/// root of a sync and a folder with the marks of one). With the setting "Keep a copy of each
/// original after a write" off, the photos' folder lists exactly what it listed before the writes:
/// no photo that a Windows replace kept, no staging folder and no folder of FastTagger's own. With
/// it on, FastTagger's own folder holds the retained originals and nothing else, and goes with the
/// last of them when the user removes them.
#[test]
fn committed_writes_leave_no_file_of_fasttaggers_beside_the_photos() {
    if !writes_here() {
        return;
    }
    let Scene { mut lab, photo, .. } = scene();
    let photos = lab.photos();
    let second = lab.photo("b.jpg", vec![xmp(&["old"])]);
    let filesystem = fasttagger_core::fsops::filesystem(&photos).unwrap();
    // Whether the folder's file system syncs folders, for the report: where it does not (a share
    // may not), the files are what a write forces to the disk.
    let folder_sync = match fasttagger_core::fsops::open_dir_to_sync(&photos).and_then(|d| d.sync_all()) {
        Ok(()) => "the folder is synced".to_string(),
        Err(e) if fasttagger_core::fsops::folder_sync_unsupported(&e) => {
            format!("the file system does not sync folders ({e})")
        }
        Err(e) => format!("the sync of the folder failed ({e})"),
    };
    let before = every_name(&photos);
    let mut writes = 0;
    let mut write_both = |lab: &Lab, keyword: &str| {
        for photo in [&photo, &second] {
            lab.stage(photo, &format!("+++{keyword}"));
        }
        let report = lab.write();
        for (path, outcome) in &report.files {
            let FileOutcome::Committed { transaction_id, .. } = outcome else {
                unreachable!("{path}: {outcome:?}")
            };
            // The journal has the removal of what the replace kept, where it keeps one.
            let record = lab.engine.store().transaction(transaction_id).unwrap().unwrap();
            assert_eq!(
                record.api_backup_removed_ms.is_some(),
                cfg!(windows),
                "{record:?}; {folder_sync}"
            );
        }
        assert_eq!(report.files.len(), 2, "{:?}", report.files);
        writes += 2;
    };

    keep_originals(&mut lab, false);
    write_both(&lab, "first");
    write_both(&lab, "second");
    assert_eq!(every_name(&photos), before, "the setting off");
    assert_eq!(lab.keywords(&photo), "old; first; second;");

    keep_originals(&mut lab, true);
    write_both(&lab, "third");
    let mut with_own = before.clone();
    with_own.push(".fasttagger".to_string());
    with_own.sort();
    assert_eq!(names(&photos), with_own, "the setting on");
    let own = photos.join(".fasttagger");
    assert_eq!(names(&own), ["originals"]);
    assert_eq!(files_under(&own).len(), 2, "{:?}", files_under(&own));
    nothing_moved_aside(&lab);
    let report = remove(&lab, &every_copy(&lab));
    assert_eq!(report.removed, 2, "{report:?}");
    assert_eq!(every_name(&photos), before, "the copies removed");
    common::report(&format!(
        "RECOVERY RUN: {writes} committed writes on {} ({}) left no file of FastTagger's beside the photos; {folder_sync}",
        filesystem.kind,
        filesystem.shared.as_deref().unwrap_or("a disk of this computer"),
    ));
}

/// The ID of the one transaction that is under way in a photo folder: the name of its staging
/// folder.
#[cfg(windows)]
fn transaction_under_way(photos: &Path) -> String {
    let mut found: Vec<String> = std::fs::read_dir(photos.join(".fasttagger").join("staging"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

/// A write of "+++new" that leaves the photo which its replace kept: it stops where the journal
/// says that the write is committed, as if the process had ended there. FastTagger is then started
/// again.
#[cfg(windows)]
fn write_that_leaves_the_replaced_photo(mut lab: Lab, photo: &Path) -> (Lab, String) {
    lab.stage(photo, "+++new");
    lab.engine.set_fault(Some(stop_at(Step::CommittedRecorded)));
    let FileOutcome::NeedsRecovery { transaction_id, .. } = write_one(&lab) else {
        unreachable!("the write is stopped")
    };
    let lab = lab.restart();
    assert!(lab.engine.recover().unwrap().is_empty());
    (lab, transaction_id)
}

#[cfg(windows)]
#[test]
fn a_replace_keeps_the_replaced_photo_under_a_name_that_says_where_it_belongs() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    decorate(&photo, true);
    let before = kept_attributes(&photo, true);
    let (lab, transaction_id) = write_that_leaves_the_replaced_photo(lab, &photo);
    let transaction_id = &transaction_id;
    // The replaced photo is the file that was the photo, with its bytes and with everything
    // that NTFS holds of it; the photo is a new file that has all of that too, and the time of
    // the write.
    let aside = lab
        .photos()
        .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
    assert_eq!(moved_aside(&lab.photos()), std::slice::from_ref(&aside));
    assert_eq!(read(&aside), original);
    assert_eq!(kept_attributes(&aside, true), before);
    assert_eq!(kept_attributes(&photo, true), before);
    assert!(has_the_time_of(&aside, true) && has_the_time_of(&photo, false));
    assert_eq!(lab.keywords(&photo), "old; new;");
    // It is found by its name, and nothing is offered for it: its photo is there. The browser
    // does not list it.
    let inventory = lab.engine.inventory(&lab.photos()).unwrap();
    assert_eq!(inventory.api_backups.len(), 1);
    assert!(inventory.api_backups[0].destination_exists);
    assert_eq!(&inventory.api_backups[0].transaction_id, transaction_id);
    assert_eq!(Path::new(&inventory.api_backups[0].original_path), photo);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.recover().unwrap().is_empty());
    assert_eq!(thumbs::list_folder(&lab.photos()).unwrap().entries.len(), 1);

    // A restore is a replace too. It removes what its own replace kept, the written version, and
    // nothing else: what was left before is not its business.
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(report.restored(), 1, "{:?}", report.files);
    assert_eq!(read(&photo), original);
    assert_eq!(kept_attributes(&photo, true), before);
    assert!(has_the_time_of(&photo, true));
    let left = moved_aside(&lab.photos());
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left.contains(&aside));
    assert_eq!(read(&aside), original);
    assert_eq!(kept_attributes(&aside, true), before);
}

#[cfg(windows)]
#[test]
fn a_write_removes_the_replaced_photo_once_the_new_one_and_the_retained_original_are_safe() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    decorate(&photo, true);
    let before = kept_attributes(&photo, true);
    let outcome = lab.tag(&photo, "+++new");
    let FileOutcome::Committed { transaction_id, .. } = &outcome else {
        unreachable!("{outcome:?}")
    };
    assert!(moved_aside(&lab.photos()).is_empty());
    let written = read(&photo);
    assert_eq!(lab.keywords(&photo), "old; new;");
    assert_eq!(kept_attributes(&photo, true), before);
    // Its content and its attributes are in the retained original.
    let kept = lab.engine.last_write(&photo).unwrap().unwrap();
    assert_eq!(read(Path::new(&kept.backup_path)), original);
    assert_eq!(kept_attributes(Path::new(&kept.backup_path), true), before);
    // The journal has the removal, after the commit.
    let record = lab.engine.store().transaction(transaction_id).unwrap().unwrap();
    assert_eq!(record.state, TxState::Committed);
    assert!(record.api_backup_removed_ms.is_some() && record.api_backup_path.is_some());
    let events = lab.engine.store().transaction_events(transaction_id).unwrap();
    let last = &events[events.len() - 2..];
    assert_eq!(last[0].0, "COMMITTED");
    assert!(last[0].1.contains("read back"), "{events:?}");
    assert!(last[1].0 == "COMMITTED" && last[1].1.contains("removed"), "{events:?}");
    // Nothing waits for anybody, and there is nothing to clean up.
    let lab = lab.restart();
    assert!(lab.engine.recover().unwrap().is_empty());
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    let inventory = lab.engine.inventory(&lab.photos()).unwrap();
    assert!(inventory.api_backups.is_empty() && inventory.orphan_staging.is_empty());
    assert_eq!(retained(&lab).replaced, []);
    // Asked for again, it is said to be gone, and nothing happens.
    let report = remove_replaced(&lab, std::slice::from_ref(transaction_id));
    assert_eq!((report.removed, report.kept.len()), (0, 1));
    assert!(report.kept[0].1.message().contains("not there any more"), "{report:?}");
    assert_eq!(read(&photo), written);

    // A restore does the same with the version that it replaces.
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(report.restored(), 1, "{:?}", report.files);
    assert_eq!(read(&photo), original);
    assert_eq!(kept_attributes(&photo, true), before);
    assert!(has_the_time_of(&photo, true));
    assert!(moved_aside(&lab.photos()).is_empty());
}

/// After the removal of the photo that a replace kept was interrupted at `step`, and FastTagger was
/// started again: the photo is the new version, the file is complete or gone, and only the user's
/// own clean-up goes on with it.
#[cfg(windows)]
fn check_interrupted_replaced_removal(lab: &Lab, photo: &Path, original: &[u8], step: Step) {
    let written = read(photo);
    assert_ne!(written, original, "{step:?}");
    assert_eq!(lab.keywords(photo), "old; new;", "{step:?}");
    let there = step == Step::ReplacedRemovalRecorded;
    let found = moved_aside(&lab.photos());
    assert_eq!(found.len(), usize::from(there), "{step:?}");
    assert!(
        lab.engine.recover().unwrap().is_empty(),
        "{step:?}: the write is committed"
    );
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
    assert_eq!(moved_aside(&lab.photos()), found, "{step:?}: no start goes on with it");
    for aside in &found {
        assert_eq!(read(aside), original, "{step:?}");
    }
    let kept = lab.engine.last_write(photo).unwrap().unwrap();
    assert_eq!(read(Path::new(&kept.backup_path)), original, "{step:?}");
    let listed: Vec<String> = retained(lab)
        .replaced
        .into_iter()
        .map(|found| found.transaction_id)
        .collect();
    assert_eq!(listed.len(), usize::from(there), "{step:?}");
    assert_eq!(remove_replaced(lab, &listed).removed, usize::from(there), "{step:?}");
    assert!(moved_aside(&lab.photos()).is_empty(), "{step:?}");
    assert_eq!(read(photo), written, "{step:?}");
    assert_eq!(lab.engine.restore_last_write(photo).unwrap().restored(), 1, "{step:?}");
    assert_eq!(read(photo), original, "{step:?}");
}

#[cfg(windows)]
#[test]
fn a_removal_of_the_replaced_photo_killed_at_any_step_leaves_a_complete_file_or_none() {
    if !writes_here() {
        return;
    }
    for step in Step::REPLACED_REMOVAL {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        check_interrupted_replaced_removal(&lab, &photo, &original, step);
    }
}

#[cfg(windows)]
#[test]
fn a_removal_of_the_replaced_photo_that_recovery_makes_can_be_killed_too() {
    if !writes_here() {
        return;
    }
    // The write is killed after the replace; the recovery of the next start finishes it and is
    // killed at the same steps.
    for step in Step::REPLACED_REMOVAL {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", Step::Replaced);
        other.wait_for("AT Replaced");
        other.kill();
        let mut other = Other::start(&dir, "recover", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        check_interrupted_replaced_removal(&lab, &photo, &original, step);
    }
}

#[cfg(windows)]
#[test]
fn a_replaced_photo_is_kept_when_its_removal_could_lose_something() {
    use std::os::windows::fs::OpenOptionsExt;
    if !writes_here() {
        return;
    }
    // What is done between the end of a committed write and the clean-up, what the clean-up then
    // says, and whether the file it leaves has the bytes of the replaced photo.
    type Deed = fn(&Lab, photo: &Path, aside: &Path, retained: &Path);
    let cases: [(&str, Deed, &str, bool); 11] = [
        (
            "another file has its name, with the same bytes",
            |_, _, aside, _| {
                let bytes = read(aside);
                std::fs::rename(aside, aside.with_extension("moved")).unwrap();
                std::fs::write(aside, bytes).unwrap();
            },
            "is not the photo that the replace kept",
            true,
        ),
        (
            "another file has its name, with other bytes",
            |_, _, aside, _| {
                std::fs::remove_file(aside).unwrap();
                std::fs::write(aside, b"not a photo").unwrap();
            },
            "is not the photo that the replace kept",
            false,
        ),
        (
            "its content was changed",
            |_, _, aside, _| {
                let time = modified(aside);
                let mut bytes = read(aside);
                bytes[40] ^= 1;
                std::fs::write(aside, bytes).unwrap();
                set_modified(aside, time);
            },
            "is not the photo that the replace kept",
            false,
        ),
        (
            "it has a second name",
            |_, _, aside, _| std::fs::hard_link(aside, aside.with_extension("second")).unwrap(),
            "is not the photo that the replace kept",
            true,
        ),
        (
            "something was added to it in a named stream",
            |_, _, aside, _| {
                let time = modified(aside);
                let mut stream = aside.as_os_str().to_os_string();
                stream.push(":note");
                std::fs::write(stream, b"added").unwrap();
                set_modified(aside, time);
            },
            "other attributes",
            true,
        ),
        (
            "the retained original is missing",
            |_, _, _, retained| std::fs::remove_file(retained).unwrap(),
            "the copy is not there",
            true,
        ),
        (
            "the retained original is damaged",
            |_, _, _, retained| {
                let mut bytes = read(retained);
                bytes.truncate(100);
                std::fs::write(retained, bytes).unwrap();
            },
            "not the copy that was retained",
            true,
        ),
        (
            "the user had the retained original removed",
            |lab, _, _, _| assert_eq!(remove(lab, &every_copy(lab)).removed, 1),
            "no retained original",
            true,
        ),
        (
            "the photo is missing",
            |_, photo, _, _| std::fs::remove_file(photo).unwrap(),
            "its photo is not there any more",
            true,
        ),
        (
            "there is a folder in the photo's place",
            |_, photo, _, _| {
                std::fs::remove_file(photo).unwrap();
                std::fs::create_dir(photo).unwrap();
            },
            "its photo is not there any more",
            true,
        ),
        (
            "there is no record of it",
            |lab, _, aside, _| {
                let other = aside.with_file_name(named("a.jpg.fasttagger-api-0123456789abcdef0123456789abcdef"));
                std::fs::rename(aside, &other).unwrap();
                std::fs::copy(&other, aside).unwrap();
                // The copy has all that the kept photo has, but its number: its creation time too.
                let created = std::fs::metadata(&other).unwrap().created().unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(aside)
                    .and_then(|file| {
                        use std::os::windows::fs::FileTimesExt;
                        file.set_times(std::fs::FileTimes::new().set_created(created))
                    })
                    .unwrap();
                let listed = retained(lab).replaced;
                assert_eq!(listed.len(), 2);
                assert!(listed.iter().any(|found| !found.recorded), "{listed:?}");
                let unknown = vec!["0123456789abcdef0123456789abcdef".to_string()];
                let report = remove_replaced(lab, &unknown);
                assert!(report.kept[0].1.message().contains("no record"), "{report:?}");
                assert!(other.exists());
            },
            "is not the photo that the replace kept",
            true,
        ),
    ];
    for (case, deed, reason, is_the_replaced) in cases {
        let mut names_seen = true;
        if case == "it has a second name" {
            match common::reports_second_names("RECOVERY", "a replaced photo with a second name is kept") {
                None => continue,
                Some(reported) => names_seen = reported,
            }
        }
        if case == "something was added to it in a named stream" {
            let probe = Lab::new().dir;
            let file = probe.beside().join("streams");
            std::fs::write(&file, b"").unwrap();
            let made = std::fs::write(stream_of(&file, "probe"), b"").map_err(|e| e.to_string());
            if !common::made_here("RECOVERY", "a replaced photo with an added named stream is kept", made) {
                continue;
            }
        }
        let Scene { lab, photo, original } = scene();
        let (lab, transaction_id) = write_that_leaves_the_replaced_photo(lab, &photo);
        let aside = lab
            .photos()
            .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
        let record = lab.engine.store().transaction(&transaction_id).unwrap().unwrap();
        let retained_original = PathBuf::from(record.backup_path.as_deref().unwrap());
        deed(&lab, &photo, &aside, &retained_original);
        let before = names(&lab.photos());
        let report = remove_replaced(&lab, std::slice::from_ref(&transaction_id));
        if !names_seen {
            // A Samba share seen from Windows: the second name cannot be seen, and the kept photo's
            // own name goes (SPEC.md §4.3). The other name keeps its bytes, and nothing is lost.
            common::report(
                "RECOVERY NOT_RUN: a replaced photo with a second name is kept: the file system does not report a file's second name here (SPEC.md §4.3)",
            );
            assert_eq!((report.removed, report.kept.len()), (1, 0), "{case}: {report:?}");
            assert_eq!(read(&aside.with_extension("second")), original, "{case}");
            continue;
        }
        if case == "there is no record of it" && fasttagger_core::fsops::renames_renumber(&lab.photos()).unwrap() {
            // Where a rename may give a file another number, a copy under the kept photo's name with
            // its bytes, size, times and flags cannot be told from it, and goes. Nothing is lost:
            // the retained original has all of that, and the file without a record stays.
            assert_eq!((report.removed, report.kept.len()), (1, 0), "{case}: {report:?}");
            assert!(!aside.exists(), "{case}");
            let unrecorded = aside.with_file_name(named("a.jpg.fasttagger-api-0123456789abcdef0123456789abcdef"));
            assert_eq!(read(&unrecorded), original, "{case}");
            assert_eq!(read(&retained_original), original, "{case}");
            continue;
        }
        assert_eq!((report.removed, report.kept.len()), (0, 1), "{case}: {report:?}");
        assert!(report.kept[0].1.message().contains(reason), "{case}: {report:?}");
        assert_eq!(names(&lab.photos()), before, "{case}");
        assert_eq!(read(&aside) == original, is_the_replaced, "{case}");
        // The journal does not say that it was removed.
        let record = lab.engine.store().transaction(&transaction_id).unwrap().unwrap();
        assert_eq!(record.api_backup_removed_ms, None, "{case}");
    }

    // Another program holds it: once with nothing but the right to read shared, once for writing.
    for (access, share) in [(0x8000_0000_u32, 1_u32), (0x4000_0000, 7)] {
        let Scene { lab, photo, original } = scene();
        let (lab, transaction_id) = write_that_leaves_the_replaced_photo(lab, &photo);
        let aside = lab
            .photos()
            .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
        let holder = std::fs::File::options()
            .access_mode(access)
            .share_mode(share)
            .open(&aside)
            .unwrap();
        let ids = [transaction_id];
        let report = remove_replaced(&lab, &ids);
        assert_eq!((report.removed, report.kept.len()), (0, 1), "{report:?}");
        assert_eq!(read(&aside), original);
        drop(holder);
        assert_eq!(remove_replaced(&lab, &ids).removed, 1);
        assert!(!aside.exists());
    }

    // Another FastTagger is working on the photo.
    let Scene { lab, photo, original } = scene();
    let (lab, transaction_id) = write_that_leaves_the_replaced_photo(lab, &photo);
    let aside = lab
        .photos()
        .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
    lab.stage(&photo, "+++later");
    let mut other = Other::start(&lab.dir, "write", Step::BeforeReplace);
    other.wait_for("AT BeforeReplace");
    let ids = [transaction_id];
    let report = remove_replaced(&lab, &ids);
    assert!(report.kept[0].1.message().contains("another FastTagger"), "{report:?}");
    other.go_on();
    other.finish();
    assert_eq!(
        read(&aside),
        original,
        "the later write removed only what its own replace kept"
    );
    assert_eq!(moved_aside(&lab.photos()), std::slice::from_ref(&aside));
    assert_eq!(remove_replaced(&lab, &ids).removed, 1);
}

#[cfg(windows)]
#[test]
fn a_write_that_cannot_remove_the_replaced_photo_is_committed_all_the_same() {
    use std::os::windows::fs::OpenOptionsExt;
    if !writes_here() {
        return;
    }
    // Between the replace and the removal: another program opens the kept photo, or the retained
    // original goes away.
    for hold_it in [true, false] {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let held: Arc<Mutex<Option<std::fs::File>>> = Arc::default();
        let (keep, photos) = (held.clone(), lab.photos());
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::CommittedRecorded {
                if hold_it {
                    let aside = moved_aside(&photos).remove(0);
                    let file = std::fs::File::options().read(true).share_mode(1).open(aside).unwrap();
                    *keep.lock().unwrap() = Some(file);
                } else {
                    let batch = std::fs::read_dir(photos.join(".fasttagger").join("originals"))
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap();
                    for copy in std::fs::read_dir(batch.path()).unwrap() {
                        std::fs::remove_file(copy.unwrap().path()).unwrap();
                    }
                }
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        assert!(is_committed(&outcome), "{outcome:?}");
        held.lock().unwrap().take();
        let aside = moved_aside(&lab.photos());
        assert_eq!(aside.len(), 1);
        assert_eq!(read(&aside[0]), original);
        assert_eq!(lab.keywords(&photo), "old; new;");
        assert!(lab.engine.recovery_items().unwrap().is_empty());
        // Once nothing is in the way, the clean-up removes it; without the retained original, never.
        let ids: Vec<String> = retained(&lab)
            .replaced
            .into_iter()
            .map(|found| found.transaction_id)
            .collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(remove_replaced(&lab, &ids).removed, usize::from(hold_it));
        assert_eq!(moved_aside(&lab.photos()).len(), usize::from(!hold_it));
    }
}

#[cfg(windows)]
#[test]
fn a_replace_that_fails_with_both_files_under_their_names_leaves_the_photo_and_the_edit() {
    use std::os::windows::fs::OpenOptionsExt;
    if !writes_here() {
        return;
    }
    // The state of the errors 1175 and 1176. Another program holds the prepared file open and
    // lets nobody move it: the real call fails, and both files keep their names.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    let held: Arc<Mutex<Option<std::fs::File>>> = Arc::default();
    let (keep, photos) = (held.clone(), lab.photos());
    lab.engine.set_fault(Some(Box::new(move |at| {
        if at == Step::BeforeReplace {
            let prepared = photos
                .join(".fasttagger")
                .join("staging")
                .join(transaction_under_way(&photos))
                .join(named("prepared.jpg"));
            // Shared for reading only.
            let handle = std::fs::File::options()
                .read(true)
                .share_mode(1)
                .open(prepared)
                .unwrap();
            *keep.lock().unwrap() = Some(handle);
        }
        Ok(())
    })));
    let outcome = write_one(&lab);
    lab.engine.set_fault(None);
    assert!(held.lock().unwrap().take().is_some(), "the prepared file was held");
    assert!(matches!(outcome, FileOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(read(&photo), original, "the photo is as it was");
    assert!(moved_aside(&lab.photos()).is_empty(), "nothing was moved aside");
    assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit is still pending");
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.recover().unwrap().is_empty());
    // The prepared file may have been changed by the failed call. It is never used again: the
    // next write prepares a new one, and what is left of this one is removed on request.
    lab.engine.clean_staging(&lab.photos()).unwrap();
    assert!(lab.engine.inventory(&lab.photos()).unwrap().orphan_staging.is_empty());
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new;");
}

// ---------------------------------------------------------------------------------------------
// Other programs and access control lists on Windows (SPEC.md §17.3)

/// The file names under `folder`, without sizes.
fn names_under(folder: &Path) -> Vec<PathBuf> {
    files_under(folder).into_iter().map(|(path, _)| path).collect()
}

/// What a case of the tests below ends in.
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
enum Expected {
    /// Refused before anything is made for the photo, with a refusal that says this.
    Refused(&'static str),
    /// Failed at the backend's reading of the photo, before anything is made for it, with this in its
    /// message. Only on the oracle, whose ExifTool opens the photo itself.
    Unread(&'static str),
    /// Failed at the replace, or at the last check before it, with this in its message; the retained
    /// copy stays, as after every replace that fails, where the user sees and removes it.
    Failed(&'static str),
    /// Written. `kept`: the photo that the replace moved aside could not be removed at once, because
    /// the other program still has it, and is listed for the user to remove later.
    Written { kept: bool },
}

/// Checks a write of the photo of a [`Scene`] against `expected`: the photo is one of its two
/// versions, the edit stays unless it was written, nothing waits for recovery, what FastTagger keeps
/// is listed for the user, and once the user removed it nothing of the write is left (`before`: the
/// names under the photos' folder before the write, `right_after`: right after it). Says what
/// happened.
#[cfg(windows)]
fn check_the_write(
    lab: &Lab,
    photo: &Path,
    original: &[u8],
    (outcome, expected): (&FileOutcome, Expected),
    (before, right_after): (&[PathBuf], &[PathBuf]),
) -> String {
    let folder = lab.photos();
    let kept = retained(lab);
    let replaced: Vec<String> = kept.replaced.iter().map(|found| found.transaction_id.clone()).collect();
    let ids: Vec<String> = copies_of(&kept).into_iter().map(|copy| copy.backup_id).collect();
    let said = match (expected, outcome) {
        (Expected::Refused(says), FileOutcome::Refused(refusal)) => {
            assert!(refusal.message.contains(says), "{outcome:?}");
            assert_eq!(right_after, before, "nothing is made: {outcome:?}");
            format!("refused: {}", refusal.message)
        }
        (Expected::Unread(says), FileOutcome::Failed(e)) => {
            assert!(e.message.contains(says), "{outcome:?}");
            assert_eq!(e.kind, ErrorKind::Backend, "{outcome:?}");
            assert_eq!(right_after, before, "nothing is made: {outcome:?}");
            format!("its reading failed: {}", e.message)
        }
        (Expected::Failed(says), FileOutcome::Failed(e)) => {
            assert!(e.message.contains(says), "{outcome:?}");
            assert_eq!(ids.len(), 1, "the retained copy is listed: {outcome:?}");
            format!("failed, its retained copy listed: {}", e.message)
        }
        (Expected::Written { kept }, FileOutcome::Committed { .. }) => {
            assert_eq!(replaced.len(), usize::from(kept), "{outcome:?}");
            assert_eq!(ids.len(), 1, "{outcome:?}");
            if kept {
                "written; the replaced photo is listed, as the other program still has it".to_string()
            } else {
                "written".to_string()
            }
        }
        _ => unreachable!("{expected:?}: {outcome:?}"),
    };
    if is_committed(outcome) {
        assert_eq!(lab.keywords(photo), "old; new;", "{outcome:?}");
        assert!(lab.engine.pending().unwrap().is_empty(), "{outcome:?}");
    } else {
        assert_eq!(read(photo), original, "{outcome:?}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "the edit stays: {outcome:?}");
    }
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{outcome:?}");
    assert!(
        lab.engine.store().open_transactions().unwrap().is_empty(),
        "{outcome:?}"
    );
    assert!(lab.engine.recover().unwrap().is_empty(), "{outcome:?}");
    assert!(kept.unrecorded.is_empty(), "{outcome:?}");
    if !replaced.is_empty() {
        assert_eq!(remove_replaced(lab, &replaced).removed, replaced.len(), "{outcome:?}");
    }
    if !ids.is_empty() {
        assert_eq!(remove(lab, &ids).removed, ids.len(), "{outcome:?}");
    }
    // What a failed replace leaves in its staging folder is removed on request (as in
    // a_replace_that_fails_with_both_files_under_their_names_leaves_the_photo_and_the_edit).
    lab.engine.clean_staging(&folder).unwrap();
    assert!(
        lab.engine.inventory(&folder).unwrap().orphan_staging.is_empty(),
        "{outcome:?}"
    );
    assert_eq!(
        names_under(&folder),
        before,
        "nothing else of the write is left: {outcome:?}"
    );
    said
}

/// How another program has the photo open: its access, its share mode (`FILE_SHARE_READ` 1, `WRITE`
/// 2, `DELETE` 4), whether it maps the file into its memory and closes its handle, and the step of the
/// write at which it opens it (`None`: before the write).
#[cfg(windows)]
#[derive(Clone, Copy)]
struct Holder {
    what: &'static str,
    access: u32,
    share: u32,
    mapped: bool,
    at: Option<Step>,
}

/// What another program holds of the photo until it is dropped.
#[cfg(windows)]
enum Held {
    Handle(#[allow(dead_code)] std::fs::File),
    View(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS),
}

#[cfg(windows)]
impl Drop for Held {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if let Held::View(view) = self {
            // SAFETY: the view was mapped by `hold_open` and is unmapped once.
            unsafe { windows_sys::Win32::System::Memory::UnmapViewOfFile(*view) };
        }
    }
}

// SAFETY: a view of a file that nothing reads through; it is only unmapped.
#[cfg(windows)]
#[allow(unsafe_code)]
unsafe impl Send for Held {}

/// Opens `photo` as `holder` says; `None` when the system refuses it.
#[cfg(windows)]
#[allow(unsafe_code)]
fn hold_open(photo: &Path, holder: &Holder) -> Option<Held> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
    let file = std::fs::File::options()
        .access_mode(holder.access)
        .share_mode(holder.share)
        .open(photo)
        .ok()?;
    if !holder.mapped {
        return Some(Held::Handle(file));
    }
    // SAFETY: the handle is open for reading; the mapping's handle is closed at once, the view
    // stays until it is dropped, and the file's own handle is closed by dropping it.
    unsafe {
        let mapping = CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        );
        assert!(!mapping.is_null(), "{}", std::io::Error::last_os_error());
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        CloseHandle(mapping);
        assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
        Some(Held::View(view))
    }
}

#[cfg(windows)]
#[test]
fn a_photo_that_another_program_holds_open_is_refused_or_written_and_nothing_is_lost() {
    if !writes_here() {
        return;
    }
    // Viewers, editors, indexers and virus scanners open photos, and how they share them decides
    // whether a replace can delete the old file (SPEC.md §17.3). Where it cannot, the system
    // says so before anything is made; a program that opens the photo after that question makes the
    // replace itself fail. Where it can, the photo is written, and the old file that the program still
    // has stays listed until it can go.
    const READ: u32 = 0x8000_0000;
    const WRITE: u32 = 0x4000_0000;
    const ATTRIBUTES: u32 = 0x80;
    const IN_USE: Expected = Expected::Refused("Another program has this photo open");
    let open = |what, access, share| Holder {
        what,
        access,
        share,
        mapped: false,
        at: None,
    };
    let cases = [
        (open("reads it and shares reading only", READ, 1), IN_USE),
        (open("reads it and shares reading and writing", READ, 3), IN_USE),
        (
            open("reads it and shares reading and deleting", READ, 5),
            Expected::Written { kept: false },
        ),
        (
            open("reads it and shares everything", READ, 7),
            Expected::Written { kept: false },
        ),
        (open("writes it and shares reading only", READ | WRITE, 1), IN_USE),
        (
            open("writes it and shares everything", READ | WRITE, 7),
            Expected::Written { kept: true },
        ),
        (open("reads it and shares nothing", READ, 0), IN_USE),
        (
            open("asks for its attributes only and shares nothing", ATTRIBUTES, 0),
            Expected::Written { kept: false },
        ),
        (
            Holder {
                mapped: true,
                ..open("maps it into its memory and closes its handle", READ, 7)
            },
            Expected::Written { kept: true },
        ),
        (
            Holder {
                at: Some(Step::BeforeReplace),
                ..open("opens it right before the replace and shares reading only", READ, 1)
            },
            // ERROR_SHARING_VIOLATION, whatever the language of the system.
            Expected::Failed("(os error 32)"),
        ),
        (
            // Its content cannot be read at the last check, while its identity can: it is not known to
            // have changed, so it is no conflict.
            Holder {
                at: Some(Step::CommittingRecorded),
                ..open("opens it right before the last check and shares nothing", READ, 0)
            },
            Expected::Failed("the photo could not be examined before the replace: opening a file to hash it: "),
        ),
    ];
    for (holder, expected) in cases {
        // The oracle's ExifTool opens the photo once more itself, after FastTagger read its bytes, and
        // does not share writing: while another program has it open for writing, also when that program
        // shares everything, its reading fails ("File not found") before any check of the write
        // (observed in a Windows VM). The native backend reads the bytes it is handed. The
        // product's own open shares everything, so it finds no reason to name, and the write fails
        // with the photo and the edit kept: no loss.
        let expected = if !common::NATIVE && holder.at.is_none() && holder.access & WRITE != 0 {
            Expected::Unread("ExifTool could not read the file")
        } else {
            expected
        };
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        lab.stage(&photo, "+++new");
        let before = names_under(&lab.photos());
        let held: Arc<Mutex<Option<Held>>> = Arc::default();
        match holder.at {
            None => *held.lock().unwrap() = Some(hold_open(&photo, &holder).expect(holder.what)),
            Some(step) => {
                let (keep, target) = (held.clone(), photo.clone());
                lab.engine.set_fault(Some(Box::new(move |at| {
                    if at == step {
                        *keep.lock().unwrap() = Some(hold_open(&target, &holder).expect(holder.what));
                    }
                    Ok(())
                })));
            }
        }
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        // The other program lets go first: a file that was removed while it had it open (for its
        // attributes only, say) is gone from a Samba share only then, and until then it cannot
        // even be examined ("Access is denied").
        assert!(held.lock().unwrap().take().is_some(), "{}: it was held", holder.what);
        let right_after = names_under(&lab.photos());
        let said = check_the_write(&lab, &photo, &original, (&outcome, expected), (&before, &right_after));
        common::report(&format!(
            "RECOVERY RUN: a photo that another program {}: {said}",
            holder.what
        ));
        if !is_committed(&outcome) {
            assert!(
                is_committed(&write_one(&lab)),
                "{}: written once it is free",
                holder.what
            );
            assert_eq!(lab.keywords(&photo), "old; new;");
        }
    }
}

/// `icacls` of the photo, its entries in one line.
#[cfg(windows)]
fn access_list(photo: &Path) -> String {
    let listed = std::process::Command::new("icacls").arg(photo).output().unwrap();
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<&str>>()
        .join(" ")
}

#[cfg(windows)]
#[test]
fn photos_whose_access_control_lists_deny_other_rights_are_refused_or_written_with_them() {
    if !writes_here() {
        return;
    }
    // Beyond an owner that cannot be kept, a folder that forbids new files and a photo that may not be
    // deleted (the tests above): an entry for Everyone (S-1-1-0) that denies one right, on the photo
    // or inherited from its folder (SPEC.md §17.3 "ACL failures"). The photo is refused with
    // the reason before anything is made, or written with its list as it was.
    if has_no_permissions(&scene().lab.photos()) {
        common::report(
            "RECOVERY NOT_RUN: access control lists that deny a right (this file system has no permissions)",
        );
        return;
    }
    const CHANGING: Expected = Expected::Refused("The permissions of this photo deny changing it");
    const OPENING: Expected = Expected::Refused("The permissions of this photo do not let FastTagger open it");
    const WRITTEN: Expected = Expected::Written { kept: false };
    // (what, the entry on the photo, the entry on its folder, what happens). "W" holds the right to
    // wait for the file, which every open asks for.
    let cases = [
        ("denies writing its attributes", "(WA)", "", CHANGING),
        ("denies writing its extended attributes", "(WEA)", "", CHANGING),
        ("denies writing its content", "(WD)", "", CHANGING),
        ("denies writing (W)", "(W)", "", OPENING),
        ("denies reading its content", "(RD)", "", OPENING),
        ("denies reading its attributes", "(RA)", "", WRITTEN),
        ("denies reading its permissions", "(RC)", "", WRITTEN),
        ("denies changing its permissions", "(WDAC)", "", WRITTEN),
        ("denies taking it over", "(WO)", "", WRITTEN),
        (
            "inherits from its folder a deny of writing (W)",
            "",
            "(OI)(IO)(W)",
            OPENING,
        ),
        (
            "inherits from its folder a deny of writing its attributes",
            "",
            "(OI)(IO)(WA)",
            CHANGING,
        ),
        (
            "inherits from its folder a deny of reading its content",
            "",
            "(OI)(IO)(RD)",
            OPENING,
        ),
        (
            "inherits a deny of deleting, as all in its folder",
            "",
            "(OI)(CI)(DE)",
            WRITTEN,
        ),
    ];
    for (what, on_photo, on_folder, expected) in cases {
        let Scene { lab, photo, original } = scene();
        lab.stage(&photo, "+++new");
        let folder = lab.photos();
        let before = names_under(&folder);
        if !on_folder.is_empty() {
            assert!(icacls(&folder, &["/deny", &format!("*S-1-1-0:{on_folder}")]), "{what}");
        }
        if !on_photo.is_empty() {
            assert!(icacls(&photo, &["/deny", &format!("*S-1-1-0:{on_photo}")]), "{what}");
        }
        let outcome = write_one(&lab);
        let right_after = names_under(&folder);
        let list = access_list(&photo);
        assert!(icacls(&folder, &["/remove:d", "*S-1-1-0"]), "{what}");
        assert!(icacls(&photo, &["/remove:d", "*S-1-1-0"]), "{what}");
        // The entry is still there, on the photo as it was or as it is now: what was written has the
        // list of the photo that it replaced (the confirmation compares them, too).
        let entry = on_photo.trim_matches(['(', ')']);
        let entry = if entry.is_empty() { "(I)(DENY)" } else { entry };
        // `icacls` prints "RC" as "Rc".
        let (shown, entry) = (list.to_ascii_uppercase(), entry.to_ascii_uppercase());
        assert!(shown.contains("(DENY)") && shown.contains(&entry), "{what}: {list}");
        let said = check_the_write(&lab, &photo, &original, (&outcome, expected), (&before, &right_after));
        common::report(&format!(
            "RECOVERY RUN: a photo whose access control list {what}: {said}"
        ));
        if !is_committed(&outcome) {
            assert!(is_committed(&write_one(&lab)), "{what}: written once it is allowed");
            assert_eq!(lab.keywords(&photo), "old; new;");
        }
    }
}

#[test]
fn a_batch_is_written_while_a_virus_scanner_looks_at_every_file() {
    if !writes_here() {
        return;
    }
    // A virus scanner that watches in real time opens each file that is made, changed or renamed,
    // in the moment between two steps of a write (SPEC.md §17.3). Every photo of a batch is
    // written all the same, and what the batch made is gone or listed. `tools/wintest.sh` asks the
    // administrator of the Windows test machine whether Microsoft Defender watches so, and says it in
    // FASTTAGGER_TEST_VIRUS_SCANNER; without that the batch runs as any other.
    const PHOTOS: usize = 64;
    let lab = Lab::new();
    let photos: Vec<PathBuf> = (0..PHOTOS)
        .map(|i| lab.photo(&format!("p{i:03}.jpg"), vec![xmp(&["old"]), iptc(&["old"])]))
        .collect();
    let staged = lab
        .engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "+++new".to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), PHOTOS, "{:?}", staged.not_staged);
    let folder = lab.photos();
    let before = names_under(&folder);
    let report = lab.write();
    let written = report.files.iter().filter(|(_, outcome)| is_committed(outcome)).count();
    assert_eq!(written, PHOTOS, "{:?}", report.files);
    for photo in &photos {
        assert_eq!(lab.keywords(photo), "old; new;", "{}", photo.display());
    }
    assert!(lab.engine.pending().unwrap().is_empty());
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.inventory(&folder).unwrap().orphan_staging.is_empty());
    // What the batch keeps: a retained original of each photo, listed, and no replaced photo. Once
    // the copies are removed, nothing else is new there.
    let kept = retained(&lab);
    assert!(kept.unrecorded.is_empty() && kept.replaced.is_empty(), "{kept:?}");
    nothing_moved_aside(&lab);
    assert_eq!(remove(&lab, &every_copy(&lab)).removed, PHOTOS);
    let left = names_under(&folder);
    let new: Vec<&PathBuf> = left.iter().filter(|name| !before.contains(name)).collect();
    let gone: Vec<&PathBuf> = before.iter().filter(|name| !left.contains(name)).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "nothing else of the batch is left: new {new:?}, gone {gone:?}"
    );
    match std::env::var("FASTTAGGER_TEST_VIRUS_SCANNER") {
        Ok(scanner) if !scanner.is_empty() => common::report(&format!(
            "RECOVERY RUN: a batch of {PHOTOS} photos written while {scanner} watches: every photo written, nothing left"
        )),
        _ => common::report(
            "RECOVERY NOT_RUN: a batch written while a virus scanner watches (no FASTTAGGER_TEST_VIRUS_SCANNER: none is known to watch here)",
        ),
    }
}

#[cfg(windows)]
#[test]
fn a_replace_that_stops_between_its_two_renames_leaves_the_photo_where_it_can_be_put_back_from() {
    if !writes_here() {
        return;
    }
    // The state of the error 1177, and of a call that was interrupted: the photo under the name
    // that the replace was given for it, nothing at the photo's place, the prepared file still
    // in its folder. The second round is the same after the copy that FastTagger retained was
    // lost as well.
    for retained_copy_survives in [true, false] {
        let case = format!("the retained copy survives: {retained_copy_survives}");
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        decorate(&photo, true);
        let before = kept_attributes(&photo, true);
        lab.stage(&photo, "+++new");
        let (from, photos) = (photo.clone(), lab.photos());
        lab.engine.set_fault(Some(Box::new(move |at| {
            if at == Step::BeforeReplace {
                let under_way = transaction_under_way(&photos);
                let aside = photos.join(named(&format!("a.jpg.fasttagger-api-{under_way}")));
                std::fs::rename(&from, aside).unwrap();
            }
            Ok(())
        })));
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        let FileOutcome::NeedsRecovery { transaction_id, .. } = &outcome else {
            unreachable!("{case}: {outcome:?}")
        };
        // The surviving bytes first: the photo is intact, under the name that says where it
        // belongs, and nothing was deleted.
        assert!(!photo.exists(), "{case}");
        let aside = lab
            .photos()
            .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
        assert_eq!(read(&aside), original, "{case}");
        let record = lab.engine.store().transaction(transaction_id).unwrap().unwrap();
        assert_eq!(record.state, TxState::NeedsRecovery, "{case}");
        assert_eq!(record.api_backup_path.as_deref(), aside.to_str(), "{case}");
        assert!(Path::new(record.prepared_path.as_deref().unwrap()).is_file(), "{case}");
        let retained = PathBuf::from(record.backup_path.clone().unwrap());
        assert_eq!(read(&retained), original, "{case}");
        if !retained_copy_survives {
            std::fs::remove_file(&retained).unwrap();
        }

        // After a restart: a reviewed restore is offered, and nothing is published unasked.
        let lab = lab.restart();
        let recovered = lab.engine.recover().unwrap();
        assert_eq!(
            (recovered[0].decision, recovered[0].state),
            (Some(Decision::OfferRestore), TxState::NeedsRecovery),
            "{case}: {}",
            recovered[0].detail
        );
        assert!(!photo.exists(), "{case}: recovery publishes nothing by itself");
        let items = lab.engine.recovery_items().unwrap();
        assert!(items.len() == 1 && items[0].can_put_back, "{case}");
        // A file appears at the photo's place before the user decides: it is never overwritten.
        std::fs::write(&photo, b"something else").unwrap();
        assert!(
            lab.engine.resolve(transaction_id, Resolution::PutBack).is_err(),
            "{case}"
        );
        assert_eq!(read(&photo), b"something else", "{case}");
        assert_eq!(read(&aside), original, "{case}");
        std::fs::remove_file(&photo).unwrap();

        // The reviewed recovery: an exact copy with everything that the photo had is published,
        // and what survived stays where it is.
        let resolved = lab.engine.resolve(transaction_id, Resolution::PutBack).unwrap();
        assert_eq!(resolved.state, TxState::Failed, "{case}: {}", resolved.detail);
        assert_eq!(read(&photo), original, "{case}");
        assert_eq!(kept_attributes(&photo, true), before, "{case}");
        assert!(has_the_time_of(&photo, true), "{case}");
        assert_eq!(read(&aside), original, "{case}");
        assert_eq!(retained.exists(), retained_copy_survives, "{case}");
        assert!(lab.engine.recovery_items().unwrap().is_empty(), "{case}");
        assert!(lab.engine.recover().unwrap().is_empty(), "{case}");
        // The photo is the version the edit was staged for: the edit is still pending, and an
        // explicit Write commits it.
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{case}");
        assert!(is_committed(&write_one(&lab)), "{case}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{case}");
    }
}

#[cfg(windows)]
#[test]
fn a_photo_that_a_replace_moved_aside_is_recovered_without_the_store() {
    if !writes_here() {
        return;
    }
    // SPEC.md §17.3: the write is interrupted after the original moved to its replace-backup name
    // and before the replacement is installed, and the journal is lost with it. FastTagger starts
    // with a new store that has no record of anything, and the folder is opened.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(stop_at(Step::BeforeReplace)));
    let outcome = write_one(&lab);
    let FileOutcome::NeedsRecovery { transaction_id, .. } = &outcome else {
        unreachable!("{outcome:?}")
    };
    let record = lab.engine.store().transaction(transaction_id).unwrap().unwrap();
    assert_eq!(
        record.state,
        TxState::Committing,
        "the journal was written before the replace"
    );
    let aside = PathBuf::from(record.api_backup_path.clone().unwrap());
    assert!(
        !aside.exists(),
        "the name was reserved and recorded, and nothing has it yet"
    );
    std::fs::rename(&photo, &aside).unwrap();
    let dir = lab.shut_down();
    let photos = dir.photos();

    let fresh = common::engine(&dir.path().join("a-new-data-folder"));
    assert!(fresh.recover().unwrap().is_empty());
    assert!(fresh.recovery_items().unwrap().is_empty());
    assert!(fresh.pending().unwrap().is_empty());
    // The browser's filter for picture files does not show the photo under that name. The scan
    // for interrupted replaces finds it, and reads from its name alone where it belongs.
    assert_eq!(thumbs::list_folder(&photos).unwrap().entries.len(), 0);
    let inventory = fresh.inventory(&photos).unwrap();
    assert_eq!(inventory.api_backups.len(), 1);
    let found = &inventory.api_backups[0];
    assert_eq!(Path::new(&found.original_path), photo);
    assert_eq!(&found.transaction_id, transaction_id);
    assert!(!found.destination_exists);
    assert!(!photo.exists(), "finding it publishes nothing");

    // A file appears at the photo's place first: nothing is overwritten, and what survived stays.
    std::fs::write(&photo, b"appeared").unwrap();
    assert!(fresh.recover_api_backup(Path::new(&found.backup_path)).is_err());
    assert_eq!(read(&photo), b"appeared");
    assert_eq!(read(&aside), original);
    std::fs::remove_file(&photo).unwrap();

    // The reviewed recovery into the missing destination: exact bytes; the survivor is kept.
    fresh.recover_api_backup(Path::new(&found.backup_path)).unwrap();
    assert_eq!(read(&photo), original);
    assert_eq!(read(&aside), original);
    assert_eq!(thumbs::list_folder(&photos).unwrap().entries.len(), 1);
    // What the lost transaction left in FastTagger's own folder is shown, and not removed.
    let inventory = fresh.inventory(&photos).unwrap();
    assert!(inventory.api_backups[0].destination_exists);
    let copies = fresh.retained(&photos).unwrap().unrecorded.len();
    assert_eq!((inventory.orphan_staging.len(), copies), (1, 1));
}

// ---------------------------------------------------------------------------------------------
// A disk that is really full (SPEC.md §17.3)

fn free_space(dir: &Path) -> u64 {
    fasttagger_core::fsops::free_bytes(dir).unwrap()
}

/// Waits until the free space of the volume of `dir` stays the same, at `baseline` or more, or
/// for 5 s below it (what a file system keeps for itself after a case), and returns the time
/// waited and the free bytes. APFS can free a large removed object over several of its
/// transactions (its reaper, Apple File System Reference): the space of the case before may come
/// back while the next case's write runs, on a volume that the test has filled. A
/// minute at most.
fn settled_free_space(dir: &Path, baseline: u64) -> (Duration, u64) {
    let start = Instant::now();
    let (mut last, mut same) = (free_space(dir), 0);
    for _ in 0..600 {
        if (same >= 10 && last >= baseline) || same >= 50 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        let now = free_space(dir);
        if now == last {
            same += 1;
        } else {
            (last, same) = (now, 0);
        }
    }
    (start.elapsed(), last)
}

/// What [`fill_the_volume`] took.
struct Filled {
    /// The free bytes before.
    free_before: u64,
    /// The bytes in each file, the large one first, after the bytes to leave were given back.
    files: Vec<u64>,
    /// Whether a new file could not be made at the end.
    refused: bool,
    /// The bytes that new files took after the large one could not grow any more.
    new_files: u64,
    /// The bytes that came free later, while the volume was full, and the time until none came
    /// for a second.
    later: u64,
    waited: Duration,
    /// Each file that could not be shrunk to give bytes back, and so was written again shorter
    /// ([`give_back`]): why the shrink was refused, and the time that writing it again took.
    rewritten: Vec<(String, Duration)>,
    /// The free bytes that the file system reports after.
    free_after: u64,
}

impl std::fmt::Display for Filled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Filled {
            free_before,
            files,
            refused,
            new_files,
            later,
            waited,
            rewritten,
            free_after,
        } = self;
        let refused = if *refused {
            ", then no new file could be made"
        } else {
            ""
        };
        let rewritten: String = rewritten
            .iter()
            .map(|(refusal, took)| format!(", {refusal}, so it was written again shorter (in {took:?})"))
            .collect();
        write!(
            f,
            "{free_before} bytes free, files of {files:?} bytes{refused} (new ones took {new_files} bytes \
             after the large one), {later} bytes came free later (in {waited:?}){rewritten}, \
             {free_after} bytes free after"
        )
    }
}

/// Fills the volume that `folder` is to be made on, all but `leave` bytes, with files in that
/// folder. Setting the length reserves the space at once on NTFS; what a file system does not
/// reserve that way is written, down to the last block. A file system may still have room for a
/// new file when a large one cannot grow any more (what APFS keeps for the records of a file with
/// many extents?), and the files of a write are new ones: new files take the last blocks, until
/// one gets none. Then the `leave` bytes are given back ([`give_back`]). An error names what could
/// not be done: the case did not run on the volume it needs.
fn fill_the_volume(folder: &Path, leave: u64) -> Result<Filled, String> {
    use std::io::Seek;
    fn write_until_full(file: &mut std::fs::File, blocks: &[usize]) -> u64 {
        for &block in blocks {
            let zeros = vec![0_u8; block];
            // Bounded: the volume of this test is a small one.
            for _ in 0..(1 << 16) {
                if file.write_all(&zeros).is_err() {
                    break;
                }
            }
        }
        let _ = file.sync_all();
        file.metadata().unwrap().len()
    }
    std::fs::create_dir(folder).unwrap();
    let free_before = free_space(folder);
    let path = folder.join("0");
    let mut large = std::fs::File::create(&path).unwrap();
    // A file system that cannot reserve says so, or reserves nothing: the loop does the rest.
    if large.set_len(free_before.saturating_sub(1 << 20)).is_ok() {
        large.seek(std::io::SeekFrom::End(0)).unwrap();
    }
    let length = write_until_full(&mut large, &[1 << 16, 1 << 12]);
    let mut files = vec![(large, path, length)];
    let mut refused = false;
    // Bounded: a file system that gave each new file room of its own would be reported.
    for n in 1..16 {
        // (A file system without room for the record of a new file refuses to make it.)
        let path = folder.join(n.to_string());
        let Ok(mut file) = std::fs::File::create(&path) else {
            refused = true;
            break;
        };
        let length = write_until_full(&mut file, &[1 << 12]);
        files.push((file, path, length));
        if length == 0 {
            break;
        }
    }
    // What the file system frees afterwards (APFS's reaper works in its transactions, which the
    // flushes of the files above may start) goes to one more file, until nothing came for a
    // second. Bounded: a minute.
    let new_files = files.iter().skip(1).map(|(_, _, length)| length).sum();
    let start = Instant::now();
    let mut later = 0;
    let path = folder.join("later");
    match std::fs::File::create(&path) {
        Ok(mut file) => {
            let mut quiet = 0;
            for _ in 0..600 {
                if quiet >= 10 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
                let length = write_until_full(&mut file, &[1 << 12]);
                if length > later {
                    (later, quiet) = (length, 0);
                } else {
                    quiet += 1;
                }
            }
            files.push((file, path, later));
        }
        Err(_) => refused = true,
    }
    let waited = start.elapsed();
    // The bytes left are taken from the end of the last files first.
    let (mut give, mut rewritten, mut kept) = (leave, Vec::new(), Vec::new());
    for (file, path, length) in files.into_iter().rev() {
        let taken = give.min(length);
        give -= taken;
        if taken == 0 {
            kept.push((file, length));
            continue;
        }
        let (file, refused) = give_back(file, &path, length, length - taken)?;
        rewritten.extend(refused);
        kept.push((file, length - taken));
    }
    kept.reverse();
    Ok(Filled {
        free_before,
        files: kept.iter().map(|(_, length)| *length).collect(),
        refused,
        new_files,
        later,
        waited,
        rewritten,
        free_after: free_space(folder),
    })
}

/// Gives bytes of a full volume back: `file` at `path`, of `length` bytes, keeps `keep`. Its
/// length is set, which frees the rest at once on NTFS and on Linux's file systems. A full APFS
/// volume refused that with ENOSPC: there a shrink is a copy-on-write change that needs
/// room for its records. Then the file is removed, which a full APFS volume allows, and written
/// again with `keep` bytes; the room of the removed file can come back over APFS's later
/// transactions, so a refused step is tried again, for a minute at most. Returns the file and,
/// when it was written again, why its shrink was refused and the time it took; the error names
/// what was tried.
fn give_back(
    file: std::fs::File,
    path: &Path,
    length: u64,
    keep: u64,
) -> Result<(std::fs::File, Option<(String, Duration)>), String> {
    fn note(tried: &mut Vec<String>, what: String) {
        if tried.last() != Some(&what) {
            tried.push(what);
        }
    }
    let refusal = match file.set_len(keep) {
        Ok(()) => {
            let _ = file.sync_all();
            return Ok((file, None));
        }
        Err(error) => format!(
            "shrinking {} from {length} to {keep} bytes was refused ({error})",
            path.display()
        ),
    };
    // (Closed first: a removed file that is still open keeps its room.)
    drop(file);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(60);
    let mut tried = Vec::new();
    let failed = |tried: &[String]| {
        format!(
            "{refusal}, and it could not be written again shorter in {:?}: {}",
            start.elapsed(),
            tried.join("; ")
        )
    };
    // Bounded: the deadline.
    while let Err(error) = std::fs::remove_file(path) {
        note(&mut tried, format!("removing it: {error}"));
        if Instant::now() >= deadline {
            return Err(failed(&tried));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut again = loop {
        match std::fs::File::create(path) {
            Ok(again) => break again,
            Err(error) => note(&mut tried, format!("making it again: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(failed(&tried));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let zeros = vec![0_u8; 1 << 16];
    let mut written = 0;
    // Bounded: the deadline.
    while written < keep {
        let block = usize::try_from((keep - written).min(1 << 16)).unwrap();
        match again.write(&zeros[..block]) {
            Ok(0) => note(
                &mut tried,
                format!("writing it again: nothing more after {written} bytes"),
            ),
            Ok(n) => {
                written += u64::try_from(n).unwrap();
                continue;
            }
            Err(error) => note(&mut tried, format!("writing it again after {written} bytes: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(failed(&tried));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Bounded: the deadline.
    while let Err(error) = again.sync_all() {
        note(&mut tried, format!("flushing it again: {error}"));
        if Instant::now() >= deadline {
            return Err(failed(&tried));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok((again, Some((refusal, start.elapsed()))))
}

/// The `NOT_RUN` line of the full-disk test when the store would refuse a data folder on the small
/// volume (`ask` is `store::unsuitable`; a test says it itself), and nothing when it would not.
fn small_volume_not_run(
    volume: &Path,
    ask: &dyn Fn(&Path) -> fasttagger_core::Result<Option<String>>,
) -> Option<String> {
    let why = match ask(&volume.join("data")) {
        Ok(None) => return None,
        Ok(Some(why)) => why,
        Err(error) => error.to_string(),
    };
    let hint = if why.contains("no permissions") {
        " (on a Mac mount it with owners on: hdiutil attach -owners on)"
    } else {
        ""
    };
    Some(format!(
        "RECOVERY NOT_RUN: a disk that fills up: the small volume has no permissions here{hint}: {why}"
    ))
}

#[test]
fn a_small_volume_without_permissions_is_not_run() {
    let volume = tempfile::tempdir().unwrap();
    let line = small_volume_not_run(volume.path(), &|_| {
        Ok(Some(
            "this folder cannot be protected from other users, because its file system (apfs) has no permissions"
                .into(),
        ))
    })
    .expect("a refusal gives the line");
    assert!(
        line.starts_with("RECOVERY NOT_RUN: a disk that fills up: the small volume has no permissions here"),
        "{line}"
    );
    assert!(line.contains("hdiutil attach -owners on"), "{line}");
    // With permissions the test runs.
    assert_eq!(small_volume_not_run(volume.path(), &|_| Ok(None)), None);
    // A real folder of this machine's temp area has them (the store's own answer).
    assert_eq!(
        small_volume_not_run(volume.path(), &fasttagger_core::store::unsuitable),
        None
    );
}

#[test]
fn a_disk_that_fills_up_during_a_write_loses_nothing() {
    // The volume of the photo becomes really full while the photo is written: before and while
    // the prepared file is written, before and while the retained copy is made, and around the
    // replace. Then the same with FastTagger's journal on that volume, so that the journal
    // cannot grow either. The test is told a small volume of its own (`tools/wintest.sh` has the
    // administrator of the Windows test machine make one); it fills nothing else.
    let told = std::env::var_os("FASTTAGGER_TEST_SMALL_VOLUME").filter(|folder| !folder.is_empty());
    let Some(volume) = told.map(PathBuf::from) else {
        common::report("RECOVERY NOT_RUN: a disk that is really full (no FASTTAGGER_TEST_SMALL_VOLUME)");
        return;
    };
    // The cases put FastTagger's data folder on the volume too, and the store refuses a file
    // system without permissions (a Mac's disk image mounted without owners): ask as the store does.
    if let Some(line) = small_volume_not_run(&volume, &fasttagger_core::store::unsuitable) {
        common::report(&line);
        return;
    }
    let original = synth::jpeg(&synth::JpegSpec {
        width: 2000,
        height: 1500,
        segments: vec![xmp(&["old"])],
        ..Default::default()
    })
    .unwrap();
    let half = u64::try_from(original.len()).unwrap() / 2;
    // The step at which the disk fills up, and the bytes that stay free.
    let cases = [
        (Step::Recorded, 0),
        (Step::Recorded, half),
        (Step::Prepared, 0),
        (Step::PreparedFlushed, 0),
        (Step::PreparedRecorded, 0),
        (Step::Verified, 0),
        (Step::Verified, half),
        (Step::BackupCreated, 0),
        (Step::CommittingRecorded, 0),
        (Step::BeforeReplace, 0),
        (Step::Replaced, 0),
        (Step::DestinationSynced, 0),
    ];
    let mut not_written = Vec::new();
    let (mut longest_wait, mut most_in_new_files, mut most_later) = (Duration::ZERO, 0, 0);
    let (mut rewritten, mut longest_rewrite) = (0, Duration::ZERO);
    let (_, baseline) = settled_free_space(&volume, 0);
    for journal_on_the_volume in [false, true] {
        for (step, leave) in cases {
            let what = format!("{step:?} with {leave} bytes left, the journal on the volume: {journal_on_the_volume}");
            // What the case before removed is free again before this one fills the volume.
            let (waited, free) = settled_free_space(&volume, baseline);
            longest_wait = longest_wait.max(waited);
            let root = tempfile::tempdir_in(&volume).unwrap();
            let mut lab = if journal_on_the_volume {
                Lab::reopen(tempfile::tempdir_in(root.path()).unwrap())
            } else {
                Lab::new()
            };
            let photos = root.path().join("photos");
            std::fs::create_dir(&photos).unwrap();
            let photo = photos.join("a.jpg");
            std::fs::write(&photo, &original).unwrap();
            commit::admit_folder(&photos, &|_| Ok(())).expect("the small volume must be one that FastTagger writes to");
            lab.stage(&photo, "+++new");

            let filler = root.path().join("the rest of the disk");
            let filled = Arc::new(Mutex::new(None));
            // The free space at each step from the one that filled the volume on.
            let steps_after = Arc::new(Mutex::new(Vec::new()));
            lab.engine.set_fault(Some(Box::new({
                let (filler, filled, steps_after) = (filler.clone(), filled.clone(), steps_after.clone());
                move |at| {
                    let mut filled = filled.lock().unwrap();
                    if at == step && filled.is_none() {
                        *filled = Some(fill_the_volume(&filler, leave));
                    }
                    if filled.is_some() {
                        steps_after.lock().unwrap().push((at, free_space(&filler)));
                    }
                    Ok(())
                }
            })));
            // Whatever the write answers: what counts is what is on the disk.
            let answer = lab.engine.write(&AtomicBool::new(false), &mut |_, _| {});
            lab.engine.set_fault(None);
            let filled = filled.lock().unwrap().take();
            let filled = match filled {
                Some(Ok(filled)) => filled,
                Some(Err(error)) => panic!("{what}: the volume could not be filled as the case needs: {error}"),
                None => panic!("{what}: the step was not reached: {answer:?}"),
            };
            most_in_new_files = most_in_new_files.max(filled.new_files);
            most_later = most_later.max(filled.later);
            rewritten += filled.rewritten.len();
            for (_, took) in &filled.rewritten {
                longest_rewrite = longest_rewrite.max(*took);
            }
            let on_the_full_disk = std::fs::read(&photo).ok();
            // What the volume was like, for a case that fails.
            let measured = format!(
                "{free} bytes free at the start after {waited:?}; filled: {filled}; free at the steps after: {:?}; \
                 free after the write: {}",
                steps_after.lock().unwrap(),
                free_space(&filler)
            );

            // There is space again, and FastTagger starts again.
            std::fs::remove_dir_all(&filler).unwrap();
            let lab = lab.restart();
            lab.engine.recover().unwrap();
            for item in lab.engine.recovery_items().unwrap() {
                assert!(item.can_put_back, "{what}: {}", item.detail);
                lab.engine.resolve(&item.transaction_id, Resolution::PutBack).unwrap();
            }
            // The photo is one complete version: the one it was, or the one that was staged.
            if read(&photo) == original {
                // (Or it was missing, and what the replace had moved aside was put back.)
                assert!(
                    on_the_full_disk.as_deref().is_none_or(|bytes| bytes == original),
                    "{what}"
                );
                not_written.push(format!("{step:?}/{leave}/{journal_on_the_volume}"));
                assert_eq!(
                    lab.engine.pending().unwrap().len(),
                    1,
                    "{what}: the intent is kept ({answer:?})"
                );
                let outcome = write_one(&lab);
                assert!(is_committed(&outcome), "{what}: {outcome:?}");
            } else {
                assert!(lab.engine.pending().unwrap().is_empty(), "{what}: {answer:?}");
            }
            assert_eq!(lab.keywords(&photo), "old; new;", "{what}");
            // Nothing is lost: the original is retained and comes back byte for byte.
            let report = lab.engine.restore_last_write(&photo).unwrap();
            assert_eq!(report.restored(), 1, "{what}: {:?}", report.files);
            assert_eq!(read(&photo), original, "{what}");
            // Without room for a file that the write needs, the photo cannot have been written.
            if matches!(step, Step::Recorded | Step::Verified) {
                assert_eq!(
                    on_the_full_disk.as_deref(),
                    Some(original.as_slice()),
                    "{what}: {answer:?}; {measured}"
                );
            }
        }
    }
    common::report(&format!(
        "RECOVERY RUN: a disk that is really full, {} cases; the photo was not written in {}: {}; \
         {baseline} bytes free at the start; the longest wait for the space of the case before: {longest_wait:?}; \
         the most that new files took after the large one was full: {most_in_new_files} bytes; \
         the most that came free later on the full volume: {most_later} bytes; \
         fill files that could not be shrunk to leave bytes free and were written again shorter: {rewritten} \
         (the longest took {longest_rewrite:?})",
        2 * cases.len(),
        not_written.len(),
        not_written.join(" ")
    ));
}

// ---------------------------------------------------------------------------------------------
// Restore

#[test]
fn restore_last_write_goes_back_one_write_at_a_time() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++one")));
    assert!(has_the_time_of(&photo, false));
    // (An hour earlier: two writes in one step of a file system's time have the same time.)
    set_modified(&photo, modified(&photo) - Duration::from_secs(3600));
    let (first, first_time) = (read(&photo), modified(&photo));
    assert!(is_committed(&lab.tag(&photo, "+++two")));
    assert_eq!(lab.keywords(&photo), "old; one; two;");
    assert!(modified(&photo) > first_time);

    // Each version comes back with the time that it had: the first write's, then the original's.
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!((read(&photo), modified(&photo)), (first, first_time));
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!((read(&photo), modified(&photo)), (original, long_ago()));
    assert!(
        lab.engine.restore_last_write(&photo).is_err(),
        "nothing is left to restore"
    );

    // A photo that another program changed after the write is not replaced.
    assert!(is_committed(&lab.tag(&photo, "+++three")));
    std::fs::write(&photo, b"changed elsewhere").unwrap();
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!((report.restored(), report.conflicted()), (0, 1));
    assert_eq!(read(&photo), b"changed elsewhere");
    // Neither is a photo that is gone put back by a restore.
    std::fs::remove_file(&photo).unwrap();
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(conflict_code(&report.files[0].1), Some(ConflictCode::SourceMissing));
    assert!(!photo.exists());
}

/// Gives a photo attributes that are not the default ones, of the kinds that the platform has:
/// permissions and an extended attribute on Unix; on Windows the hidden flag and, where the file
/// system has them, a named stream and, with `permissions`, an entry of its own in the access
/// control list; on a file system of Linux with DOS flags and nothing else, the hidden flag. Its
/// modification time is [`long_ago`] afterwards.
fn decorate(photo: &Path, permissions: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = permissions;
        if has_no_permissions(photo) {
            fasttagger_core::fsops::set_unusual_attributes(photo).unwrap();
            // macOS keeps one there too, in the photo's AppleDouble companion; Linux does not.
            let _ = rustix::fs::setxattr(photo, "user.fasttagger.test", b"kept", rustix::fs::XattrFlags::empty());
        } else {
            std::fs::set_permissions(photo, std::fs::Permissions::from_mode(0o640)).unwrap();
            rustix::fs::setxattr(photo, "user.fasttagger.test", b"kept", rustix::fs::XattrFlags::empty()).unwrap();
        }
    }
    #[cfg(windows)]
    {
        let plain = has_no_permissions(photo);
        if !plain {
            let mut stream = photo.as_os_str().to_os_string();
            stream.push(":fasttagger.test");
            std::fs::write(stream, b"kept").unwrap();
        }
        if permissions && !plain {
            let done = std::process::Command::new("icacls")
                .arg(photo)
                .args(["/grant", "*S-1-1-0:(R)"])
                .output()
                .unwrap();
            assert!(done.status.success(), "icacls /grant");
        }
        let done = std::process::Command::new("attrib")
            .arg("+H")
            .arg(photo)
            .output()
            .unwrap();
        assert!(done.status.success(), "attrib +H");
    }
    set_modified(photo, long_ago());
}

/// What both a write and a restore must leave as it was, besides the photo's bytes. The modification
/// time is not part of it: a write leaves its own time.
#[derive(Debug, PartialEq)]
struct Kept {
    /// All of it but the creation time on a Mac, as one text.
    line: String,
    /// The creation time on a Mac. A file system there may keep a time that a program sets to the
    /// whole second only (exFAT through FSKit), so it is compared as the write compares it.
    created: Option<SystemTime>,
}

impl Kept {
    /// Whether `found` has what this had, by the write's own rule for the creation time
    /// ([`fasttagger_core::fsops::same_created`]).
    fn kept_in(&self, found: &Kept) -> bool {
        self.line == found.line && fasttagger_core::fsops::same_created(self.created, found.created)
    }
}

fn kept_attributes(photo: &Path, permissions: bool) -> Kept {
    let meta = std::fs::metadata(photo).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = permissions;
        let mut value = [0u8; 16];
        let extended = rustix::fs::getxattr(photo, "user.fasttagger.test", &mut value)
            .map(|length| String::from_utf8_lossy(&value[..length]).into_owned())
            .ok();
        // Linux gives every new file a creation time of its own.
        let created = cfg!(target_os = "macos").then(|| meta.created().unwrap());
        // Without the "archive" flag, which every change of a file sets.
        #[cfg(target_os = "linux")]
        let flags = fasttagger_core::fsops::dos_flags(photo)
            .unwrap()
            .map(|flags| flags & !0x20);
        #[cfg(not(target_os = "linux"))]
        let flags: Option<u32> = None;
        let line = format!(
            "{:o} {} {} {extended:?} {flags:x?}",
            meta.mode(),
            meta.uid(),
            meta.gid()
        );
        Kept { line, created }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let mut stream = photo.as_os_str().to_os_string();
        stream.push(":fasttagger.test");
        // The access control list as `icacls` prints it, without the file's name.
        let list = permissions.then(|| {
            let printed = std::process::Command::new("icacls").arg(photo).output().unwrap();
            assert!(printed.status.success());
            let text = String::from_utf8_lossy(&printed.stdout).into_owned();
            text.replace(&photo.to_string_lossy().into_owned(), "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
        // Without the "archive" flag, which Windows sets on every changed file. The creation time is
        // kept exactly on every file system that Windows writes to here.
        let kept = std::fs::read(stream).ok();
        let line = format!(
            "{:#x} {} {:?} {list:?}",
            meta.file_attributes() & !0x20,
            meta.creation_time(),
            kept.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        );
        Kept { line, created: None }
    }
}

/// The steps of each photo's transactions in a batch, by the thread of the photo, as they came.
type StepsSeen = Arc<Mutex<Vec<(String, Step, Instant)>>>;

/// Notes the steps that tell how often a photo's transaction was made (`Step::Begun`) and how long
/// its prepared file had its attributes, named streams too, before the replace call.
fn note_tries(lab: &mut Lab) -> StepsSeen {
    let seen = StepsSeen::default();
    let into = seen.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if matches!(step, Step::Begun | Step::PreparedFlushed | Step::ReplaceCall) {
            let photo = std::thread::current().name().unwrap_or_default().to_string();
            into.lock().unwrap().push((photo, step, Instant::now()));
        }
        Ok(())
    })));
    seen
}

/// One line of the photos of a write or a restore (`what`) that were made anew, each with the
/// times from its prepared file's attributes to its replace call; and forgets the steps. On a
/// share from Windows a virus scanner that reads a new file's named stream makes the server
/// refuse the replace for a moment, and the transaction is made anew: the line says how often
/// that came, also in a batch that passed.
fn tries_line(what: &str, seen: &StepsSeen) -> String {
    let mut by_photo: std::collections::BTreeMap<String, Vec<(Step, Instant)>> = Default::default();
    for (photo, step, at) in std::mem::take(&mut *seen.lock().unwrap()) {
        by_photo.entry(photo).or_default().push((step, at));
    }
    let mut anew = Vec::new();
    for (photo, steps) in &by_photo {
        let tries = steps.iter().filter(|(step, _)| *step == Step::Begun).count();
        if tries < 2 {
            continue;
        }
        let mut attributes = None;
        let mut waits = Vec::new();
        for (step, at) in steps {
            match step {
                Step::Begun => attributes = None,
                Step::PreparedFlushed => attributes = Some(*at),
                _ => {
                    if let Some(since) = attributes.take() {
                        waits.push(format!("{} ms", at.duration_since(since).as_millis()));
                    }
                }
            }
        }
        anew.push(format!("{photo} {tries} times ({})", waits.join(", ")));
    }
    format!(
        "RECOVERY RUN: {what}: {} of {} photos made anew{}{}",
        anew.len(),
        by_photo.len(),
        if anew.is_empty() {
            ""
        } else {
            ", from the attributes to each replace call: "
        },
        anew.join("; ")
    )
}

/// A wrong but valid edit of `count` photos in one action, then Restore batch.
fn a_wrong_batch_is_restored(count: usize) {
    let mut lab = Lab::new();
    let seen = note_tries(&mut lab);
    // No two photos have the same time, also where a time is stored in steps of two seconds.
    let time_of = |i: usize| long_ago() + Duration::from_secs(2 * i as u64);
    let mut originals = Vec::new();
    for i in 0..count {
        let segments = match i % 4 {
            0 => vec![],
            1 => vec![xmp(&["a"])],
            2 => vec![xmp(&["a"]), iptc(&["a"])],
            _ => vec![iptc(&["a", "b"])],
        };
        let photo = lab.photo(&format!("p{i:03}.jpg"), segments);
        // Not everybody's permissions and attributes are the default ones.
        let permissions = i % 50 == 0;
        if i % 5 == 0 {
            decorate(&photo, permissions);
        }
        set_modified(&photo, time_of(i));
        originals.push((photo.clone(), read(&photo), kept_attributes(&photo, permissions)));
    }
    let staged = lab
        .engine
        .stage(&StageRequest {
            files: originals.iter().map(|(photo, _, _)| photo.clone()).collect(),
            field_id: "keywords".to_string(),
            text: "wrong".to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), count);

    // The space estimate before the write: every retained original, one prepared file, a margin.
    let bytes: u64 = originals.iter().map(|(_, bytes, _)| bytes.len() as u64).sum();
    let estimate = lab.engine.space_estimate().unwrap();
    assert_eq!(estimate.files, count);
    assert!(estimate.needed_bytes > bytes && estimate.enough() && !estimate.clone_available);

    let started = Instant::now();
    // The write may take hours on a slow share: its times are compared with this, not with now.
    let started_at = SystemTime::now();
    let written = lab.write();
    common::report(&tries_line("the write", &seen));
    assert_eq!(
        written.count(is_committed),
        count,
        "not committed: {:#?}",
        not_as_expected(&written.files, is_committed)
    );
    let write_time = started.elapsed();
    assert!(originals.iter().all(|(photo, bytes, _)| &read(photo) != bytes));
    // A write changes the photo's metadata, and nothing that the file system holds of it but the
    // modification time.
    for (i, (photo, _, before)) in originals.iter().enumerate() {
        let found = kept_attributes(photo, i % 50 == 0);
        assert!(before.kept_in(&found), "{}: {before:?} {found:?}", photo.display());
        assert!(
            written_since(photo, started_at),
            "{}: {:?}",
            photo.display(),
            modified(photo)
        );
    }
    let batch = lab
        .engine
        .restorable_batch()
        .unwrap()
        .expect("the batch can be restored");
    assert_eq!(
        (batch.batch_id.as_str(), batch.files, batch.bytes),
        (written.batch_id.as_str(), count, bytes)
    );
    assert_eq!(
        lab.engine.space_estimate().unwrap().files,
        0,
        "nothing is pending any more"
    );

    let started = Instant::now();
    let report = lab
        .engine
        .restore_batch(&batch.batch_id, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    common::report(&tries_line("the restore", &seen));
    assert_eq!(
        (
            report.restored(),
            report.skipped(),
            report.conflicted(),
            report.failed()
        ),
        (count, 0, 0, 0),
        "not restored: {:#?}",
        not_as_expected(&report.files, is_committed)
    );
    for (i, (photo, bytes, before)) in originals.iter().enumerate() {
        assert!(&read(photo) == bytes, "{}: not byte for byte", photo.display());
        let found = kept_attributes(photo, i % 50 == 0);
        assert!(before.kept_in(&found), "{}: {before:?} {found:?}", photo.display());
        assert_eq!(modified(photo), time_of(i), "{}", photo.display());
    }
    let plain = has_no_permissions(&lab.photos());
    let shown = if plain && cfg!(target_os = "linux") {
        "Some(2)"
    } else {
        "kept"
    };
    assert!(
        originals[0].2.line.contains(shown) || (plain && cfg!(windows)),
        "{:?}",
        originals[0].2
    );
    // The written versions were kept as recoverable versions first.
    assert_eq!(
        lab.engine.store().backups_of_batch(&report.batch_id).unwrap().len(),
        count
    );
    assert!(lab.engine.restorable_batch().unwrap().is_none());
    common::report(&format!(
        "RECOVERY RUN: {count} photos written in {:.1} s and restored byte for byte in {:.1} s",
        write_time.as_secs_f64(),
        started.elapsed().as_secs_f64()
    ));
}

#[test]
fn a_wrong_batch_is_restored_byte_for_byte() {
    if !writes_here() {
        return;
    }
    a_wrong_batch_is_restored(12);
}

#[test]
fn restore_batch_after_a_wrong_500_file_edit() {
    if !writes_here() {
        return;
    }
    a_wrong_batch_is_restored(500);
}

#[test]
fn restore_batch_reports_each_photo_on_its_own() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photos: Vec<PathBuf> = (0..6)
        .map(|i| lab.photo(&format!("r{i}.jpg"), vec![xmp(&["a"])]))
        .collect();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    lab.engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "wrong".to_string(),
        })
        .unwrap();
    let written = lab.write();
    assert_eq!(written.count(is_committed), 6);
    let after_write: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();

    // One photo is changed by another program afterwards, one retained original is damaged,
    // one is missing, and one photo was already put back by hand.
    std::fs::write(&photos[1], b"changed elsewhere").unwrap();
    let damaged = lab.engine.last_write(&photos[2]).unwrap().unwrap();
    std::fs::write(&damaged.backup_path, b"damaged").unwrap();
    let missing = lab.engine.last_write(&photos[3]).unwrap().unwrap();
    std::fs::remove_file(&missing.backup_path).unwrap();
    std::fs::write(&photos[4], &originals[4]).unwrap();

    let restore = |lab: &Lab| {
        lab.engine
            .restore_batch(&written.batch_id, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap()
    };
    let report = restore(&lab);
    assert_eq!(
        (
            report.restored(),
            report.skipped(),
            report.conflicted(),
            report.failed()
        ),
        (2, 1, 1, 2),
        "{:?}",
        report.files
    );
    assert_eq!(refusal_code(&report.files[2].1), Some(RefusalCode::BackupFailed));
    assert_eq!(refusal_code(&report.files[3].1), Some(RefusalCode::BackupFailed));
    let expected = [
        &originals[0],
        &b"changed elsewhere".to_vec(),
        &after_write[2],
        &after_write[3],
        &originals[4],
        &originals[5],
    ];
    for (photo, bytes) in photos.iter().zip(expected) {
        assert!(&read(photo) == bytes, "{}", photo.display());
    }

    // A repeated restore, after a restart: what is restored is skipped, the rest is as before.
    let lab = lab.restart();
    let again = restore(&lab);
    assert_eq!(
        (again.restored(), again.skipped(), again.conflicted(), again.failed()),
        (0, 3, 1, 2)
    );
    for (photo, bytes) in photos.iter().zip(expected) {
        assert!(&read(photo) == bytes, "{}", photo.display());
    }
    let left = lab
        .engine
        .restorable_batch()
        .unwrap()
        .expect("three originals are still retained");
    assert_eq!((left.batch_id.as_str(), left.files), (written.batch_id.as_str(), 3));
}

// ---------------------------------------------------------------------------------------------
// Retained originals (SPEC.md §8.8): what there is, and its removal on request

/// The retained copies with a record, the latest batch first.
fn copies_of(retained: &Retained) -> Vec<RetainedCopy> {
    retained
        .batches
        .iter()
        .flat_map(|batch| batch.copies.iter().cloned())
        .collect()
}

fn retained(lab: &Lab) -> Retained {
    lab.engine.retained(&lab.photos()).unwrap()
}

fn copies(lab: &Lab) -> Vec<RetainedCopy> {
    copies_of(&retained(lab))
}

/// The IDs of every retained copy that has a record.
fn every_copy(lab: &Lab) -> Vec<String> {
    copies(lab).into_iter().map(|copy| copy.backup_id).collect()
}

/// Removes these retained originals, as the user asks for it in the window.
fn remove(lab: &Lab, ids: &[String]) -> RemovalReport {
    lab.engine
        .remove_retained(ids, &AtomicBool::new(false), &mut |_| {})
        .unwrap()
}

/// Removes the photos that the replaces of these transactions kept, as the user asks for it.
fn remove_replaced(lab: &Lab, transaction_ids: &[String]) -> RemovalReport {
    lab.engine
        .remove_replaced(transaction_ids, &AtomicBool::new(false), &mut |_| {})
        .unwrap()
}

/// Where a retained original is.
fn place_of(lab: &Lab, backup_id: &str) -> PathBuf {
    PathBuf::from(lab.engine.store().backup(backup_id).unwrap().unwrap().backup_path)
}

#[test]
fn what_is_retained_is_shown_by_batch_and_is_removed_only_on_request() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photos = [
        lab.photo("a.jpg", vec![xmp(&["old"])]),
        lab.photo("b.jpg", vec![xmp(&["old"])]),
    ];
    assert_eq!(retained(&lab).batches, []);
    assert!(lab.engine.retained_folders(&[]).unwrap().is_empty());

    // The first batch writes both photos, the second one only the first photo.
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    lab.engine
        .stage(&StageRequest {
            files: photos.to_vec(),
            field_id: "keywords".to_string(),
            text: "+++one".to_string(),
        })
        .unwrap();
    let first = lab.write();
    assert_eq!(first.count(is_committed), 2);
    let after_first = read(&photos[0]);
    assert!(is_committed(&lab.tag(&photos[0], "+++two")));
    let written: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();

    let shown = retained(&lab);
    assert_eq!(shown.unrecorded, []);
    let sizes = |index: usize| -> Vec<(String, u64)> {
        shown.batches[index]
            .copies
            .iter()
            .map(|copy| (copy.photo.clone(), copy.bytes))
            .collect()
    };
    let entry = |photo: &Path, bytes: &[u8]| (photo.to_string_lossy().into_owned(), bytes.len() as u64);
    assert_eq!(shown.batches.len(), 2);
    assert_eq!(sizes(0), [entry(&photos[0], &after_first)], "the latest batch first");
    assert_eq!(
        sizes(1),
        [entry(&photos[0], &originals[0]), entry(&photos[1], &originals[1])]
    );
    assert_eq!(shown.batches[1].batch_id, first.batch_id);
    assert!(shown.batches.iter().all(|batch| batch.kind == "write"));
    for copy in copies_of(&shown) {
        assert!(
            !copy.needed && !copy.photo_missing && !copy.removal_interrupted,
            "{copy:?}"
        );
    }
    let bytes: u64 = copies_of(&shown).iter().map(|copy| copy.bytes).sum();
    let folders = lab.engine.retained_folders(&[]).unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(
        (
            folders[0].batches,
            folders[0].photos,
            folders[0].copies,
            folders[0].bytes
        ),
        (2, 2, 3, bytes)
    );
    assert!(Path::new(&folders[0].folder) == lab.photos() && folders[0].there);
    assert!(lab.engine.retained_folders(&[lab.photos()]).unwrap().is_empty());
    #[cfg(unix)]
    {
        // The same folder by another way: the same copies, each with its record.
        let link = lab.dir.path().join("link");
        std::os::unix::fs::symlink(lab.photos(), &link).unwrap();
        let there = lab.engine.retained(&link).unwrap();
        assert_eq!((there.batches, there.unrecorded), (shown.batches.clone(), vec![]));
        assert!(lab.engine.retained_folders(&[link]).unwrap().is_empty());
    }

    // Neither a start, nor its reconciliation, nor the clean-up of working files removes one.
    let lab = lab.restart();
    assert!(lab.engine.recover().unwrap().is_empty());
    assert_eq!(lab.engine.clean_staging(&lab.photos()).unwrap(), 0);
    assert_eq!(retained(&lab), shown);

    // The user asks for the originals of the first batch. Exactly these go, and no photo changes.
    let asked: Vec<String> = shown.batches[1]
        .copies
        .iter()
        .map(|copy| copy.backup_id.clone())
        .collect();
    let their_folder = place_of(&lab, &asked[0]).parent().unwrap().to_path_buf();
    let report = remove(&lab, &asked);
    let freed = (originals[0].len() + originals[1].len()) as u64;
    assert_eq!((report.removed, report.bytes, report.not_started), (2, freed, 0));
    assert_eq!(report.kept, []);
    assert!(
        photos.iter().map(|photo| read(photo)).eq(written),
        "no photo is touched"
    );
    assert!(!their_folder.exists(), "the batch's own folder went with its last copy");
    let left = retained(&lab);
    assert_eq!((left.batches.len(), left.batches[0].copies.len()), (1, 1));
    assert_eq!(left.batches[0], shown.batches[0], "the other batch is as it was");

    // What is still retained is still restored; what was removed is not offered.
    assert!(lab.engine.last_write(&photos[1]).unwrap().is_none());
    assert_eq!(lab.engine.restore_last_write(&photos[0]).unwrap().restored(), 1);
    assert_eq!(read(&photos[0]), after_first);
    assert!(lab.engine.last_write(&photos[0]).unwrap().is_none());
    assert!(lab.engine.restorable_batch().unwrap().is_none());
    let kinds: Vec<String> = retained(&lab).batches.into_iter().map(|batch| batch.kind).collect();
    assert_eq!(kinds, ["restore", "write"], "the restore retained what it replaced");

    // Asking again for what is gone removes nothing.
    let again = remove(&lab, &asked);
    assert_eq!((again.removed, again.bytes, again.kept.len()), (0, 0, 2));
    assert_eq!(again.kept[0].0, photos[0].to_string_lossy());
    assert!(again.kept[0].1.message().contains("not there"), "{:?}", again.kept);
}

#[test]
fn an_older_original_does_not_take_the_place_of_a_removed_one() {
    if !writes_here() {
        return;
    }
    // The original of the latest write is removed. The one before it is still retained, but it is
    // not what the photo was before its latest write.
    let Scene { lab, photo, .. } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++one")));
    assert!(is_committed(&lab.tag(&photo, "+++two")));
    let written = read(&photo);
    assert_eq!(remove(&lab, &every_copy(&lab)[..1]).removed, 1);
    assert_eq!(copies(&lab).len(), 1);
    assert!(lab.engine.last_write(&photo).unwrap().is_none());
    assert!(lab.engine.restorable_batch().unwrap().is_none());
    assert!(lab.engine.restore_last_write(&photo).is_err());
    assert_eq!(read(&photo), written);

    // The original of a write that was restored is removed. That write is not in effect any more,
    // so the one before it is restored as ever.
    let Scene { lab, photo, original } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++one")));
    assert!(is_committed(&lab.tag(&photo, "+++two")));
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    let batches = retained(&lab).batches;
    let restored = &batches[1].copies[0].backup_id;
    assert_eq!(
        lab.engine.store().backup(restored).unwrap().unwrap().state,
        "restored",
        "{batches:?}"
    );
    assert_eq!(remove(&lab, std::slice::from_ref(restored)).removed, 1);
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(read(&photo), original);
}

#[test]
fn an_original_that_an_open_transaction_needs_is_not_removed() {
    if !writes_here() {
        return;
    }
    for step in [
        Step::Recorded,
        Step::PreparedRecorded,
        Step::BackupCreated,
        Step::CommittingRecorded,
        Step::BeforeReplace,
        Step::Replaced,
        Step::DestinationSynced,
    ] {
        // A finished write, and then one that is interrupted. The application is started again.
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++one")));
        let first = read(&photo);
        lab.stage(&photo, "+++two");
        lab.engine.set_fault(Some(stop_at(step)));
        assert!(is_interrupted(&write_one(&lab)));
        let lab = lab.restart();
        let on_disk = read(&photo);

        // Before recovery has looked at it, the transaction is open. Its own copy is there from
        // the step on at which it is made, whether it has its record yet or not.
        let open = retained(&lab);
        assert_eq!(open.unrecorded, [], "{step:?}");
        let made = !matches!(step, Step::Recorded | Step::PreparedRecorded);
        let found = copies_of(&open);
        assert_eq!(found.len(), 1 + usize::from(made), "{step:?}");
        assert!(found.iter().all(|copy| copy.needed), "{step:?}: {found:?}");
        let report = remove(&lab, &every_copy(&lab));
        assert_eq!((report.removed, report.kept.len()), (0, found.len()), "{step:?}");
        assert!(
            report
                .kept
                .iter()
                .any(|(_, why)| why.message().contains("interrupted write")),
            "{step:?}: {:?}",
            report.kept
        );
        assert_eq!(retained(&lab), open, "{step:?}");
        let mut kept: Vec<Vec<u8>> = lab
            .engine
            .store()
            .backup_paths()
            .unwrap()
            .iter()
            .map(|path| read(Path::new(path)))
            .collect();
        kept.sort_by_key(|bytes| *bytes != original);
        assert_eq!(kept[0], original, "{step:?}");
        assert!(kept.len() == 1 || kept[1] == first, "{step:?}");

        // The removal has not disturbed the recovery. Once nothing is open, the originals can go.
        let recovered = lab.engine.recover().unwrap();
        assert_eq!(recovered.len(), 1, "{step:?}");
        let expected = if replaced_at(step) {
            Decision::Finalise
        } else {
            Decision::BackToPending
        };
        assert_eq!(recovered[0].decision, Some(expected), "{step:?}");
        // A copy that was made before its record has one now.
        let found = copies(&lab);
        assert_eq!(found.len(), 1 + usize::from(made), "{step:?}: {found:?}");
        assert!(found.iter().all(|copy| !copy.needed), "{step:?}: {found:?}");
        assert_eq!(remove(&lab, &every_copy(&lab)).removed, found.len(), "{step:?}");
        let left = retained(&lab);
        assert!(
            left.batches.is_empty() && left.unrecorded.is_empty(),
            "{step:?}: {left:?}"
        );
        assert_eq!(read(&photo), on_disk, "{step:?}");
    }
}

#[test]
fn an_original_that_an_interrupted_restore_needs_is_not_removed() {
    if !writes_here() {
        return;
    }
    // The restore has replaced the photo, and its journal does not say so. Finalising it compares
    // the photo with the retained original that was put back.
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    lab.engine.set_fault(Some(stop_at(Step::Replaced)));
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert!(is_interrupted(&report.files[0].1));
    let lab = lab.restart();
    let found = copies(&lab);
    assert!(
        found.len() == 2 && found.iter().all(|copy| copy.needed),
        "the restored original, and what the restore replaced: {found:?}"
    );
    assert_eq!(remove(&lab, &every_copy(&lab)).removed, 0);
    let recovered = lab.engine.recover().unwrap();
    assert_eq!(
        (recovered[0].decision, recovered[0].state),
        (Some(Decision::Finalise), TxState::Committed),
        "{}",
        recovered[0].detail
    );
    assert_eq!(read(&photo), original);
    assert_eq!(remove(&lab, &every_copy(&lab)).removed, 2);
}

#[test]
fn an_original_that_an_unreviewed_recovery_item_needs_is_not_removed() {
    if !writes_here() {
        return;
    }
    // A conflict: the photo is neither version. And a missing photo, which the copy can put back.
    for missing in [false, true] {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++one")));
        lab.stage(&photo, "+++two");
        lab.engine.set_fault(Some(stop_at(Step::BeforeReplace)));
        assert!(is_interrupted(&write_one(&lab)));
        let first = read(&photo);
        std::fs::remove_file(&photo).unwrap();
        if !missing {
            std::fs::write(&photo, b"saved by another program").unwrap();
        }
        let lab = lab.restart();
        lab.engine.recover().unwrap();
        let items = lab.engine.recovery_items().unwrap();
        assert_eq!(
            (items.len(), items[0].state, items[0].can_put_back),
            if missing {
                (1, TxState::NeedsRecovery, true)
            } else {
                (1, TxState::Conflict, false)
            }
        );
        let found = copies(&lab);
        assert_eq!(found.len(), 2);
        for copy in &found {
            assert!(copy.needed && copy.photo_missing == missing, "{copy:?}");
        }
        let ids = every_copy(&lab);
        let report = remove(&lab, &ids);
        assert_eq!((report.removed, report.kept.len()), (0, 2), "{report:?}");
        assert!(report.kept[0].1.message().contains("Recovery view"), "{report:?}");
        assert!(ids.iter().any(|id| read(&place_of(&lab, id)) == original));
        assert!(ids.iter().any(|id| read(&place_of(&lab, id)) == first));

        // The user decides. Then the originals can go, and only on request.
        if missing && !puts_back_here() {
            continue;
        }
        let decision = if missing {
            Resolution::PutBack
        } else {
            Resolution::AcceptCurrent
        };
        lab.engine.resolve(&items[0].transaction_id, decision).unwrap();
        let now = read(&photo);
        assert_eq!(now == first, missing);
        assert!(copies(&lab).iter().all(|copy| !copy.needed && !copy.photo_missing));
        assert_eq!(remove(&lab, &ids).removed, 2);
        assert_eq!(read(&photo), now);
    }
}

#[test]
fn an_original_of_a_photo_that_a_replace_left_under_its_other_name_is_not_removed() {
    if !writes_here() {
        return;
    }
    // The state that an interrupted Windows replace can leave, with a journal that says COMMITTED
    // or has lost the transaction: the photo is only there under its replace-backup name. The
    // Recovery view offers to put it back, so its original waits too.
    let Scene { lab, photo, original } = scene();
    let FileOutcome::Committed { transaction_id, .. } = lab.tag(&photo, "+++new") else {
        unreachable!("the write commits")
    };
    nothing_moved_aside(&lab);
    let aside = lab
        .photos()
        .join(named(&format!("a.jpg.fasttagger-api-{transaction_id}")));
    assert!(!aside.exists());
    std::fs::rename(&photo, &aside).unwrap();
    let found = copies(&lab);
    assert!(
        found.len() == 1 && found[0].needed && found[0].photo_missing,
        "{found:?}"
    );
    let ids = every_copy(&lab);
    assert_eq!(remove(&lab, &ids).removed, 0);
    assert_eq!(read(&place_of(&lab, &ids[0])), original);

    let backup = lab.engine.inventory(&lab.photos()).unwrap().api_backups.remove(0);
    if !puts_back_here() {
        return;
    }
    lab.engine.recover_api_backup(Path::new(&backup.backup_path)).unwrap();
    assert!(!copies(&lab)[0].needed);
    assert_eq!(remove(&lab, &ids).removed, 1);
    assert!(photo.exists());
}

#[test]
fn an_original_is_not_removed_while_another_process_works_on_its_photo() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, .. } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++one")));
    lab.stage(&photo, "+++two");
    let ids = every_copy(&lab);
    // The other process is at the very start of a write: the photo's lock is taken.
    let mut other = Other::start(&lab.dir, "write", Step::Recorded);
    other.wait_for("AT Recorded");
    let report = remove(&lab, &ids);
    assert_eq!(report.removed, 0);
    assert!(report.kept[0].1.message().contains("another FastTagger"), "{report:?}");
    other.go_on();
    assert!(other.wait_for("FILE ").starts_with("committed"));
    other.finish();
    std::fs::remove_file(lab.dir.path().join("go")).unwrap();

    // And the other way round: while a process removes a photo's originals, nobody writes it.
    let mut other = Other::start(&lab.dir, "remove", Step::RemovalRecorded);
    other.wait_for("AT RemovalRecorded");
    let before = read(&photo);
    lab.stage(&photo, "+++three");
    assert_eq!(conflict_code(&write_one(&lab)), Some(ConflictCode::WriterActive));
    assert_eq!(read(&photo), before);
    other.go_on();
    assert_eq!(other.wait_for("REMOVED "), "2 0");
    other.finish();
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(copies(&lab).len(), 1, "what the new write retained");
}

#[test]
fn a_copy_without_a_record_is_shown_and_never_removed() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    let ids = every_copy(&lab);
    let copy = place_of(&lab, &ids[0]);
    let unrecorded = |found: &Retained| -> Vec<(PathBuf, u64)> {
        found
            .unrecorded
            .iter()
            .map(|copy| (PathBuf::from(&copy.path), copy.bytes))
            .collect()
    };

    // Another account, or a store that was lost: it has no record of the copy. It shows the copy,
    // and nothing removes it: no start, no clean-up, and no request that names it.
    let stranger = common::engine(&lab.dir.path().join("other-data"));
    let seen = stranger.retained(&lab.photos()).unwrap();
    assert_eq!(seen.batches, []);
    assert_eq!(unrecorded(&seen), [(copy.clone(), original.len() as u64)]);
    assert!(stranger.recover().unwrap().is_empty());
    stranger.clean_staging(&lab.photos()).unwrap();
    let report = stranger
        .remove_retained(&ids, &AtomicBool::new(false), &mut |_| {})
        .unwrap();
    assert_eq!((report.removed, report.kept.len()), (0, 1));
    assert!(report.kept[0].1.message().contains("no record"), "{report:?}");
    assert_eq!(read(&copy), original);

    // The same folder, copied with what FastTagger keeps in it: the record is of the copy that
    // was made here, and not of the one there.
    let batch = copy.parent().unwrap().file_name().unwrap();
    let there = lab.dir.beside().join("copied");
    let there_batch = there.join(".fasttagger").join("originals").join(batch);
    std::fs::create_dir_all(&there_batch).unwrap();
    let there_copy = there_batch.join(copy.file_name().unwrap());
    std::fs::copy(&copy, &there_copy).unwrap();
    let seen = lab.engine.retained(&there).unwrap();
    assert_eq!(seen.batches, []);
    assert_eq!(unrecorded(&seen).len(), 1);

    // Next to a copy that has its record: a file in the batch's folder, one in a folder of its
    // own, and one beside the folders.
    let strays = [
        copy.with_file_name("0123456789abcdef0123456789abcdef.jpg"),
        lab.photos().join(".fasttagger/originals/some batch/stray.jpg"),
        lab.photos().join(".fasttagger/originals/stray"),
    ];
    for stray in &strays {
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(stray, b"a version of something").unwrap();
    }
    let lab = lab.restart();
    let seen = retained(&lab);
    assert_eq!(copies_of(&seen).len(), 1);
    let mut expected: Vec<(PathBuf, u64)> = strays.iter().map(|stray| (stray.clone(), 22)).collect();
    expected.sort();
    assert_eq!(unrecorded(&seen), expected);

    // All that has a record is removed. The rest stays, and so does the copy in the other folder.
    assert_eq!(remove(&lab, &ids).removed, 1);
    assert!(!copy.exists());
    assert_eq!(unrecorded(&retained(&lab)), expected);
    assert!(strays.iter().all(|stray| read(stray) == b"a version of something"));
    assert_eq!(read(&there_copy), original);
}

#[test]
fn a_file_that_is_not_the_recorded_copy_is_not_removed() {
    if !writes_here() {
        return;
    }
    // Another content, in the place of the copy.
    let Scene { lab, photo, original } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    let ids = every_copy(&lab);
    let copy = place_of(&lab, &ids[0]);
    std::fs::write(&copy, b"something else").unwrap();
    let report = remove(&lab, &ids);
    assert_eq!((report.removed, report.kept.len()), (0, 1));
    assert!(report.kept[0].1.message().contains("left alone"), "{report:?}");
    assert_eq!(read(&copy), b"something else");

    // A link in the place of the copy: neither it nor what it leads to is removed.
    std::fs::remove_file(&copy).unwrap();
    let elsewhere = lab.dir.beside().join("elsewhere.jpg");
    std::fs::write(&elsewhere, &original).unwrap();
    let links = common::symlink_file(&elsewhere, &copy).is_ok();
    if links {
        assert_eq!(copies(&lab), [], "a link is not a copy");
        assert_eq!(remove(&lab, &ids).removed, 0);
        assert!(std::fs::symlink_metadata(&copy).is_ok());
        assert_eq!(read(&elsewhere), original);
        std::fs::remove_file(&copy).unwrap();
    } else {
        common::report("RECOVERY NOT_RUN: a link in the place of a retained copy (links cannot be made here)");
    }

    // A link in the place of a folder that FastTagger made: nothing behind it is listed or removed.
    #[cfg(unix)]
    if links {
        std::fs::write(&copy, &original).unwrap();
        assert_eq!(copies(&lab).len(), 1, "the copy is back");
        let outside = lab.dir.beside().join("outside");
        let batch = copy.parent().unwrap().to_path_buf();
        std::fs::rename(&batch, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &batch).unwrap();
        assert_eq!(copies(&lab), []);
        let report = remove(&lab, &ids);
        assert_eq!((report.removed, report.kept.len()), (0, 1), "{report:?}");
        assert!(report.kept[0].1.message().contains("link"), "{report:?}");
        assert_eq!(read(&outside.join(copy.file_name().unwrap())), original);

        let work = lab.photos().join(".fasttagger");
        std::fs::rename(&work, lab.dir.beside().join("work")).unwrap();
        std::os::unix::fs::symlink(lab.dir.beside().join("work"), &work).unwrap();
        assert!(lab.engine.retained(&lab.photos()).is_err());
        assert_eq!(remove(&lab, &ids).removed, 0);
    }
}

/// Keeps a file from being removed, as long as the result lives. `None` when that cannot be done
/// for this process.
fn protect(file: &Path) -> Option<impl Drop> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        struct Protected(PathBuf);
        impl Drop for Protected {
            fn drop(&mut self) {
                std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let folder = file.parent()?.to_path_buf();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let protected = Protected(folder.clone());
        // An administrator can change any folder.
        std::fs::write(folder.join("probe"), b"").is_err().then_some(protected)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        struct Protected(Option<std::fs::File>);
        impl Drop for Protected {
            fn drop(&mut self) {
                self.0 = None;
            }
        }
        // FILE_SHARE_READ: others may read it, and nobody may remove it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(file).ok()?;
        Some(Protected(Some(held)))
    }
}

#[test]
fn an_original_that_cannot_be_removed_stays_retained() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, original } = scene();
    assert!(is_committed(&lab.tag(&photo, "+++new")));
    let ids = every_copy(&lab);
    let copy = place_of(&lab, &ids[0]);
    let Some(protected) = protect(&copy) else {
        common::report("RECOVERY NOT_RUN: a retained copy that cannot be removed (administrator rights)");
        return;
    };
    let report = remove(&lab, &ids);
    assert_eq!((report.removed, report.bytes, report.kept.len()), (0, 0, 1));
    assert!(
        report.kept[0].1.message().contains("could not be removed"),
        "{report:?}"
    );
    drop(protected);

    // It is retained as before, and is restored as before.
    assert_eq!(read(&copy), original);
    assert!(!copies(&lab)[0].removal_interrupted);
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(read(&photo), original);
}

#[test]
fn a_cancelled_removal_keeps_the_rest_retained() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photos: Vec<PathBuf> = (0..3)
        .map(|i| lab.photo(&format!("c{i}.jpg"), vec![xmp(&["a"])]))
        .collect();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    lab.engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "wrong".to_string(),
        })
        .unwrap();
    let written = lab.write();
    assert_eq!(written.count(is_committed), 3);
    let first = read(&photos[0]);

    let cancel = AtomicBool::new(false);
    let report = lab
        .engine
        .remove_retained(&every_copy(&lab), &cancel, &mut |done| {
            assert_eq!(done, 1);
            cancel.store(true, Ordering::SeqCst);
        })
        .unwrap();
    assert_eq!((report.removed, report.kept.len(), report.not_started), (1, 0, 2));
    assert_eq!(copies(&lab).len(), 2);

    // Restore batch is offered for what is still retained, and leaves the first photo as it is.
    let batch = lab.engine.restorable_batch().unwrap().expect("two are retained");
    assert_eq!((batch.batch_id.as_str(), batch.files), (written.batch_id.as_str(), 2));
    let restored = lab
        .engine
        .restore_batch(&batch.batch_id, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    assert_eq!((restored.restored(), restored.files.len()), (2, 2));
    assert_eq!(read(&photos[0]), first);
    assert!(read(&photos[1]) == originals[1] && read(&photos[2]) == originals[2]);
}

/// After the removal of the one original of `photo` was interrupted at `step`, and the
/// application was started again.
fn check_interrupted_removal(lab: &Lab, photo: &Path, original: &[u8], written: &[u8], step: Step) {
    // The photo has nothing to do with it. The copy is complete, or it is gone.
    assert_eq!(read(photo), written, "{step:?}");
    let there = step == Step::RemovalRecorded;
    let found = copies(lab);
    assert_eq!(found.len(), usize::from(there), "{step:?}");
    // Whatever was interrupted, nothing offers a restore from a copy that may be gone.
    assert!(lab.engine.last_write(photo).unwrap().is_none(), "{step:?}");
    assert!(lab.engine.restorable_batch().unwrap().is_none(), "{step:?}");
    assert!(lab.engine.retained_folders(&[]).unwrap().is_empty(), "{step:?}");

    // No start goes on with it: only the user does.
    assert!(lab.engine.recover().unwrap().is_empty(), "{step:?}");
    assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
    lab.engine.clean_staging(&lab.photos()).unwrap();
    assert_eq!(copies(lab), found, "{step:?}");
    assert_eq!(retained(lab).unrecorded, [], "{step:?}");
    for copy in &found {
        assert!(copy.removal_interrupted && !copy.needed, "{step:?}: {copy:?}");
        assert_eq!(read(&place_of(lab, &copy.backup_id)), original, "{step:?}");
    }
    assert_eq!(remove(lab, &every_copy(lab)).removed, usize::from(there), "{step:?}");
    assert_eq!(retained(lab).batches, [], "{step:?}");
    assert_eq!(read(photo), written, "{step:?}");

    // The photo is written and restored as ever.
    assert!(is_committed(&lab.tag(photo, "+++later")), "{step:?}");
    assert_eq!(lab.engine.restore_last_write(photo).unwrap().restored(), 1, "{step:?}");
    assert_eq!(read(photo), written, "{step:?}");
}

#[test]
fn a_removal_interrupted_at_any_step_leaves_a_complete_copy_or_none() {
    if !writes_here() {
        return;
    }
    for step in Step::REMOVAL {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++new")));
        let written = read(&photo);
        lab.engine.set_fault(Some(stop_at(step)));
        let report = remove(&lab, &every_copy(&lab));
        assert_eq!((report.removed, report.kept.len()), (0, 1), "{step:?}");
        let lab = lab.restart();
        check_interrupted_removal(&lab, &photo, &original, &written, step);
    }
}

#[test]
fn a_removal_killed_at_any_step_leaves_a_complete_copy_or_none() {
    if !writes_here() {
        return;
    }
    for step in Step::REMOVAL {
        let Scene { lab, photo, original } = scene();
        assert!(is_committed(&lab.tag(&photo, "+++new")));
        let written = read(&photo);
        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "remove", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        check_interrupted_removal(&lab, &photo, &original, &written, step);
    }
}

#[test]
fn a_removal_of_a_batch_that_is_killed_keeps_what_it_had_not_come_to() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photos: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"]
        .iter()
        .map(|name| lab.photo(name, vec![xmp(&["a"])]))
        .collect();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    lab.engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "wrong".to_string(),
        })
        .unwrap();
    assert_eq!(lab.write().count(is_committed), 3);
    let written: Vec<Vec<u8>> = photos.iter().map(|photo| read(photo)).collect();
    let dir = lab.shut_down();
    let mut other = Other::start(&dir, "remove", Step::RetainedRemoved);
    other.wait_for("AT RetainedRemoved");
    other.kill();

    let lab = Lab::reopen(dir);
    assert!(lab.engine.recover().unwrap().is_empty());
    assert!(photos.iter().map(|photo| read(photo)).eq(written.iter().cloned()));
    assert_eq!(copies(&lab).len(), 2);
    let batch = lab.engine.restorable_batch().unwrap().expect("two are retained");
    let restored = lab
        .engine
        .restore_batch(&batch.batch_id, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    assert_eq!((restored.restored(), restored.files.len()), (2, 2));
    assert_eq!(read(&photos[0]), written[0]);
    assert!(read(&photos[1]) == originals[1] && read(&photos[2]) == originals[2]);
}

/// The names of the staging folders of the transactions next to the photos of `folder`, without the
/// AppleDouble companions that macOS gives them on exFAT. The companion of a folder that
/// is gone is listed: FastTagger removes it with its folder.
fn staging_folders(folder: &Path) -> Vec<String> {
    let staging = folder.join(".fasttagger").join("staging");
    if !staging.exists() {
        return Vec::new();
    }
    names(&staging)
}

/// SPEC.md §9.4 "Commit": a write or a restore whose replace the system refused for a
/// moment, with the photo as it was, is made anew: a new transaction, with a new prepared file at a
/// fresh path and every check again, never the prepared file of the refused replace. On a Samba
/// share Microsoft Defender reads a new file's named stream for a few milliseconds about a second
/// after it was written, and the server refuses the rename of the file meanwhile (ReplaceFileW:
/// error 1176). The hook before the replace call plays that system here: its error stands for the
/// call's. A refusal that lasts ends after three transactions and says so, and another error of the
/// replace is not tried again.
#[test]
fn a_write_or_a_restore_whose_replace_is_refused_for_a_moment_is_made_anew() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let folder = lab.photos();
    // The staging folders that are there at each replace call; the first `refusals` calls fail.
    type Calls = Arc<Mutex<Vec<Vec<String>>>>;
    let refusing = |calls: &Calls, refusals: usize, kind: ErrorKind| -> Fault {
        let (calls, folder) = (calls.clone(), folder.clone());
        Box::new(move |at| {
            if at != Step::ReplaceCall {
                return Ok(());
            }
            let mut calls = calls.lock().unwrap();
            calls.push(staging_folders(&folder));
            if calls.len() <= refusals {
                Err(Error::new(kind, "refused for a moment by the test"))
            } else {
                Ok(())
            }
        })
    };
    let calls: Calls = Arc::default();
    let taken = || std::mem::take(&mut *calls.lock().unwrap());

    // Refused twice: the third transaction writes the photo.
    lab.stage(&photo, "+++new");
    lab.engine.set_fault(Some(refusing(&calls, 2, ErrorKind::Busy)));
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "old; new;");
    let tries = taken();
    assert_eq!(tries.len(), 3, "{tries:?}");
    // Each transaction prepared its file in a folder of its own, and the folder of a refused one was
    // gone before the next replace.
    for (i, folders) in tries.iter().enumerate() {
        assert_eq!(folders.len(), 1, "{tries:?}");
        assert!(tries[..i].iter().all(|earlier| earlier != folders), "{tries:?}");
    }
    assert!(staging_folders(&folder).is_empty());
    // The first transaction retained a copy of the photo before its replace, and the two after it
    // retained that copy again: one write, one copy, which a restore puts back below.
    assert_eq!(copies(&lab).len(), 1);

    // A refusal that lasts: three transactions, and the failure says so. The photo is as it was, and
    // the edit stays.
    lab.stage(&photo, "+++newer");
    let before = read(&photo);
    lab.engine
        .set_fault(Some(refusing(&calls, usize::MAX, ErrorKind::Busy)));
    let outcome = write_one(&lab);
    let FileOutcome::Failed(failure) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        failure.message.starts_with("refused for a moment by the test. "),
        "{}",
        failure.message
    );
    assert!(
        failure
            .message
            .contains("FastTagger made the write anew, each time with a new prepared file, 3 times in"),
        "{}",
        failure.message
    );
    assert_eq!(taken().len(), 3);
    assert_eq!(read(&photo), before);
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    assert_eq!(copies(&lab).len(), 2, "the failed write retained one copy");

    // Another error of the replace is not made anew.
    lab.engine.set_fault(Some(refusing(&calls, usize::MAX, ErrorKind::Io)));
    let outcome = write_one(&lab);
    let FileOutcome::Failed(failure) = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(failure.message, "refused for a moment by the test");
    assert_eq!(taken().len(), 1);
    assert_eq!(read(&photo), before);

    // The next write asks again, and writes.
    lab.engine.set_fault(None);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(lab.keywords(&photo), "old; new; newer;");

    // A restore that is refused for a moment is made anew too, and retains one copy.
    let held = copies(&lab).len();
    lab.engine.set_fault(Some(refusing(&calls, 1, ErrorKind::Busy)));
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(taken().len(), 2);
    assert_eq!(lab.keywords(&photo), "old; new;");
    assert_eq!(copies(&lab).len(), held + 1);
    lab.engine.set_fault(None);
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(read(&photo), original);
}

/// SPEC.md §8.8 "Retained originals", §9.4 "Commit": a write made anew retains the copy that
/// its first transaction retained again, and makes no other, only while that copy is what a new one
/// would be. Here something changes after the first transaction's refused replace, and the second
/// transaction then makes a copy of its own: where the first copy is not the photo's revision any more
/// by its content alone (the write would leave no intact copy of what it replaced), and where the
/// photo got another modification time (a restore gives the photo the attributes of the copy, which
/// must be those that the photo had right before the write). Each time the photo is written, and the
/// restore of the write gives it back as it was right before.
#[test]
fn a_write_made_anew_retains_its_first_copy_again_only_while_that_is_what_a_new_copy_would_be() {
    if !writes_here() {
        return;
    }
    /// A change to the photo or to the first copy, made at `at`: the first transaction's replace call,
    /// or a step of the second transaction before its copy is retained (the photo itself does not
    /// change in a transaction without a conflict). Then the write retains so many copies, and the
    /// restore gives the photo the time `time`.
    struct Meanwhile {
        what: &'static str,
        at: Step,
        change: fn(&Path, &Path),
        retained: usize,
        time: SystemTime,
    }
    let cases = [
        Meanwhile {
            what: "nothing changed",
            at: Step::ReplaceCall,
            change: |_, _| {},
            retained: 1,
            time: long_ago(),
        },
        Meanwhile {
            what: "the first copy changed, its time did not",
            at: Step::Verified,
            change: |_, copy| {
                let time = modified(copy);
                let mut bytes = read(copy);
                let last = bytes.len() - 1;
                bytes[last] ^= 0xff;
                std::fs::write(copy, bytes).unwrap();
                set_modified(copy, time);
            },
            retained: 2,
            time: long_ago(),
        },
        Meanwhile {
            what: "the photo got another modification time",
            at: Step::ReplaceCall,
            change: |photo, _| set_modified(photo, long_ago() + Duration::from_secs(86_400)),
            retained: 2,
            time: long_ago() + Duration::from_secs(86_400),
        },
    ];
    for Meanwhile {
        what,
        at: step,
        change,
        retained,
        time,
    } in cases
    {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        let originals = lab.photos().join(".fasttagger").join("originals");
        // The first transaction's replace call is refused for a moment, the second's is not. The
        // change is made once, where the first copy is the only one.
        let (refused, changed) = (AtomicBool::new(false), Arc::new(AtomicBool::new(false)));
        let (at_photo, at_originals, was_changed) = (photo.clone(), originals.clone(), changed.clone());
        lab.engine.set_fault(Some(Box::new(move |at| {
            let first = !refused.load(Ordering::SeqCst);
            if at == step && first == (at == Step::ReplaceCall) && !was_changed.swap(true, Ordering::SeqCst) {
                let copies = files_under(&at_originals);
                assert_eq!(copies.len(), 1, "{copies:?}");
                change(&at_photo, &copies[0].0);
            }
            if at == Step::ReplaceCall && first {
                refused.store(true, Ordering::SeqCst);
                return Err(Error::new(ErrorKind::Busy, "refused for a moment by the test"));
            }
            Ok(())
        })));
        lab.stage(&photo, "+++new");
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        assert!(changed.load(Ordering::SeqCst), "{what}: the change was not made");
        assert!(is_committed(&outcome), "{what}: {outcome:?}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{what}");
        let copies = copies(&lab);
        assert_eq!(copies.len(), retained, "{what}: {copies:?}");
        assert_eq!(files_under(&originals).len(), retained, "{what}");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{what}");
        assert_eq!(read(&photo), original, "{what}");
        assert_eq!(modified(&photo), time, "{what}");
    }
}

/// SPEC.md §8.8 "Retained originals", §9.3 "Verify", §9.4 "Commit": the original is retained in the
/// commit, after the verification. A write that fails at its verification therefore retains no
/// copy, however often it fails, and leaves no staging folder; the write that then succeeds retains
/// one copy, which has its record and gives the photo back as it was. The prepared file gets
/// another modification time after it is recorded `PREPARED`: the verification then finds that its
/// attributes are not the photo's, as it does for an extended attribute that the system gives
/// every new file of a process and that the photo does not have (macOS's provenance).
#[test]
fn a_write_that_fails_at_verification_retains_no_copy_and_the_write_after_it_retains_one() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let folder = lab.photos();
    let (staging, originals) = (
        folder.join(".fasttagger").join("staging"),
        folder.join(".fasttagger").join("originals"),
    );
    const FAILURES: usize = 2;
    let changed = Arc::new(AtomicUsize::new(0));
    let (count, at_staging) = (changed.clone(), staging.clone());
    lab.engine.set_fault(Some(Box::new(move |at| {
        if at == Step::PreparedRecorded && count.load(Ordering::SeqCst) < FAILURES {
            let prepared = files_under(&at_staging);
            assert_eq!(prepared.len(), 1, "{prepared:?}");
            set_modified(&prepared[0].0, long_ago());
            count.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    })));
    lab.stage(&photo, "+++new");
    for failure in 1..=FAILURES {
        let outcome = write_one(&lab);
        assert_eq!(
            refusal_code(&outcome),
            Some(RefusalCode::VerificationFailed),
            "{failure}: {outcome:?}"
        );
        assert_eq!(changed.load(Ordering::SeqCst), failure);
        assert_eq!(read(&photo), original, "{failure}");
        assert!(!originals.exists(), "{failure}: {:?}", files_under(&originals));
        assert!(staging_folders(&folder).is_empty(), "{failure}");
        assert!(
            copies(&lab).is_empty() && retained(&lab).unrecorded.is_empty(),
            "{failure}"
        );
        assert!(lab.engine.store().backup_paths().unwrap().is_empty(), "{failure}");
        assert!(lab.engine.store().open_transactions().unwrap().is_empty(), "{failure}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{failure}: the edit stays");
    }

    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(changed.load(Ordering::SeqCst), FAILURES);
    assert_eq!(lab.keywords(&photo), "old; new;");
    let found = retained(&lab);
    assert_eq!(copies_of(&found).len(), 1, "{found:?}");
    assert!(found.unrecorded.is_empty(), "{found:?}");
    assert_eq!(files_under(&originals).len(), 1);
    assert_eq!(lab.engine.store().backup_paths().unwrap().len(), 1);
    assert!(staging_folders(&folder).is_empty());
    lab.engine.set_fault(None);
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(read(&photo), original);
}

/// A fault that refuses the replace call of the first `refusals` transactions with an error that
/// is not made anew: each of those writes fails after its copy was retained, with the photo as it
/// was.
fn replace_refused(refusals: usize) -> Fault {
    let count = AtomicUsize::new(0);
    Box::new(move |at| {
        if at == Step::ReplaceCall && count.fetch_add(1, Ordering::SeqCst) < refusals {
            return Err(Error::new(ErrorKind::Io, "refused by the test"));
        }
        Ok(())
    })
}

/// The batches of the retained copies next to the photos of a lab, each with its number of copies.
fn batches_of_copies(lab: &Lab) -> Vec<(String, usize)> {
    let found = retained(lab);
    assert!(found.unrecorded.is_empty(), "{found:?}");
    found
        .batches
        .iter()
        .map(|batch| (batch.batch_id.clone(), batch.copies.len()))
        .collect()
}

/// Next to the photos of a lab there is one retained copy in each of these batches, with its record,
/// and no other copy and no other folder of copies.
fn expect_one_copy_in_each(lab: &Lab, batches: &[String], what: &str) {
    let mut found = batches_of_copies(lab);
    found.sort();
    let mut expected: Vec<(String, usize)> = batches.iter().map(|batch| (batch.clone(), 1)).collect();
    expected.sort();
    assert_eq!(found, expected, "{what}");
    let originals = originals_of(lab);
    assert_eq!(files_under(&originals).len(), batches.len(), "{what}");
    let mut folders = names(&originals);
    folders.sort();
    let mut expected: Vec<String> = batches.to_vec();
    expected.sort();
    assert_eq!(folders, expected, "{what}");
}

/// Whether a retained copy next to the photos of a lab may move to a later write: not on a drive
/// where FastTagger leaves its leftovers (FAT and exFAT where the system does not say that the drive
/// was checked, SPEC.md §8.8). There each write makes a copy of its own.
fn copies_move(lab: &Lab) -> bool {
    matches!(fasttagger_core::fsops::leftovers_stay(&lab.photos()), Ok(None))
}

/// SPEC.md §8.8 "Retained originals", §9.4 "Commit": a write that fails after its copy was made,
/// with the photo as it was, keeps that copy under its batch. The next write of the photo, still of
/// that revision, takes the copy over as its own and makes no other: one revision has one copy. Two
/// failed writes and one that succeeds leave one copy, under the batch of the last write, and its
/// restore gives the photo back as it was. The batch that gave its copy up leaves no folder behind.
/// On a drive where FastTagger leaves its leftovers, each write keeps a copy of its own.
#[test]
fn failed_writes_after_the_copy_and_a_write_that_succeeds_leave_one_copy_that_restores() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    let moves = copies_move(&lab);
    const FAILURES: usize = 2;
    lab.engine.set_fault(Some(replace_refused(FAILURES)));
    lab.stage(&photo, "+++new");
    let mut batches = Vec::new();
    for failure in 1..=FAILURES {
        let report = lab.write();
        assert_eq!(report.files.len(), 1);
        let outcome = &report.files[0].1;
        assert!(matches!(outcome, FileOutcome::Failed(_)), "{failure}: {outcome:?}");
        assert_eq!(read(&photo), original, "{failure}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{failure}: the edit stays");
        // One copy, under the batch of the write that failed last; or one for each.
        if moves {
            batches = vec![report.batch_id.clone()];
        } else {
            batches.push(report.batch_id.clone());
        }
        expect_one_copy_in_each(&lab, &batches, &format!("{failure}"));
        assert!(copies(&lab).iter().all(|copy| !copy.removal_interrupted), "{failure}");
    }
    // Each failed write had a record of the copy, and each but the last one gave it up: no record
    // offers a copy that is not in its place, and the copy is counted once.
    let store = lab.engine.store();
    assert_eq!(store.backup_paths().unwrap().len(), FAILURES);
    assert_eq!(store.backup_sizes().unwrap().len(), batches.len());

    let report = lab.write();
    let outcome = &report.files[0].1;
    assert!(is_committed(outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "old; new;");
    let backup = backup_of_outcome(&lab, outcome);
    assert_eq!(backup.batch_id, report.batch_id);
    if moves {
        batches.clear();
    }
    batches.push(report.batch_id.clone());
    let store = lab.engine.store();
    assert_eq!(store.backup_paths().unwrap().len(), FAILURES + 1);
    assert_eq!(store.backup_sizes().unwrap().len(), batches.len());
    assert!(store.backup_sizes().unwrap().contains(&(
        backup.original_path.clone(),
        backup.batch_id.clone(),
        backup.size
    )));
    expect_one_copy_in_each(&lab, &batches, "after the commit");
    assert!(staging_folders(&lab.photos()).is_empty());
    lab.engine.set_fault(None);
    assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1);
    assert_eq!(read(&photo), original);
    assert_eq!(modified(&photo), long_ago());
}

/// SPEC.md §8.8: the copy of a failed write is taken over only while it is what a new copy would
/// be. Where it changed, or the photo got another modification time (its copy must have the
/// photo's attributes of right before the write), the next write makes a copy of its own, and the
/// copy of the failed write stays under its batch, with its record. With the setting that keeps no
/// copy after a write, the copy that is taken over goes with the commit: nothing is left.
#[test]
fn the_copy_of_a_failed_write_is_taken_over_only_while_it_is_what_a_new_copy_would_be() {
    if !writes_here() {
        return;
    }
    struct Case {
        what: &'static str,
        /// Made after the failed write, to the photo and to the copy of the failed write.
        change: fn(&Path, &Path),
        keep: bool,
        /// The copies after the write that succeeds.
        left: usize,
        /// The modification time that the restore gives the photo, where there is a copy to restore.
        time: SystemTime,
    }
    let cases = [
        Case {
            what: "nothing changed",
            change: |_, _| {},
            keep: true,
            left: 1,
            time: long_ago(),
        },
        Case {
            what: "the copy changed, its time did not",
            change: |_, copy| {
                let time = modified(copy);
                let mut bytes = read(copy);
                let last = bytes.len() - 1;
                bytes[last] ^= 0xff;
                std::fs::write(copy, bytes).unwrap();
                set_modified(copy, time);
            },
            keep: true,
            left: 2,
            time: long_ago(),
        },
        Case {
            what: "the photo got another modification time",
            change: |photo, _| set_modified(photo, long_ago() + Duration::from_secs(86_400)),
            keep: true,
            left: 2,
            time: long_ago() + Duration::from_secs(86_400),
        },
        Case {
            what: "the setting keeps no copy after a write",
            change: |_, _| {},
            keep: false,
            left: 0,
            time: long_ago(),
        },
    ];
    for Case {
        what,
        change,
        keep,
        left,
        time,
    } in cases
    {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        keep_originals(&mut lab, keep);
        let originals = originals_of(&lab);
        lab.engine.set_fault(Some(replace_refused(1)));
        lab.stage(&photo, "+++new");
        let failed = lab.write();
        assert!(
            matches!(failed.files[0].1, FileOutcome::Failed(_)),
            "{what}: {failed:?}"
        );
        let copy = files_under(&originals);
        assert_eq!(copy.len(), 1, "{what}: {copy:?}");
        change(&photo, &copy[0].0);

        let outcome = write_one(&lab);
        assert!(is_committed(&outcome), "{what}: {outcome:?}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{what}");
        // Where copies do not move, the failed write keeps its copy in every case.
        let taken = left < 2 && copies_move(&lab);
        let left = if taken || left == 2 { left } else { left + 1 };
        let on_disk = if originals.exists() {
            files_under(&originals).len()
        } else {
            0
        };
        assert_eq!(on_disk, left, "{what}");
        let batches = batches_of_copies(&lab);
        assert_eq!(
            batches.iter().map(|(_, n)| n).sum::<usize>(),
            left,
            "{what}: {batches:?}"
        );
        if !taken {
            // The failed write keeps its own.
            assert!(batches.contains(&(failed.batch_id.clone(), 1)), "{what}: {batches:?}");
        }
        lab.engine.set_fault(None);
        if !keep {
            assert_eq!(originals.exists(), left > 0, "{what}");
            assert!(lab.engine.restore_last_write(&photo).is_err(), "{what}");
            continue;
        }
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{what}");
        assert_eq!(read(&photo), original, "{what}");
        assert_eq!(modified(&photo), time, "{what}");
    }
}

/// SPEC.md §8.2, §8.8: a write that is killed while it takes over the copy of a failed write leaves
/// the photo as it was and the copy intact. Killed after the record of the failed write gave the copy
/// up and before the copy moved, the copy stays in its place, offered for no restore, and the user
/// can have it removed; the next write makes a copy of its own. Killed after the copy moved, the
/// recovery records it for the killed write, and the next write takes it over again: one copy.
#[test]
fn a_write_killed_while_it_takes_over_the_copy_of_a_failed_write_leaves_the_copy() {
    if !writes_here() {
        return;
    }
    for (step, left) in [(Step::TakeoverRecorded, 2), (Step::BackupCreated, 1)] {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        if !copies_move(&lab) {
            common::report("RECOVERY NOT_RUN: a write killed while it takes over a copy (copies do not move here)");
            return;
        }
        let originals = originals_of(&lab);
        lab.engine.set_fault(Some(replace_refused(1)));
        lab.stage(&photo, "+++new");
        assert!(matches!(write_one(&lab), FileOutcome::Failed(_)), "{step:?}");
        lab.engine.set_fault(None);
        let copy = files_under(&originals);
        assert_eq!(copy.len(), 1, "{step:?}: {copy:?}");
        let copy = (copy[0].0.clone(), read(&copy[0].0));

        let dir = lab.shut_down();
        let mut other = Other::start(&dir, "write", step);
        other.wait_for(&format!("AT {step:?}"));
        other.kill();
        let lab = Lab::reopen(dir);
        lab.engine.recover().unwrap();
        assert_eq!(read(&photo), original, "{step:?}");
        assert_eq!(lab.engine.pending().unwrap().len(), 1, "{step:?}: the edit stays");
        let found = files_under(&originals);
        assert_eq!(found.len(), 1, "{step:?}: {found:?}");
        assert_eq!(read(&found[0].0), copy.1, "{step:?}");
        let listed = copies(&lab);
        assert_eq!(listed.len(), 1, "{step:?}: {listed:?}");
        assert!(retained(&lab).unrecorded.is_empty(), "{step:?}");
        let moved = found[0].0 != copy.0;
        assert_eq!(
            (moved, listed[0].removal_interrupted),
            (step != Step::TakeoverRecorded, step == Step::TakeoverRecorded),
            "{step:?}: {listed:?}"
        );

        assert!(is_committed(&write_one(&lab)), "{step:?}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{step:?}");
        assert_eq!(files_under(&originals).len(), left, "{step:?}");
        assert_eq!(lab.engine.restore_last_write(&photo).unwrap().restored(), 1, "{step:?}");
        assert_eq!(read(&photo), original, "{step:?}");
        // What the interrupted takeover left, the user removes.
        let interrupted: Vec<String> = copies(&lab)
            .into_iter()
            .filter(|copy| copy.removal_interrupted)
            .map(|copy| copy.backup_id)
            .collect();
        assert_eq!(interrupted.len(), left - 1, "{step:?}");
        assert_eq!(remove(&lab, &interrupted).removed, interrupted.len(), "{step:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// The setting that keeps a copy of each original after a write (SPEC.md §8.8)

/// Saves whether a write keeps its copy of the original, as the Settings page does.
fn keep_originals(lab: &mut Lab, keep: bool) {
    let fields = lab.engine.fields().to_vec();
    let settings = Settings {
        keep_originals: keep,
        ..lab.engine.settings().clone()
    };
    lab.engine.save_configuration(fields, settings, "user").unwrap();
}

/// The folder of the retained originals of the photos of a lab.
fn originals_of(lab: &Lab) -> PathBuf {
    lab.photos().join(".fasttagger").join("originals")
}

/// The record of the copy that a committed write retained.
fn backup_of_outcome(lab: &Lab, outcome: &FileOutcome) -> fasttagger_core::store::BackupRecord {
    let FileOutcome::Committed { backup_id, .. } = outcome else {
        unreachable!("not committed: {outcome:?}");
    };
    lab.engine
        .store()
        .backup(backup_id)
        .unwrap()
        .expect("the copy has its record")
}

/// A new installation keeps no copies: a committed write leaves nothing next to the photo. With the
/// setting on, a committed write leaves one copy, which restores the photo; with it off, none, its
/// record says that it is removed, and the restore is refused with the reason. A copy of a write
/// before the setting was turned off stays, and is no restore of the latest write.
#[test]
fn a_committed_write_keeps_its_copy_of_the_original_only_where_the_setting_says_so() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene_in(Lab::installed());
    assert!(!lab.engine.settings().keep_originals, "off in a new installation");
    assert_eq!(
        lab.engine.store().setting("settings").unwrap(),
        None,
        "nothing is saved"
    );
    let originals = originals_of(&lab);

    // A new installation: the write of another photo commits, and its copy is removed with
    // FastTagger's folder.
    let other = lab.photo("b.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    lab.stage(&other, "+++first");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert!(backup_of_outcome(&lab, &outcome).removed_ms.is_some());
    assert!(
        !lab.photos().join(".fasttagger").exists(),
        "nothing is left next to the photos"
    );
    assert!(lab.engine.no_copy_of_last_write(&other).unwrap());
    keep_originals(&mut lab, true);

    // On: one copy, restorable.
    lab.stage(&photo, "+++new");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    let first = backup_of_outcome(&lab, &outcome);
    assert_eq!(first.removed_ms, None);
    assert_eq!(files_under(&originals).len(), 1);
    assert_eq!(read(Path::new(&first.backup_path)), original);
    assert_eq!(lab.engine.last_write(&photo).unwrap(), Some(first.clone()));
    assert!(lab.engine.restorable_batch().unwrap().is_some());
    let (_, written) = commit::read_photo(&photo).unwrap();

    // Off: the next write commits and keeps no copy.
    keep_originals(&mut lab, false);
    lab.stage(&photo, "+++later");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "old; new; later;");
    let second = backup_of_outcome(&lab, &outcome);
    assert!(
        second.removed_ms.is_some(),
        "the record says that it is removed: {second:?}"
    );
    assert_eq!(second.sha256, written, "it was made and verified all the same");
    assert!(!Path::new(&second.backup_path).exists());
    assert!(
        !Path::new(&second.backup_path).parent().unwrap().exists(),
        "the batch's folder of copies is gone with its copy"
    );
    // The copy of the first write stays, and it is all that is retained.
    assert_eq!(
        files_under(&originals),
        [(PathBuf::from(&first.backup_path), original.len() as u64)]
    );
    assert_eq!(every_copy(&lab), std::slice::from_ref(&first.id));
    assert!(lab.engine.store().open_transactions().unwrap().is_empty());
    assert!(lab.engine.recovery_items().unwrap().is_empty());
    // The latest write cannot be restored, and an older copy is not what the photo was before it.
    assert_eq!(lab.engine.last_write(&photo).unwrap(), None);
    assert_eq!(lab.engine.restorable_batch().unwrap(), None);
    let refused = lab.engine.restore_last_write(&photo).unwrap_err();
    assert_eq!(refused.message, fasttagger_core::engine::NO_COPY_OF_LAST_WRITE);
    assert!(
        lab.engine.no_copy_of_last_write(&photo).unwrap(),
        "the window says why there is no restore"
    );
    assert_eq!(lab.keywords(&photo), "old; new; later;");

    // On again: the next write keeps its copy, which restores the photo as it was before it.
    keep_originals(&mut lab, true);
    let before = read(&photo);
    lab.stage(&photo, "+++last");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(backup_of_outcome(&lab, &outcome).removed_ms, None);
    assert_eq!(files_under(&originals).len(), 2);
    assert!(!lab.engine.no_copy_of_last_write(&photo).unwrap());
    // A restore keeps its copy of what it replaced, also with the setting off.
    keep_originals(&mut lab, false);
    let report = lab.engine.restore_last_write(&photo).unwrap();
    assert_eq!(report.restored(), 1, "{:?}", report.files);
    assert_eq!(read(&photo), before);
    assert_eq!(files_under(&originals).len(), 3);
    let restore = retained(&lab).batches.remove(0);
    assert_eq!((restore.kind.as_str(), restore.copies.len()), ("restore", 1));
}

/// Settings that a version with the old default saved hold the setting as on, chosen or not
/// (SPEC.md §8.8). They read as off, the start writes nothing, and a committed write keeps no copy.
/// Once the user turns the setting on and saves, it stays on across restarts, and so does off.
#[test]
fn settings_of_an_earlier_version_read_as_off_and_a_later_choice_stays() {
    if !writes_here() {
        return;
    }
    let Scene { lab, photo, .. } = scene_in(Lab::installed());
    // The settings as such a version saved them: every value, the setting on, no key of the choice.
    let mut earlier = serde_json::to_value(lab.engine.settings()).unwrap();
    earlier["keep_originals"] = serde_json::Value::Bool(true);
    assert!(earlier.get(KEEP_ORIGINALS_CHOSEN).is_none());
    lab.engine
        .store()
        .set_settings(&[], &[("settings", earlier.clone())], "user")
        .unwrap();
    let mut lab = lab.restart();
    assert!(!lab.engine.settings().keep_originals, "read as off");
    let stored = |lab: &Lab| lab.engine.store().setting("settings").unwrap().unwrap().0;
    assert_eq!(stored(&lab), earlier, "the start writes nothing");
    lab.stage(&photo, "+++new");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert!(backup_of_outcome(&lab, &outcome).removed_ms.is_some());
    assert!(!lab.photos().join(".fasttagger").exists());

    // On, saved: on after each restart, and a write keeps its copy.
    keep_originals(&mut lab, true);
    assert_eq!(stored(&lab)[KEEP_ORIGINALS_CHOSEN], serde_json::Value::Bool(true));
    let lab = lab.restart();
    assert!(lab.engine.settings().keep_originals);
    let mut lab = lab.restart();
    assert!(lab.engine.settings().keep_originals);
    lab.stage(&photo, "+++later");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(backup_of_outcome(&lab, &outcome).removed_ms, None);
    assert_eq!(files_under(&originals_of(&lab)).len(), 1);

    // Off, saved: off after a restart.
    keep_originals(&mut lab, false);
    let lab = lab.restart();
    assert!(!lab.engine.settings().keep_originals);
}

/// A write that fails after its copy was made keeps the copy, whatever the setting says: here the
/// system refuses the replace. The next write, which commits, takes that copy over as its own
/// (SPEC.md §8.8), and keeps none: nothing is left.
#[test]
fn a_write_that_fails_after_its_copy_keeps_the_copy_with_the_setting_off() {
    if !writes_here() {
        return;
    }
    let Scene {
        mut lab,
        photo,
        original,
    } = scene();
    keep_originals(&mut lab, false);
    let originals = originals_of(&lab);
    lab.engine.set_fault(Some(Box::new(|at| {
        if at == Step::ReplaceCall {
            Err(Error::new(ErrorKind::Io, "the replace is refused by the test"))
        } else {
            Ok(())
        }
    })));
    lab.stage(&photo, "+++new");
    let outcome = write_one(&lab);
    assert!(matches!(outcome, FileOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(read(&photo), original);
    let kept = files_under(&originals);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(read(&kept[0].0), original);
    let listed = copies(&lab);
    assert!(
        listed.len() == 1 && !listed[0].removal_interrupted,
        "the copy has its record, which offers it: {listed:?}"
    );

    lab.engine.set_fault(None);
    nothing_moved_aside(&lab);
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(lab.keywords(&photo), "old; new;");
    // The setting removes the committed write's own copy alone: with no copy left, the one of the
    // failed write was that copy. Both records say that they gave it up. Where copies do not move,
    // the failed write's copy stays, as before.
    let backup = backup_of_outcome(&lab, &outcome);
    let failed = lab.engine.store().backup(&listed[0].backup_id).unwrap().unwrap();
    assert!(backup.id != failed.id && backup.batch_id != failed.batch_id);
    assert!(backup.removed_ms.is_some(), "{backup:?}");
    if !copies_move(&lab) {
        assert_eq!(
            files_under(&originals),
            kept,
            "only the copy of the failed write is there"
        );
        assert_eq!(copies(&lab), listed);
        return;
    }
    assert!(failed.removed_ms.is_some(), "{failed:?}");
    assert!(!originals.exists(), "{:?}", files_under(&originals));
    assert!(copies(&lab).is_empty());
}

/// A write with the setting off that is interrupted between its replace and the removal of its
/// copy: recovery decides as with the setting on, and nothing of the photo is lost. Until the commit
/// is recorded the copy stays, as recovery finishes the write; after that, an interrupted removal
/// leaves a copy that is offered for no restore, which the user can remove, or no copy.
#[test]
fn a_write_without_a_kept_copy_that_is_interrupted_after_its_replace_recovers_as_with_one() {
    if !writes_here() {
        return;
    }
    for step in [
        Step::Replaced,
        Step::StagingRemoved,
        Step::PhotoFlushed,
        Step::DestinationSynced,
        Step::CommittedRecorded,
        Step::RemovalRecorded,
        Step::RetainedRemoved,
    ] {
        let Scene {
            mut lab,
            photo,
            original,
        } = scene();
        keep_originals(&mut lab, false);
        lab.engine.set_fault(Some(stop_at(step)));
        lab.stage(&photo, "+++new");
        let outcome = write_one(&lab);
        lab.engine.set_fault(None);
        // FastTagger's own folder goes with the last copy in it.
        let originals = originals_of(&lab);
        let copied = if originals.exists() {
            files_under(&originals)
        } else {
            Vec::new()
        };
        if Step::ALL.contains(&step) {
            check_recovered_write(&lab, &photo, &original, step);
            assert_eq!(copied.len(), 1, "{step:?}: the copy stays");
            continue;
        }
        // The commit was recorded: the write is done.
        assert!(is_committed(&outcome), "{step:?}: {outcome:?}");
        assert_eq!(lab.keywords(&photo), "old; new;", "{step:?}");
        assert!(lab.engine.recover().unwrap().is_empty(), "{step:?}");
        assert!(lab.engine.recovery_items().unwrap().is_empty(), "{step:?}");
        assert_eq!(lab.engine.last_write(&photo).unwrap(), None, "{step:?}");
        assert!(lab.engine.no_copy_of_last_write(&photo).unwrap(), "{step:?}");
        let listed = copies(&lab);
        if step == Step::RemovalRecorded {
            assert_eq!(copied.len(), 1, "{step:?}");
            assert_eq!(read(&copied[0].0), original, "{step:?}");
            assert!(
                listed.len() == 1 && listed[0].removal_interrupted,
                "{step:?}: {listed:?}"
            );
            let report = remove(&lab, &[listed[0].backup_id.clone()]);
            assert_eq!((report.removed, report.kept.len()), (1, 0), "{step:?}: {report:?}");
        } else {
            assert!(copied.is_empty(), "{step:?}: {copied:?}");
        }
        assert!(!lab.photos().join(".fasttagger").exists(), "{step:?}");
        assert!(copies(&lab).is_empty(), "{step:?}");
    }
}

/// The path of a named stream of a file (Windows).
#[cfg(windows)]
fn stream_of(file: &Path, name: &str) -> PathBuf {
    let mut path = file.as_os_str().to_os_string();
    path.push(":");
    path.push(name);
    PathBuf::from(path)
}

/// A write made anew (SPEC.md §9.4 "Commit") on a real system: a photo that has a named stream, as a
/// downloaded photo has its Zone.Identifier, whose prepared file's stream another program reads at
/// the replace, as Microsoft Defender does on a share (opened for reading, sharing everything: its
/// trace). A Samba server
/// refuses the replace meanwhile, and the write is made anew; NTFS does not refuse it. Either way the
/// photo is written and keeps its stream.
#[cfg(windows)]
#[test]
fn a_photo_whose_prepared_files_stream_another_program_reads_at_the_replace_is_written() {
    use std::os::windows::fs::OpenOptionsExt;
    if !writes_here() {
        return;
    }
    let Scene { mut lab, photo, .. } = scene();
    let zone = stream_of(&photo, "Zone.Identifier");
    let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    if let Err(e) = std::fs::write(&zone, mark) {
        common::report(&format!(
            "RECOVERY NOT_RUN: a prepared file's stream read at the replace: no named stream here ({e})"
        ));
        return;
    }
    let folder = lab.photos();
    // The replaces, and the stream that is held from the first one's last check to the next step
    // after its call.
    type Held = Arc<Mutex<(usize, Option<std::fs::File>)>>;
    let held: Held = Arc::default();
    let holding = {
        let (held, folder) = (held.clone(), folder.clone());
        Box::new(move |at| {
            let mut held = held.lock().unwrap();
            match at {
                Step::BeforeReplace => {
                    held.0 += 1;
                    if held.0 == 1 {
                        let staging = staging_folders(&folder);
                        assert_eq!(staging.len(), 1, "{staging:?}");
                        let prepared = folder
                            .join(".fasttagger")
                            .join("staging")
                            .join(&staging[0])
                            .join(format!("prepared.{}", common::FORMAT.extension()));
                        let stream = stream_of(&prepared, "Zone.Identifier");
                        held.1 = Some(
                            std::fs::OpenOptions::new()
                                .read(true)
                                .share_mode(7)
                                .open(stream)
                                .unwrap(),
                        );
                    }
                }
                Step::ReplaceCall => {}
                _ => drop(held.1.take()),
            }
            Ok(())
        })
    };
    lab.engine.set_fault(Some(holding));
    lab.stage(&photo, "+++new");
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    let (replaces, left) = std::mem::take(&mut *held.lock().unwrap());
    assert!(left.is_none());
    assert!(replaces == 1 || replaces == 2, "{replaces}");
    assert_eq!(lab.keywords(&photo), "old; new;");
    assert_eq!(read(&zone), mark);
    common::report(&format!(
        "RECOVERY RUN: a prepared file's stream read at the replace: {}",
        if replaces == 2 {
            "the replace was refused while it was read, the write was made anew, and the photo was written"
        } else {
            "NOT refused here (another handle on a named stream does not keep this system from the replace); the photo was written"
        }
    ));
}
