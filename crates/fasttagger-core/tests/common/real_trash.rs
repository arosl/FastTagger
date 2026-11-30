//! The user's real trash, looked at from a test: a test that deletes photos into a trash of
//! its own shows with it that none of them went into the user's. The core's tests and the app's share
//! this file (`#[path]`); it uses nothing but the standard library.
//!
//! A file counts as the test's when it holds the bytes of one of the test's photos. The look is taken
//! before the deletion and after it, and only what is new counts: a trash may hold such a file from
//! before, of a run of an older version that did not have a trash of its own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The files in the user's real trash, for the photos in the folder `near`, that hold one of
/// `contents`. `None` where the trash cannot be read: macOS keeps its trash from programs without
/// Full Disk Access.
pub fn holding(near: &Path, contents: &[Vec<u8>]) -> Option<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    for (place, depth) in places(near) {
        match std::fs::read_dir(&place) {
            Ok(_) => look_in(&place, depth, contents, &mut found),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return None,
            // No trash there yet.
            Err(_) => {}
        }
    }
    Some(found)
}

/// Asserts that the user's real trash holds no file of `contents` that it did not hold `before`
/// (from [`holding`]). Where it cannot be read, a `NOT_RUN` line says so in the test's log.
pub fn assert_untouched(near: &Path, contents: &[Vec<u8>], before: Option<BTreeSet<PathBuf>>) {
    match (before, holding(near, contents)) {
        (Some(before), Some(after)) => {
            let new: Vec<_> = after.difference(&before).collect();
            assert!(
                new.is_empty(),
                "the test's photos are in the user's real trash: {new:?}"
            );
            report("REAL TRASH: none of the test's photos is in the user's trash");
        }
        _ => report("REAL TRASH NOT_RUN: the user's trash cannot be read here"),
    }
}

fn report(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// The folders in which the system keeps what is in its trash, and how deep its files are in them.
#[cfg(target_os = "linux")]
fn places(near: &Path) -> Vec<(PathBuf, usize)> {
    use std::os::unix::fs::MetadataExt;
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut places = Vec::new();
    if let Some(base) = var("XDG_DATA_HOME")
        .filter(|base| base.is_absolute())
        .or_else(|| var("HOME").map(|home| home.join(".local").join("share")))
    {
        places.push((base.join("Trash").join("files"), 1));
    }
    // The trash at the top of the photos' own file system (the Trash specification).
    if let Ok(meta) = std::fs::metadata(near) {
        let uid = meta.uid();
        if let Some(top) = near
            .ancestors()
            .take_while(|place| std::fs::metadata(place).is_ok_and(|m| m.dev() == meta.dev()))
            .last()
        {
            places.push((top.join(format!(".Trash-{uid}")).join("files"), 1));
            places.push((top.join(".Trash").join(uid.to_string()).join("files"), 1));
        }
    }
    places
}

#[cfg(target_os = "macos")]
fn places(near: &Path) -> Vec<(PathBuf, usize)> {
    use std::os::unix::fs::MetadataExt;
    let mut places = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        places.push((PathBuf::from(home).join(".Trash"), 1));
    }
    // The trash of another volume, at its top.
    if let Ok(meta) = std::fs::metadata(near)
        && let Some(top) = near
            .ancestors()
            .take_while(|place| std::fs::metadata(place).is_ok_and(|m| m.dev() == meta.dev()))
            .last()
    {
        places.push((top.join(".Trashes").join(meta.uid().to_string()), 1));
    }
    places
}

/// The recycle bin of the photos' drive: a folder for each account, with the files as `$R…`.
#[cfg(windows)]
fn places(near: &Path) -> Vec<(PathBuf, usize)> {
    let drive: String = near.to_string_lossy().chars().take(3).collect();
    vec![(PathBuf::from(format!("{drive}$Recycle.Bin")), 2)]
}

/// Adds the files in `folder`, down to `depth` levels, that hold one of `contents`. A folder that
/// cannot be read (another account's in the recycle bin) is passed over.
fn look_in(folder: &Path, depth: usize, contents: &[Vec<u8>], found: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if depth > 1 {
                look_in(&path, depth - 1, contents, found);
            }
        } else if meta.is_file()
            && contents.iter().any(|bytes| bytes.len() as u64 == meta.len())
            && std::fs::read(&path).is_ok_and(|bytes| contents.contains(&bytes))
        {
            found.insert(path);
        }
    }
}
