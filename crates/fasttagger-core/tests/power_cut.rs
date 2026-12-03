//! The Windows power-loss qualification (SPEC.md §9.4, §17.3): what a photo, its journal and its
//! copies are after the power of the machine was cut at a named step of a write.
//!
//! The protocol: a write stops at a named step, the power of the machine is cut (a virtual machine
//! that is ended at once and started again), and the check runs after the restart. This program
//! is what runs in that machine, before and after each cut: [`write`] makes a folder with a photo
//! and writes the photo up to the step, says so and waits for the cut; [`check`] looks at what is
//! on the disk after the restart, at the bytes first and at the journal second, and prints one line
//! for the record. Neither runs by itself. Ending a process is not a power cut, so nothing here
//! stands for one where no power was cut; the one ordinary test runs the two parts around the kill
//! of a process, so that the program itself is known to work and to tell a loss from a pass.
//!
//! The photo is in the folder of the run, or, with `FASTTAGGER_POWER_PHOTOS_IN`, in a folder on
//! another volume: the file system under test. FastTagger's own data stays in the folder of the run.
//! With `FASTTAGGER_POWER_FILL` that volume is the run's alone: [`check`] also has the clean-up of
//! leftovers made and fills the volume after it, and [`clean_up`] does the same after the volume
//! was repaired. Each time the photo must be unchanged on the disk (SPEC.md §4.1, §8.9).

mod common;

use common::{iptc, xmp};
use fasttagger_core::commit::{FileOutcome, Step};
use fasttagger_core::engine::{Engine, StageRequest};
use fasttagger_core::model::RefusalCode;
use fasttagger_core::store::TxState;
use fasttagger_core::{Error, synth, thumbs};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The steps at which the power is cut: before and after the replace, the removal of the staging
/// folder, the flush of the photo, the flush of its folder, the commit in the journal and the
/// removal of the replaced photo.
const STEPS: [Step; 8] = [
    Step::BeforeReplace,
    Step::Replaced,
    Step::StagingRemoved,
    Step::PhotoFlushed,
    Step::DestinationSynced,
    Step::CommittedRecorded,
    Step::ReplacedRemovalRecorded,
    Step::ReplacedRemoved,
];

/// One more place for a cut: the replaced photo has been removed, and that has reached the disk.
/// FastTagger does not flush a removal; Windows writes it in its own time, which on exFAT was more
/// than 20 seconds (on NTFS less). So this program flushes the folder of the photo after the
/// removal, and the run flushes the volumes too (on exFAT the folder's flush did not write the
/// removal); then the power is cut: the state that the removal leaves, whenever it is written.
const LATER: &str = "ReplacedRemovedLater";

