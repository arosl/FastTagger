//! Shared by the integration tests of the core.
#![allow(dead_code)]

use oracle::{ExifToolBackend, Oracle};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

/// A small deterministic generator (xorshift64*).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit.max(1) as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn shuffled<T: Clone>(&mut self, items: &[T]) -> Vec<T> {
        let mut items = items.to_vec();
        for last in (1..items.len()).rev() {
            items.swap(last, self.below(last + 1));
        }
        items
    }
}

/// Where the photos of the labs are, when they are not next to their data: a folder on another file
/// system, which the test is told (`tools/wintest.sh` has a network share and a volume with exFAT).
/// FastTagger's own data stays on this machine's disk, as it does for its users.
pub fn other_place_for_photos() -> Option<PathBuf> {
    std::env::var_os("FASTTAGGER_TEST_PHOTOS_IN")
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
}

/// Whether the photos of this run are where FastTagger writes, so that a test of writes can run. On
/// the tests' own disk they always are. A folder on another file system that the run was told
/// ([`other_place_for_photos`]) may refuse every write by its folder check (SPEC.md §9.6), as exFAT
/// does on macOS, whose FSKit driver has no rename that overwrites nothing. That refusal
/// is the safe answer, and a test of writes would fail for it. So a write is tried there once in each
/// test program. It must commit, or be refused by the folder check with the reason that the check
/// itself gives there and leave the photo, its folder and the staged edit as they were; anything else
/// fails the test that asks. When it was refused, the test that asks is reported `NOT_RUN` under its
/// own name with that reason, and this is false.
pub fn writes_here(suite: &str) -> bool {
    static REFUSED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(why) = REFUSED.get_or_init(why_writes_are_refused) else {
        return true;
    };
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("a test of writes");
    report(&format!("{suite} NOT_RUN: {test}: writes are refused {why}"));
    false
}

/// Whether a missing photo is put back in the place for photos, for a test of that recovery
/// ([`writes_here`] first). A folder whose system does not have the rename that overwrites nothing
/// (a NAS over SMB, exFAT on macOS) is written, and a missing photo is not put back there (SPEC.md
/// §9.6). The folder check is asked once in each test program, and where it says
/// so, the test that asks is reported `NOT_RUN` under its own name with the system's words, and this
/// is false. That the put-back is refused there, and everything else works, is tested everywhere by
/// `recovery.rs` with the answer given to the check.
pub fn puts_back_here(suite: &str) -> bool {
    use fasttagger_core::commit::{Publishing, check_folder};
    static UNSUPPORTED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let unsupported = UNSUPPORTED.get_or_init(|| {
        other_place_for_photos()?;
        let lab = Lab::new();
        match check_folder(&lab.photos(), &|_| Ok(())) {
            Ok(Publishing::Unsupported(why)) => {
                let system = fasttagger_core::fsops::filesystem(&lab.photos()).expect("the file system is known");
                Some(format!("on {} here ({why})", system.kind))
            }
            _ => None,
        }
    });
    let Some(why) = unsupported else {
        return true;
    };
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("a test of the put-back");
    report(&format!(
        "{suite} NOT_RUN: {test}: a missing photo is not put back {why}"
    ));
    false
}

/// Whether a photo can be renamed, moved or copied within the place for photos, for a test of file
/// operations (FPT's Rename, Copy to and Move to, SPEC.md §3.2). Those publish the photo with the
/// same rename that overwrites nothing as a write does ([`writes_here`]), but without the folder
/// check in front of it, so a volume that has no such rename (exFAT through FSKit on macOS) answers
/// them with the system's own error instead of a refusal of the check. A rename is tried there once
/// in each test program. It must succeed, or fail with exactly what the same rename gives in the
/// file system and leave the photo and its folder as they were; anything else fails the test that
/// asks. When it failed so, the test that asks is reported `NOT_RUN` under its own name with that
/// reason, and this is false.
pub fn moves_here(suite: &str) -> bool {
    static REFUSED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(why) = REFUSED.get_or_init(why_moves_are_refused) else {
        return true;
    };
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("a test of file operations");
    report(&format!("{suite} NOT_RUN: {test}: renames and moves are refused {why}"));
    false
}

/// Whether a case that a test made where the photos are is there: `made` is what making it gave,
/// and an `Err` says why it is not there. On the tests' own disk every case is made, or the test
/// fails. A place that the run was told ([`other_place_for_photos`]) may have no such thing: exFAT
/// has no second name or link for a file, and on macOS (FSKit) no permissions. There the
/// case is reported `NOT_RUN` with that reason, and this is false.
pub fn made_here(suite: &str, case: &str, made: Result<(), String>) -> bool {
    let Err(why) = made else {
        return true;
    };
    assert!(
        other_place_for_photos().is_some(),
        "{case}: it cannot be made on the tests' own disk: {why}"
    );
    let system = fasttagger_core::fsops::filesystem(&other_place_for_photos().unwrap_or_default())
        .map_or_else(|e| e.message, |system| system.kind);
    report(&format!(
        "{suite} NOT_RUN: {case}: it cannot be made on {system} here ({why})"
    ));
    false
}

