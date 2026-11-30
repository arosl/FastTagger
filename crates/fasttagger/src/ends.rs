//! How FastTagger ended where its window was not closed (SPEC.md §14.3).
//!
//! Such an end leaves a line in `ends.log` in the application data folder. What the program notices
//! itself (an error of the window, a panic) is written when it happens. Nothing of it can run when it is
//! ended from outside, when a system library ends the process (Xlib does when the display is lost) or
//! when the memory is used up: the next start writes that line. It finds the file that each window
//! keeps locked while it runs, and that only a window which was closed takes away.
//!
//! The lines name no photo and no metadata (SPEC.md §14.2): of a panic they have the place in
//! the code, and its words, which may quote either, go to the standard error stream only.

use fasttagger_core::{fsops, model, store};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The file with the lines, in the application data folder.
pub const FILE: &str = "ends.log";
/// What the name of the file of a running window begins with.
const RUNNING: &str = "running-";
/// The log keeps its newest half when it is larger than this at a start.
const KEPT: u64 = 64 * 1024;

/// A window that runs. One that goes away without [`Running::closed`] is found by the next start.
pub struct Running {
    /// `None` where FastTagger can keep nothing.
    folder: Option<PathBuf>,
    /// Tells the lines of this window from those of others.
    id: String,
    /// The locked file. The lock goes with it, however the process ends.
    file: Option<(File, PathBuf)>,
}

impl Running {
    /// A window starts: says which ones of before were not closed, and is found itself from now on if
    /// it is not. Where the application data cannot be kept, nothing is.
    pub fn begin(data_dir: &Path) -> (Running, Vec<String>) {
        let mut running = Running {
            folder: None,
            id: model::new_id().unwrap_or_default().chars().take(8).collect(),
            file: None,
        };
        // Asks and protects as the store does: the lines are kept only where it would be.
        if !matches!(store::prepare(data_dir), Ok(None)) {
            return (running, Vec::new());
        }
        running.folder = Some(data_dir.to_path_buf());
        trim(data_dir);
        let told = earlier(data_dir);
        running.file = running.lock(data_dir);
        (running, told)
    }

    /// The file that says that this window runs, locked.
    fn lock(&self, data_dir: &Path) -> Option<(File, PathBuf)> {
        // It gets the name that others look for once it is locked: they never see it open.
        let making = data_dir.join(format!("starting-{}", self.id));
        let path = data_dir.join(format!("{RUNNING}{}", self.id));
        let mut file = protected(OpenOptions::new().read(true).write(true).create_new(true))
            .open(&making)
            .ok()?;
        let begun = writeln!(file, "{}", stamp(&self.id));
        if begun.is_ok() && file.try_lock().is_ok() && std::fs::rename(&making, &path).is_ok() {
            return Some((file, path));
        }
        // Without a lock nobody could tell a window that runs from one that is gone.
        let _ = std::fs::remove_file(&making);
        None
    }

    /// Writes down an end that the program noticed itself. The window is done after it.
    pub fn ended(self, how: &str) {
        if let Some(folder) = &self.folder {
            note(folder, &self.id, how);
        }
        self.closed();
    }

    /// The window was closed.
    pub fn closed(mut self) {
        if let Some((file, path)) = self.file.take() {
            let _ = std::fs::remove_file(path);
            drop(file);
        }
    }

    /// From now on a panic of any thread leaves a line with its place. A release build ends with it
    /// (`panic = "abort"`), and the next start writes that too.
    pub fn watch_panics(&self) {
        let Some(folder) = self.folder.clone() else { return };
        let id = self.id.clone();
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            before(info);
            let place = info.location().map_or_else(
                || "an unknown place".to_string(),
                |at| format!("{}:{}", at.file(), at.line()),
            );
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("without a name");
            note(&folder, &id, &format!("panic in the thread {name} at {place}"));
        }));
    }
}

/// The lines, the oldest first.
pub fn lines(data_dir: &Path) -> Vec<String> {
    let bytes = std::fs::read(data_dir.join(FILE)).unwrap_or_default();
    String::from_utf8_lossy(&bytes).lines().map(str::to_string).collect()
}

/// Writes down the windows that went away without being closed, once each, and says so.
fn earlier(data_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut told: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(RUNNING))
        .filter_map(|entry| gone(data_dir, &entry.path()))
        .collect();
    told.sort();
    told
}

/// What is said of the window that this file is of, if it is gone.
fn gone(data_dir: &Path, path: &Path) -> Option<String> {
    let mut file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    // A window that runs has the lock.
    file.try_lock().ok()?;
    let mut begun = String::new();
    file.read_to_string(&mut begun).ok()?;
    // Of two starts at the same time, the one that takes the file away writes the line.
    std::fs::remove_file(path).ok()?;
    let (begun, id) = begun.trim_end().rsplit_once(' ')?;
    let how = format!(
        "The window of {begun} ended without being closed: a crash, ended from outside, or its display was lost."
    );
    note(data_dir, id.trim_matches(['[', ']']), &how);
    Some(how)
}