/// From this step on the new photo and its folder have been forced to the disk: no power cut may
/// take the photo away. This is what the removal of the replaced photo rests on. (What the flush of
/// the photo alone achieves is recorded too, and nothing rests on it.)
fn published(step: Step) -> bool {
    !matches!(
        step,
        Step::BeforeReplace | Step::Replaced | Step::StagingRemoved | Step::PhotoFlushed
    )
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// What the photo is before the write. Every run makes the same bytes, so the check needs nothing
/// that was kept on the disk.
fn original() -> Vec<u8> {
    synth::jpeg(&synth::JpegSpec {
        width: 4000,
        height: 3000,
        segments: vec![xmp(&["old"]), iptc(&["old"])],
        ..Default::default()
    })
    .unwrap()
}

/// The place of the cut: its name, and the step at which it is.
fn the_cut() -> (String, Step) {
    let name = environment("FASTTAGGER_POWER_STEP").unwrap_or_default();
    if name == LATER {
        return (name, Step::ReplacedRemoved);
    }
    let step = STEPS.into_iter().find(|step| format!("{step:?}") == name);
    match step {
        Some(step) => (name, step),
        None => unreachable!("no such place for a cut: {name:?}"),
    }
}

fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The folder of the photo: `photos` in the folder of the run `dir`, or in the folder that
/// `FASTTAGGER_POWER_PHOTOS_IN` names.
fn photos_folder(dir: &Path) -> PathBuf {
    environment("FASTTAGGER_POWER_PHOTOS_IN")
        .map_or_else(|| dir.to_path_buf(), PathBuf::from)
        .join("photos")
}

/// Before the cut, on a machine that loses its power at `AT`.
#[test]
#[ignore = "runs before a power cut, and as a second process of the test in this file"]
fn write() {
    let Some(dir) = environment("FASTTAGGER_POWER_DIR").map(PathBuf::from) else {
        return;
    };
    let (cut, step) = the_cut();
    let photos = photos_folder(&dir);
    let photo = photos.join("a.jpg");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&photos).unwrap();
    std::fs::write(&photo, original()).unwrap();
    let mut engine = common::engine(&dir.join("data"));
    let staged = engine
        .stage(&StageRequest {
            files: vec![photo.clone()],
            field_id: "keywords".to_string(),
            text: "+++new".to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), 1);
    // What was there before the write belongs to an earlier time: only what the write itself does
    // is in question, so everything before it is forced to the disk, as it would be by then.
    let log = dir.join("data").join("fasttagger.sqlite3-wal");
    for file in [photo.as_path(), engine.store().path(), &log] {
        fasttagger_core::fsops::flush_path(file).unwrap();
    }
    // The folders that were just made, with their entries in the folders above them.
    let data = dir.join("data");
    for folder in photos.ancestors().take(3).chain([data.as_path(), dir.as_path()]) {
        assert!(
            fasttagger_core::fsops::sync_dir(folder),
            "{}: a folder cannot be flushed here",
            folder.display()
        );
    }

    let folder = photos.clone();
    let settle = environment("FASTTAGGER_POWER_SETTLE").is_some();
    engine.set_fault(Some(Box::new(move |at| {
        if settle && at == Step::BeforeReplace {
            settled(&folder);
        }
        if at != step {
            return Ok(());
        }
        if cut == LATER {
            assert!(
                fasttagger_core::fsops::sync_dir(&folder),
                "the folder cannot be flushed"
            );
        }
        // The last thing that this machine says. The power goes while the process sleeps.
        println!("AT {cut}.");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(120));
        Err(Error::internal("nobody cut the power"))
    })));
    let report = engine.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    let FileOutcome::Committed { transaction_id, .. } = &report.files[0].1 else {
        println!("NOT CUT committed=false {:?}", report.files[0].1);
        return;
    };
    // The step was a later one than the write got to: what kept the replaced photo, as the removal
    // on request says it.
    engine.set_fault(None);
    let asked = engine
        .remove_replaced(
            std::slice::from_ref(transaction_id),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
    let kept: Vec<String> = asked.kept.iter().map(|(_, why)| why.message().to_string()).collect();
    println!(
        "NOT CUT committed=true removed_on_request={} kept={kept:?}",
        asked.removed
    );
}

/// With `FASTTAGGER_POWER_SETTLE`, everything that the write has done before the replace is forced
/// to the disk of the photo, as the system does in its own time where a write takes long (Linux:
/// after 30 seconds by default). The cut then finds FastTagger's own folders on the disk, also on a
/// file system whose flush of a folder does not write them (FAT on Linux).
fn settled(folder: &Path) {
    #[cfg(target_os = "linux")]
    {
        let folder = std::fs::File::open(folder).unwrap();
        rustix::fs::syncfs(&folder).unwrap();
    }
    #[cfg(not(target_os = "linux"))]
    assert!(fasttagger_core::fsops::sync_dir(folder), "the folder cannot be flushed");
}

/// What became of the photo, in the words of the record.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Version {
    Old,
    New,
    Missing,
    /// Neither of the two complete versions.
    Damaged,
}

