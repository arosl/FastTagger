//! File operations on photos (FPT's file operations, SPEC.md §3.2): rename, copy, move and trash.
//! Nothing is ever overwritten, and what FastTagger keeps of a photo (staged edits, retained
//! originals, the journal) follows it or is the reason for a refusal, also when the operation is
//! interrupted.

mod common;
#[path = "common/real_trash.rs"]
mod real_trash;

use common::{Lab, LabDir, iptc, long_ago, modified, other_place_for_photos, report, set_modified, xmp};
use fasttagger_core::Error;
use fasttagger_core::commit::{FileOutcome, Step};
use fasttagger_core::engine::{Fault, RestoreReport};
use fasttagger_core::files::{FileDone, FileOperation, FilesReport};
use fasttagger_core::model::{ConflictCode, Reason, RefusalCode};
use fasttagger_core::store::MoveState;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Whether a test that writes, renames, moves or copies photos can run in the place for photos. Where a volume
/// has no rename that overwrites nothing (macOS exFAT through FSKit), its folder check refuses the writes and the
/// system refuses the renames and moves; the test is reported `NOT_RUN` instead ([`common::writes_here`],
/// [`common::moves_here`]).
fn files_here() -> bool {
    common::moves_here("FILES") && common::writes_here("FILES")
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| unreachable!("{}: {e}", path.display()))
}

fn run(lab: &Lab, operation: &FileOperation) -> FilesReport {
    lab.engine
        .file_operation(operation, &AtomicBool::new(false), &mut |_| {})
        .expect("the operation runs")
}

/// The outcome of an operation on one photo.
fn one(lab: &Lab, operation: &FileOperation) -> FileDone {
    let mut done = run(lab, operation);
    assert_eq!(done.files.len(), 1, "{done:?}");
    done.files.remove(0).1
}

fn rename(photo: &Path, stem: &str) -> FileOperation {
    FileOperation::Rename {
        photo: photo.to_path_buf(),
        stem: stem.to_string(),
    }
}

fn move_to(photo: &Path, folder: &Path) -> FileOperation {
    FileOperation::Move {
        photos: vec![photo.to_path_buf()],
        folder: folder.to_path_buf(),
    }
}

fn copy_to(photo: &Path, folder: &Path) -> FileOperation {
    FileOperation::Copy {
        photos: vec![photo.to_path_buf()],
        folder: folder.to_path_buf(),
    }
}

fn trash(photo: &Path) -> FileOperation {
    FileOperation::Trash {
        photos: vec![photo.to_path_buf()],
    }
}

fn at(done: &FileDone) -> PathBuf {
    match done {
        FileDone::At { path, note } if note.is_empty() => PathBuf::from(path),
        other => unreachable!("not done: {other:?}"),
    }
}

fn refusal(done: &FileDone) -> RefusalCode {
    match done {
        FileDone::NotDone {
            why: Reason::Refused(refusal),
        } => refusal.code,
        other => unreachable!("no refusal: {other:?}"),
    }
}

fn conflict(done: &FileDone) -> ConflictCode {
    match done {
        FileDone::NotDone {
            why: Reason::Conflict(conflict),
        } => conflict.code,
        other => unreachable!("no conflict: {other:?}"),
    }
}

fn stop_at(step: Step) -> Fault {
    Box::new(move |at| match at == step {
        true => Err(Error::internal(format!("stopped at {step:?} by the test"))),
        false => Ok(()),
    })
}

fn write_one(lab: &Lab) -> FileOutcome {
    let mut written = lab.write();
    assert_eq!(written.files.len(), 1, "{written:?}");
    written.files.remove(0).1
}

fn committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

/// What FastTagger made in a folder: whether its own folder is there.
fn has_work_folder(folder: &Path) -> bool {
    folder.join(".fasttagger").exists()
}

/// A folder next to the photos' one, on the same file system.
fn another_folder(lab: &Lab) -> PathBuf {
    let folder = lab.dir.beside().join("other");
    std::fs::create_dir_all(&folder).expect("the other folder");
    folder
}

/// A folder on another file system than the photos. `None` where this machine has none that a test may
/// use: the case is then in the log as `NOT_RUN`. It is removed as a lab's folders are, also where a
/// folder lists an accented name in another form than the one that removes it (macOS's exFAT).
fn another_disk(lab: &Lab, what: &str) -> Option<LabDir> {
    // A run whose photos are on a volume of their own has the data on the disk of the machine.
    let volume = |path: &Path| {
        fasttagger_core::fsops::identity(path)
            .ok()
            .flatten()
            .map(|id| id.volume)
    };
    let here = volume(&lab.photos());
    // The folders that the run is told about (a disk image on the Mac, the second volume of the VM)
    // come first, as in recovery.rs; then memory on Linux and the lab's own folder.
    let told = std::env::var_os("FASTTAGGER_TEST_OTHER_VOLUMES").filter(|folders| !folders.is_empty());
    let mut places: Vec<PathBuf> = told
        .map(|told| std::env::split_paths(&told).collect())
        .unwrap_or_default();
    places.push(PathBuf::from("/dev/shm"));
    places.push(lab.dir.path().to_path_buf());
    for place in &places {
        if volume(place).is_some_and(|there| Some(there) != here)
            && let Ok(folder) = tempfile::tempdir_in(place)
        {
            return Some(LabDir::from(folder));
        }
    }
    report(&format!("OTHER DISK NOT_RUN: {what}"));
    None
}

/// A photo that was written once ("first") and has another edit staged ("second"): everything that
/// FastTagger can keep of one.
struct Kept {
    lab: Lab,
    photo: PathBuf,
    original: Vec<u8>,
    written: Vec<u8>,
}