/// A photo that [`write_protect`] made write-protected. A locked flag that it set goes when this ends,
/// as no folder with a locked file in it can be removed.
pub struct WriteProtected {
    locked: Option<PathBuf>,
}

impl WriteProtected {
    /// How the photo is write-protected, for the test's report.
    pub fn how(&self) -> &'static str {
        if self.locked.is_some() {
            "by its locked flag (chflags uchg)"
        } else {
            "by its permissions"
        }
    }
}

impl Drop for WriteProtected {
    fn drop(&mut self) {
        if let Some(photo) = &self.locked {
            let _ = Command::new("chflags").arg("nouchg").arg(photo).output();
        }
    }
}

/// Makes `photo` write-protected: no write permission on Unix, the read-only flag on Windows. Where
/// the file system keeps no permissions, as macOS's exFAT (FSKit) keeps none, a photo is
/// write-protected on macOS by its locked flag (`chflags uchg`), which that file system keeps (measured
/// on macOS) and FastTagger refuses as it refuses a write-protected photo. The
/// error says why the photo could not be made write-protected, for [`made_here`].
pub fn write_protect(photo: &Path) -> Result<WriteProtected, String> {
    let mut permissions = std::fs::metadata(photo).map_err(|e| e.to_string())?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(photo, permissions).map_err(|e| e.to_string())?;
    if std::fs::metadata(photo)
        .map_err(|e| e.to_string())?
        .permissions()
        .readonly()
    {
        return Ok(WriteProtected { locked: None });
    }
    let not_kept = "the file system does not keep it write-protected";
    if !cfg!(target_os = "macos") {
        return Err(not_kept.to_string());
    }
    let set = Command::new("chflags")
        .arg("uchg")
        .arg(photo)
        .output()
        .map_err(|e| format!("{not_kept}, and chflags does not run: {e}"))?;
    // From here on, a flag that was set goes again.
    let protected = WriteProtected {
        locked: Some(photo.to_path_buf()),
    };
    if !set.status.success() {
        return Err(format!(
            "{not_kept}, and chflags uchg failed: {}",
            String::from_utf8_lossy(&set.stderr).trim()
        ));
    }
    if !locked(photo) {
        return Err(format!("{not_kept}, nor its locked flag"));
    }
    Ok(protected)
}

/// Whether the file at `path` has its locked flag (`UF_IMMUTABLE`), asked of the file.
fn locked(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const UF_IMMUTABLE: u32 = 0x2;
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.st_flags() & UF_IMMUTABLE != 0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// The answer of [`moves_here`]: `None` when a rename in the place for photos succeeds.
fn why_moves_are_refused() -> Option<String> {
    use fasttagger_core::files::{FileDone, FileOperation};
    use fasttagger_core::model::{ErrorKind, Reason};
    other_place_for_photos()?;
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["old"])]);
    let original = std::fs::read(&photo).expect("the photo is read");
    let operation = FileOperation::Rename {
        photo: photo.clone(),
        stem: "b".to_string(),
    };
    let report = lab
        .engine
        .file_operation(&operation, &std::sync::atomic::AtomicBool::new(false), &mut |_| {})
        .expect("the operation runs");
    assert_eq!(report.files.len(), 1, "{report:?}");
    if matches!(report.files[0].1, FileDone::At { .. }) {
        return None;
    }
    let message = match &report.files[0].1 {
        FileDone::NotDone {
            why: Reason::Failed(error),
        } if error.kind == ErrorKind::Io => Some(error.message.clone()),
        _ => None,
    };
    assert!(
        message.is_some(),
        "a rename in the place for photos neither succeeds nor fails in the system: {:?}",
        report.files[0].1
    );
    let message = message.unwrap_or_default();
    assert_eq!(
        std::fs::read(&photo).expect("the photo is where it was"),
        original,
        "the photo is as it was"
    );
    assert_eq!(
        names(&lab.photos()),
        [named("a.jpg")],
        "nothing is left next to the photo"
    );
    // The failure is the system's own for that rename, not the product's.
    let target = lab.photos().join(named("b.jpg"));
    let system = fasttagger_core::fsops::rename_new(&photo, &target)
        .expect_err("the rename that overwrites nothing fails here as it did in the operation");
    assert!(
        message.ends_with(&system.to_string()),
        "the operation failed for what the system itself says: {message} / {system}"
    );
    assert!(photo.exists() && !target.exists(), "the failed rename changed nothing");
    let system = fasttagger_core::fsops::filesystem(&lab.photos()).expect("the file system is known");
    Some(format!("on {} here ({message})", system.kind))
}