/// Looks at the photo, with nothing but its bytes: the old version byte for byte, or a complete
/// picture with the old one's image data and the new keyword.
fn version(photo: &Path, backend: &Engine) -> Version {
    let Ok(bytes) = std::fs::read(photo) else {
        return Version::Missing;
    };
    let old = original();
    if bytes == old {
        return Version::Old;
    }
    let pixels = |bytes: &[u8]| jpeg_decoder::Decoder::new(bytes).decode().ok();
    let whole = pixels(&bytes).is_some() && pixels(&bytes) == pixels(&old);
    let tagged = backend
        .view(photo)
        .is_ok_and(|view| view.text("keywords") == "old; new;" && view.read_only.is_none());
    if whole && tagged {
        Version::New
    } else {
        Version::Damaged
    }
}

/// After the restart. It prints one line with what it found, and fails when the photo was lost, or
/// when the state on the disk is not one that the step allows.
#[test]
#[ignore = "runs after the restart that follows a power cut, and as a second process of the test in this file"]
fn check() {
    let Some(dir) = environment("FASTTAGGER_POWER_DIR").map(PathBuf::from) else {
        return;
    };
    let (cut, step) = the_cut();
    let photos = photos_folder(&dir);
    let photo = photos.join("a.jpg");
    let engine = common::engine(&dir.join("data"));
    let on_disk = version(&photo, &engine);
    // Where the photo was: the record names the file system, as this machine says it.
    let filesystem = fasttagger_core::fsops::filesystem(&photos).unwrap();
    let aside: Vec<PathBuf> = std::fs::read_dir(&photos)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".fasttagger-api-"))
        .collect();
    let aside_is_old = aside.iter().any(|file| read(file) == original());
    let retained_is_old = walk(&photos.join(".fasttagger").join("originals"))
        .iter()
        .any(|file| read(file) == original());

    // The journal as the power cut left it, before recovery has a look at it.
    let journal = journal_states(engine.store().path());
    let offered = engine.inventory(&photos).unwrap().api_backups;
    let recovered = engine.recover().unwrap();
    let decisions: Vec<String> = recovered
        .iter()
        .map(|r| r.decision.map_or("undecided".to_string(), |d| format!("{d:?}")))
        .collect();
    let after = version(&photo, &engine);
    println!(
        "CHECK step={cut} photo={on_disk:?} aside={} aside_is_old={aside_is_old} retained_is_old={retained_is_old} journal={journal} recovery={} after={after:?} filesystem={}{}",
        aside.len(),
        if decisions.is_empty() {
            "none".to_string()
        } else {
            decisions.join("+")
        },
        filesystem.kind,
        if filesystem.shared.is_some() { ",shared" } else { "" },
    );

    // The photo itself is never lost or left corrupt (SPEC.md §4.1).
    let found_by_name = offered.iter().any(|backup| !backup.destination_exists);
    match on_disk {
        Version::Damaged => unreachable!("the photo is damaged"),
        // Missing is allowed only while an intact copy says by its own name where it belongs.
        Version::Missing => assert!(found_by_name && aside_is_old, "the photo is lost"),
        Version::Old | Version::New => {}
    }
    // The claim that the removal of the replaced photo rests on: from the flush on, the photo is
    // the new version, whatever the power cut took.
    if published(step) {
        assert_eq!(
            on_disk,
            Version::New,
            "{step:?}: the write was flushed and is not there"
        );
    }
    // A removal that was made is never the end of the only copy of what the photo was.
    if step == Step::ReplacedRemoved || aside.is_empty() {
        assert!(on_disk == Version::Old || retained_is_old, "the original is nowhere");
    }
    // This cut is made to have the removal on the disk. Where it is not, the cut came too early.
    if cut == LATER {
        assert!(aside.is_empty(), "the removal had not reached the disk");
    }
    // Recovery changes no photo, and replays nothing.
    assert_eq!(after, on_disk);
    for found in &recovered {
        assert!(
            matches!(
                found.state,
                TxState::Committed | TxState::Failed | TxState::NeedsRecovery | TxState::Conflict
            ),
            "{found:?}"
        );
    }
    // The folder is used further: the photo is still listed and can still be written.
    if on_disk != Version::Missing {
        assert_eq!(thumbs::list_folder(&photos).unwrap().entries.len(), 1);
    }
    if environment("FASTTAGGER_POWER_FILL").is_some() {
        println!("{}", cleaned_up(&engine, &photos));
    }
    println!("CHECK PASS");
}