fn kept() -> Kept {
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    set_modified(&photo, long_ago());
    let original = read(&photo);
    lab.stage(&photo, "+++first");
    assert!(committed(&write_one(&lab)));
    let written = read(&photo);
    lab.stage(&photo, "+++second");
    Kept {
        lab,
        photo,
        original,
        written,
    }
}

fn restore(lab: &Lab, photo: &Path) -> RestoreReport {
    lab.engine.restore_last_write(photo).expect("the restore runs")
}

/// The photo is at `photo` with everything that FastTagger keeps of it: the staged edit is written
/// there, and both versions before are restored there, one after the other.
fn everything_is_at(lab: &Lab, photo: &Path, original: &[u8], written: &[u8]) {
    assert_eq!(read(photo), written);
    let pending = lab.engine.pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(Path::new(&pending[0].path), photo);
    assert_eq!(lab.engine.view(photo).unwrap().text("keywords"), "old; first;");
    let review = lab.engine.review().unwrap();
    assert_eq!(review.impact.will_change, 1, "{:?}", review.plans);
    let outcome = write_one(lab);
    assert!(committed(&outcome), "{outcome:?}");
    assert_eq!(lab.engine.view(photo).unwrap().text("keywords"), "old; first; second;");
    let listed = lab.engine.retained(photo.parent().unwrap()).unwrap();
    let copies: Vec<_> = listed.batches.iter().flat_map(|batch| &batch.copies).collect();
    assert_eq!(copies.len(), 2, "{listed:?}");
    assert!(copies.iter().all(|copy| Path::new(&copy.photo) == photo));
    assert!(listed.unrecorded.is_empty(), "{listed:?}");
    assert_eq!(restore(lab, photo).restored(), 1);
    assert_eq!(read(photo), written);
    assert_eq!(restore(lab, photo).restored(), 1);
    assert_eq!(read(photo), original);
    assert!(lab.engine.recovery_items().unwrap().is_empty());
}

/// The views of a photo (FPT's view counts, SPEC.md §3.2) go with it when it is renamed or moved,
/// and a copy has none.
#[test]
fn a_renamed_or_moved_photo_takes_its_view_count_along_and_a_copy_has_none() {
    if !files_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["dog"])]);
    let text = |path: &Path| path.to_string_lossy().into_owned();
    // An earlier photo of the new name was viewed: that count is not the renamed photo's.
    let earlier = photo.with_file_name("b.jpg");
    lab.engine
        .count_views(&[text(&photo), text(&photo), text(&earlier)])
        .unwrap();
    let views = || {
        fasttagger_core::store::Store::open(&lab.data_dir())
            .unwrap()
            .views()
            .unwrap()
    };
    let renamed = at(&one(&lab, &rename(&photo, "b")));
    assert_eq!(renamed, earlier);
    assert_eq!(views().get(&text(&renamed)), Some(&2), "{:?} {renamed:?}", views());
    assert_eq!(views().get(&text(&photo)), None);
    let other = another_folder(&lab);
    let copy = at(&one(&lab, &copy_to(&renamed, &other)));
    assert_eq!(views().get(&text(&copy)), None, "a copy was never viewed");
    std::fs::remove_file(&copy).unwrap();
    let moved = at(&one(&lab, &move_to(&renamed, &other)));
    assert_eq!(views().len(), 1);
    assert_eq!(views().get(&text(&moved)), Some(&2));
}

#[test]
fn a_renamed_photo_takes_its_pending_changes_and_originals_along() {
    if !files_here() {
        return;
    }
    let Kept {
        lab,
        photo,
        original,
        written,
    } = kept();
    let time = modified(&photo);
    let renamed = at(&one(&lab, &rename(&photo, "beach 1")));
    assert_eq!(renamed, photo.with_file_name("beach 1.jpg"));
    assert!(!photo.exists());
    assert_eq!(modified(&renamed), time, "a rename changes nothing of the file");
    assert!(lab.engine.last_write(&photo).unwrap().is_none());
    // A restart finds nothing to settle.
    let lab = lab.restart();
    assert!(lab.engine.recover_moves().unwrap().is_empty());
    assert!(lab.engine.recover().unwrap().is_empty());
    everything_is_at(&lab, &renamed, &original, &written);
}

#[test]
fn a_moved_photo_takes_its_originals_into_the_new_folder() {
    if !files_here() {
        return;
    }
    let Kept {
        lab,
        photo,
        original,
        written,
    } = kept();
    let folder = another_folder(&lab);
    let moved = at(&one(&lab, &move_to(&photo, &folder)));
    assert_eq!(moved, folder.join("a.jpg"));
    assert!(!photo.exists() && !has_work_folder(&lab.photos()));
    // Nothing of it needs the old folder any more.
    let old = lab.photos();
    std::fs::remove_dir(&old).expect("the old folder is empty");
    let folders = lab.engine.retained_folders(&[]).unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(Path::new(&folders[0].folder), folder);
    everything_is_at(&lab, &moved, &original, &written);
}

#[test]
fn a_photo_is_moved_to_another_disk_with_every_attribute_or_not_at_all() {
    if !files_here() {
        return;
    }
    let Kept {
        lab,
        photo,
        original,
        written,
    } = kept();
    let Some(disk) = another_disk(&lab, "a move to another disk") else {
        return;
    };
    set_modified(&photo, long_ago());
    let done = one(&lab, &move_to(&photo, disk.path()));
    if let FileDone::NotDone { why } = &done {
        // A file system that cannot keep what this one has of a photo.
        report(&format!("OTHER DISK NOT_RUN: moving there is refused here: {why}"));
        assert_eq!(read(&photo), written);
        assert_eq!(
            std::fs::read_dir(disk.path()).unwrap().count(),
            0,
            "nothing is left there"
        );
        return;
    }
    let moved = at(&done);
    assert_eq!(moved, disk.path().join("a.jpg"));
    assert!(!photo.exists() && !has_work_folder(&lab.photos()));
    assert_eq!(modified(&moved), long_ago());
    let folder = lab.engine.retained(disk.path()).unwrap();
    assert_eq!(folder.batches.len(), 1, "the original came along: {folder:?}");
    everything_is_at(&lab, &moved, &original, &written);
}