/// The answer of [`writes_here`]: `None` when a write in the place for photos commits.
fn why_writes_are_refused() -> Option<String> {
    use fasttagger_core::model::RefusalCode;
    other_place_for_photos()?;
    let lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["old"])]);
    let original = std::fs::read(&photo).expect("the photo is read");
    let outcome = lab.tag(&photo, "+++new");
    if matches!(outcome, FileOutcome::Committed { .. }) {
        return None;
    }
    let refused = match &outcome {
        FileOutcome::Refused(refusal) if refusal.code == RefusalCode::FolderCheck => Some(refusal.message.clone()),
        _ => None,
    };
    assert!(
        refused.is_some(),
        "a write in the place for photos is neither committed nor refused by its folder check: {outcome:?}"
    );
    let message = refused.unwrap_or_default();
    let checked = fasttagger_core::commit::check_folder(&lab.photos(), &|_| Ok(()));
    assert_eq!(
        checked.map_err(|refusal| refusal.message),
        Err(message.clone()),
        "the write is refused for what the folder check itself finds there"
    );
    assert_eq!(
        std::fs::read(&photo).expect("the photo is read"),
        original,
        "the photo is as it was"
    );
    assert_eq!(
        names(&lab.photos()),
        [named("a.jpg")],
        "nothing is left next to the photo"
    );
    assert_eq!(
        lab.engine.pending().expect("the staged edits").len(),
        1,
        "the edit stays staged"
    );
    let system = fasttagger_core::fsops::filesystem(&lab.photos()).expect("the file system is known");
    Some(format!("on {} here ({message})", system.kind))
}

/// The names in a folder, sorted, without the AppleDouble companions of the files and folders that
/// are there: macOS makes those itself on exFAT, FAT and many shares, also beside each file that a
/// test makes, for the attributes that macOS 26 gives every new file. A companion is no photo. A
/// companion of a file that is gone is a leftover, and listed.
pub fn names(folder: &Path) -> Vec<String> {
    let every = every_name(folder);
    let present = |owner: PathBuf| {
        owner
            .file_name()
            .is_some_and(|owner| every.iter().any(|name| std::ffi::OsStr::new(name) == owner))
    };
    every
        .iter()
        .filter(|name| !fasttagger_core::fsops::companion_owner(&folder.join(name)).is_some_and(present))
        .cloned()
        .collect()
}

/// Every name in a folder, sorted, AppleDouble companions too.
pub fn every_name(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .expect("the folder is listed")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The step in which the file systems of the photos store a modification time, at the least: Windows
/// rounds it up to two seconds on exFAT (observed), also the time of a write; Linux keeps it in two
/// seconds on FAT32 and in hundredths of a second on exFAT, cut down.
fn time_step() -> Duration {
    Duration::from_secs(if other_place_for_photos().is_some() { 2 } else { 0 })
}

/// The time of a photo that nobody has touched in years: a modification time that no write of a
/// test can have, and that every file system here stores as it is.
pub fn long_ago() -> SystemTime {
    let nanoseconds = if time_step().is_zero() { 123_456_700 } else { 0 };
    SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, nanoseconds)
}

pub fn modified(file: &Path) -> SystemTime {
    std::fs::metadata(file)
        .and_then(|meta| meta.modified())
        .expect("the file's modification time")
}

pub fn set_modified(file: &Path, time: SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .and_then(|file| file.set_modified(time))
        .expect("the file gets another modification time");
}

/// Whether the file has the time of a write that this test made: from the last minutes, and not
/// from the future (but for the step that the file system rounds it up by).
pub fn written_by_this_test(file: &Path) -> bool {
    let now = SystemTime::now();
    written_since(file, now - Duration::from_secs(30 * 60))
}

/// Whether the file has the time of a write made since `since` (a time that the test took before
/// the write), and not from the future (but for the step that the file system rounds it up by).
/// For a write that takes longer than the fixed window of [`written_by_this_test`], as on a slow
/// share.
pub fn written_since(file: &Path, since: SystemTime) -> bool {
    written_between(file, since, SystemTime::now())
}

/// Whether the file has the time of a write made between `started` and `finished`, times that the
/// test took before and after it, but for the step in which the file system stores the time, up or
/// down. On the tests' own disk the step is none.
pub fn written_between(file: &Path, started: SystemTime, finished: SystemTime) -> bool {
    let time = modified(file);
    time <= finished + time_step() && time + time_step() >= started
}

/// The root of the repository. Cargo tells a test where its package is when it runs it; a test
/// program that was built on another machine (`tools/wintest.sh`) is told the same way by what
/// runs it. Without that, it is where the program was built.
pub fn repository_root() -> PathBuf {
    let package = std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    package.join("..").join("..")
}

/// The development folder: the plan, the gate record with its evidence and the classification
/// record of FPT's behaviour. It is not part of the public tree, which builds and tests on its own.
/// A test finds it only where `FASTTAGGER_DEV_FOLDER` names it (the landing gate does); without
/// that, a test that reads it reports NOT_RUN and passes without testing anything. Where the
/// variable names a folder, its files must be there too: a missing one fails the test that reads it.
///
/// The gate record names its files by their path from the root of the repository. The folder may
/// lie outside that root, so [`record_path`] finds each file: a path that starts with the folder's
/// own name is looked up beside the folder (in the parent of the folder), and every other path is
/// looked up in the repository root.
pub fn dev_folder(test: &str) -> Option<PathBuf> {
    let Some(dev) = std::env::var_os("FASTTAGGER_DEV_FOLDER").filter(|dir| !dir.is_empty()) else {
        report(&format!(
            "DEV NOT_RUN: {test}: FASTTAGGER_DEV_FOLDER names no development folder"
        ));
        return None;
    };
    let dev = PathBuf::from(dev);
    assert!(
        dev.join("acceptance").join("gates.json").is_file(),
        "FASTTAGGER_DEV_FOLDER names no development folder with a gate record: {}",
        dev.display()
    );
    Some(dev)
}