/// After the check, once the volume of the photo has been repaired: the clean-up again.
#[test]
#[ignore = "runs after the check and a repair of the volume, as a second process of the test in this file"]
fn clean_up() {
    let Some(dir) = environment("FASTTAGGER_POWER_DIR").map(PathBuf::from) else {
        return;
    };
    if environment("FASTTAGGER_POWER_FILL").is_none() {
        return;
    }
    let engine = common::engine(&dir.join("data"));
    println!("{}", cleaned_up(&engine, &photos_folder(&dir)));
    println!("CLEAN-UP PASS");
}

/// The explicit clean-up of FastTagger's leftovers next to the photo, as the Recovery view has it
/// made (SPEC.md §8.8), and then a file that takes all the free space of the photo's volume, forced
/// to the disk. Had the clean-up freed clusters of the photo, that file has written over them: the
/// photo, read from the disk past the system's cache, must be what it was. Only with
/// `FASTTAGGER_POWER_FILL`: the volume is one of the run alone. Says what the clean-up did.
fn cleaned_up(engine: &Engine, photos: &Path) -> String {
    let photo = photos.join("a.jpg");
    let before = read_from_the_disk(&photo);
    let leftovers = engine.inventory(photos).unwrap().orphan_staging.len();
    let cleaned = match engine.clean_staging(photos) {
        Ok(removed) => format!("removed-{removed}"),
        Err(e) if e.refusal == Some(RefusalCode::DriveNotChecked) => "refused".to_string(),
        Err(e) => panic!("the clean-up failed: {e}"),
    };
    let left = engine.inventory(photos).unwrap().orphan_staging.len();
    let filler = photos.parent().unwrap().join("filler");
    let mut file = std::fs::File::create_new(&filler).unwrap();
    for size in [1 << 20, 4096] {
        let chunk = vec![0xa5_u8; size];
        while file.write_all(&chunk).is_ok() {}
    }
    let _ = file.sync_all();
    drop(file);
    let after = read_from_the_disk(&photo);
    std::fs::remove_file(&filler).unwrap();
    assert!(
        after == before,
        "the photo changed when its volume was filled after the clean-up ({cleaned})"
    );
    format!("CLEANUP leftovers={leftovers} cleanup={cleaned} left={left} photo=unchanged")
}

/// The bytes of a file as its clusters on the disk hold them, past the system's cache of it; `None`
/// when it cannot be read.
#[cfg(windows)]
fn read_from_the_disk(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    /// A read past the cache must be of whole sectors, into memory that starts at one.
    #[repr(align(4096))]
    struct Block([u8; 4096]);
    // FILE_FLAG_NO_BUFFERING
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x2000_0000)
        .open(path)
        .ok()?;
    let mut bytes = Vec::new();
    let mut block = Box::new(Block([0; 4096]));
    loop {
        let got = file.read(&mut block.0).ok()?;
        bytes.extend_from_slice(&block.0[..got]);
        if got < block.0.len() {
            return Some(bytes);
        }
    }
}

/// The system's cache of the file is dropped first (it holds no change: the file is only read), so
/// the read goes to the disk.
#[cfg(target_os = "linux")]
fn read_from_the_disk(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::DontNeed).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// No power is cut on a Mac (the cuts are of a Windows and a Linux virtual machine): a plain read.
#[cfg(all(unix, not(target_os = "linux")))]
fn read_from_the_disk(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

/// The states of the transactions that the journal has, as it has them. `none` when a power cut took
/// the records themselves, which SPEC.md §4.1 allows.
fn journal_states(database: &Path) -> String {
    let connection = rusqlite::Connection::open(database).unwrap();
    let mut statement = connection
        .prepare("SELECT state FROM transactions ORDER BY rowid")
        .unwrap();
    let states: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(|state| state.unwrap())
        .collect();
    if states.is_empty() {
        "none".to_string()
    } else {
        states.join("+")
    }
}

/// Every file below a folder.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}

/// One of the two parts, as a second process, with the photos in the folder of the run or in
/// `photos_in`.
fn part(name: &str, dir: &Path, step: Step, photos_in: Option<&Path>) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env("FASTTAGGER_POWER_DIR", dir)
        .env("FASTTAGGER_POWER_STEP", format!("{step:?}"))
        .env_remove("FASTTAGGER_POWER_PHOTOS_IN")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    if let Some(folder) = photos_in {
        command.env("FASTTAGGER_POWER_PHOTOS_IN", folder);
    }
    command
}