/// The same for a photo that was never written, which is the one that a file system without access lists
/// and a share can give away.
#[test]
fn an_unwritten_photo_goes_to_another_disk_or_stays() {
    let lab = Lab::new();
    let Some(disk) = another_disk(&lab, "a move of an unwritten photo to another disk") else {
        return;
    };
    let photo = lab.photo("a.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    set_modified(&photo, long_ago());
    let original = read(&photo);
    lab.stage(&photo, "+++new");
    let done = one(&lab, &move_to(&photo, disk.path()));
    let place = match &done {
        FileDone::NotDone { why } => {
            report(&format!("OTHER DISK: an unwritten photo stays here: {why}"));
            assert_eq!(std::fs::read_dir(disk.path()).unwrap().count(), 0);
            photo.clone()
        }
        done => {
            report("OTHER DISK: an unwritten photo was moved");
            let moved = at(done);
            assert!(!photo.exists() && !has_work_folder(disk.path()));
            assert_eq!(modified(&moved), long_ago());
            moved
        }
    };
    assert_eq!(read(&place), original);
    assert!(lab.engine.store().open_moves().unwrap().is_empty());
    assert_eq!(Path::new(&lab.engine.pending().unwrap()[0].path), place);
    assert!(committed(&write_one(&lab)));
    assert_eq!(lab.engine.view(&place).unwrap().text("keywords"), "old; new;");
}

#[test]
fn a_photo_that_changes_while_it_is_copied_to_another_disk_stays() {
    if !files_here() {
        return;
    }
    let Kept { mut lab, photo, .. } = kept();
    let Some(disk) = another_disk(&lab, "a photo that changes while it is moved to another disk") else {
        return;
    };
    let changing = photo.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::MoveCopied {
            std::fs::write(&changing, b"saved by another program").unwrap();
        }
        Ok(())
    })));
    let done = one(&lab, &move_to(&photo, disk.path()));
    if matches!(
        &done,
        FileDone::NotDone {
            why: Reason::Refused(_)
        }
    ) {
        report("OTHER DISK NOT_RUN: moving there is refused here");
        return;
    }
    assert_eq!(conflict(&done), ConflictCode::SourceChanged);
    assert_eq!(read(&photo), b"saved by another program");
    assert!(disk.path().join("a.jpg").exists(), "the copy is complete and stays");
    let pending = lab.engine.pending().unwrap();
    assert_eq!(Path::new(&pending[0].path), photo);
    assert!(lab.engine.last_write(&photo).unwrap().is_some());
}

/// Interrupted at every step, as a crash there, and started again: what is on disk decides, and the
/// records say where the photo is.
#[test]
fn an_interrupted_rename_or_move_is_settled_from_what_is_on_disk() {
    if !files_here() {
        return;
    }
    for step in Step::MOVE {
        for to_folder in [false, true] {
            if step == Step::MoveCopied {
                continue;
            }
            let case = format!("{step:?}, to another folder: {to_folder}");
            let Kept {
                mut lab,
                photo,
                original,
                written,
            } = kept();
            let folder = another_folder(&lab);
            let (operation, to) = match to_folder {
                true => (move_to(&photo, &folder), folder.join("a.jpg")),
                false => (rename(&photo, "b"), photo.with_file_name("b.jpg")),
            };
            lab.engine.set_fault(Some(stop_at(step)));
            let done = one(&lab, &operation);
            assert!(matches!(done, FileDone::Interrupted { .. }), "{case}: {done:?}");
            let there = step != Step::MoveRecorded;
            assert_eq!((photo.exists(), to.exists()), (!there, there), "{case}");
            // Nothing else is done with it before it is settled.
            lab.engine.set_fault(None);
            let place = if there { &to } else { &photo };
            let again = one(&lab, &rename(place, "c"));
            assert_eq!(refusal(&again), RefusalCode::NeededForRecovery, "{case}");
            assert_eq!(
                refusal(&one(&lab, &trash(place))),
                RefusalCode::NeededForRecovery,
                "{case}"
            );

            let lab = lab.restart();
            let settled = lab.engine.recover_moves().unwrap();
            assert_eq!(settled.len(), 1, "{case}");
            let state = if there { MoveState::Done } else { MoveState::Failed };
            assert_eq!(settled[0].state, state, "{case}: {settled:?}");
            assert!(lab.engine.recover_moves().unwrap().is_empty(), "{case}");
            everything_is_at(&lab, place, &original, &written);
        }
    }
}

#[test]
fn an_interrupted_move_to_another_disk_is_settled_from_what_is_on_disk() {
    if !files_here() {
        return;
    }
    for step in Step::MOVE {
        let Kept {
            mut lab,
            photo,
            original,
            written,
        } = kept();
        let Some(disk) = another_disk(&lab, "an interrupted move to another disk") else {
            return;
        };
        lab.engine.set_fault(Some(stop_at(step)));
        let done = one(&lab, &move_to(&photo, disk.path()));
        if !matches!(done, FileDone::Interrupted { .. }) {
            report(&format!(
                "OTHER DISK NOT_RUN: an interruption at {step:?}; moving there is refused here"
            ));
            continue;
        }
        let to = disk.path().join("a.jpg");
        let copied = step != Step::MoveRecorded;
        let gone = matches!(step, Step::MoveDone | Step::MoveRecordsDone);
        assert_eq!((photo.exists(), to.exists()), (!gone, copied), "{step:?}");
        let lab = lab.restart();
        let settled = lab.engine.recover_moves().unwrap();
        assert_eq!(settled.len(), 1);
        let place = if gone { &to } else { &photo };
        let state = if gone { MoveState::Done } else { MoveState::Failed };
        assert_eq!(settled[0].state, state, "{step:?}: {settled:?}");
        if copied && !gone {
            assert!(settled[0].detail.contains("copy"), "{settled:?}");
            assert_eq!(read(&to), written, "the copy is whole, and no start removes it");
        }
        everything_is_at(&lab, place, &original, &written);
    }
}