/// Where a file that the gate record names is. `file` is the path as the record writes it. Call it
/// only after [`dev_folder`] has given a folder, because it reads `FASTTAGGER_DEV_FOLDER` again.
pub fn record_path(file: &str) -> PathBuf {
    let dev = PathBuf::from(
        std::env::var_os("FASTTAGGER_DEV_FOLDER")
            .filter(|dir| !dir.is_empty())
            .expect("the development folder is named, as dev_folder checked"),
    );
    // A trailing separator in the variable must not hide the folder's own name.
    let dev: PathBuf = dev.components().collect();
    let first = Path::new(file).components().next();
    match (dev.file_name(), dev.parent(), first) {
        (Some(name), Some(parent), Some(std::path::Component::Normal(first))) if first == name => parent.join(file),
        _ => repository_root().join(file),
    }
}

/// The text of the record that classifies each FPT behaviour that FastTagger relies on (SPEC.md
/// §3.1), whose rows the rules of the comparisons cite. The gate record of the development folder
/// names it (`assumptions`, a path from the root of the repository). `None` (NOT_RUN) in a tree
/// without the development folder.
pub fn assumptions(test: &str) -> Option<String> {
    let dev = dev_folder(test)?;
    let gates: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dev.join("acceptance").join("gates.json")).expect("the gate record"))
            .expect("the gate record is JSON");
    let record = gates["assumptions"]
        .as_str()
        .expect("the gate record names the classification record");
    Some(std::fs::read_to_string(record_path(record)).expect("the classification record is there"))
}

/// Ends a process as the operating system does it, by its number: at once, and without asking.
pub fn kill_process(pid: u32) {
    let ended = if cfg!(windows) {
        // `taskkill` asks the management service, which a standard account may not use.
        let command = format!("Stop-Process -Id {pid} -Force -ErrorAction Stop");
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &command])
            .status()
    } else {
        Command::new("kill").args(["-KILL", &pid.to_string()]).status()
    };
    assert!(
        ended.expect("the tool that ends a process runs").success(),
        "process {pid} could not be ended"
    );
}

/// Asks a process to end, as the system does when the user logs out or shuts it down: SIGTERM on
/// Unix; on Windows a console control event, for which the process must have been started as
/// the head of a process group of its own ([`NEW_PROCESS_GROUP`]). `false` when the request
/// could not be sent here.
pub fn ask_to_end(pid: u32) -> bool {
    let asked = if cfg!(windows) {
        // Windows has no tool for this, so PowerShell calls the system function itself. Event 1
        // is Ctrl-Break; a program that does not handle it ends, as it does for the events of a
        // logout or a shutdown.
        let command = format!(
            "Add-Type -Namespace FastTaggerTest -Name Console -MemberDefinition '[DllImport(\"kernel32.dll\")] public static extern bool GenerateConsoleCtrlEvent(uint e, uint g);'; if (-not [FastTaggerTest.Console]::GenerateConsoleCtrlEvent(1, {pid})) {{ exit 1 }}"
        );
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &command])
            .status()
    } else {
        Command::new("kill").args(["-TERM", &pid.to_string()]).status()
    };
    asked.is_ok_and(|status| status.success())
}

/// The process creation flag `CREATE_NEW_PROCESS_GROUP` of Windows (see [`ask_to_end`]).
#[cfg(windows)]
pub const NEW_PROCESS_GROUP: u32 = 0x200;

/// Whether a process with this number is there (also one that has ended and waits for its
/// parent to take notice).
pub fn process_is_there(pid: u32) -> bool {
    let found = if cfg!(windows) {
        let command = format!("if (-not (Get-Process -Id {pid} -ErrorAction SilentlyContinue)) {{ exit 1 }}");
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &command])
            .status()
    } else {
        Command::new("kill").args(["-0", &pid.to_string()]).status()
    };
    found.is_ok_and(|status| status.success())
}

/// Makes a symbolic link to a file. A standard account on Windows may not make one; the error
/// says so.
pub fn symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(target, link);
}

/// Whether the file system of the place for photos reports a file's second name: a file of the
/// test's own is given one, and both names must count two. A Samba share seen from Windows
/// counts one. `None` where it makes no second name at all: exFAT and a
/// Mac's SMB client (ENOTSUP). The case of the `suite` is then in the log as `NOT_RUN`,
/// through [`made_here`], which allows that only in another place for photos.
pub fn reports_second_names(suite: &str, case: &str) -> Option<bool> {
    let probe = Lab::new().dir;
    let (first, second) = (probe.beside().join("first"), probe.beside().join("second"));
    std::fs::write(&first, b"").unwrap();
    let made = std::fs::hard_link(&first, &second).map_err(|e| e.to_string());
    if !made_here(suite, case, made) {
        return None;
    }
    let links = |name: &Path| fasttagger_core::fsops::identity(name).unwrap().unwrap().links;
    let counts = [links(&first), links(&second)];
    assert!(counts.iter().all(|&count| count >= 1), "{counts:?}");
    Some(counts == [2, 2])
}