/// Writes up to the step in a second process, and kills it there.
fn write_and_kill(dir: &Path, step: Step, photos_in: Option<&Path>) {
    let mut child = part("write", dir, step, photos_in).spawn().unwrap();
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let until = Instant::now() + Duration::from_secs(100);
    loop {
        let line = lines.next().and_then(|line| line.ok());
        assert!(
            line.is_some() && Instant::now() < until,
            "{step:?}: the write never got there"
        );
        if line.is_some_and(|line| line.contains(&format!("AT {step:?}."))) {
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Runs the check, and returns whether it passed and everything that it printed.
fn checked(dir: &Path, step: Step, photos_in: Option<&Path>) -> (bool, String) {
    let done = part("check", dir, step, photos_in).output().unwrap();
    (
        done.status.success(),
        String::from_utf8_lossy(&done.stdout).into_owned(),
    )
}

#[test]
fn the_parts_of_the_power_cut_test_work_around_the_kill_of_a_process() {
    // Not a power cut: everything that the process handed to the system is still there. This says
    // only that the parts find the step, the files and the journal.
    for step in [Step::BeforeReplace, Step::Replaced, Step::DestinationSynced] {
        let dir = tempfile::tempdir().unwrap();
        write_and_kill(dir.path(), step, None);
        let (passed, said) = checked(dir.path(), step, None);
        assert!(passed && said.contains("CHECK PASS"), "{step:?}: {said}");
        let expected = if step == Step::BeforeReplace {
            "photo=Old"
        } else {
            "photo=New"
        };
        assert!(
            said.contains(expected) && said.contains("journal=COMMITTING"),
            "{step:?}: {said}"
        );
        assert!(dir.path().join("photos").join("a.jpg").is_file(), "{step:?}");
    }
    // With the photo in a folder of its own (on another volume in a power cut), and the data where
    // it was. The check looks at the photo there, and names its file system.
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write_and_kill(dir.path(), Step::DestinationSynced, Some(elsewhere.path()));
    assert!(!dir.path().join("photos").exists());
    let (passed, said) = checked(dir.path(), Step::DestinationSynced, Some(elsewhere.path()));
    let filesystem = fasttagger_core::fsops::filesystem(elsewhere.path()).unwrap().kind;
    assert!(
        passed && said.contains("photo=New") && said.contains(&format!(" filesystem={filesystem}")),
        "{said}"
    );
    // Told nothing of that folder, the check does not find the photo.
    let (passed, said) = checked(dir.path(), Step::DestinationSynced, None);
    assert!(!passed, "{said}");
    // And that the check tells a loss from a pass.
    type Loss = fn(&Path);
    let losses: [(&str, Loss); 4] = [
        ("the photo is gone", |photo| std::fs::remove_file(photo).unwrap()),
        ("the photo is cut short", |photo| {
            let bytes = read(photo);
            std::fs::write(photo, &bytes[..bytes.len() / 2]).unwrap();
        }),
        ("the photo is empty", |photo| std::fs::write(photo, b"").unwrap()),
        ("the photo is the old one", |photo| {
            std::fs::write(photo, original()).unwrap();
        }),
    ];
    for (loss, make_it) in losses {
        let dir = tempfile::tempdir().unwrap();
        write_and_kill(dir.path(), Step::DestinationSynced, None);
        make_it(&dir.path().join("photos").join("a.jpg"));
        let (passed, said) = checked(dir.path(), Step::DestinationSynced, None);
        assert!(!passed, "{loss}: {said}");
    }
    common::report(
        "POWER_CUT NOT_RUN: no power is cut here (the power of a Windows machine is cut between write and check)",
    );
}