/// A power cut that takes the rename back although the records were kept: the photo is in its old
/// place again, and they follow it there.
#[test]
fn a_rename_that_a_power_cut_took_back_is_taken_back_in_the_records() {
    if !files_here() {
        return;
    }
    for to_folder in [false, true] {
        let Kept {
            mut lab,
            photo,
            original,
            written,
        } = kept();
        let folder = another_folder(&lab);
        let (operation, to) = match to_folder {
            true => (move_to(&photo, &folder), folder.join("a.jpg")),
            false => (rename(&photo, "b"), photo.with_file_name("b.jpg")),
        };
        lab.engine.set_fault(Some(stop_at(Step::MoveRecordsDone)));
        assert!(matches!(one(&lab, &operation), FileDone::Interrupted { .. }));
        assert_eq!(Path::new(&lab.engine.pending().unwrap()[0].path), to);
        std::fs::rename(&to, &photo).unwrap();
        let lab = lab.restart();
        let settled = lab.engine.recover_moves().unwrap();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].state, MoveState::Failed, "{settled:?}");
        everything_is_at(&lab, &photo, &original, &written);
    }
}

#[test]
fn nothing_is_ever_overwritten() {
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let other = lab.photo("b.jpg", vec![xmp(&["b"])]);
    let folder = another_folder(&lab);
    let elsewhere = folder.join("a.jpg");
    std::fs::write(&elsewhere, b"another file").unwrap();
    let (before, taken) = (read(&photo), read(&other));

    assert_eq!(refusal(&one(&lab, &rename(&photo, "b"))), RefusalCode::NameTaken);
    assert_eq!(refusal(&one(&lab, &rename(&photo, "a"))), RefusalCode::NameTaken);
    assert_eq!(refusal(&one(&lab, &move_to(&photo, &folder))), RefusalCode::NameTaken);
    assert_eq!(refusal(&one(&lab, &copy_to(&photo, &folder))), RefusalCode::NameTaken);
    assert_eq!(
        refusal(&one(&lab, &copy_to(&photo, &lab.photos()))),
        RefusalCode::NameTaken
    );
    assert_eq!(
        refusal(&one(&lab, &move_to(&photo, &lab.photos()))),
        RefusalCode::NameTaken
    );
    assert_eq!((read(&photo), read(&other)), (before.clone(), taken));
    assert_eq!(read(&elsewhere), b"another file");
    assert!(!has_work_folder(&folder));
}

/// A file that another program makes between the look at the place and the rename.
#[test]
fn a_file_that_appears_in_the_last_moment_is_not_overwritten() {
    if !files_here() {
        return;
    }
    let Kept {
        mut lab,
        photo,
        original,
        written,
    } = kept();
    let to = photo.with_file_name("b.jpg");
    let appearing = to.clone();
    lab.engine.set_fault(Some(Box::new(move |step| {
        if step == Step::MoveRecorded {
            std::fs::write(&appearing, b"just made").unwrap();
        }
        Ok(())
    })));
    assert_eq!(refusal(&one(&lab, &rename(&photo, "b"))), RefusalCode::NameTaken);
    assert_eq!(read(&to), b"just made");
    lab.engine.set_fault(None);
    let lab = lab.restart();
    assert!(lab.engine.recover_moves().unwrap().is_empty(), "it is at its end");
    everything_is_at(&lab, &photo, &original, &written);
}