/// The oracle for what a test compares with it. `None` where this machine does not have it: the
/// comparison is then in the log as `NOT_RUN`, which is no pass (SPEC.md §10.11).
pub fn oracle_for(what: &str) -> Option<ExifToolBackend> {
    match oracle::find() {
        Oracle::Ready(oracle) => Some(oracle),
        Oracle::NotRun(reason) => {
            report(&format!("ORACLE NOT_RUN: {what}: {reason}"));
            None
        }
    }
}

/// Whether the tests of this program run on the product's backend. `oracle_backend.rs` is the
/// program that takes in the tests of other files and runs them with the oracle in its place.
pub const NATIVE: bool = !matches!(env!("CARGO_CRATE_NAME").as_bytes(), b"oracle_backend");

/// The format of the photos of a test program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
    Heic,
}

/// The format of the photos of this program. `png_format.rs` and `heic_format.rs` are the programs that take in
/// the tests of other files and run them with a photo of that format in the place of each JPEG.
pub const FORMAT: Format = match env!("CARGO_CRATE_NAME").as_bytes() {
    b"png_format" => Format::Png,
    b"heic_format" => Format::Heic,
    _ => Format::Jpeg,
};

impl Format {
    /// What the name of a photo of this format ends in, in lower case.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Png => "png",
            Format::Heic => "heic",
        }
    }
}

/// The name of a JPEG as this program's photos are named.
pub fn named(jpeg: &str) -> String {
    match jpeg.to_lowercase().rfind(".jp").filter(|_| FORMAT != Format::Jpeg) {
        Some(at) => {
            // What is behind the name of a photo (the mark of an API backup) stays there.
            let extension = jpeg[at + 1..].split('.').next().unwrap_or("");
            let is_upper = extension.chars().all(char::is_uppercase);
            let new = FORMAT.extension();
            let new = if is_upper { new.to_uppercase() } else { new.to_string() };
            format!("{}.{new}{}", &jpeg[..at], &jpeg[at + 1 + extension.len()..])
        }
        None => jpeg.to_string(),
    }
}

/// A synthetic JPEG with these extra segments, or the photo of this program's format with the same metadata.
pub fn picture(segments: Vec<Vec<u8>>) -> Vec<u8> {
    let jpeg = synth::jpeg(&JpegSpec {
        width: 96,
        height: 64,
        segments,
        ..JpegSpec::default()
    });
    let jpeg = jpeg.expect("a synthetic JPEG");
    match FORMAT {
        Format::Jpeg => jpeg,
        Format::Png => png::from_jpeg(&jpeg).unwrap_or_else(|| png::photo(Vec::new())),
        Format::Heic => heic::instead_of(&jpeg),
    }
}

/// The backend of this program: the native one, or the oracle. A program whose tests all run on the
/// oracle ends here where there is none. Each of its tests runs in a program of its own too, on
/// the native backend, so no failure is hidden by that.
pub fn backend() -> Box<dyn MetadataBackend> {
    if NATIVE {
        return Box::new(NativeBackend);
    }
    match oracle_for("the tests of the pipeline once more, on the oracle") {
        Some(oracle) => Box::new(oracle),
        None => std::process::exit(0),
    }
}

/// An engine on the backend of this program.
pub fn engine(data_dir: &Path) -> Engine {
    if NATIVE {
        Engine::open(data_dir)
    } else {
        Engine::with_backend(data_dir, backend())
    }
    .expect("the engine opens")
}

/// Saves "Keep a copy of each original after a write" as on (SPEC.md §8.8), for a test that examines
/// the copies of the writes of this engine.
pub fn keep_copies(engine: &mut Engine) {
    let fields = engine.fields().to_vec();
    let settings = fasttagger_core::engine::Settings {
        keep_originals: true,
        ..engine.settings().clone()
    };
    engine
        .save_configuration(fields, settings, "user")
        .expect("the copies of the originals are kept");
}

#[path = "../oracle/mod.rs"]
pub mod oracle;

pub mod corpus;
pub mod fpt;
pub mod heic;
pub mod png;
pub mod profiles;
pub mod shadow;