fn stamp(id: &str) -> String {
    let now = fsops::civil_time(model::now_ms() / 1000);
    format!("{now}Z FastTagger {} [{id}]", env!("CARGO_PKG_VERSION"))
}

/// Adds one line. That it cannot be kept is not worth a message.
fn note(folder: &Path, id: &str, what: &str) {
    let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = format!("{} {what}\n", stamp(id));
    if let Ok(mut log) = protected(OpenOptions::new().append(true).create(true)).open(folder.join(FILE)) {
        let _ = log.write_all(line.as_bytes());
    }
}

/// Only the user reads what is made.
fn protected(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Keeps the newest half of a log that has become large.
fn trim(folder: &Path) {
    let path = folder.join(FILE);
    if !std::fs::metadata(&path).is_ok_and(|meta| meta.len() > KEPT) {
        return;
    }
    let Ok(bytes) = std::fs::read(&path) else { return };
    let half = bytes.len() / 2;
    let Some(line) = bytes.iter().skip(half).position(|byte| *byte == b'\n') else {
        return;
    };
    let shorter = folder.join(format!("{FILE}.{}", std::process::id()));
    let written = protected(OpenOptions::new().write(true).create(true).truncate(true))
        .open(&shorter)
        .and_then(|mut file| file.write_all(&bytes[half + line + 1..]));
    if written.is_ok() {
        let _ = std::fs::rename(&shorter, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with("fasttagger.sqlite3"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_window_that_was_not_closed_is_told_once_and_one_that_runs_is_not() {
        let place = tempfile::tempdir().unwrap();
        let data = place.path().join("data");
        let (closed, told) = Running::begin(&data);
        assert!(told.is_empty(), "{told:?}");
        assert_eq!(names(&data).len(), 1, "it runs");
        closed.closed();
        assert!(names(&data).is_empty(), "a closed window leaves nothing");

        let (gone, _) = Running::begin(&data);
        let (runs, told) = Running::begin(&data);
        assert!(told.is_empty(), "both run: {told:?}");
        let id = gone.id.clone();
        // The process of the first one ends: its lock goes, and its file stays.
        drop(gone);
        let (next, told) = Running::begin(&data);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("without being closed"), "{told:?}");
        let written = lines(&data);
        assert_eq!(written.len(), 1, "{written:?}");
        assert!(written[0].contains(&format!("[{id}]")), "{written:?}");
        assert!(written[0].ends_with(&told[0]), "{written:?}");

        let (again, told) = Running::begin(&data);
        assert!(told.is_empty(), "it is told once: {told:?}");
        for running in [runs, next, again] {
            running.closed();
        }
        assert_eq!(names(&data), [FILE]);
        assert_eq!(lines(&data).len(), 1);
    }

    #[test]
    fn an_end_that_the_program_noticed_is_written_at_once_and_not_told_again() {
        let place = tempfile::tempdir().unwrap();
        let (running, _) = Running::begin(place.path());
        running.ended("The window ended with an error:\n\nof two\tlines");
        let written = lines(place.path());
        assert_eq!(written.len(), 1, "one line: {written:?}");
        assert!(
            written[0].ends_with("The window ended with an error: of two lines"),
            "{written:?}"
        );
        let (next, told) = Running::begin(place.path());
        assert!(told.is_empty(), "{told:?}");
        next.closed();
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_kept_where_the_store_is_refused() {
        // A link that leads nowhere: what it names could be made anywhere (store.rs).
        let place = tempfile::tempdir().unwrap();
        let data = place.path().join("data");
        let elsewhere = place.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, &data).unwrap();
        let (running, told) = Running::begin(&data);
        assert!(told.is_empty() && running.file.is_none() && running.folder.is_none());
        running.ended("an error");
        assert!(!elsewhere.exists(), "a refused start made something");
    }

    #[test]
    fn a_large_log_keeps_its_newest_lines() {
        let place = tempfile::tempdir().unwrap();
        let old: String = (0..3000).map(|n| format!("line {n} of an old log\n")).collect();
        assert!(old.len() as u64 > KEPT);
        std::fs::write(place.path().join(FILE), &old).unwrap();
        Running::begin(place.path()).0.closed();
        let kept = lines(place.path());
        assert_eq!(kept.last().unwrap(), "line 2999 of an old log");
        assert!(kept.len() < 1600 && kept.len() > 1400, "{}", kept.len());
        assert!(kept[0].starts_with("line "), "only whole lines: {}", kept[0]);
        assert_eq!(names(place.path()), [FILE]);
        // A log that is not large stays as it is.
        Running::begin(place.path()).0.closed();
        assert_eq!(lines(place.path()), kept);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_reads_the_files() {
        use std::os::unix::fs::PermissionsExt;
        let place = tempfile::tempdir().unwrap();
        drop(Running::begin(place.path()).0);
        let (running, _) = Running::begin(place.path());
        let found = names(place.path());
        assert_eq!(found.len(), 2, "{found:?}");
        for name in found {
            let mode = std::fs::metadata(place.path().join(&name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{name}");
        }
        running.closed();
    }
}