#[test]
fn what_cannot_follow_a_photo_refuses_the_move() {
    if !files_here() {
        return;
    }
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let unchanged = |lab: &Lab, case: &str| {
        assert!(photo.exists(), "{case}");
        assert!(lab.engine.store().open_moves().unwrap().is_empty(), "{case}");
    };

    // A sidecar of the photo, or one that its new name would give it.
    let sidecar = photo.with_file_name("A.XMP");
    std::fs::write(&sidecar, b"<x/>").unwrap();
    assert_eq!(
        refusal(&one(&lab, &rename(&photo, "b"))),
        RefusalCode::AssociatedSidecar
    );
    assert_eq!(
        refusal(&one(&lab, &move_to(&photo, &folder))),
        RefusalCode::AssociatedSidecar
    );
    std::fs::remove_file(&sidecar).unwrap();
    let foreign = folder.join("a.jpg.xmp");
    std::fs::write(&foreign, b"<x/>").unwrap();
    assert_eq!(
        refusal(&one(&lab, &move_to(&photo, &folder))),
        RefusalCode::AssociatedSidecar
    );
    assert_eq!(
        refusal(&one(&lab, &copy_to(&photo, &folder))),
        RefusalCode::AssociatedSidecar
    );
    assert!(read(&foreign) == b"<x/>" && !folder.join("a.jpg").exists());
    std::fs::remove_file(&foreign).unwrap();
    unchanged(&lab, "a sidecar");

    // A photo of the new name is gone, and FastTagger still keeps something of it.
    let gone = lab.photo("gone.jpg", vec![xmp(&["x"])]);
    lab.stage(&gone, "+++y");
    std::fs::remove_file(&gone).unwrap();
    assert_eq!(refusal(&one(&lab, &rename(&photo, "gone"))), RefusalCode::NameTaken);
    let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
    lab.engine.discard(&ids).unwrap();
    let written = lab.photo("written.jpg", vec![xmp(&["x"])]);
    lab.stage(&written, "+++y");
    assert!(committed(&write_one(&lab)));
    std::fs::remove_file(&written).unwrap();
    // Where a Windows replace left the version before, that is the reason that comes first.
    let left_aside = lab.engine.inventory(&lab.photos()).unwrap().api_backups.len();
    let reason = match left_aside {
        0 => RefusalCode::NameTaken,
        _ => RefusalCode::NeededForRecovery,
    };
    assert_eq!(refusal(&one(&lab, &rename(&photo, "written"))), reason);
    unchanged(&lab, "records of another photo");

    // Another FastTagger works on the photo, or on one of the new name.
    let held = lab.hold_lock(&photo);
    for operation in [rename(&photo, "b"), move_to(&photo, &folder), trash(&photo)] {
        assert_eq!(conflict(&one(&lab, &operation)), ConflictCode::WriterActive);
    }
    drop(held);
    let held = lab.hold_lock(&photo.with_file_name("b.jpg"));
    assert_eq!(conflict(&one(&lab, &rename(&photo, "b"))), ConflictCode::WriterActive);
    drop(held);
    unchanged(&lab, "another writer");

    // No photo, a name that is none, a folder that is none.
    let missing = lab.photos().join("missing.jpg");
    for operation in [rename(&missing, "b"), copy_to(&missing, &folder), trash(&missing)] {
        assert_eq!(conflict(&one(&lab, &operation)), ConflictCode::SourceMissing);
    }
    assert_eq!(refusal(&one(&lab, &rename(&photo, "a/b"))), RefusalCode::InvalidName);
    let own = lab.photos().join(".fasttagger").join("originals");
    let a_file = lab.photo("file.jpg", Vec::new());
    for target in [
        own,
        a_file,
        lab.photos().join("no such folder"),
        PathBuf::from("relative"),
    ] {
        for operation in [move_to(&photo, &target), copy_to(&photo, &target)] {
            let refused = lab
                .engine
                .file_operation(&operation, &AtomicBool::new(false), &mut |_| {});
            assert!(refused.is_err(), "{}", target.display());
        }
    }
    unchanged(&lab, "nothing");
}

#[test]
fn links_stay_where_they_are() {
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let second = lab.photos().join("second.jpg");
    if let Some(reported) = common::reports_second_names("FILES", "a photo with a second name is not renamed or moved")
    {
        std::fs::hard_link(&photo, &second).unwrap();
        if reported {
            assert_eq!(refusal(&one(&lab, &rename(&photo, "b"))), RefusalCode::NotAPlainFile);
            assert_eq!(
                refusal(&one(&lab, &move_to(&second, &folder))),
                RefusalCode::NotAPlainFile
            );
            std::fs::remove_file(&second).unwrap();
        } else {
            // A Samba share seen from Windows: the second name cannot be seen, and the
            // rename and the move go on (SPEC.md §4.3). Each moves only its own
            // name; the other name still holds the photo.
            report(
                "FILES NOT_RUN: a photo with a second name is not renamed or moved: the file system does not report a file's second name here (SPEC.md §4.3)",
            );
            let bytes = read(&photo);
            let renamed = at(&one(&lab, &rename(&photo, "b")));
            assert_eq!(renamed, photo.with_file_name("b.jpg"));
            assert!(!photo.exists());
            assert!(read(&renamed) == bytes && read(&second) == bytes, "after the rename");
            let moved = at(&one(&lab, &move_to(&second, &folder)));
            assert_eq!(moved, folder.join("second.jpg"));
            assert!(!second.exists());
            assert!(read(&moved) == bytes && read(&renamed) == bytes, "after the move");
            std::fs::remove_file(&moved).unwrap();
            // The symbolic link below points at the photo under its first name.
            assert_eq!(at(&one(&lab, &rename(&renamed, "a"))), photo);
        }
    }
    let link = lab.photos().join("link.jpg");
    if common::symlink_file(&photo, &link).is_ok() {
        for operation in [
            rename(&link, "b"),
            move_to(&link, &folder),
            copy_to(&link, &folder),
            trash(&link),
        ] {
            assert_eq!(refusal(&one(&lab, &operation)), RefusalCode::NotAPlainFile);
        }
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    }
    assert!(photo.exists());
}

#[test]
fn a_photo_with_an_unsettled_transaction_stays() {
    if !files_here() {
        return;
    }
    for step in [Step::Recorded, Step::BeforeReplace, Step::Replaced] {
        let mut lab = Lab::new();
        let folder = another_folder(&lab);
        let photo = lab.photo("a.jpg", vec![xmp(&["old"])]);
        lab.stage(&photo, "+++new");
        lab.engine.set_fault(Some(stop_at(step)));
        assert!(matches!(write_one(&lab), FileOutcome::NeedsRecovery { .. }));
        lab.engine.set_fault(None);
        for operation in [rename(&photo, "b"), move_to(&photo, &folder), trash(&photo)] {
            assert_eq!(
                refusal(&one(&lab, &operation)),
                RefusalCode::NeededForRecovery,
                "{step:?}"
            );
        }
        // Another photo does not get the name of one that waits, also where that one is gone.
        let other = lab.photo("other.jpg", vec![xmp(&["x"])]);
        let away = lab.photos().join("away.tmp");
        std::fs::rename(&photo, &away).unwrap();
        for operation in [rename(&other, "a"), copy_to(&folder.join("a.jpg"), &lab.photos())] {
            if let FileOperation::Copy { photos, .. } = &operation {
                std::fs::write(&photos[0], read(&other)).unwrap();
            }
            assert_eq!(
                refusal(&one(&lab, &operation)),
                RefusalCode::NeededForRecovery,
                "{step:?}"
            );
        }
        assert!(other.exists() && !photo.exists());
        std::fs::rename(&away, &photo).unwrap();
        std::fs::remove_file(folder.join("a.jpg")).unwrap();
        let lab = lab.restart();
        lab.engine.recover().unwrap();
        assert_eq!(at(&one(&lab, &rename(&photo, "b"))), photo.with_file_name("b.jpg"));
    }
}