/// Writes one status line that the test harness does not capture, so that it is in the log of
/// `cargo test` also when the test passes. A gate result may depend on
/// whether a test really ran: `NOT_RUN` must be visible.
pub fn report(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

use fasttagger_core::commit::{FileOutcome, MetadataBackend};
use fasttagger_core::engine::{Engine, StageRequest, WriteReport};
use fasttagger_core::native::NativeBackend;
use fasttagger_core::synth::{self, JpegSpec};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

/// An XMP segment with these keywords in `dc:subject`.
pub fn xmp(keywords: &[&str]) -> Vec<u8> {
    synth::xmp_segment(&synth::xmp_packet(keywords)).expect("an XMP segment")
}

/// A Photoshop segment with an IPTC block that holds these keywords (and no digest).
pub fn iptc(keywords: &[&str]) -> Vec<u8> {
    synth::iptc_segment(keywords).expect("an IPTC segment")
}

/// What each entry of a file's index of further images (MPF) leads to, found as a reader of the
/// format finds it: the recorded number of bytes at the recorded distance from the index's own
/// header. The first image's entry is left out.
pub fn listed_images(bytes: &[u8]) -> Vec<Vec<u8>> {
    use fasttagger_core::jpeg;
    let structure = jpeg::inspect(bytes);
    let index = structure.segments.iter().find(|s| s.class == jpeg::SegmentClass::Mpf);
    let header = index.map_or(0, |index| index.offset as usize + 8);
    let entries = structure.mpf.iter().skip(1);
    entries
        .map(|entry| {
            let start = header + entry.offset as usize;
            bytes.get(start..start + entry.size as usize).unwrap_or(&[]).to_vec()
        })
        .collect()
}

/// The bytes of a photo without the segments of these classes, and without the fill bytes in front of
/// them where stray bytes then follow: the two would be a marker.
pub fn without(bytes: &[u8], classes: &[fasttagger_core::jpeg::SegmentClass]) -> Vec<u8> {
    use fasttagger_core::jpeg::SegmentClass;
    let mut left = vec![(SegmentClass::Decoding, &bytes[..bytes.len().min(2)])];
    let mut at = left[0].1.len();
    for segment in fasttagger_core::jpeg::inspect(bytes).segments {
        at = (segment.offset + segment.length) as usize;
        if !classes.contains(&segment.class) {
            let is_fill = |(class, _): &mut (SegmentClass, &[u8])| *class == SegmentClass::Fill;
            while segment.class == SegmentClass::Stray && left.pop_if(is_fill).is_some() {}
            left.push((segment.class, &bytes[segment.offset as usize..at]));
        }
    }
    left.push((SegmentClass::Decoding, &bytes[at..]));
    left.into_iter().flat_map(|(_, part)| part.iter().copied()).collect()
}

/// What a preparation made of a photo, besides the segments that it is about: the rest of the segments
/// in their order with the stray bytes between them, each with how far it moved, and the data after
/// the image. Fill bytes are left out: the oracle drops them.
pub struct Rest {
    pub segments: Vec<(u8, Vec<u8>, i64)>,
    pub trailer: Vec<u8>,
}

impl Rest {
    /// Of `result`, made of `source`. `None` when the other segments are not the same ones.
    pub fn of(source: &[u8], result: &[u8]) -> Option<Rest> {
        use fasttagger_core::jpeg::{self, SegmentClass};
        let left_out = [
            SegmentClass::Xmp,
            SegmentClass::PhotoshopIrb,
            SegmentClass::ExtendedXmp,
            SegmentClass::Fill,
        ];
        let list = |bytes: &[u8]| -> Vec<(u8, u64, Vec<u8>)> {
            let structure = jpeg::inspect(bytes);
            let kept = structure.segments.iter().filter(|s| !left_out.contains(&s.class));
            kept.map(|s| {
                let whole = &bytes[s.offset as usize..(s.offset + s.length) as usize];
                (s.marker, s.offset, whole.to_vec())
            })
            .collect()
        };
        let (before, after) = (list(source), list(result));
        if before.len() != after.len() || before.iter().zip(&after).any(|(b, a)| (b.0, &b.2) != (a.0, &a.2)) {
            return None;
        }
        let trailer = jpeg::inspect(result).trailer_length as usize;
        Some(Rest {
            segments: before
                .into_iter()
                .zip(after)
                .map(|(b, a)| (b.0, b.2, a.1 as i64 - b.1 as i64))
                .collect(),
            trailer: result[result.len() - trailer..].to_vec(),
        })
    }

    /// What this one, made by FastTagger, moves or does not keep although the other one, made of the
    /// same `source` by the oracle, leaves it in its place: the markers, and how far. Empty: the
    /// edit is no more harmful there than the oracle's.
    pub fn moved_more_than(&self, oracle: &Rest) -> Vec<(u8, i64)> {
        let pairs = self.segments.iter().zip(&oracle.segments);
        let more = pairs.filter(|((_, _, by), (_, _, oracle_by))| *by != 0 && *oracle_by == 0);
        more.map(|((marker, _, by), _)| (*marker, *by)).collect()
    }
}

/// The keywords edit of a photo, as a backend prepares it. `None` where the plan refuses it, or the
/// backend that planned it: the plan and the writer are of one backend, the writer's is the one asked.
pub fn prepared_by(
    backend: &dyn MetadataBackend,
    planner: &dyn MetadataBackend,
    fields: &[fasttagger_core::plan::FieldDefinition],
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Option<std::result::Result<Vec<u8>, String>> {
    let field = fields.iter().find(|f| f.id == "keywords").unwrap();
    prepared_edit(backend, planner, field, "+++delta", dir, name, bytes)
}

/// The same for an edit of a field, as it is typed.
pub fn prepared_edit(
    backend: &dyn MetadataBackend,
    planner: &dyn MetadataBackend,
    field: &fasttagger_core::plan::FieldDefinition,
    entry: &str,
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Option<std::result::Result<Vec<u8>, String>> {
    use fasttagger_core::commit::{self, PrepareRequest};
    use fasttagger_core::plan;
    let photo = dir.join(format!("{name}.jpg"));
    std::fs::write(&photo, bytes).unwrap();
    let facts = commit::examine(planner, &photo).unwrap();
    let operation = plan::PlannedOperation {
        id: "1".to_string(),
        field_id: field.id.clone(),
        field_fingerprint: field.fingerprint(),
        action: plan::parse_entry(entry, field.kind()).unwrap(),
    };
    let planned = plan::plan_for(&facts, std::slice::from_ref(field), &[operation]);
    if planned.state != plan::PlanState::Change {
        return None;
    }
    let staging = format!("staging-{name}");
    std::fs::create_dir(dir.join(&staging)).unwrap();
    let request = PrepareRequest {
        source: &photo,
        source_sha256: &facts.revision.sha256,
        source_bytes: None,
        staging: &staging,
        output_name: "prepared.jpg",
        footprint: &planned.footprint,
    };
    Some(match backend.prepare(&request) {
        Ok(()) => Ok(std::fs::read(request.output()).unwrap()),
        Err(e) => Err(e.message),
    })
}

/// The journal events of a write or restore that went through these states to its commit. On Windows
/// one more follows: the removal of the photo that the replace kept, which is journalled before the
/// file goes.
pub fn events_to_the_commit(states: &[&'static str]) -> Vec<&'static str> {
    let mut events = states.to_vec();
    events.push("COMMITTED");
    if cfg!(windows) {
        events.push("COMMITTED");
    }
    events
}

/// The disposable folders of a lab: one for FastTagger's data with the photos next to it, or one for
/// the data and one for the photos ([`other_place_for_photos`]).
pub struct LabDir {
    data: tempfile::TempDir,
    photos: Option<tempfile::TempDir>,
}

impl LabDir {
    fn new() -> LabDir {
        LabDir {
            data: tempfile::tempdir().expect("a temporary folder"),
            photos: other_place_for_photos()
                .map(|place| tempfile::tempdir_in(place).expect("a temporary folder in the place for photos")),
        }
    }

    pub fn path(&self) -> &Path {
        self.data.path()
    }

    /// The folder that the photos' folder is in, on the photos' file system.
    pub fn beside(&self) -> &Path {
        self.photos.as_ref().unwrap_or(&self.data).path()
    }

    pub fn photos(&self) -> PathBuf {
        self.beside().join("photos")
    }

    /// Removes the folders now, and fails with what is left in them and the system's error where
    /// they cannot be removed: dropped, they would stay without a word. macOS exFAT (FSKit) kept the
    /// folder of a photo with an accented name: it lists the name with each mark after its
    /// letter and removes the entry only by the name in single letters, so the folders are removed
    /// as FastTagger removes its own ([`fasttagger_core::fsops::remove_tree`]).
    pub fn remove(self) {
        for path in self.folders() {
            let removed = fasttagger_core::fsops::remove_tree(&path);
            assert!(
                removed.is_ok(),
                "{} is left ({removed:?}), with {:?}",
                path.display(),
                every_name_below(&path)
            );
        }
    }

    fn folders(&self) -> Vec<PathBuf> {
        std::iter::once(&self.data)
            .chain(&self.photos)
            .map(|dir| dir.path().to_path_buf())
            .collect()
    }
}

/// The folders go as in [`LabDir::remove`], without a word where they cannot; what the temporary
/// folders then do finds nothing.
impl Drop for LabDir {
    fn drop(&mut self) {
        for path in self.folders() {
            if path.exists() {
                let _ = fasttagger_core::fsops::remove_tree(&path);
            }
        }
    }
}

/// Every path below a folder, sorted, as the folder lists the names.
fn every_name_below(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path.clone());
            }
            found.push(path.strip_prefix(folder).unwrap_or(&path).to_path_buf());
        }
    }
    found.sort();
    found
}

impl From<tempfile::TempDir> for LabDir {
    fn from(data: tempfile::TempDir) -> LabDir {
        LabDir { data, photos: None }
    }
}

/// A disposable folder with photos, and an engine with its own data folder next to it.
pub struct Lab {
    /// Before the folder, so that it ends first: Windows does not remove a folder in which a
    /// program still has its store open.
    pub engine: Engine,
    pub dir: LabDir,
}

impl Lab {
    /// A lab whose writes keep their copies of the originals, which most suites examine: the setting
    /// "Keep a copy of each original after a write" is saved as on (SPEC.md §8.8). [`Lab::installed`]
    /// has the settings of a new installation, where it is off.
    pub fn new() -> Lab {
        Lab::with_backend(backend())
    }

    /// A lab with the settings of a new installation: nothing saved.
    pub fn installed() -> Lab {
        Lab::installed_with(backend())
    }

    /// A lab on this backend, whichever the program's own is, whose writes keep their copies of the
    /// originals, as [`Lab::new`].
    pub fn with_backend(backend: Box<dyn MetadataBackend>) -> Lab {
        let mut lab = Lab::installed_with(backend);
        keep_copies(&mut lab.engine);
        lab
    }

    /// A lab on this backend with the settings of a new installation.
    pub fn installed_with(backend: Box<dyn MetadataBackend>) -> Lab {
        let dir = LabDir::new();
        std::fs::create_dir(dir.photos()).expect("the photo folder");
        if std::env::var_os("FASTTAGGER_TEST_PHOTOS_MARKED").is_some_and(|marked| !marked.is_empty()) {
            // One of the marks of a synchronisation program on Windows ("offline"), and the one that
            // a new file of the folder does not take over: such a file is not a plain one.
            let marked = Command::new("attrib").arg("+O").arg(dir.photos()).arg("/D").output();
            assert!(marked.expect("attrib runs").status.success(), "attrib +O");
        }
        let engine = Engine::with_backend(&dir.path().join("data"), backend).expect("the engine opens");
        Lab { dir, engine }
    }

    /// The same lab with a Keywords field that writes the XMP packet alone, for tests of that packet.
    pub fn with_xmp_keywords(mut self) -> Lab {
        let mut fields = self.engine.fields().to_vec();
        for field in fields.iter_mut().filter(|field| field.id == "keywords") {
            field.tags = vec!["XMP-dc:Subject".to_string()];
        }
        self.engine.set_fields(fields);
        self
    }

    /// The same lab with the three fields that FPT 4.3's users edit, with the tags of a new installation
    /// (SPEC.md §3.2): Caption `IPTC:Caption-Abstract`, Keywords `IPTC:Keywords` (FPT's default
    /// field) and Title `XMP:Title`. In a HEIC the first two are XMP (SPEC.md §6.5). The
    /// fields are not kept by a restart: call it again after one.
    pub fn with_fpt_fields(mut self) -> Lab {
        let mut fields = self.engine.fields().to_vec();
        for field in fields.iter_mut() {
            let tag = match field.id.as_str() {
                "caption" => "IPTC:Caption-Abstract",
                "keywords" => "IPTC:Keywords",
                "title" => "XMP:Title",
                _ => continue,
            };
            field.tags = vec![tag.to_string()];
        }
        self.engine.set_fields(fields);
        self
    }

    /// Ends this process's use of the lab, as closing the application does, and hands the
    /// folders on.
    pub fn shut_down(self) -> LabDir {
        let Lab { dir, engine } = self;
        drop(engine);
        dir
    }

    /// Starts again on the folders of an earlier lab, as starting the application again does.
    pub fn reopen(dir: impl Into<LabDir>) -> Lab {
        let dir = dir.into();
        let engine = engine(&dir.path().join("data"));
        Lab { dir, engine }
    }

    pub fn restart(self) -> Lab {
        Lab::reopen(self.shut_down())
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    pub fn photos(&self) -> PathBuf {
        self.dir.photos()
    }

    /// Takes the photo's writer lock, as another FastTagger that works on it does, until it is
    /// dropped.
    pub fn hold_lock(&self, photo: &std::path::Path) -> fasttagger_core::fsops::WriterLock {
        let locks = self.data_dir().join(fasttagger_core::store::LOCK_FOLDER);
        fasttagger_core::fsops::lock_writer(&locks, photo)
            .expect("the folder takes locks")
            .expect("nobody else holds the lock")
    }

    /// Writes a synthetic JPEG with the given extra segments and returns its path. In a program that tests
    /// with another format it is a photo of that format with the same metadata, and has the name of one.
    pub fn photo(&self, name: &str, segments: Vec<Vec<u8>>) -> PathBuf {
        let path = self.photos().join(named(name));
        std::fs::write(&path, picture(segments)).expect("the photo is written");
        path
    }

    pub fn stage(&self, photo: &std::path::Path, text: &str) -> fasttagger_core::engine::StageReport {
        self.engine
            .stage(&StageRequest {
                files: vec![photo.to_path_buf()],
                field_id: "keywords".to_string(),
                text: text.to_string(),
            })
            .expect("staging persists")
    }

    pub fn write(&self) -> WriteReport {
        self.engine
            .write(&AtomicBool::new(false), &mut |_, _| {})
            .expect("the batch runs")
    }

    /// Stages one entry for one photo and writes it; returns that photo's outcome.
    pub fn tag(&self, photo: &std::path::Path, text: &str) -> FileOutcome {
        let staged = self.stage(photo, text);
        assert_eq!(
            staged.staged.len(),
            1,
            "one operation is staged: {:?}",
            staged.not_staged
        );
        let mut report = self.write();
        assert_eq!(report.files.len(), 1);
        report.files.remove(0).1
    }

    /// The Keywords field of a photo as the panel shows it.
    pub fn keywords(&self, photo: &std::path::Path) -> String {
        self.field(photo, "keywords")
    }

    /// The value on disk of one field of a photo, as the panel shows it.
    pub fn field(&self, photo: &std::path::Path, field_id: &str) -> String {
        self.engine.view(photo).expect("the photo is read").text(field_id)
    }

    /// Stages one entry for one field of one photo.
    pub fn stage_field(
        &self,
        photo: &std::path::Path,
        field_id: &str,
        text: &str,
    ) -> fasttagger_core::engine::StageReport {
        self.engine
            .stage(&StageRequest {
                files: vec![photo.to_path_buf()],
                field_id: field_id.to_string(),
                text: text.to_string(),
            })
            .expect("staging persists")
    }
}