/// The copy that a Windows replace kept next to the photo names its photo (SPEC.md §9.4): it gets the
/// new name too, so that nobody takes the old name for a photo that was lost.
#[test]
fn what_a_replace_kept_next_to_a_photo_follows_it() {
    if !files_here() {
        return;
    }
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let id = "0123456789abcdef0123456789abcdef";
    let aside = lab.photos().join(format!("a.jpg.fasttagger-api-{id}"));
    std::fs::write(&aside, b"the version before").unwrap();

    let renamed = at(&one(&lab, &rename(&photo, "b")));
    let follows = lab.photos().join(format!("b.jpg.fasttagger-api-{id}"));
    assert!(!aside.exists());
    assert_eq!(read(&follows), b"the version before");
    let moved = at(&one(&lab, &move_to(&renamed, &folder)));
    let follows_again = folder.join(format!("b.jpg.fasttagger-api-{id}"));
    assert_eq!(read(&follows_again), b"the version before");
    assert!(!follows.exists());
    for place in [lab.photos(), folder] {
        let found = lab.engine.inventory(&place).unwrap().api_backups;
        assert!(found.iter().all(|found| found.destination_exists), "{found:?}");
    }
    // A photo is not deleted away from it, and no other photo gets the name of one that only has
    // such a copy.
    assert_eq!(refusal(&one(&lab, &trash(&moved))), RefusalCode::NeededForRecovery);
    std::fs::remove_file(&moved).unwrap();
    let other = lab.photo("other.jpg", vec![xmp(&["x"])]);
    let there = at(&one(&lab, &move_to(&other, moved.parent().unwrap())));
    assert_eq!(
        refusal(&one(&lab, &rename(&there, "b"))),
        RefusalCode::NeededForRecovery
    );
}

#[test]
fn a_copy_is_the_photo_as_it_is_on_disk_and_nothing_follows_it() {
    if !files_here() {
        return;
    }
    let Kept {
        lab,
        photo,
        original,
        written,
    } = kept();
    let folder = another_folder(&lab);
    let copy = at(&one(&lab, &copy_to(&photo, &folder)));
    assert_eq!(copy, folder.join("a.jpg"));
    assert_eq!(read(&copy), written);
    assert!(!has_work_folder(&folder), "nothing of FastTagger is left there");
    assert_eq!(lab.engine.view(&copy).unwrap().text("keywords"), "old; first;");
    assert!(lab.engine.last_write(&copy).unwrap().is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&copy), mode(&photo));
    }
    everything_is_at(&lab, &photo, &original, &written);
}

#[cfg(unix)]
#[test]
fn a_copy_of_a_private_photo_is_private() {
    if !files_here() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    std::fs::set_permissions(&photo, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    if mode(&photo) != 0o600 {
        report("PERMISSIONS NOT_RUN: this file system has none");
        return;
    }
    assert_eq!(mode(&at(&one(&lab, &copy_to(&photo, &folder)))), 0o600);
}

#[test]
fn a_photo_that_changes_while_it_is_copied_gives_no_copy() {
    if !files_here() {
        return;
    }
    // The folder check is the first thing that the copy does in the other folder: the photo is
    // saved by another program right after it was looked at.
    let mut lab = Lab::new();
    let folder = another_folder(&lab);
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let changing = photo.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    lab.engine.set_fault(Some(Box::new(move |step| {
        if matches!(step, Step::FolderCall(_)) && !done.swap(true, Ordering::SeqCst) {
            std::fs::write(&changing, b"saved by another program").unwrap();
        }
        Ok(())
    })));
    assert_eq!(
        conflict(&one(&lab, &copy_to(&photo, &folder))),
        ConflictCode::SourceChanged
    );
    assert!(!folder.join("a.jpg").exists() && !has_work_folder(&folder));
}

#[test]
fn a_folder_that_does_not_pass_its_check_gets_no_copy_and_no_original() {
    if !files_here() {
        return;
    }
    let Kept {
        mut lab,
        photo,
        original,
        written,
    } = kept();
    let folder = another_folder(&lab);
    lab.engine.set_fault(Some(Box::new(|step| match step {
        Step::FolderCall(_) => Err(Error::internal("refused by the test")),
        _ => Ok(()),
    })));
    assert_eq!(refusal(&one(&lab, &copy_to(&photo, &folder))), RefusalCode::FolderCheck);
    assert_eq!(refusal(&one(&lab, &move_to(&photo, &folder))), RefusalCode::FolderCheck);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    // A rename needs nothing but the rename.
    let renamed = at(&one(&lab, &rename(&photo, "b")));
    lab.engine.set_fault(None);
    everything_is_at(&lab, &renamed, &original, &written);
}

/// The records of a photo may name its folder by another way that leads to it.
#[cfg(unix)]
#[test]
fn records_that_name_the_photo_by_another_way_follow_too() {
    if !files_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["old"]), iptc(&["old"])]);
    let way = lab.dir.beside().join("way");
    // FAT32 and exFAT have no symbolic links.
    let linked = std::os::unix::fs::symlink(lab.photos(), &way).map_err(|e| e.to_string());
    if !common::made_here("FILES", "records that name the photo by a symbolic link", linked) {
        return;
    }
    let by_way = way.join("a.jpg");
    let original = read(&photo);
    lab.stage(&by_way, "+++first");
    assert!(committed(&write_one(&lab)));
    lab.stage(&by_way, "+++second");
    assert_eq!(Path::new(&lab.engine.pending().unwrap()[0].path), by_way);
    let renamed = at(&one(&lab, &rename(&photo, "b")));
    let pending = lab.engine.pending().unwrap();
    assert_eq!(Path::new(&pending[0].path), renamed);
    assert!(committed(&write_one(&lab)));
    assert_eq!(restore(&lab, &renamed).restored(), 1);
    assert_eq!(restore(&lab, &renamed).restored(), 1);
    assert_eq!(read(&renamed), original);
}

/// Where the trash of a test is: a folder of its own on every platform, next to its photos. A test
/// never puts a photo into the user's trash, except where it says so (the recycle bin below).
fn with_own_trash(lab: &mut Lab) -> PathBuf {
    let trash = lab.dir.beside().join("Trash");
    lab.engine.set_home_trash(Some(trash.clone()));
    trash
}

#[test]
fn a_deleted_photo_is_in_the_trash_and_its_originals_stay() {
    if !files_here() {
        return;
    }
    let mut lab = Lab::new();
    let bin = with_own_trash(&mut lab);
    let photo = lab.photo("a b%é.jpg", vec![xmp(&["old"])]);
    let original = read(&photo);
    lab.stage(&photo, "+++new");
    // Not while there is something to write for it.
    assert_eq!(refusal(&one(&lab, &trash(&photo))), RefusalCode::PendingChanges);
    assert!(committed(&write_one(&lab)));
    let written = read(&photo);
    let contents = [written.clone(), original.clone()];
    let in_real_trash = real_trash::holding(&lab.photos(), &contents);
    let done = one(&lab, &trash(&photo));
    if refusal_or_none(&done) == Some(RefusalCode::NeededForRecovery) {
        report("TRASH NOT_RUN: the replace left a copy here that is not removed");
        assert_eq!(read(&photo), written);
        return;
    }
    assert_eq!(done, FileDone::InTrash);
    assert!(!photo.exists());
    let retained = lab.engine.retained(&lab.photos()).unwrap();
    let copies: Vec<_> = retained.batches.iter().flat_map(|batch| &batch.copies).collect();
    assert!(copies.len() == 1 && copies[0].photo_missing, "{retained:?}");
    assert_eq!(read(&bin.join("files").join("a b%é.jpg")), written);
    let note = String::from_utf8(read(&bin.join("info").join("a b%é.jpg.trashinfo"))).unwrap();
    let mut lines = note.lines();
    assert_eq!(lines.next(), Some("[Trash Info]"));
    let path = lines.next().unwrap().strip_prefix("Path=").unwrap();
    let separator = if cfg!(windows) { "%5C" } else { "/" };
    assert!(path.ends_with(&format!("{separator}a%20b%25%C3%A9.jpg")), "{path}");
    if cfg!(unix) {
        let folder = std::fs::canonicalize(lab.photos()).unwrap();
        assert!(
            path.starts_with(folder.to_str().unwrap().split(' ').next().unwrap()),
            "{path}"
        );
    }
    let date = lines.next().unwrap().strip_prefix("DeletionDate=").unwrap();
    assert!(date.len() == 19 && date.starts_with("20"), "{date}");
    // A second one of the name gets another name there.
    std::fs::write(&photo, &original).unwrap();
    assert_eq!(one(&lab, &trash(&photo)), FileDone::InTrash);
    assert_eq!(read(&bin.join("files").join("a b%é.2.jpg")), original);
    assert!(bin.join("info").join("a b%é.2.jpg.trashinfo").exists());
    // None of them went into the user's trash.
    real_trash::assert_untouched(&lab.photos(), &contents, in_real_trash);
    // Put back by hand, it is the photo that it was, with its original.
    std::fs::rename(bin.join("files").join("a b%é.jpg"), &photo).unwrap();
    assert_eq!(restore(&lab, &photo).restored(), 1);
    assert_eq!(read(&photo), original);
}

/// The trash of a test on another disk than the photo does not take it, and the photo stays: it is
/// neither copied there nor put into the system's trash instead.
#[test]
fn a_trash_on_another_disk_does_not_take_the_photo() {
    let mut lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let before = read(&photo);
    let Some(disk) = another_disk(&lab, "a test's trash on another disk") else {
        return;
    };
    let contents = [before.clone()];
    let in_real_trash = real_trash::holding(&lab.photos(), &contents);
    lab.engine.set_home_trash(Some(disk.path().join("Trash")));
    assert_eq!(refusal(&one(&lab, &trash(&photo))), RefusalCode::NoTrash);
    assert_eq!(read(&photo), before);
    let files = disk.path().join("Trash").join("files");
    assert!(std::fs::read_dir(&files).is_ok_and(|mut found| found.next().is_none()));
    real_trash::assert_untouched(&lab.photos(), &contents, in_real_trash);
}

/// The recycle bin of Windows has the photo afterwards, or the photo stays: it is never deleted for
/// good, which Windows would do on a share. This test uses the user's real recycle bin on purpose,
/// and removes its own file from it again.
#[cfg(windows)]
#[test]
fn the_recycle_bin_has_the_photo_or_the_photo_stays() {
    let lab = Lab::new();
    let photo = lab.photo("a b é.jpg", vec![xmp(&["in the bin"])]);
    let before = read(&photo);
    let done = one(&lab, &trash(&photo));
    let drive = photo.to_string_lossy().chars().take(3).collect::<String>();
    if refusal_or_none(&done) == Some(RefusalCode::NoTrash) {
        report(&format!(
            "TRASH: there is no recycle bin in {drive}, and the photo stays"
        ));
        assert_eq!(read(&photo), before);
        return;
    }
    assert_eq!(done, FileDone::InTrash);
    assert!(!photo.exists());
    assert!(!drive.starts_with("\\\\"), "a share has no recycle bin");
    // The bin keeps what it holds as `$R…`, with the name in `$I…`: in a folder of the account, or, where
    // the file system has no accounts, at once.
    let mut found = Vec::new();
    let mut seen = Vec::new();
    let mut folders = vec![PathBuf::from(format!("{drive}$Recycle.Bin"))];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && folders.len() < 100 {
                folders.push(path.clone());
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("$R") && std::fs::read(&path).is_ok_and(|bytes| bytes == before) {
                found.push(path.clone());
            }
            seen.push(path);
        }
    }
    assert_eq!(found.len(), 1, "{found:?} of {seen:?}");
    report(&format!("TRASH: the photo is in the recycle bin of {drive}"));
    // This test's own file.
    let note = found[0].with_file_name(found[0].file_name().unwrap().to_string_lossy().replacen("$R", "$I", 1));
    std::fs::remove_file(&found[0]).unwrap();
    let _ = std::fs::remove_file(note);
}

fn refusal_or_none(done: &FileDone) -> Option<RefusalCode> {
    match done {
        FileDone::NotDone {
            why: Reason::Refused(refusal),
        } => Some(refusal.code),
        _ => None,
    }
}

/// Where there is no trash, or it does not take the photo, the photo stays.
#[cfg(unix)]
#[test]
fn without_a_trash_nothing_is_deleted() {
    use std::os::unix::fs::PermissionsExt;
    let mut lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["a"])]);
    let before = read(&photo);
    let closed = lab.dir.beside().join("closed");
    std::fs::create_dir(&closed).unwrap();
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o500)).unwrap();
    lab.engine.set_home_trash(Some(closed.join("Trash")));
    if std::fs::create_dir(closed.join("probe")).is_ok() {
        report("TRASH NOT_RUN: this user or file system may write everywhere");
        return;
    }
    assert_eq!(refusal(&one(&lab, &trash(&photo))), RefusalCode::NoTrash);
    assert_eq!(read(&photo), before);
    // A trash whose note folder is a file.
    let broken = lab.dir.beside().join("Broken");
    std::fs::create_dir(&broken).unwrap();
    std::fs::write(broken.join("info"), b"").unwrap();
    lab.engine.set_home_trash(Some(broken));
    assert_eq!(refusal(&one(&lab, &trash(&photo))), RefusalCode::NoTrash);
    assert_eq!(read(&photo), before);
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_cancelled_operation_finishes_the_photo_in_flight_and_reports_the_rest() {
    if !files_here() {
        return;
    }
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let photos: Vec<PathBuf> = (0..5)
        .map(|n| lab.photo(&format!("p{n}.jpg"), vec![xmp(&["a"])]))
        .collect();
    let cancel = AtomicBool::new(false);
    let operation = FileOperation::Move {
        photos: photos.clone(),
        folder: folder.clone(),
    };
    let mut seen = Vec::new();
    let done = lab
        .engine
        .file_operation(&operation, &cancel, &mut |n| {
            seen.push(n);
            cancel.store(n == 2, Ordering::SeqCst);
        })
        .unwrap();
    assert_eq!(seen, [1, 2]);
    assert_eq!((done.files.len(), done.not_started.len()), (2, 3));
    assert!(photos[..2].iter().all(|photo| !photo.exists()));
    assert!(photos[2..].iter().all(|photo| photo.exists()));
    // The report and the request are plain data for a caller without a window.
    let json = serde_json::to_value(&done).unwrap();
    assert_eq!(json["files"][0][1]["outcome"], "at", "{json}");
    let request = serde_json::to_string(&operation).unwrap();
    assert_eq!(serde_json::from_str::<FileOperation>(&request).unwrap(), operation);
}

/// 10,000 photos, one in ten with a pending change, go into another folder and are found there.
#[test]
fn ten_thousand_photos_are_moved() {
    if other_place_for_photos().is_some() {
        report("FILES NOT_RUN: 10,000 photos are moved on the disk of the data only");
        return;
    }
    let lab = Lab::new();
    let folder = another_folder(&lab);
    let first = lab.photo("IMG_00000.jpg", vec![xmp(&["old"])]);
    let bytes = read(&first);
    let photos: Vec<PathBuf> = (0..10_000)
        .map(|n| lab.photos().join(format!("IMG_{n:05}.jpg")))
        .collect();
    for photo in &photos[1..] {
        std::fs::write(photo, &bytes).unwrap();
    }
    let staged: Vec<PathBuf> = photos.iter().step_by(10).cloned().collect();
    let request = fasttagger_core::engine::StageRequest {
        files: staged.clone(),
        field_id: "keywords".to_string(),
        text: "+++new".to_string(),
    };
    assert_eq!(lab.engine.stage(&request).unwrap().staged.len(), staged.len());
    let started = Instant::now();
    let done = run(
        &lab,
        &FileOperation::Move {
            photos: photos.clone(),
            folder: folder.clone(),
        },
    );
    let took = started.elapsed();
    report(&format!("FILES: 10,000 photos moved in {:.1} s", took.as_secs_f64()));
    let not_done: Vec<_> = done
        .files
        .iter()
        .filter(|(_, done)| !matches!(done, FileDone::At { note, .. } if note.is_empty()))
        .collect();
    assert!(not_done.is_empty(), "{:?}", &not_done[..not_done.len().min(3)]);
    let listing = fasttagger_core::thumbs::list_folder(&folder).unwrap();
    assert_eq!(listing.entries.len(), 10_000);
    assert!(
        fasttagger_core::thumbs::list_folder(&lab.photos())
            .unwrap()
            .entries
            .is_empty()
    );
    let pending = lab.engine.pending().unwrap();
    assert_eq!(pending.len(), staged.len());
    assert!(
        pending
            .iter()
            .all(|op| Path::new(&op.path).parent() == Some(folder.as_path()))
    );
}
