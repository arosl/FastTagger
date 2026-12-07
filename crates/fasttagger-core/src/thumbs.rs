//! The image browser's data (SPEC.md §11): the directory indexer and the thumbnail service.
//!
//! Browsing never hashes a file and never reads metadata: a folder listing costs one directory
//! read and one `stat` per entry. Everything a write needs is checked again, authoritatively,
//! when a file is staged and when it is written.

use crate::fsops::{self, FolderWatch};
use crate::inspect::{HEIC_EXTENSIONS, JPEG_EXTENSIONS, PNG_EXTENSIONS};
use crate::model::{Error, Result};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// What a browser needs to notice that a file changed: cheap, and never proof for a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct LightweightRevision {
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (0 when the platform gives none).
    pub mtime_ns: i64,
    /// Device and inode on Unix; `None` where a listing does not give an identity.
    pub identity: Option<(u64, u64)>,
    pub read_only: bool,
}

/// Why a listed photo can only be looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowseOnly {
    /// A symbolic link (or another kind of alias): writes go only to real files (SPEC.md §4.3).
    Link,
    /// The name is not valid Unicode: the store, whose records are texts, cannot hold it.
    NameNotRepresentable,
}

/// One photo of a folder listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    #[serde(serialize_with = "lossy_path")]
    pub path: PathBuf,
    /// The file name for display (lossy when it is not Unicode).
    pub name: String,
    /// `None` while it has not been read, and when it cannot be read: the photo stays listed.
    pub revision: Option<LightweightRevision>,
    /// A file in the same folder looks like this photo's XMP sidecar. A hint for the grid; the
    /// write path checks again (SPEC.md §2).
    pub sidecar_hint: bool,
    pub browse_only: Option<BrowseOnly>,
}

fn lossy_path<S: serde::Serializer>(path: &Path, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

fn lossy_paths<S: serde::Serializer>(paths: &[PathBuf], serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_seq(paths.iter().map(|path| path.to_string_lossy()))
}

/// The photos of one or several folders in display order, and what was left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderListing {
    #[serde(serialize_with = "lossy_paths")]
    pub folders: Vec<PathBuf>,
    /// The photos are ordered folder by folder; otherwise their names order them all.
    pub grouped: bool,
    pub entries: Vec<FileEntry>,
    /// Entries that are not listed as photos (other formats, subfolders, special files).
    pub other_entries: u64,
    /// Entries of which the folder does not even tell what they are.
    pub unreadable_entries: u64,
    /// Of several folders, the ones that cannot be read. What was listed of them before stays.
    pub unreadable: Vec<Error>,
}

/// Whether a file with this extension (in lower case) is listed as a photo.
fn is_photo_extension(extension: &str) -> bool {
    let mut known = JPEG_EXTENSIONS.iter().chain(&PNG_EXTENSIONS).chain(&HEIC_EXTENSIONS);
    known.any(|known| *known == extension)
}

/// Whether this file name is one of the photos that FastTagger lists. The AppleDouble companion of
/// a photo (`._IMG_1.jpg`, [`fsops::is_apple_double`]) has a photo's extension and is none.
pub fn is_photo_name(name: &str) -> bool {
    !name.starts_with("._") && extension_lower(name).is_some_and(|extension| is_photo_extension(&extension))
}

fn extension_lower(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| extension.to_lowercase())
}

/// The names (lower case) that would be an XMP sidecar of the photo `name`: `IMG_1.xmp` and
/// `IMG_1.jpg.xmp` for `IMG_1.jpg`. Association is by name, compared without regard to case.
pub fn sidecar_names(name: &str) -> Vec<String> {
    let lower = name.to_lowercase();
    let mut names = vec![format!("{lower}.xmp")];
    if let Some((stem, _)) = lower.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
        names.push(format!("{stem}.xmp"));
    }
    names
}

/// Lists the photos of `folder` with their revisions, sorted for display. Links are listed but
/// never followed, and subfolders are not entered (SPEC.md §14.1).
pub fn list_folder(folder: &Path) -> Result<FolderListing> {
    list_folders(&[folder.to_path_buf()], false)
}

/// The same for several folders at once: in groups, one for each folder in the order given, or
/// merged by name. An error only when none of them can be read.
pub fn list_folders(folders: &[PathBuf], grouped: bool) -> Result<FolderListing> {
    let mut parts: Vec<Part> = folders.iter().map(|folder| Part::new(folder)).collect();
    let mut entries = Vec::new();
    for part in &mut parts {
        if let Some(names) = part.list(&mut |_| true) {
            entries.extend(names);
        }
    }
    if let Some(error) = parts.iter().find_map(|part| part.error.clone())
        && parts.iter().all(|part| part.error.is_some())
    {
        return Err(error);
    }
    for entry in entries.iter_mut().filter(|entry| entry.revision.is_none()) {
        entry.revision = revision_of(&entry.path);
    }
    Ok(combine(&parts, grouped, entries))
}

/// The folders of `folders` in the order of their groups: by name, a folder before the folders in
/// it, and each once.
pub fn in_group_order(mut folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let name = |part: std::path::Component<'_>| part.as_os_str().to_string_lossy().into_owned();
    folders.sort_by(|a, b| {
        let (mut x, mut y) = (a.components().map(name), b.components().map(name));
        loop {
            let order = match (x.next(), y.next()) {
                (None, None) => return a.cmp(b),
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (Some(p), Some(q)) => natural_order(&p, &q),
            };
            if order != Ordering::Equal {
                return order;
            }
        }
    });
    folders.dedup();
    folders
}

/// The revision of what is at `path`, without following a link; `None` when it cannot be read.
fn revision_of(path: &Path) -> Option<LightweightRevision> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| lightweight_revision(&meta))
}

/// The photos at these paths in the order given, listed as a folder's entries are: from their
/// attributes, without opening one (for what a search found). The listing names no folder. A path
/// that is not there any more is left out, and counted as unreadable.
pub fn list_photos(photos: &[PathBuf]) -> FolderListing {
    let mut sidecars: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut entries = Vec::with_capacity(photos.len());
    let mut unreadable_entries = 0;
    for path in photos {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            unreadable_entries += 1;
            continue;
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let browse_only = if meta.file_type().is_symlink() {
            Some(BrowseOnly::Link)
        } else if path.to_str().is_none() {
            Some(BrowseOnly::NameNotRepresentable)
        } else {
            None
        };
        let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let beside = sidecars.entry(folder.clone()).or_insert_with(|| {
            std::fs::read_dir(&folder)
                .map(|read| {
                    read.flatten()
                        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                        .filter(|name| name.ends_with(".xmp"))
                        .collect()
                })
                .unwrap_or_default()
        });
        entries.push(FileEntry {
            path: path.clone(),
            revision: Some(lightweight_revision(&meta)),
            sidecar_hint: sidecar_names(&name).iter().any(|sidecar| beside.contains(sidecar)),
            name,
            browse_only,
        });
    }
    FolderListing {
        folders: Vec::new(),
        grouped: false,
        entries,
        other_entries: 0,
        unreadable_entries,
        unreadable: Vec::new(),
    }
}

/// How many entries of a folder are looked at before the caller is asked whether to go on.
const CHUNK: usize = 256;

/// What one read of a folder gives.
#[derive(Default)]
struct Names {
    entries: Vec<FileEntry>,
    other_entries: u64,
    unreadable_entries: u64,
    /// The folders in it that a user can go to ([`is_place`]).
    subfolders: Vec<PathBuf>,
}

/// A user can go to this entry of a folder: a folder that is not hidden. Links are not followed
/// (SPEC.md §14.1), and FastTagger's own folder is none, on no system.
///
/// The type that the listing gives with the name only narrows what is asked, so that a listing
/// costs no `stat` of each photo: whether the entry is a folder is asked of the entry itself,
/// without following a link (`lstat` on Unix). A listing can give a link the type of what it
/// leads to, or that of a plain file (a Mac's SMB client does).
fn is_place(entry: &std::fs::DirEntry) -> bool {
    if entry.file_name().to_string_lossy().starts_with('.') || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
        return false;
    }
    let Ok(meta) = entry.metadata() else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 0x2;
        meta.is_dir() && meta.file_attributes() & HIDDEN == 0
    }
    #[cfg(not(windows))]
    meta.is_dir()
}

/// The name of a folder, for its place among others; empty for a root.
fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The first step of a listing: one read of the folder. It gives every name, so the order and the
/// place of each photo are final; the revisions are read later, except on Windows, where the
/// folder holds them. `go_on` is called now and then with the number of photos found so far.
/// `None` when it stopped the reading.
fn list_names(folder: &Path, go_on: &mut dyn FnMut(usize) -> bool) -> Result<Option<Names>> {
    let reader = std::fs::read_dir(folder).map_err(|e| Error::io("opening the folder", folder, &e))?;
    let mut listing = Names::default();
    let mut sidecars: HashSet<String> = HashSet::new();
    for (at, entry) in reader.enumerate() {
        if at % CHUNK == CHUNK - 1 && !go_on(listing.entries.len()) {
            return Ok(None);
        }
        let Ok(entry) = entry else {
            listing.unreadable_entries += 1;
            continue;
        };
        if is_place(&entry) {
            listing.subfolders.push(entry.path());
        }
        let os_name = entry.file_name();
        let name = os_name.to_string_lossy().into_owned();
        let extension = extension_lower(&name);
        if extension.as_deref() == Some("xmp") {
            sidecars.insert(name.to_lowercase());
        }
        if !extension.as_deref().is_some_and(is_photo_extension) || fsops::is_apple_double(&os_name) {
            listing.other_entries += 1;
            continue;
        }
        // DirEntry does not follow a link. The type is the listing's own, which costs nothing, and it
        // decides only what the grid marks: a listing can give a link the type of a plain file (a Mac's
        // SMB client does), and such a photo is then shown without its mark. Whether a photo
        // can be edited, the panel, staging and the write ask the photo itself (`fsops::identity`,
        // `lstat`), and they refuse a link with its reason.
        let Ok(kind) = entry.file_type() else {
            listing.unreadable_entries += 1;
            continue;
        };
        let browse_only = if kind.is_symlink() {
            Some(BrowseOnly::Link)
        } else if !kind.is_file() {
            listing.other_entries += 1;
            continue;
        } else if os_name.to_str().is_none() {
            Some(BrowseOnly::NameNotRepresentable)
        } else {
            None
        };
        listing.entries.push(FileEntry {
            path: entry.path(),
            name,
            #[cfg(windows)]
            revision: entry.metadata().ok().map(|meta| lightweight_revision(&meta)),
            #[cfg(not(windows))]
            revision: None,
            sidecar_hint: false,
            browse_only,
        });
    }
    for entry in &mut listing.entries {
        entry.sidecar_hint = sidecar_names(&entry.name).iter().any(|n| sidecars.contains(n));
    }
    listing.entries.sort_by(|a, b| natural_order(&a.name, &b.name));
    listing
        .subfolders
        .sort_by(|a, b| natural_order(&folder_name(a), &folder_name(b)));
    Ok(Some(listing))
}

/// Where a user can go from a folder that is open alone.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Around {
    /// The folder before and after it, by name, among the folders next to it.
    #[serde(serialize_with = "lossy_option")]
    pub previous: Option<PathBuf>,
    #[serde(serialize_with = "lossy_option")]
    pub next: Option<PathBuf>,
    /// The folder that it is in.
    #[serde(serialize_with = "lossy_option")]
    pub up: Option<PathBuf>,
    /// The folders in it, by name.
    #[serde(serialize_with = "lossy_paths")]
    pub down: Vec<PathBuf>,
}

fn lossy_option<S: serde::Serializer>(path: &Option<PathBuf>, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    match path {
        Some(path) => lossy_path(path, serializer),
        None => serializer.serialize_none(),
    }
}

impl Around {
    /// Reads the folder that `folder` is in. `down` is what a listing found in it. The folder itself
    /// need not be there: its neighbours are the ones that its name comes between.
    fn of(folder: &Path, down: Vec<PathBuf>) -> Around {
        let up = folder.parent().map(Path::to_path_buf);
        let own = folder_name(folder);
        let mut around = Around {
            up,
            down,
            ..Around::default()
        };
        let Some(reader) = around.up.as_ref().and_then(|up| std::fs::read_dir(up).ok()) else {
            return around;
        };
        let name = |path: &Option<PathBuf>| path.as_deref().map(folder_name);
        for entry in reader.flatten().filter(is_place) {
            let path = entry.path();
            let here = folder_name(&path);
            match natural_order(&here, &own) {
                Ordering::Less if name(&around.previous).is_none_or(|best| natural_order(&here, &best).is_gt()) => {
                    around.previous = Some(path);
                }
                Ordering::Greater if name(&around.next).is_none_or(|best| natural_order(&here, &best).is_lt()) => {
                    around.next = Some(path);
                }
                _ => {}
            }
        }
        around
    }
}

/// A place that a tree of folders begins at: one that the system lists for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// What the user knows it by.
    pub name: String,
    pub path: PathBuf,
}

/// The folders in `folder` that a user can go to, by name, as the folder buttons have them: hidden
/// folders and links are left out. Nothing else of the folder is read.
pub fn subfolders(folder: &Path) -> Result<Vec<PathBuf>> {
    let reader = std::fs::read_dir(folder).map_err(|e| Error::io("opening the folder", folder, &e))?;
    let mut found: Vec<PathBuf> = reader.flatten().filter(is_place).map(|entry| entry.path()).collect();
    found.sort_by(|a, b| natural_order(&folder_name(a), &folder_name(b)));
    Ok(found)
}

/// The places that a tree of folders begins at, as the system lists them: the home folder, the
/// desktop and the pictures, then the drives (Windows), or the root of the computer and the volumes
/// and shares that are mounted (macOS, Linux). Only the lists of them are read: a drive or a share
/// that does not answer is listed without a look into it.
pub fn places() -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    let mut add = |name: String, path: PathBuf| {
        if !places.iter().any(|place| place.path == path) {
            places.push(Place { name, path });
        }
    };
    let home = std::env::home_dir().filter(|home| home.is_absolute());
    if let Some(home) = &home {
        add("Home".to_string(), home.clone());
    }
    for (name, folder) in personal_folders(home.as_deref()) {
        if folder.is_dir() {
            add(name.to_string(), folder);
        }
    }
    #[cfg(windows)]
    for drive in fsops::drives() {
        add(drive.to_string_lossy().into_owned(), drive);
    }
    #[cfg(not(windows))]
    {
        let (root, volumes) = mounted();
        add(root, PathBuf::from("/"));
        for volume in volumes {
            add(folder_name(&volume), volume);
        }
    }
    places
}

/// The desktop and the pictures of the user, where the system keeps them.
fn personal_folders(home: Option<&Path>) -> Vec<(&'static str, PathBuf)> {
    let Some(home) = home else {
        return Vec::new();
    };
    // The desktop's own list of the folders of the user (XDG), which may name them in the user's language.
    #[cfg(all(unix, not(target_os = "macos")))]
    let named = std::fs::read_to_string(home.join(".config").join("user-dirs.dirs")).unwrap_or_default();
    let folder_of = |name: &'static str, _key: &str| -> (&'static str, PathBuf) {
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(path) = xdg_folder(&named, _key, home) {
            return (name, path);
        }
        let folder = home.join(name);
        // OneDrive can take the desktop and the pictures into its own folder.
        #[cfg(windows)]
        if !folder.is_dir()
            && let Some(moved) = std::env::var_os("OneDrive").map(|cloud| PathBuf::from(cloud).join(name))
            && moved.is_dir()
        {
            return (name, moved);
        }
        (name, folder)
    };
    vec![
        folder_of("Desktop", "XDG_DESKTOP_DIR"),
        folder_of("Pictures", "XDG_PICTURES_DIR"),
    ]
}

/// A folder of the user in the XDG list `user-dirs.dirs`: a line `KEY="$HOME/Name"` or
/// `KEY="/absolute/path"`. The home folder itself is no answer: that is where XDG puts a folder that
/// the user does not want.
#[cfg(all(unix, not(target_os = "macos")))]
fn xdg_folder(named: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let line = named
        .lines()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))?;
    let value = line.trim().strip_prefix('"')?.strip_suffix('"')?;
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None if value.starts_with('/') => PathBuf::from(value),
        None => return None,
    };
    (path != home).then_some(path)
}

/// The name of the root of the computer, and the volumes and shares that are mounted, by name. They
/// are taken from the folders that the system mounts them in, by the type that the listing gives,
/// without a look into one: a `stat` of a share that does not answer waits for it. The type only
/// puts a place at the top of the tree of folders, which decides nothing that is written or removed.
#[cfg(not(windows))]
fn mounted() -> (String, Vec<PathBuf>) {
    let mut root = "/".to_string();
    let mut volumes = Vec::new();
    let mut take = |folder: &Path, root: &mut String| {
        let Ok(reader) = std::fs::read_dir(folder) else { return };
        for entry in reader.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_symlink() {
                // macOS puts the startup volume here as a link to the root: it gives the root its name.
                if std::fs::read_link(&path).is_ok_and(|target| target == Path::new("/")) {
                    *root = folder_name(&path);
                }
            } else if kind.is_dir() {
                volumes.push(path);
            }
        }
    };
    if cfg!(target_os = "macos") {
        take(Path::new("/Volumes"), &mut root);
    } else {
        let user = std::env::var_os("USER").unwrap_or_default();
        let mut folders = vec![
            Path::new("/media").join(&user),
            Path::new("/run/media").join(&user),
            PathBuf::from("/mnt"),
        ];
        // The shares that the desktop mounts for the user (GVfs).
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            folders.push(PathBuf::from(runtime).join("gvfs"));
        }
        if user.is_empty() {
            folders.drain(..2);
        }
        for folder in folders {
            take(&folder, &mut root);
        }
    }
    volumes.sort_by(|a, b| natural_order(&folder_name(a), &folder_name(b)));
    (root, volumes)
}

/// The cheap revision of a file from attributes that were already read.
pub fn lightweight_revision(meta: &std::fs::Metadata) -> LightweightRevision {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let identity = None;
    LightweightRevision {
        size: meta.len(),
        mtime_ns,
        identity,
        read_only: meta.permissions().readonly(),
    }
}

/// Display order of file names: without regard to case, with runs of digits compared as numbers
/// (`IMG_2` before `IMG_10`), and the exact name as the last word so that the order is total.
pub fn natural_order(a: &str, b: &str) -> Ordering {
    let key = |s: &str| s.to_lowercase();
    natural(&key(a), &key(b)).then_with(|| a.cmp(b))
}

fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(d) = it.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(d);
                        it.next();
                    }
                    digits
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let (m_trim, n_trim) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let by_value = m_trim.len().cmp(&n_trim.len()).then_with(|| m_trim.cmp(n_trim));
                // Equal values with different leading zeros: the shorter spelling first.
                let order = by_value.then_with(|| m.len().cmp(&n.len()));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(p), Some(q)) => {
                if p != q {
                    return p.cmp(&q);
                }
                x.next();
                y.next();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The folder that is open (SPEC.md §11.1)

/// What the indexer reports about the folder that was opened with `generation`.
#[derive(Debug, Clone)]
pub enum FolderEvent {
    /// The folder is being read: so many photos were found so far.
    Reading { generation: u64, found: usize },
    /// Every photo, in its final order. The revisions follow as [`FolderEvent::Revisions`].
    Listed { generation: u64, listing: FolderListing },
    /// Where a user can go from the folder, when it is open alone. Also from one that cannot be
    /// read, and again when that is different now.
    Around { generation: u64, around: Around },
    /// The revisions of the photos from place `first` of the listing on. `None` is a photo whose
    /// attributes cannot be read.
    Revisions {
        generation: u64,
        first: usize,
        revisions: Vec<Option<LightweightRevision>>,
    },
    /// The folder looks different now (or can be read again): its complete new listing. A photo
    /// that is missing is part of it, as it was, until it has been missing for a while.
    Changed { generation: u64, listing: FolderListing },
    /// The folder cannot be read. With `listed`, it could be read before, and what was reported
    /// is the last that is known of it; the indexer tries again by itself.
    Failed {
        generation: u64,
        error: Error,
        listed: bool,
    },
}

impl FolderEvent {
    /// The number of the request that this answers.
    pub fn generation(&self) -> u64 {
        match self {
            FolderEvent::Reading { generation, .. }
            | FolderEvent::Listed { generation, .. }
            | FolderEvent::Around { generation, .. }
            | FolderEvent::Revisions { generation, .. }
            | FolderEvent::Changed { generation, .. }
            | FolderEvent::Failed { generation, .. } => *generation,
        }
    }
}

/// How often the indexer looks for hints that the folder changed.
const POLL: Duration = Duration::from_millis(200);
/// After a hint, the folder is listed again when nothing more happened for this long...
const QUIET: Duration = Duration::from_millis(300);
/// ...or when the first hint is this old.
const LATEST: Duration = Duration::from_secs(2);
/// A folder that cannot be listed any more is tried again after this time.
const RETRY: Duration = Duration::from_secs(5);
/// A photo that a new listing does not have is gone when a listing made this long after that one
/// does not have it either.
const GONE: Duration = Duration::from_secs(2);

#[derive(Default)]
struct IndexRequests {
    /// The folders to open, with their generation, and whether in groups.
    open: Option<(u64, Vec<PathBuf>, bool)>,
    /// The open folders shall be in groups now, or merged.
    arrange: Option<bool>,
    again: bool,
    /// Photos that the user had taken away.
    gone: HashSet<PathBuf>,
    /// The place in the listing that is on screen.
    on_screen: usize,
    stop: bool,
}

struct IndexShared {
    requests: Mutex<IndexRequests>,
    wake: Condvar,
    deliver: Box<dyn Fn(FolderEvent) + Send + Sync>,
}

impl IndexShared {
    /// A request that makes the current work pointless waits.
    fn superseded(&self) -> bool {
        self.requests
            .lock()
            .map_or(true, |requests| requests.stop || requests.open.is_some())
    }
}

/// Lists folders on a thread of its own and follows them (SPEC.md §11.1): names first, so that
/// positions are stable, then the revisions, those on screen first; and a new listing when the
/// system hints that a folder changed, reported only when something really did. It never reads
/// a photo.
pub struct DirectoryIndexer {
    shared: Arc<IndexShared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DirectoryIndexer {
    /// Starts the thread. `deliver` is called on it for every event.
    pub fn start(deliver: impl Fn(FolderEvent) + Send + Sync + 'static) -> Result<DirectoryIndexer> {
        let shared = Arc::new(IndexShared {
            requests: Mutex::default(),
            wake: Condvar::new(),
            deliver: Box::new(deliver),
        });
        let for_thread = shared.clone();
        let thread = std::thread::Builder::new()
            .name("ft-indexer".to_string())
            .spawn(move || index_thread(&for_thread))
            .map_err(|e| Error::internal(format!("could not start the indexer thread: {e}")))?;
        Ok(DirectoryIndexer {
            shared,
            thread: Some(thread),
        })
    }

    fn request(&self, change: impl FnOnce(&mut IndexRequests)) {
        if let Ok(mut requests) = self.shared.requests.lock() {
            change(&mut requests);
        }
        self.shared.wake.notify_all();
    }

    /// Opens folders in the place of what is open: in groups, or merged. Work on the earlier ones
    /// is given up.
    pub fn open(&self, generation: u64, folders: Vec<PathBuf>, grouped: bool) {
        self.request(|requests| {
            requests.open = Some((generation, folders, grouped));
            requests.arrange = None;
            requests.again = false;
            requests.gone.clear();
            requests.on_screen = 0;
        });
    }

    /// Shows the open folders in groups, or merged. The new order is reported as a change.
    pub fn arrange(&self, grouped: bool) {
        self.request(|requests| requests.arrange = Some(grouped));
    }

    /// Lists the open folders again, as after a hint.
    pub fn again(&self) {
        self.request(|requests| requests.again = true);
    }

    /// The same after the user had these photos renamed, moved or trashed: they are gone at once, and
    /// not kept listed for a while as photos that another program may be saving.
    pub fn gone(&self, photos: &[PathBuf]) {
        self.request(|requests| {
            requests.gone.extend(photos.iter().cloned());
            requests.again = true;
        });
    }

    /// Says which place of the listing is on screen: its revisions are read next.
    pub fn on_screen(&self, place: usize) {
        if let Ok(mut requests) = self.shared.requests.lock() {
            requests.on_screen = place;
        }
    }
}

impl Drop for DirectoryIndexer {
    fn drop(&mut self) {
        self.request(|requests| requests.stop = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The folders that the indexer follows.
struct Following {
    generation: u64,
    grouped: bool,
    parts: Vec<Part>,
    /// What was reported last. `None` until a folder could be listed once.
    reported: Option<FolderListing>,
    /// The last listing failed, and that was reported.
    failed: bool,
    /// Photos that the user had taken away: they are not kept when a listing does not have them.
    gone: HashSet<PathBuf>,
    /// Where a user can go from here, as reported last.
    around: Option<Around>,
}

/// One of the folders that are open.
struct Part {
    folder: PathBuf,
    /// Why the last listing of it failed.
    error: Option<Error>,
    other_entries: u64,
    unreadable_entries: u64,
    subfolders: Vec<PathBuf>,
    watch: FolderWatch,
    /// The first and the latest hint since the last listing.
    hints: Option<(Instant, Instant)>,
    /// The reported photos that the last listing did not have, and since when.
    missing: HashMap<PathBuf, Instant>,
    /// No new listing before this time.
    not_before: Instant,
}

impl Part {
    /// The watch starts before the listing: nothing can change unnoticed between them.
    fn new(folder: &Path) -> Part {
        Part {
            folder: folder.to_path_buf(),
            error: None,
            other_entries: 0,
            unreadable_entries: 0,
            subfolders: Vec::new(),
            watch: FolderWatch::open(folder),
            hints: None,
            missing: HashMap::new(),
            not_before: Instant::now(),
        }
    }

    /// Reads the names in the folder. `None` when it cannot be read (`error` says why) or when
    /// `go_on` stopped it (there is no error then).
    fn list(&mut self, go_on: &mut dyn FnMut(usize) -> bool) -> Option<Vec<FileEntry>> {
        self.hints = None;
        if self.error.take().is_some() {
            // The folder may be another one now, or have come back.
            self.watch = FolderWatch::open(&self.folder);
        }
        match list_names(&self.folder, go_on) {
            Ok(names) => {
                let names = names?;
                self.other_entries = names.other_entries;
                self.unreadable_entries = names.unreadable_entries;
                self.subfolders = names.subfolders;
                Some(names.entries)
            }
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    /// Whether it is time to list the folder again.
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if self.watch.changed() {
            let first = self.hints.map_or(now, |(first, _)| first);
            self.hints = Some((first, now));
        }
        let hinted = self
            .hints
            .is_some_and(|(first, latest)| now - latest >= QUIET || now - first >= LATEST);
        let decided = self.missing.values().any(|since| now - *since >= GONE);
        (hinted || decided || self.error.is_some()) && now >= self.not_before
    }
}

/// What the folders hold together, in display order. Photos of one name lie in the order of their
/// folders.
fn combine(parts: &[Part], grouped: bool, entries: Vec<FileEntry>) -> FolderListing {
    FolderListing {
        folders: parts.iter().map(|part| part.folder.clone()).collect(),
        grouped,
        entries: arrange(parts, grouped, entries),
        other_entries: parts.iter().map(|part| part.other_entries).sum(),
        unreadable_entries: parts.iter().map(|part| part.unreadable_entries).sum(),
        unreadable: parts.iter().filter_map(|part| part.error.clone()).collect(),
    }
}

fn arrange(parts: &[Part], grouped: bool, entries: Vec<FileEntry>) -> Vec<FileEntry> {
    let places: HashMap<&Path, usize> = parts
        .iter()
        .enumerate()
        .map(|(place, part)| (part.folder.as_path(), place))
        .collect();
    let mut placed: Vec<(Option<usize>, FileEntry)> = entries
        .into_iter()
        .map(|entry| {
            (
                entry.path.parent().and_then(|folder| places.get(folder)).copied(),
                entry,
            )
        })
        .collect();
    placed.sort_by(|(p, a), (q, b)| {
        let group = if grouped { p.cmp(q) } else { Ordering::Equal };
        group
            .then_with(|| natural_order(&a.name, &b.name))
            .then_with(|| p.cmp(q))
    });
    placed.into_iter().map(|(_, entry)| entry).collect()
}

/// Puts the photos that were reported and are not in the new listing, begun at `now`, back into
/// it, until they have been missing for [`GONE`].
///
/// A photo that is being replaced can have no file for a moment: `ReplaceFileW` renames twice (in
/// the Windows test VM, 5,364 of 18,119 listings made during 2,000 replaces did not have the
/// photo), and other programs save in two steps as well. Taken for gone, it would lose the
/// selection, and the Metadata panel would be at another photo under the user's hands.
fn keep_missing(
    reported: &[FileEntry],
    entries: &mut Vec<FileEntry>,
    missing: &mut HashMap<PathBuf, Instant>,
    now: Instant,
) {
    let there: HashSet<&Path> = entries.iter().map(|entry| entry.path.as_path()).collect();
    let lost: Vec<&FileEntry> = reported
        .iter()
        .filter(|entry| !there.contains(entry.path.as_path()))
        .collect();
    let before = std::mem::take(missing);
    if lost.is_empty() {
        return;
    }
    // The same name in another case is the photo itself under its new name.
    let names: HashSet<String> = entries.iter().map(|entry| entry.name.to_lowercase()).collect();
    let mut kept = Vec::new();
    for entry in lost {
        let since = before.get(&entry.path).copied().unwrap_or(now);
        if now.saturating_duration_since(since) < GONE && !names.contains(&entry.name.to_lowercase()) {
            missing.insert(entry.path.clone(), since);
            kept.push(entry.clone());
        }
    }
    entries.extend(kept);
    entries.sort_by(|a, b| natural_order(&a.name, &b.name));
}

fn index_thread(shared: &IndexShared) {
    let mut following: Option<Following> = None;
    loop {
        let (open, arrange, again, gone) = {
            let Ok(mut requests) = shared.requests.lock() else {
                return;
            };
            if !requests.stop && requests.open.is_none() && requests.arrange.is_none() && !requests.again {
                let woken = match following {
                    Some(_) => shared.wake.wait_timeout(requests, POLL).map(|(guard, _)| guard).ok(),
                    None => shared.wake.wait(requests).ok(),
                };
                let Some(guard) = woken else { return };
                requests = guard;
            }
            if requests.stop {
                return;
            }
            (
                requests.open.take(),
                requests.arrange.take(),
                std::mem::take(&mut requests.again),
                std::mem::take(&mut requests.gone),
            )
        };
        if let Some((generation, folders, grouped)) = open {
            let mut opened = Following {
                generation,
                grouped,
                parts: folders.iter().map(|folder| Part::new(folder)).collect(),
                reported: None,
                failed: false,
                gone: HashSet::new(),
                around: None,
            };
            opened.list(shared, true);
            following = Some(opened);
            continue;
        }
        let Some(followed) = &mut following else { continue };
        if let Some(grouped) = arrange {
            followed.arrange(shared, grouped);
        }
        followed.gone.extend(gone);
        followed.list(shared, again);
    }
}

impl Following {
    /// The same photos in another order.
    fn arrange(&mut self, shared: &IndexShared, grouped: bool) {
        self.grouped = grouped;
        let Some(reported) = &mut self.reported else { return };
        reported.grouped = grouped;
        reported.entries = arrange(&self.parts, grouped, std::mem::take(&mut reported.entries));
        (shared.deliver)(FolderEvent::Changed {
            generation: self.generation,
            listing: reported.clone(),
        });
    }

    /// Lists the folders for which it is time, or all, and reports what is new. The first listing
    /// is reported step by step; a later one when it is complete, and only if it differs from what
    /// was reported before.
    fn list(&mut self, shared: &IndexShared, all: bool) {
        let started = Instant::now();
        let generation = self.generation;
        let first_time = self.reported.is_none();
        let mut found_before = 0;
        // The folders that were tried, and what those that could be read hold.
        let mut tried: Vec<usize> = Vec::new();
        let mut listed: Vec<(usize, Vec<FileEntry>)> = Vec::new();
        for (at, part) in self.parts.iter_mut().enumerate() {
            if !(part.due() || all) {
                continue;
            }
            tried.push(at);
            let names = part.list(&mut |found| {
                if first_time && found_before + found > 0 {
                    (shared.deliver)(FolderEvent::Reading {
                        generation,
                        found: found_before + found,
                    });
                }
                !shared.superseded()
            });
            match names {
                Some(entries) => {
                    found_before += entries.len();
                    listed.push((at, entries));
                }
                None if part.error.is_some() => {}
                // Other folders were asked for meanwhile.
                None => return,
            }
        }
        if tried.is_empty() {
            return;
        }
        if let Some(error) = self.parts.iter().find_map(|part| part.error.clone())
            && self.parts.iter().all(|part| part.error.is_some())
        {
            if !self.failed {
                (shared.deliver)(FolderEvent::Failed {
                    generation,
                    error,
                    listed: !first_time,
                });
            }
            self.failed = true;
            self.look_around(shared);
        } else if let Some(reported) = self.reported.take() {
            if !self.list_again(shared, reported, listed, started) {
                return;
            }
        } else {
            let entries = listed.into_iter().flat_map(|(_, entries)| entries).collect();
            let mut listing = combine(&self.parts, self.grouped, entries);
            (shared.deliver)(FolderEvent::Listed {
                generation,
                listing: listing.clone(),
            });
            self.look_around(shared);
            if !read_revisions(&mut listing.entries, shared, Some(generation)) {
                return;
            }
            self.reported = Some(listing);
            self.failed = false;
        }
        // A folder that takes long to list (a network drive) is not listed all the time.
        let not_before = Instant::now() + started.elapsed() * 5;
        for at in tried {
            if let Some(part) = self.parts.get_mut(at) {
                part.not_before = if part.error.is_some() {
                    Instant::now() + RETRY
                } else {
                    not_before
                };
            }
        }
    }

    /// `listed` has what some of the folders hold now; the others are as they were reported. False
    /// when a newer request stopped it.
    fn list_again(
        &mut self,
        shared: &IndexShared,
        reported: FolderListing,
        listed: Vec<(usize, Vec<FileEntry>)>,
        started: Instant,
    ) -> bool {
        let mut entries = reported.entries.clone();
        for (at, mut found) in listed {
            let Some(part) = self.parts.get_mut(at) else { continue };
            let (mut before, others): (Vec<FileEntry>, Vec<FileEntry>) = entries
                .into_iter()
                .partition(|entry| entry.path.parent() == Some(part.folder.as_path()));
            entries = others;
            before.retain(|entry| !self.gone.contains(&entry.path));
            keep_missing(&before, &mut found, &mut part.missing, started);
            if !read_revisions(&mut found, shared, None) {
                return false;
            }
            entries.extend(found);
        }
        let listing = combine(&self.parts, self.grouped, entries);
        if self.failed || reported != listing {
            (shared.deliver)(FolderEvent::Changed {
                generation: self.generation,
                listing: listing.clone(),
            });
        }
        self.reported = Some(listing);
        self.gone.clear();
        self.failed = false;
        self.look_around(shared);
        true
    }

    /// Where a user can go from a folder that is open alone, if that is different now.
    fn look_around(&mut self, shared: &IndexShared) {
        let [only] = self.parts.as_slice() else { return };
        let down = if only.error.is_some() {
            Vec::new()
        } else {
            only.subfolders.clone()
        };
        let around = Around::of(&only.folder, down);
        if self.around.as_ref() != Some(&around) {
            (shared.deliver)(FolderEvent::Around {
                generation: self.generation,
                around: around.clone(),
            });
            self.around = Some(around);
        }
    }
}

/// Reads the revisions that a listing does not have yet, in chunks, the chunk on screen first.
/// With a generation, each chunk is reported. False when a newer request stopped it.
fn read_revisions(listing: &mut [FileEntry], shared: &IndexShared, report: Option<u64>) -> bool {
    let mut open: std::collections::BTreeSet<usize> = (0..listing.len().div_ceil(CHUNK)).collect();
    loop {
        let on_screen = {
            let Ok(requests) = shared.requests.lock() else {
                return false;
            };
            if requests.stop || requests.open.is_some() {
                return false;
            }
            requests.on_screen / CHUNK
        };
        // The chunk on screen, the ones after it, and then the ones before.
        let Some(chunk) = open.range(on_screen..).next().or_else(|| open.first()).copied() else {
            return true;
        };
        open.remove(&chunk);
        let first = chunk * CHUNK;
        let last = (first + CHUNK).min(listing.len());
        let Some(entries) = listing.get_mut(first..last) else {
            continue;
        };
        for entry in entries.iter_mut().filter(|entry| entry.revision.is_none()) {
            entry.revision = revision_of(&entry.path);
        }
        if let Some(generation) = report {
            (shared.deliver)(FolderEvent::Revisions {
                generation,
                first,
                revisions: entries.iter().map(|entry| entry.revision).collect(),
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pictures for the grid and the Fast Tagger (SPEC.md §11.2)

/// The version of the decoding rules below. It is part of every cache key, so that a change of
/// the rules never shows a picture made by the old ones.
pub const DECODER_VERSION: u32 = 4;

/// A picture decoded for display: 8-bit RGB, row by row, turned as its EXIF orientation says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// It was made from the thumbnail embedded in the photo's EXIF block.
    pub embedded: bool,
}

/// How much of a file is read to find its EXIF block and its size.
const HEAD: u64 = 256 * 1024;
/// The most memory one decode may take. A picture that needs more is not shown.
const LARGEST_DECODE: usize = 768 * 1024 * 1024;

/// The edge of a request for the whole picture, one pixel of the photo for one pixel.
pub const FULL: u32 = u32::MAX;
/// The most pixels of a decoded picture, and its longest side, which is what graphics hardware
/// takes. Only a request for the whole picture can come to these: the others are reduced while
/// decoding.
const LARGEST_PICTURE: u64 = 120_000_000;
const LONGEST_SIDE: u16 = 16_384;

#[derive(Default)]
struct Head {
    /// Width and height of the picture, from its frame header.
    frame: Option<(u32, u32)>,
    /// The EXIF block, from its TIFF header on.
    exif: Option<Vec<u8>>,
    /// The colour profile. It is complete when `frame` is known: it stands before the frame.
    icc: Option<Vec<u8>>,
    /// There is an "Adobe" segment: the inks of a CMYK picture are stored inverted.
    adobe: bool,
    /// Where markers without contents (TEM, RSTn, SOI) stand in front of the first scan, as the
    /// two bytes of each. The decoder refuses them there.
    bare: Vec<std::ops::Range<usize>>,
}

/// The next marker at or after `at`, and where the bytes behind it start. As a decoder does, it
/// skips stray bytes up to a 0xFF, fill bytes (further 0xFF) and a 0xFF 0x00 pair. `None` where the
/// bytes end before a marker is complete.
fn next_marker(bytes: &[u8], mut at: usize) -> Option<(u8, usize)> {
    loop {
        at += bytes.get(at..)?.iter().position(|byte| *byte == 0xff)? + 1;
        while *bytes.get(at)? == 0xff {
            at += 1;
        }
        let marker = bytes[at];
        at += 1;
        if marker != 0 {
            return Some((marker, at));
        }
    }
}

/// Walks the segments at the start of a JPEG, up to the first scan. Colour profile, EXIF block and
/// frame are those in front of the frame header; markers without contents are noted up to the scan.
fn read_head(bytes: &[u8]) -> Head {
    let mut head = Head::default();
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return head;
    }
    // The parts of the colour profile: number (from 1), count, bytes.
    let mut icc: Vec<(u8, u8, &[u8])> = Vec::new();
    let mut framed = false;
    let mut at = 2;
    while let Some((marker, after)) = next_marker(bytes, at) {
        // Markers without contents (TEM, RSTn, SOI) have no length.
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            head.bare.push(after - 2..after);
            at = after;
            continue;
        }
        let Some(&[high, low]) = bytes.get(after..after + 2).and_then(|two| two.first_chunk::<2>()) else {
            break;
        };
        let length = usize::from(u16::from_be_bytes([high, low]));
        let Some(payload) = bytes.get(after + 2..after + length).filter(|_| length >= 2) else {
            break;
        };
        match marker {
            0xe1 if !framed && head.exif.is_none() => {
                head.exif = payload.strip_prefix(b"Exif\0\0").map(<[u8]>::to_vec);
            }
            0xe2 if !framed => {
                if let Some([number, count, part @ ..]) = payload.strip_prefix(b"ICC_PROFILE\0") {
                    icc.push((*number, *count, part));
                }
            }
            0xee if !framed && payload.starts_with(b"Adobe") => head.adobe = true,
            0xc0..=0xcf if !framed && !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                framed = true;
                if let Some(&[_, h1, h0, w1, w0]) = payload.first_chunk::<5>() {
                    head.frame = Some((
                        u32::from(u16::from_be_bytes([w1, w0])),
                        u32::from(u16::from_be_bytes([h1, h0])),
                    ));
                }
            }
            0xda => break,
            _ => {}
        }
        at = after + length;
    }
    icc.sort_by_key(|(number, _, _)| *number);
    let complete = icc
        .iter()
        .enumerate()
        .all(|(place, (number, count, _))| usize::from(*number) == place + 1 && usize::from(*count) == icc.len());
    if complete && !icc.is_empty() {
        head.icc = Some(icc.iter().flat_map(|(_, _, part)| part.iter().copied()).collect());
    }
    head
}

/// A copy of `bytes` without the given ranges, which are in order and do not overlap.
fn without_ranges(bytes: &[u8], ranges: &[std::ops::Range<usize>]) -> std::io::Cursor<Vec<u8>> {
    let mut kept = Vec::with_capacity(bytes.len());
    let mut at = 0;
    for range in ranges {
        kept.extend_from_slice(bytes.get(at..range.start).unwrap_or_default());
        at = range.end;
    }
    kept.extend_from_slice(bytes.get(at..).unwrap_or_default());
    std::io::Cursor::new(kept)
}

/// What says which colours the numbers of a picture mean.
#[derive(Default)]
struct Colours {
    /// The profile for a picture that has none of its own (an embedded thumbnail).
    icc: Option<Vec<u8>>,
    /// Without any profile: Adobe RGB (1998) instead of sRGB.
    adobe_rgb: bool,
    /// The inks of a CMYK picture are stored inverted, as the decoder takes them.
    inverted_inks: bool,
}

/// Turns decoded pixels into sRGB, which the window takes every picture as. A picture without a
/// profile is taken as sRGB, or as Adobe RGB where its EXIF block says so; a profile that cannot
/// be used (damaged, of another kind than the picture) counts as none.
fn to_srgb(mut pixels: Vec<u8>, format: jpeg_decoder::PixelFormat, own: Option<Vec<u8>>, colours: &Colours) -> Vec<u8> {
    use jpeg_decoder::PixelFormat;
    use moxcms::{ColorProfile, DataColorSpace, Layout};
    match format {
        // Big-endian 16-bit grey: the high byte.
        PixelFormat::L16 => pixels = pixels.as_chunks::<2>().0.iter().map(|grey| grey[0]).collect(),
        // The decoder expects inverted inks and turns them; here they are the share of each ink.
        PixelFormat::CMYK32 if !colours.inverted_inks => pixels.iter_mut().for_each(|ink| *ink = 255 - *ink),
        _ => {}
    }
    let (layout, space, channels) = match format {
        PixelFormat::RGB24 => (Layout::Rgb, DataColorSpace::Rgb, 3),
        PixelFormat::L8 | PixelFormat::L16 => (Layout::Gray, DataColorSpace::Gray, 1),
        PixelFormat::CMYK32 => (Layout::Rgba, DataColorSpace::Cmyk, 4),
    };
    let profile = own
        .as_ref()
        .or(colours.icc.as_ref())
        .and_then(|icc| ColorProfile::new_from_slice(icc).ok())
        .filter(|profile| profile.color_space == space)
        .or_else(|| (colours.adobe_rgb && layout == Layout::Rgb).then(ColorProfile::new_adobe_rgb));
    if let Some(profile) = profile {
        let srgb = ColorProfile::new_srgb();
        let mut rgb = vec![0; pixels.len() / channels * 3];
        let converted = profile
            .create_transform_8bit(layout, &srgb, Layout::Rgb, moxcms::TransformOptions::default())
            .and_then(|transform| transform.transform(&pixels, &mut rgb));
        if converted.is_ok() {
            return rgb;
        }
    }
    match format {
        PixelFormat::RGB24 => pixels,
        PixelFormat::L8 | PixelFormat::L16 => pixels.iter().flat_map(|grey| [*grey; 3]).collect(),
        // Without a profile this is an approximation: what the inks leave of the white.
        PixelFormat::CMYK32 => pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|[c, m, y, k]| {
                let left = |ink: u8| u16::from(255 - ink);
                [c, m, y].map(|ink| u8::try_from(left(*ink) * left(*k) / 255).unwrap_or(255))
            })
            .collect(),
    }
}

struct Raw {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// Decodes a JPEG to sRGB, reduced by the decoder itself (to 1/8, 1/4 or 1/2) as far as its
/// longer side stays at least `edge` pixels.
fn decode<R: std::io::Read>(reader: R, edge: u32, colours: &Colours) -> std::result::Result<Raw, String> {
    let mut decoder = jpeg_decoder::Decoder::new(reader);
    decoder.set_max_decoding_buffer_size(LARGEST_DECODE);
    decoder.read_info().map_err(|e| e.to_string())?;
    let info = decoder.info().ok_or("the picture has no frame")?;
    let longer = u32::from(info.width.max(info.height)).max(1);
    let wanted = |side: u16| {
        let scaled = (u64::from(side) * u64::from(edge)).div_ceil(u64::from(longer));
        u16::try_from(scaled.clamp(1, u64::from(side.max(1)))).unwrap_or(side)
    };
    let (width, height) = decoder
        .scale(wanted(info.width), wanted(info.height))
        .map_err(|e| e.to_string())?;
    if u64::from(width) * u64::from(height) > LARGEST_PICTURE || width.max(height) > LONGEST_SIDE {
        return Err(format!("{width} × {height} pixels are too many"));
    }
    let pixels = decoder.decode().map_err(|e| e.to_string())?;
    let format = decoder.info().ok_or("the picture has no frame")?.pixel_format;
    let count = usize::from(width) * usize::from(height);
    if count == 0 || pixels.len() != count * format.pixel_bytes() {
        return Err("the decoded picture has an unexpected size".to_string());
    }
    Ok(Raw {
        width: u32::from(width),
        height: u32::from(height),
        rgb: to_srgb(pixels, format, decoder.icc_profile(), colours),
    })
}

/// The most pixels of a PNG. Its decoder cannot leave any out, so this is what one may cost.
const LARGEST_PNG: u64 = 400_000_000;

/// Decodes a PNG to sRGB with its longer side at most `edge` pixels, and gives its EXIF orientation. It is
/// reduced by a whole number while it is read, row by row, so that a thumbnail does not cost the memory of
/// the picture, and to the size itself then. What is transparent is shown on white. Of an animation it is the
/// picture that programs show which know no animations.
fn decode_png<R: std::io::BufRead + std::io::Seek>(reader: R, edge: u32) -> std::result::Result<(Raw, u16), String> {
    use ::png::{ColorType, Decoder, Transformations};
    let mut decoder = Decoder::new(reader);
    decoder.set_ignore_text_chunk(true);
    // Eight bits for each channel, without a palette.
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let icc = info.icc_profile.as_ref().map(|profile| profile.to_vec());
    let exif = info.exif_metadata.as_ref().map(|block| crate::jpeg::exif_facts(block));
    let orientation = exif.and_then(|facts| facts.orientation).unwrap_or(1);
    let interlaced = info.interlaced;
    let (channels, has_alpha) = match reader.output_color_type().0 {
        ColorType::Grayscale => (1, false),
        ColorType::GrayscaleAlpha => (1, true),
        ColorType::Rgb => (3, false),
        ColorType::Rgba => (3, true),
        ColorType::Indexed => return Err("the picture has a palette that is not there".to_string()),
    };
    let factor = (width.max(height) / edge.max(1)).max(1);
    let (columns, rows) = (width.div_ceil(factor), height.div_ceil(factor));
    let too_many = u64::from(width) * u64::from(height) > LARGEST_PNG
        || u64::from(columns) * u64::from(rows) > LARGEST_PICTURE
        || columns.max(rows) > u32::from(LONGEST_SIDE);
    if too_many {
        return Err(format!("{width} × {height} pixels are too many"));
    }
    let (columns, factor) = (columns as usize, factor as usize);
    let mut sums = vec![0u64; columns * channels];
    let mut pixels = Vec::with_capacity(columns * rows as usize * channels);
    let mut seen = 0u32;
    let mut row = |data: &[u8]| {
        for (x, pixel) in data.chunks_exact(channels + usize::from(has_alpha)).enumerate() {
            let (colour, alpha) = pixel.split_at(channels);
            let alpha = alpha.first().map_or(255, |alpha| u32::from(*alpha));
            let sums = sums.iter_mut().skip(x / factor * channels);
            for (sum, value) in sums.zip(colour) {
                let on_white = u32::from(*value) * alpha + 255 * (255 - alpha);
                *sum += u64::from((on_white + 127) / 255);
            }
        }
        seen += 1;
        let of_block = (seen as usize - 1) % factor + 1;
        if of_block == factor || seen == height {
            for (at, sum) in sums.iter_mut().enumerate() {
                let x = at / channels;
                let across = factor.min(width as usize - x * factor);
                let average = std::mem::take(sum) / (across * of_block) as u64;
                pixels.push(u8::try_from(average).unwrap_or(255));
            }
        }
    };
    if interlaced {
        let size = reader.output_buffer_size().filter(|size| *size <= LARGEST_DECODE);
        let mut whole = vec![0; size.ok_or("an interlaced picture of this size is too large")?];
        let frame = reader.next_frame(&mut whole).map_err(|e| e.to_string())?;
        whole
            .chunks_exact(frame.line_size)
            .take(height as usize)
            .for_each(&mut row);
    } else {
        for _ in 0..height {
            match reader.next_row().map_err(|e| e.to_string())? {
                Some(data) => row(data.data()),
                None => return Err("the picture ends early".to_string()),
            }
        }
    }
    let format = match channels {
        1 => jpeg_decoder::PixelFormat::L8,
        _ => jpeg_decoder::PixelFormat::RGB24,
    };
    let raw = Raw {
        width: columns as u32,
        height: rows,
        rgb: to_srgb(pixels, format, icc, &Colours::default()),
    };
    if raw.rgb.len() != columns * rows as usize * 3 {
        return Err("the decoded picture has an unexpected size".to_string());
    }
    // The shape is that of the picture, and not of the blocks, the last of which may be smaller.
    let (shown_width, shown_height) = reduced((width, height), edge);
    Ok((reduce_to(raw, shown_width, shown_height), orientation))
}

/// Reduces a picture so that its longer side is `edge` pixels, by averaging. A picture that is
/// not larger stays as it is.
fn reduce(raw: Raw, edge: u32) -> Raw {
    let (width, height) = reduced((raw.width, raw.height), edge);
    reduce_to(raw, width, height)
}

/// The size of a picture of `size` whose longer side is at most `edge` pixels.
pub(crate) fn reduced((width, height): (u32, u32), edge: u32) -> (u32, u32) {
    let longer = width.max(height);
    if longer <= edge || edge == 0 {
        return (width, height);
    }
    let side =
        |length: u32| u32::try_from((u64::from(length) * u64::from(edge) / u64::from(longer)).max(1)).unwrap_or(1);
    (side(width), side(height))
}

/// Reduces a picture to a size that is no larger, by averaging.
fn reduce_to(raw: Raw, width: u32, height: u32) -> Raw {
    if (width, height) == (raw.width, raw.height) {
        return raw;
    }
    let at = |x: u32, y: u32| (y as usize * raw.width as usize + x as usize) * 3;
    let span = |target: u32, targets: u32, sources: u32| {
        let start = u64::from(target) * u64::from(sources) / u64::from(targets);
        let end = (u64::from(target + 1) * u64::from(sources) / u64::from(targets)).max(start + 1);
        (start as u32)..(end.min(u64::from(sources)) as u32)
    };
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            let (mut sum, mut count) = ([0u32; 3], 0u32);
            for source_y in span(y, height, raw.height) {
                for source_x in span(x, width, raw.width) {
                    if let Some(pixel) = raw.rgb.get(at(source_x, source_y)..at(source_x, source_y) + 3) {
                        for (channel, value) in sum.iter_mut().zip(pixel) {
                            *channel += u32::from(*value);
                        }
                        count += 1;
                    }
                }
            }
            rgb.extend(sum.map(|channel| u8::try_from(channel / count.max(1)).unwrap_or(255)));
        }
    }
    Raw { width, height, rgb }
}

/// Turns a picture as its EXIF orientation (1 to 8) says. An unknown value leaves it as it is.
fn orient(raw: Raw, orientation: u16) -> Raw {
    if !(2..=8).contains(&orientation) {
        return raw;
    }
    let (w, h) = (raw.width, raw.height);
    let turned = orientation >= 5;
    let (width, height) = if turned { (h, w) } else { (w, h) };
    let mut rgb = Vec::with_capacity(raw.rgb.len());
    for y in 0..height {
        for x in 0..width {
            // The place in the stored picture that is shown at (x, y).
            let (source_x, source_y) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let at = (source_y as usize * w as usize + source_x as usize) * 3;
            rgb.extend_from_slice(raw.rgb.get(at..at + 3).unwrap_or(&[0, 0, 0]));
        }
    }
    Raw { width, height, rgb }
}

/// The picture turned clockwise by so many quarters (0 to 3), as a staged turn shows it before it is
/// written.
pub fn turned(picture: &Picture, quarters: u8) -> Picture {
    // The orientations that show the stored picture turned so far clockwise.
    let orientation = [1, 6, 3, 8][usize::from(quarters % 4)];
    let raw = Raw {
        width: picture.width,
        height: picture.height,
        rgb: picture.rgb.clone(),
    };
    let Raw { width, height, rgb } = orient(raw, orientation);
    Picture {
        width,
        height,
        rgb,
        embedded: picture.embedded,
    }
}

/// Decodes a photo for display with its longer side at most `edge` pixels (SPEC.md §11.2): the
/// thumbnail embedded in its EXIF block when that is large enough and has the photo's shape,
/// otherwise the photo itself, reduced. The EXIF orientation is applied, and the colours are
/// converted to sRGB. An embedded thumbnail without a colour profile has the photo's.
pub fn picture(path: &Path, edge: u32) -> Result<Picture> {
    picture_and_revision(path, edge).map(|(picture, _)| picture)
}

/// The same with the revision of the file that was read, if it stayed the same while it was read.
fn picture_and_revision(path: &Path, edge: u32) -> Result<(Picture, Option<LightweightRevision>)> {
    let file = std::fs::File::open(path).map_err(|e| Error::io("opening the photo", path, &e))?;
    let revision = || file.metadata().ok().map(|meta| lightweight_revision(&meta));
    let before = revision();
    let picture = picture_of(&file, path, edge)?;
    Ok((picture, before.filter(|before| revision() == Some(*before))))
}

fn picture_of(mut file: &std::fs::File, path: &Path, edge: u32) -> Result<Picture> {
    use std::io::{Read, Seek};
    let failed = |what: &str, why: String| Error::new(crate::model::ErrorKind::Io, format!("{what}: {why}")).at(path);
    let mut start = Vec::new();
    file.take(HEAD)
        .read_to_end(&mut start)
        .map_err(|e| Error::io("reading the photo", path, &e))?;
    if crate::png::is_png(&start) {
        file.rewind().map_err(|e| Error::io("reading the photo", path, &e))?;
        let (raw, orientation) =
            decode_png(std::io::BufReader::new(file), edge).map_err(|why| failed("the photo cannot be shown", why))?;
        let shown = orient(raw, orientation);
        return Ok(Picture {
            width: shown.width,
            height: shown.height,
            rgb: shown.rgb,
            embedded: false,
        });
    }
    if crate::heic::is_heic(&start) {
        return heic_picture(file, edge).map_err(|why| failed("the photo cannot be shown", why));
    }
    let head = read_head(&start);
    let exif = head.exif.as_deref().map(crate::jpeg::exif_facts);
    let orientation = exif.as_ref().and_then(|facts| facts.orientation).unwrap_or(1);
    let colours = Colours {
        icc: head.icc,
        adobe_rgb: exif.as_ref().is_some_and(|facts| facts.adobe_rgb),
        inverted_inks: head.adobe,
    };
    let embedded = exif
        .and_then(|facts| facts.thumbnail)
        .zip(head.exif.as_deref())
        .and_then(|((offset, length), block)| {
            let start = usize::try_from(offset).ok()?;
            block.get(start..start.checked_add(usize::try_from(length).ok()?)?)
        })
        .and_then(|bytes| decode(bytes, edge, &colours).ok());
    let finish = |raw: Raw, embedded: bool| {
        let shown = orient(reduce(raw, edge), orientation);
        Picture {
            width: shown.width,
            height: shown.height,
            rgb: shown.rgb,
            embedded,
        }
    };
    if let (Some(small), Some((width, height))) = (embedded, head.frame) {
        // A thumbnail of another shape belongs to an earlier version of the picture.
        let same_shape = crate::system_decoders::same_shape((small.width, small.height), (width, height));
        if small.width.max(small.height) >= edge && same_shape {
            return Ok(finish(small, true));
        }
    }
    file.rewind().map_err(|e| Error::io("reading the photo", path, &e))?;
    let full = if head.bare.is_empty() {
        decode(std::io::BufReader::new(file), edge, &colours)
    } else {
        // The decoder refuses markers without contents in front of the scan: it gets a copy in
        // memory without them (the file stays as it is).
        let mut whole = Vec::new();
        file.take(u64::try_from(LARGEST_DECODE).unwrap_or(u64::MAX))
            .read_to_end(&mut whole)
            .map_err(|e| Error::io("reading the photo", path, &e))?;
        decode(without_ranges(&whole, &head.bare), edge, &colours)
    }
    .map_err(|why| failed("the photo cannot be shown", why))?;
    Ok(finish(full, false))
}

/// The largest HEIC whose picture is shown: all of it is read. A phone's has 1 to 5 MB, a camera's of 100
/// megapixels some 50.
const LARGEST_HEIC: u64 = 128 * 1024 * 1024;

/// The picture of a HEIC (SPEC.md §11.2). FastTagger's own bounds come first
/// (SPEC.md §14.1: the size of the file, the pixels that the container declares). Then the JPEG thumbnail of its
/// EXIF block where that is large enough, for which no decoder of the system is needed; then the system's decoder,
/// with the embedded thumbnail (`thmb`) before the picture. A HEIC is turned by its `irot` and `imir`, never by
/// its EXIF orientation: the system's decoder applies them, and would turn it twice.
fn heic_picture(mut file: &std::fs::File, edge: u32) -> std::result::Result<Picture, String> {
    use crate::system_decoders::{self, Failure, Request};
    use std::io::{Read, Seek};
    let length = file.metadata().map_err(|e| format!("it cannot be read: {e}"))?.len();
    if length > LARGEST_HEIC {
        return Err(format!(
            "it has more than {} MB, which is more than FastTagger reads of a HEIC to show it",
            LARGEST_HEIC / 1024 / 1024
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    file.rewind()
        .and_then(|()| file.take(LARGEST_HEIC).read_to_end(&mut bytes))
        .map_err(|e| format!("it cannot be read: {e}"))?;
    let facts = crate::heic::picture(&bytes).map_err(str::to_string)?;
    let (width, height) = facts.size;
    if u64::from(width) * u64::from(height) > LARGEST_PICTURE {
        return Err(format!("{width} × {height} pixels are too many"));
    }
    let turned = |raw: Raw| {
        let shown = facts
            .turns
            .iter()
            .fold(raw, |raw, turn| orient(raw, turn.orientation()));
        Picture {
            width: shown.width,
            height: shown.height,
            rgb: shown.rgb,
            embedded: true,
        }
    };
    // The thumbnail of the EXIF block is one of the picture as it is coded: it is turned as the picture is.
    let exif = facts.exif.as_deref().map(crate::jpeg::exif_facts);
    let colours = Colours {
        icc: facts.icc.clone(),
        adobe_rgb: exif.as_ref().is_some_and(|facts| facts.adobe_rgb),
        inverted_inks: false,
    };
    let small = exif
        .and_then(|facts| facts.thumbnail)
        .zip(facts.exif.as_deref())
        .and_then(|((offset, length), block)| {
            let start = usize::try_from(offset).ok()?;
            block.get(start..start.checked_add(usize::try_from(length).ok()?)?)
        })
        .and_then(|bytes| decode(bytes, edge, &colours).ok());
    if let Some(small) = small {
        let size = (small.width, small.height);
        if size.0.max(size.1) >= edge && system_decoders::same_shape(size, facts.size) {
            return Ok(turned(reduce(small, edge)));
        }
    }
    // The smallest thumbnail that is large enough, as a file of its own.
    let pixels = |(width, height): (u32, u32)| u64::from(width) * u64::from(height);
    let thumbnail = facts
        .thumbnails
        .iter()
        .filter(|thumbnail| pixels(thumbnail.size) <= LARGEST_PICTURE && thumbnail.size.0.max(thumbnail.size.1) >= edge)
        .min_by_key(|thumbnail| pixels(thumbnail.size))
        .and_then(|thumbnail| crate::heic::thumbnail_alone(&bytes, thumbnail.item));
    let request = Request {
        bytes: &bytes,
        edge,
        thumbnail: thumbnail.as_deref(),
        shown: facts.shown_size(),
        largest: LARGEST_PICTURE,
    };
    let decoded = system_decoders::heic(&request).map_err(|failure| match failure {
        Failure::Lacking(lacking) => lacking.sentence().to_string(),
        Failure::Other(why) => why,
    })?;
    let rgb = match decoded.srgb {
        true => decoded.rgb,
        false => to_srgb(
            decoded.rgb,
            jpeg_decoder::PixelFormat::RGB24,
            facts.icc,
            &Colours::default(),
        ),
    };
    let raw = Raw {
        width: decoded.width,
        height: decoded.height,
        rgb,
    };
    if raw.rgb.len() != raw.width as usize * raw.height as usize * 3 {
        return Err("the decoded picture has an unexpected size".to_string());
    }
    let shown = reduce(raw, edge);
    Ok(Picture {
        width: shown.width,
        height: shown.height,
        rgb: shown.rgb,
        embedded: decoded.thumbnail,
    })
}

/// What a cell of the grid says of a photo whose picture it cannot show.
pub const NOT_SHOWN: &str = "cannot be shown";

/// The one line that a cell of the grid shows of why its photo is not shown: what the system lacks,
/// where that is the reason, and otherwise [`NOT_SHOWN`]. `why` is the error of [`picture`].
pub fn cell_line(why: &str) -> &'static str {
    let mut lacking = crate::system_decoders::Lacking::ALL.into_iter();
    lacking
        .find(|lacking| why.contains(lacking.sentence()))
        .map_or(NOT_SHOWN, |lacking| lacking.line())
}

/// Which picture of which file: the path, the cheap revision of the file, and the size.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub revision: LightweightRevision,
    pub edge: u32,
}

/// A finished request.
#[derive(Debug, Clone)]
pub struct Thumb {
    /// The number the request was made with (a place in the grid).
    pub index: usize,
    /// The generation of the request; a newer one has replaced it when this differs.
    pub generation: u64,
    pub key: ThumbKey,
    pub picture: std::result::Result<Arc<Picture>, String>,
}

/// Counters of the service, for Diagnostics and the performance tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ThumbStats {
    pub decoded: u64,
    pub from_memory: u64,
    pub from_disk: u64,
    pub failed: u64,
    /// Requests that a newer request replaced before they were started.
    pub dropped: u64,
    pub memory_bytes: u64,
    pub memory_pictures: u64,
    /// The pictures in the disk cache; `None` while it has not been opened, or cannot be.
    pub disk_bytes: Option<u64>,
}

/// Where the disk cache of thumbnails is, and how many bytes of pictures it may hold.
#[derive(Debug, Clone)]
pub struct DiskBudget {
    /// The application data folder.
    pub folder: PathBuf,
    pub bytes: u64,
}

/// The file of the disk cache in the application data folder.
pub const DISK_CACHE_FILE: &str = "thumbnails.sqlite3";
/// The largest picture that the disk cache keeps: thumbnails, not the Fast Tagger's pictures.
const LARGEST_ON_DISK: u32 = 512;
/// A photo that was changed less than this ago is not kept on disk: on a file system with coarse
/// times it could change again and look the same.
const SETTLED: Duration = Duration::from_secs(3);
/// The layout of the cache file (`PRAGMA user_version`). Another one is made anew.
const DISK_LAYOUT: i64 = 1;

/// The disk cache: pictures by the hash of their key, in an SQLite file of its own. It holds no
/// file names, only pictures that can be made again, and it may be deleted at any time. Several
/// FastTagger processes can use it at once.
struct DiskCache {
    conn: rusqlite::Connection,
    /// In bytes of pictures, as SQLite counts: signed.
    budget: i64,
    bytes: i64,
}

impl DiskCache {
    /// Opens, and on first use makes, the cache. Where `unsuitable` refuses the folder or `protect`
    /// the file (they are the store's; a test says it itself), or where the cache's own file is a
    /// link to such a place, nothing is left (SPEC.md §8.3, §14.1).
    fn open(
        budget: &DiskBudget,
        unsuitable: impl Fn(&Path) -> Result<Option<String>>,
        protect: impl Fn(&Path) -> Result<Option<String>>,
    ) -> std::result::Result<DiskCache, String> {
        let path = budget.folder.join(DISK_CACHE_FILE);
        let place = |folder: &Path| match unsuitable(folder)? {
            None => crate::store::unsuitable_place(&path),
            why => Ok(why),
        };
        match crate::store::prepare_with(&budget.folder, DISK_CACHE_FILE, place, &protect) {
            Ok(None) => {}
            Ok(Some(why)) => return Err(why),
            Err(e) => return Err(e.message),
        }
        let broken = |e: &rusqlite::Error| {
            matches!(
                e.sqlite_error_code(),
                Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
            )
        };
        let opened = match Self::connect(&path) {
            // A cache that cannot be read any more is made anew: everything in it can be.
            Err(e) if broken(&e) => {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
                for companion in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(budget.folder.join(format!("{DISK_CACHE_FILE}{companion}")));
                }
                Self::connect(&path)
            }
            other => other,
        };
        let mut cache = DiskCache {
            conn: opened.map_err(|e| e.to_string())?,
            budget: i64::try_from(budget.bytes).unwrap_or(i64::MAX),
            bytes: 0,
        };
        // Again: the file may have been made anew.
        if let Some(why) = protect(&path).map_err(|e| e.message)? {
            return Err(why);
        }
        cache.shrink().map_err(|e| e.to_string())?;
        Ok(cache)
    }

    fn connect(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
        let conn = rusqlite::Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // A power cut may lose the latest pictures, and leaves the file whole.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let layout: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if layout != DISK_LAYOUT {
            conn.execute_batch(&format!(
                "BEGIN IMMEDIATE;
                 DROP TABLE IF EXISTS pictures;
                 CREATE TABLE pictures (
                     key    BLOB PRIMARY KEY,      -- SHA-256, see DiskCache::key
                     width  INTEGER NOT NULL,
                     height INTEGER NOT NULL,
                     rgb    BLOB NOT NULL,
                     used   INTEGER NOT NULL       -- the day of the last use
                 ) STRICT;
                 CREATE INDEX pictures_by_use ON pictures (used);
                 PRAGMA user_version = {DISK_LAYOUT};
                 COMMIT;"
            ))?;
        }
        Ok(conn)
    }

    /// The identity and the revision of the file, the size of the picture and the version of the
    /// decoder. Both the path and the file's identity are part of it: identities are used again,
    /// above all on memory cards.
    fn key(key: &ThumbKey) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let revision = &key.revision;
        let (volume, file) = revision.identity.unwrap_or_default();
        let mut hasher = Sha256::new();
        for number in [
            u64::from(DECODER_VERSION),
            u64::from(key.edge),
            revision.size,
            revision.mtime_ns.cast_unsigned(),
            u64::from(revision.identity.is_some()),
            volume,
            file,
        ] {
            hasher.update(number.to_le_bytes());
        }
        hasher.update(key.path.as_os_str().as_encoded_bytes());
        hasher.finalize().into()
    }

    fn today() -> i64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|since| i64::try_from(since.as_secs() / 86_400).ok())
            .unwrap_or(0)
    }

    fn get(&self, key: &ThumbKey) -> Option<Picture> {
        use rusqlite::OptionalExtension;
        let (key, edge) = (Self::key(key), key.edge);
        let found: Option<(u32, u32, Vec<u8>, i64)> = self
            .conn
            .prepare_cached("SELECT width, height, rgb, used FROM pictures WHERE key = ?1")
            .and_then(|mut query| {
                query
                    .query_row([key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
                    .optional()
            })
            .ok()?;
        let (width, height, rgb, used) = found?;
        if width == 0 || height == 0 || width.max(height) > edge || rgb.len() as u64 != bytes_of(width, height) {
            return None;
        }
        if used != Self::today() {
            let _ = self
                .conn
                .execute("UPDATE pictures SET used = ?2 WHERE key = ?1", (key, Self::today()));
        }
        Some(Picture {
            width,
            height,
            rgb,
            embedded: false,
        })
    }

    fn put(&mut self, key: &ThumbKey, picture: &Picture) -> rusqlite::Result<()> {
        self.conn
            .prepare_cached(
                "INSERT OR REPLACE INTO pictures (key, width, height, rgb, used) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute((
                Self::key(key),
                picture.width,
                picture.height,
                &picture.rgb,
                Self::today(),
            ))?;
        self.bytes += i64::try_from(picture.rgb.len()).unwrap_or(0);
        if self.bytes > self.budget {
            self.shrink()?;
        }
        Ok(())
    }

    /// Counts what the file holds, and over the budget removes the pictures that were used
    /// longest ago until a tenth of it is free.
    fn shrink(&mut self) -> rusqlite::Result<()> {
        let count = "SELECT CAST(total(length(rgb)) AS INTEGER) FROM pictures";
        self.bytes = self.conn.query_row(count, [], |row| row.get(0))?;
        if self.bytes <= self.budget {
            return Ok(());
        }
        self.conn.execute(
            "DELETE FROM pictures WHERE rowid IN (
                 SELECT rowid FROM (
                     SELECT rowid, sum(length(rgb)) OVER (ORDER BY used, rowid) - length(rgb) AS older_bytes
                     FROM pictures
                 ) WHERE older_bytes < ?1
             )",
            [self.bytes - self.budget / 10 * 9],
        )?;
        self.bytes = self.conn.query_row(count, [], |row| row.get(0))?;
        Ok(())
    }
}

fn bytes_of(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height) * 3
}

/// The disk cache is opened by the first worker that needs it, never by the window's thread.
enum Disk {
    Wanted(DiskBudget),
    Open(DiskCache),
    Off,
}

type Job = (u64, usize, ThumbKey);

#[derive(Default)]
struct ThumbState {
    jobs: std::collections::VecDeque<Job>,
    /// The jobs that a decoding thread took and has not delivered yet.
    decoding: usize,
    stop: bool,
    /// Decoded pictures with the tick of their last use.
    memory: std::collections::HashMap<(ThumbKey, u32), (Arc<Picture>, u64)>,
    tick: u64,
    stats: ThumbStats,
}

struct ThumbShared {
    state: Mutex<ThumbState>,
    disk: Mutex<Disk>,
    wake: Condvar,
    budget: u64,
    deliver: Box<dyn Fn(Thumb) + Send + Sync>,
    /// Sees each picture that a decoding thread starts on ([`ThumbnailService::watch_starts`]).
    starts: std::sync::OnceLock<StartWatch>,
}

/// What [`ThumbnailService::watch_starts`] is given.
type StartWatch = Box<dyn Fn(&ThumbKey) + Send + Sync>;

impl ThumbShared {
    /// Does something with the disk cache, if there is one. No error of it matters: the picture
    /// is made from the photo then.
    fn with_disk<T>(&self, action: impl FnOnce(&mut DiskCache) -> Option<T>) -> Option<T> {
        let mut disk = self.disk.lock().ok()?;
        if let Disk::Wanted(budget) = &*disk {
            *disk =
                DiskCache::open(budget, crate::store::unsuitable, crate::store::protect).map_or(Disk::Off, Disk::Open);
        }
        let Disk::Open(cache) = &mut *disk else {
            return None;
        };
        let done = action(cache);
        let bytes = cache.bytes;
        drop(disk);
        if let Ok(mut state) = self.state.lock() {
            state.stats.disk_bytes = u64::try_from(bytes).ok();
        }
        done
    }
}

/// Decodes pictures on a few threads of its own, the ones asked for last first (SPEC.md §11.2):
/// bounded workers, visible items first, obsolete requests dropped, and two caches of decoded
/// pictures with a budget each, keyed by file, revision and decoder version: one in memory, and
/// one on disk for the thumbnails that had to be made from the whole photo.
pub struct ThumbnailService {
    shared: Arc<ThumbShared>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl ThumbnailService {
    /// Starts `workers` decoding threads. `deliver` is called for every finished request, on a
    /// worker thread or, for a picture that is in memory, on the caller's.
    pub fn start(
        workers: usize,
        memory_budget: u64,
        disk: Option<DiskBudget>,
        deliver: impl Fn(Thumb) + Send + Sync + 'static,
    ) -> Result<ThumbnailService> {
        let shared = Arc::new(ThumbShared {
            state: Mutex::new(ThumbState::default()),
            disk: Mutex::new(disk.map_or(Disk::Off, Disk::Wanted)),
            wake: Condvar::new(),
            budget: memory_budget,
            deliver: Box::new(deliver),
            starts: std::sync::OnceLock::new(),
        });
        let mut threads = Vec::new();
        for number in 0..workers.max(1) {
            let shared = shared.clone();
            let thread = std::thread::Builder::new()
                .name(format!("ft-thumbs-{number}"))
                .spawn(move || thumb_worker(&shared))
                .map_err(|e| Error::internal(format!("could not start a thumbnail thread: {e}")))?;
            threads.push(thread);
        }
        Ok(ThumbnailService {
            shared,
            workers: threads,
        })
    }

    /// Asks for these pictures, the first first. What an earlier request asked for and has not
    /// been started is dropped: only what is wanted now is decoded.
    pub fn request(&self, generation: u64, wanted: Vec<(usize, ThumbKey)>) {
        let mut ready = Vec::new();
        {
            let Ok(mut state) = self.shared.state.lock() else {
                return;
            };
            state.stats.dropped += state.jobs.len() as u64;
            state.jobs.clear();
            for (index, key) in wanted {
                state.tick += 1;
                let tick = state.tick;
                match state.memory.get_mut(&(key.clone(), DECODER_VERSION)) {
                    Some((picture, used)) => {
                        *used = tick;
                        ready.push((index, key, picture.clone()));
                    }
                    None => state.jobs.push_back((generation, index, key)),
                }
            }
            state.stats.from_memory += ready.len() as u64;
        }
        self.shared.wake.notify_all();
        for (index, key, picture) in ready {
            (self.shared.deliver)(Thumb {
                index,
                generation,
                key,
                picture: Ok(picture),
            });
        }
    }

    pub fn stats(&self) -> ThumbStats {
        self.shared.state.lock().map(|state| state.stats).unwrap_or_default()
    }

    /// Nothing that was asked for waits or is being decoded: every picture of every request has been
    /// delivered, or was dropped for a newer request.
    pub fn is_idle(&self) -> bool {
        self.shared
            .state
            .lock()
            .is_ok_and(|state| state.jobs.is_empty() && state.decoding == 0)
    }

    /// Calls `starts` on the decoding thread each time one starts on a picture that was asked for,
    /// before it looks in either cache or at the file. A test holds a thread in it to decide when a
    /// file is read; the product watches nothing. Only the first watch that is given is kept.
    pub fn watch_starts(&self, starts: impl Fn(&ThumbKey) + Send + Sync + 'static) {
        let _ = self.shared.starts.set(Box::new(starts));
    }
}

impl Drop for ThumbnailService {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.stop = true;
            state.jobs.clear();
        }
        self.shared.wake.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// The file was last changed long enough ago.
fn settled(revision: &LightweightRevision) -> bool {
    u64::try_from(revision.mtime_ns).is_ok_and(|mtime| {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH + Duration::from_nanos(mtime))
            .is_ok_and(|age| age >= SETTLED)
    })
}

fn thumb_worker(shared: &ThumbShared) {
    loop {
        let job = {
            let Ok(mut state) = shared.state.lock() else { return };
            loop {
                if state.stop {
                    return;
                }
                if let Some(job) = state.jobs.pop_front() {
                    state.decoding += 1;
                    break job;
                }
                state = match shared.wake.wait(state) {
                    Ok(state) => state,
                    Err(_) => return,
                };
            }
        };
        let (generation, index, key) = job;
        if let Some(starts) = shared.starts.get() {
            starts(&key);
        }
        // It was being decoded for an earlier request when it was asked for again.
        let remembered = shared.state.lock().ok().and_then(|mut state| {
            state.tick += 1;
            let tick = state.tick;
            let (picture, used) = state.memory.get_mut(&(key.clone(), DECODER_VERSION))?;
            *used = tick;
            let picture = picture.clone();
            state.stats.from_memory += 1;
            Some(picture)
        });
        if let Some(picture) = remembered {
            (shared.deliver)(Thumb {
                index,
                generation,
                key,
                picture: Ok(picture),
            });
            delivered(shared);
            continue;
        }
        let for_disk = key.edge <= LARGEST_ON_DISK;
        let on_disk = for_disk
            .then(|| shared.with_disk(|cache| cache.get(&key)))
            .flatten()
            .map(Arc::new);
        let from_disk = on_disk.is_some();
        // Whether the picture is the one of the key. A file that is not (any more) what the key
        // says is shown as it is now, and remembered by no cache.
        let mut is_of_key = from_disk;
        let picture = match on_disk {
            Some(picture) => Ok(picture),
            None => picture_and_revision(&key.path, key.edge)
                .map(|(picture, revision)| {
                    is_of_key = revision == Some(key.revision);
                    if is_of_key && for_disk && !picture.embedded && settled(&key.revision) {
                        shared.with_disk(|cache| cache.put(&key, &picture).ok());
                    }
                    Arc::new(picture)
                })
                .map_err(|e| e.message),
        };
        if let Ok(mut state) = shared.state.lock() {
            match &picture {
                Ok(made) => {
                    if from_disk {
                        state.stats.from_disk += 1;
                    } else {
                        state.stats.decoded += 1;
                    }
                    state.tick += 1;
                    let tick = state.tick;
                    // A picture that is over the budget by itself is not remembered.
                    let size = |picture: &Picture| picture.rgb.len() as u64 + 64;
                    if is_of_key && size(made) <= shared.budget {
                        state
                            .memory
                            .insert((key.clone(), DECODER_VERSION), (made.clone(), tick));
                    }
                    // Over the budget, the pictures that were used longest ago go first.
                    let mut total: u64 = state.memory.values().map(|(picture, _)| size(picture)).sum();
                    while total > shared.budget {
                        let Some(oldest) = state
                            .memory
                            .iter()
                            .min_by_key(|(_, (_, used))| *used)
                            .map(|(key, _)| key.clone())
                        else {
                            break;
                        };
                        if let Some((gone, _)) = state.memory.remove(&oldest) {
                            total -= size(&gone);
                        }
                    }
                    state.stats.memory_bytes = total;
                    state.stats.memory_pictures = state.memory.len() as u64;
                }
                Err(_) => state.stats.failed += 1,
            }
        }
        (shared.deliver)(Thumb {
            index,
            generation,
            key,
            picture,
        });
        delivered(shared);
    }
}

/// A decoding thread has delivered what it took: the one who asked has it before the service is idle.
fn delivered(shared: &ThumbShared) {
    if let Ok(mut state) = shared.state.lock() {
        state.decoding = state.decoding.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_sort_as_numbers_and_case_is_ignored() {
        let mut names = vec![
            "IMG_10.jpg",
            "img_2.jpg",
            "IMG_1.jpg",
            "a.jpg",
            "B.jpg",
            "IMG_02.jpg",
            "IMG_2.JPG",
        ];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(
            names,
            [
                "a.jpg",
                "B.jpg",
                "IMG_1.jpg",
                "IMG_2.JPG",
                "img_2.jpg",
                "IMG_02.jpg",
                "IMG_10.jpg"
            ]
        );
    }

    #[test]
    fn a_listing_holds_only_photos_and_flags_sidecars_and_links() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "b.JPG",
            "a.jpeg",
            "notes.txt",
            "a.xmp",
            "c.jpg",
            "C.JPG.XMP",
            ".jpg",
            "d.PNG",
            "d.gif",
            "e.HEIC",
            "f.heif",
            "g.hif",
            "h.avif",
            // AppleDouble companions that macOS writes on exFAT, FAT and shares: of
            // photos, of one that is gone, of a sidecar.
            "._b.JPG",
            "._c.jpg",
            "._gone.jpg",
            "._a.xmp",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub.jpg")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("c.jpg"), dir.path().join("link.jpg")).unwrap();

        let listing = list_folder(dir.path()).unwrap();
        let seen: Vec<(&str, bool, Option<BrowseOnly>)> = listing
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.sidecar_hint, e.browse_only))
            .collect();
        let mut expected = vec![
            ("a.jpeg", true, None),
            ("b.JPG", false, None),
            ("c.jpg", true, None),
            ("d.PNG", false, None),
            ("e.HEIC", false, None),
            ("f.heif", false, None),
            ("g.hif", false, None),
        ];
        if cfg!(unix) {
            expected.push(("link.jpg", false, Some(BrowseOnly::Link)));
        }
        assert_eq!(seen, expected);
        // notes.txt, a.xmp, C.JPG.XMP, ".jpg" (no stem), d.gif, h.avif, the directory and the four
        // companions.
        assert_eq!(listing.other_entries, 11);
        assert!(!is_photo_name("._b.JPG") && is_photo_name("b.JPG"));
        assert_eq!(listing.unreadable_entries, 0);
        assert_eq!(listing.entries[0].revision.map(|revision| revision.size), Some(1));
    }

    #[test]
    fn a_missing_folder_is_an_error_with_its_path() {
        let e = list_folder(Path::new("/nonexistent/fasttagger")).unwrap_err();
        assert_eq!(e.kind, crate::model::ErrorKind::Io);
        assert_eq!(e.path.as_deref(), Some("/nonexistent/fasttagger"));
    }

    use crate::synth::{self, JpegSpec};

    /// An EXIF segment with an orientation and, if given, an embedded thumbnail.
    fn exif(orientation: u16, thumbnail: Option<&[u8]>) -> Vec<u8> {
        synth::exif_segment(orientation, thumbnail).unwrap()
    }

    fn photo(dir: &Path, name: &str, width: u16, height: u16, seed: u32, segments: Vec<Vec<u8>>) -> PathBuf {
        let path = dir.join(name);
        let spec = JpegSpec {
            width,
            height,
            seed,
            segments,
            ..JpegSpec::default()
        };
        std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
        path
    }

    fn mean(picture: &Picture) -> u32 {
        picture.rgb.iter().map(|value| u32::from(*value)).sum::<u32>() / picture.rgb.len() as u32
    }

    #[test]
    fn a_photo_is_reduced_to_the_wanted_size_and_keeps_its_shape() {
        let dir = tempfile::tempdir().unwrap();
        let wide = photo(dir.path(), "wide.jpg", 640, 480, 3, vec![]);
        let full = picture(&wide, 4000).unwrap();
        assert_eq!((full.width, full.height, full.rgb.len()), (640, 480, 640 * 480 * 3));
        let small = picture(&wide, 160).unwrap();
        assert_eq!((small.width, small.height, small.rgb.len()), (160, 120, 160 * 120 * 3));
        assert!(!small.embedded);
        assert!(
            mean(&small).abs_diff(mean(&full)) <= 3,
            "{} {}",
            mean(&small),
            mean(&full)
        );
        // A size the decoder cannot reach by itself is reached by averaging.
        let odd = picture(&wide, 100).unwrap();
        assert_eq!((odd.width, odd.height), (100, 75));
        let tall = photo(dir.path(), "tall.jpg", 100, 300, 4, vec![]);
        let small = picture(&tall, 160).unwrap();
        assert_eq!((small.width, small.height), (53, 160));
        // Progressive files decode the same way.
        let spec = JpegSpec {
            width: 320,
            height: 200,
            coding: synth::Coding::Progressive,
            ..JpegSpec::default()
        };
        let progressive = dir.path().join("progressive.jpg");
        std::fs::write(&progressive, synth::jpeg(&spec).unwrap()).unwrap();
        assert_eq!(
            picture(&progressive, 160).map(|p| (p.width, p.height)).unwrap(),
            (160, 100)
        );
    }

    #[test]
    fn the_exif_orientation_turns_the_picture() {
        let dir = tempfile::tempdir().unwrap();
        let (w, h) = (48u32, 32u32);
        let plain = picture(&photo(dir.path(), "plain.jpg", 48, 32, 9, vec![]), 4000).unwrap();
        let pixel = |picture: &Picture, x: u32, y: u32| {
            let at = (y * picture.width + x) as usize * 3;
            picture.rgb[at..at + 3].to_vec()
        };
        let (top_left, top_right) = (pixel(&plain, 0, 0), pixel(&plain, w - 1, 0));
        assert_ne!(top_left, top_right, "the test picture has different corners");
        // Where the stored top-left and top-right corners are shown, for each orientation:
        // T/B = top/bottom, L/R = left/right.
        let shown = ["TL TR", "TR TL", "BR BL", "BL BR", "TL BL", "TR BR", "BR TR", "BL TL"];
        for (orientation, corners) in (1u16..=8).zip(shown) {
            let file = photo(
                dir.path(),
                &format!("o{orientation}.jpg"),
                48,
                32,
                9,
                vec![exif(orientation, None)],
            );
            let turned = picture(&file, 4000).unwrap();
            let expected = if orientation >= 5 { (h, w) } else { (w, h) };
            assert_eq!((turned.width, turned.height), expected, "orientation {orientation}");
            let corner = |name: &str| {
                let x = if name.ends_with('L') { 0 } else { turned.width - 1 };
                let y = if name.starts_with('T') { 0 } else { turned.height - 1 };
                pixel(&turned, x, y)
            };
            let (left, right) = corners.split_once(' ').unwrap();
            assert_eq!(
                corner(left),
                top_left,
                "orientation {orientation}: the stored top-left corner"
            );
            assert_eq!(
                corner(right),
                top_right,
                "orientation {orientation}: the stored top-right corner"
            );
            assert_eq!(
                mean(&turned),
                mean(&plain),
                "orientation {orientation}: the same pixels"
            );
        }
        // A value outside 1 to 8 leaves the picture as it is.
        let odd = photo(dir.path(), "o9.jpg", 48, 32, 9, vec![exif(9, None)]);
        assert_eq!(picture(&odd, 4000).unwrap().rgb, plain.rgb);
    }

    /// What Rotate right and Rotate left stage (`plan::turned`) shows the picture of each of
    /// the eight orientations turned by a quarter, clockwise and counter-clockwise, as this module shows it.
    #[test]
    fn a_turned_orientation_shows_the_picture_turned_by_a_quarter() {
        use crate::model::FieldValue;
        use crate::plan::{Turn, turned};
        let (w, h) = (3u32, 2u32);
        let stored = || Raw {
            width: w,
            height: h,
            rgb: (0..w * h * 3).map(|n| n as u8).collect(),
        };
        // The picture as shown, turned by a quarter clockwise: the shown (x, y) of the new one is (y, H-1-x)
        // of the old, whose height is H.
        let clockwise = |raw: &Raw| {
            let mut rgb = Vec::new();
            for y in 0..raw.width {
                for x in 0..raw.height {
                    let at = (((raw.height - 1 - x) * raw.width + y) * 3) as usize;
                    rgb.extend_from_slice(&raw.rgb[at..at + 3]);
                }
            }
            Raw {
                width: raw.height,
                height: raw.width,
                rgb,
            }
        };
        for orientation in 1..=8u16 {
            let value = |turn| match turned(&FieldValue::Text(orientation.to_string()), turn).unwrap() {
                FieldValue::Text(text) => text.parse::<u16>().unwrap(),
                other => panic!("{other:?}"),
            };
            let shown = orient(stored(), orientation);
            let right = orient(stored(), value(Turn::Right));
            assert_eq!(right.rgb, clockwise(&shown).rgb, "{orientation} turned right");
            assert_eq!((right.width, right.height), (shown.height, shown.width));
            let left = orient(stored(), value(Turn::Left));
            assert_eq!(clockwise(&left).rgb, shown.rgb, "{orientation} turned left");
        }
        // A photo without one is shown as stored, and what is none of the eight is not turned.
        assert_eq!(
            turned(&FieldValue::Missing, Turn::Right),
            Ok(FieldValue::Text("6".to_string()))
        );
        for odd in ["0", "9", "x", ""] {
            assert!(turned(&FieldValue::Text(odd.to_string()), Turn::Left).is_err(), "{odd}");
        }
    }

    #[test]
    fn the_embedded_thumbnail_is_used_only_when_it_is_large_enough_and_has_the_photos_shape() {
        let dir = tempfile::tempdir().unwrap();
        let thumbnail = |width, height| {
            synth::jpeg(&JpegSpec {
                width,
                height,
                seed: 77,
                ..JpegSpec::default()
            })
            .unwrap()
        };
        let fitting = thumbnail(160, 120);
        assert!(fitting.len() < 60_000, "the thumbnail fits into one segment");
        let file = photo(dir.path(), "with.jpg", 640, 480, 5, vec![exif(6, Some(&fitting))]);
        let small = picture(&file, 120).unwrap();
        assert!(small.embedded);
        assert_eq!(
            (small.width, small.height),
            (90, 120),
            "reduced, then turned as the photo is"
        );
        // A larger picture than the thumbnail holds comes from the photo itself.
        let large = picture(&file, 400).unwrap();
        assert!(!large.embedded);
        assert_eq!((large.width, large.height), (300, 400));
        // A thumbnail of another shape is of an earlier version of the photo: not used.
        let stale = photo(
            dir.path(),
            "stale.jpg",
            640,
            480,
            5,
            vec![exif(1, Some(&thumbnail(120, 120)))],
        );
        assert!(!picture(&stale, 100).unwrap().embedded);
        // A thumbnail that does not decode is ignored, and the photo is shown.
        let broken = photo(
            dir.path(),
            "broken.jpg",
            640,
            480,
            5,
            vec![exif(1, Some(b"not a picture"))],
        );
        let shown = picture(&broken, 100).unwrap();
        assert!(!shown.embedded && shown.width == 100);
    }

    /// A PNG of `size` with these pixels, as an encoder writes it.
    fn encoded_png(
        path: &Path,
        size: (u32, u32),
        colour: (::png::ColorType, ::png::BitDepth),
        set: impl FnOnce(&mut ::png::Encoder<'_, std::fs::File>),
        data: &[u8],
    ) {
        let mut encoder = ::png::Encoder::new(std::fs::File::create(path).unwrap(), size.0, size.1);
        encoder.set_color(colour.0);
        encoder.set_depth(colour.1);
        set(&mut encoder);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
    }

    #[test]
    fn a_png_is_shown_whatever_its_pixels_are() {
        use ::png::{BitDepth, ColorType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let corners = |edge: u32| {
            let shown = picture(&path, edge).unwrap();
            assert_eq!((shown.width, shown.height, shown.embedded), (2, 1, false));
            shown.rgb
        };
        type Case<'a> = (ColorType, BitDepth, &'a [u8], [u8; 6]);
        let cases: [Case<'_>; 7] = [
            (
                ColorType::Rgb,
                BitDepth::Eight,
                &[1, 2, 3, 250, 251, 252],
                [1, 2, 3, 250, 251, 252],
            ),
            (
                ColorType::Rgb,
                BitDepth::Sixteen,
                &[1, 0, 2, 0, 3, 0, 250, 0, 251, 0, 252, 0],
                [1, 2, 3, 250, 251, 252],
            ),
            // What is transparent is on white.
            (
                ColorType::Rgba,
                BitDepth::Eight,
                &[9, 9, 9, 0, 100, 0, 200, 255],
                [255, 255, 255, 100, 0, 200],
            ),
            (
                ColorType::Grayscale,
                BitDepth::Eight,
                &[7, 200],
                [7, 7, 7, 200, 200, 200],
            ),
            (
                ColorType::Grayscale,
                BitDepth::One,
                &[0b0100_0000],
                [0, 0, 0, 255, 255, 255],
            ),
            (
                ColorType::GrayscaleAlpha,
                BitDepth::Eight,
                &[0, 255, 0, 128],
                [0, 0, 0, 127, 127, 127],
            ),
            (ColorType::Indexed, BitDepth::Eight, &[1, 0], [4, 5, 6, 1, 2, 3]),
        ];
        for (colour, depth, data, expected) in cases {
            let palette = |encoder: &mut ::png::Encoder<'_, std::fs::File>| {
                if colour == ColorType::Indexed {
                    encoder.set_palette(vec![1, 2, 3, 4, 5, 6]);
                }
            };
            encoded_png(&path, (2, 1), (colour, depth), palette, data);
            assert_eq!(corners(4000), expected, "{colour:?} {depth:?}");
        }
        // A colour that stands for transparent.
        let one = |encoder: &mut ::png::Encoder<'_, std::fs::File>| encoder.set_trns(vec![0, 1, 0, 2, 0, 3]);
        let rgb = (ColorType::Rgb, BitDepth::Eight);
        encoded_png(&path, (2, 1), rgb, one, &[1, 2, 3, 250, 251, 252]);
        assert_eq!(corners(4000), [255, 255, 255, 250, 251, 252]);
    }

    #[test]
    fn a_png_is_reduced_turned_and_converted_as_a_jpeg_is() {
        use ::png::{BitDepth, ColorType};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let spec = synth::PngSpec {
            width: 640,
            height: 480,
            seed: 3,
            ..synth::PngSpec::default()
        };
        std::fs::write(&path, synth::png(&spec).unwrap()).unwrap();
        let full = picture(&path, 4000).unwrap();
        assert_eq!((full.width, full.height, full.rgb.len()), (640, 480, 640 * 480 * 3));
        for (edge, size) in [
            (640, (640, 480)),
            (500, (500, 375)),
            (160, (160, 120)),
            (100, (100, 75)),
            (64, (64, 48)),
            (1, (1, 1)),
        ] {
            let small = picture(&path, edge).unwrap();
            assert_eq!((small.width, small.height), size);
            assert!(mean(&small).abs_diff(mean(&full)) <= 3, "{edge}");
        }
        // An exact average: four blocks of pixels.
        let blocks: Vec<u8> = (0..4u32)
            .flat_map(|y| (0..4u32).map(move |x| (y / 2 * 100 + x / 2 * 20 + x % 2 * 2) as u8))
            .collect();
        encoded_png(&path, (4, 4), (ColorType::Grayscale, BitDepth::Eight), |_| {}, &blocks);
        assert_eq!(
            picture(&path, 2).unwrap().rgb,
            [1, 1, 1, 21, 21, 21, 101, 101, 101, 121, 121, 121]
        );
        // A last row and column that fill no block, and an interlaced picture.
        let tall: Vec<u8> = (0..15u8).flat_map(|n| [n * 10, n * 10, n * 10]).collect();
        encoded_png(&path, (3, 5), (ColorType::Rgb, BitDepth::Eight), |_| {}, &tall);
        assert_eq!(
            (picture(&path, 2).unwrap().width, picture(&path, 2).unwrap().height),
            (1, 2)
        );

        // Turned by its EXIF block, which counts in front of the image data.
        let turned = |chunks: Vec<Vec<u8>>| {
            let spec = synth::PngSpec { chunks, ..spec.clone() };
            std::fs::write(&path, synth::png(&spec).unwrap()).unwrap();
            let shown = picture(&path, 4000).unwrap();
            (shown.width, shown.height)
        };
        let exif = &synth::exif_segment(6, None).unwrap()[10..];
        assert_eq!(turned(vec![]), (640, 480));
        assert_eq!(turned(vec![synth::png_chunk(b"eXIf", exif).unwrap()]), (480, 640));

        // Its colour profile, and a damaged one, which counts as none.
        let profile = |icc: &[u8]| {
            let mut data = b"a profile\0\0".to_vec();
            let text = synth::png_compressed_text_chunk("x", icc).unwrap();
            data.extend_from_slice(&text[8 + 3..text.len() - 4]);
            let spec = synth::PngSpec {
                chunks: vec![synth::png_chunk(b"iCCP", &data).unwrap()],
                ..synth::PngSpec::default()
            };
            std::fs::write(&path, synth::png(&spec).unwrap()).unwrap();
            picture(&path, 4000).unwrap()
        };
        std::fs::write(&path, synth::png(&synth::PngSpec::default()).unwrap()).unwrap();
        let stored = picture(&path, 4000).unwrap();
        let adobe = adobe_profile();
        assert_converted(&profile(&adobe), &stored, "a profile");
        assert_eq!(profile(&adobe[..adobe.len() / 2]).rgb, stored.rgb, "a damaged profile");
    }

    /// Where no decoder of the system decodes the picture of a HEIC, what is shown in its place says so, whatever
    /// the file's name says. The pictures themselves are in tests/heic_pictures.rs.
    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn a_heic_is_an_error_that_says_why_it_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.heic", "b.jpg"] {
            let path = dir.path().join(name);
            std::fs::write(&path, synth::heic(None)).unwrap();
            let why = picture(&path, 160).unwrap_err();
            assert_eq!(
                why.message,
                "the photo cannot be shown: this system has no decoder for the picture of a HEIC"
            );
            assert_eq!(cell_line(&why.message), "no HEIC decoder");
        }
        assert_eq!(cell_line("the photo cannot be shown: it ends early"), NOT_SHOWN);
    }

    /// A PNG is shown only within the bounds of what it may cost, and a damaged one is an error.
    #[test]
    fn a_png_that_is_damaged_or_too_large_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let good = synth::png(&synth::PngSpec::default()).unwrap();
        let data = good.windows(4).position(|window| window == b"IDAT").unwrap();
        // A header that says more pixels than there are, and more than are decoded.
        let sized = |width: u32, height: u32| {
            let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
            header.extend_from_slice(&[8, 2, 0, 0, 0]);
            [
                &good[..8],
                &synth::png_chunk(b"IHDR", &header).unwrap(),
                &good[8 + 25..],
            ]
            .concat()
        };
        for (what, bytes) in [
            ("cut", good[..data + 30].to_vec()),
            ("without data", good[..data - 4].to_vec()),
            ("only a signature", good[..8].to_vec()),
            ("more rows", sized(64, 49)),
            ("too many pixels", sized(40_000, 40_000)),
            ("too long", sized(2_000_000_000, 1)),
            ("no pixels", sized(0, 10)),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            let started = Instant::now();
            let shown = picture(&path, 128);
            assert!(shown.is_err(), "{what}");
            assert!(started.elapsed() < Duration::from_secs(5), "{what}");
        }
        std::fs::write(&path, &good).unwrap();
        assert!(picture(&path, 128).is_ok());
    }

    #[test]
    fn a_file_that_is_not_a_picture_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let good = synth::jpeg(&JpegSpec::default()).unwrap();
        for (name, bytes) in [
            ("empty.jpg", &b""[..]),
            ("text.jpg", &b"this is not a JPEG"[..]),
            ("cut.jpg", &good[..good.len() / 3]),
            ("marker.jpg", &[0xff, 0xd8, 0xff, 0xe1, 0xff, 0xff][..]),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let error = picture(&path, 128).unwrap_err();
            assert!(error.path.is_some(), "{name}: {}", error.message);
        }
        assert!(picture(&dir.path().join("missing.jpg"), 128).is_err());
    }

    #[test]
    fn the_service_decodes_what_is_wanted_now_and_remembers_within_its_budget() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let keys: Vec<ThumbKey> = (0..4u32)
            .map(|i| {
                let path = photo(dir.path(), &format!("p{i}.jpg"), 320, 240, i, vec![]);
                let revision = lightweight_revision(&std::fs::metadata(&path).unwrap());
                ThumbKey {
                    path,
                    revision,
                    edge: 64,
                }
            })
            .collect();
        let (sender, results) = mpsc::channel();
        // The first delivery waits for the test: with one worker, nothing else is decoded then.
        let (go, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some(gate));
        let service = ThumbnailService::start(1, 2 * (64 * 48 * 3 + 64), None, move |thumb: Thumb| {
            let _ = sender.send(thumb);
            if let Some(gate) = gate.lock().unwrap().take() {
                let _ = gate.recv_timeout(Duration::from_secs(60));
            }
        })
        .unwrap();
        let next = || {
            results
                .recv_timeout(Duration::from_secs(60))
                .expect("a picture arrives")
        };

        // Three pictures are asked for; while the first is being delivered, the view moves on.
        let all = |from: usize, to: usize| keys[from..to].iter().cloned().enumerate().collect::<Vec<_>>();
        service.request(1, all(0, 3));
        let first = next();
        assert_eq!((first.generation, first.index), (1, 0));
        assert_eq!(first.picture.as_ref().map(|p| (p.width, p.height)).unwrap(), (64, 48));
        service.request(2, vec![(7, keys[3].clone())]);
        go.send(()).unwrap();
        let second = next();
        assert_eq!(
            (second.generation, second.index),
            (2, 7),
            "the two obsolete requests were dropped"
        );
        assert_eq!(service.stats().dropped, 2);
        assert_eq!(service.stats().decoded, 2);

        // What is in memory comes back at once, without decoding; the budget holds two.
        service.request(3, vec![(0, keys[3].clone()), (1, keys[0].clone())]);
        let (a, b) = (next(), next());
        assert!(a.picture.is_ok() && b.picture.is_ok());
        let stats = service.stats();
        assert_eq!((stats.from_memory, stats.decoded, stats.memory_pictures), (2, 2, 2));
        service.request(4, vec![(0, keys[1].clone())]);
        assert!(next().picture.is_ok());
        let stats = service.stats();
        assert_eq!(
            (stats.decoded, stats.memory_pictures),
            (3, 2),
            "the oldest picture made room"
        );
        assert!(stats.memory_bytes <= 2 * (64 * 48 * 3 + 64));

        // A file that changed is another key; a file that is not a picture is reported.
        let bad = dir.path().join("bad.jpg");
        std::fs::write(&bad, b"no").unwrap();
        let bad_key = ThumbKey {
            revision: lightweight_revision(&std::fs::metadata(&bad).unwrap()),
            path: bad,
            edge: 64,
        };
        service.request(5, vec![(0, bad_key)]);
        assert!(next().picture.is_err());
        assert_eq!(service.stats().failed, 1);

        // The whole picture is over this budget by itself: it is delivered and not remembered.
        let whole = ThumbKey {
            edge: FULL,
            ..keys[0].clone()
        };
        service.request(6, vec![(0, whole)]);
        assert_eq!(next().picture.map(|p| (p.width, p.height)), Ok((320, 240)));
        let stats = service.stats();
        assert_eq!((stats.decoded, stats.memory_pictures), (4, 2));
        assert!(stats.memory_bytes <= 2 * (64 * 48 * 3 + 64));
    }

    #[test]
    fn a_picture_that_is_asked_for_again_while_it_is_decoded_is_decoded_once() {
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        let path = photo(dir.path(), "p.jpg", 320, 240, 1, vec![]);
        let key = key_of(&path, 64);
        let (sender, results) = mpsc::channel();
        let (go, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(Some(gate));
        let service = ThumbnailService::start(1, 1024 * 1024, None, move |thumb: Thumb| {
            let _ = sender.send((thumb.generation, thumb.index));
            if let Some(gate) = gate.lock().unwrap().take() {
                let _ = gate.recv_timeout(Duration::from_secs(60));
            }
        })
        .unwrap();
        let next = || {
            results
                .recv_timeout(Duration::from_secs(60))
                .expect("a picture arrives")
        };
        // The one worker is held at another photo; the picture is wanted twice in the queue, as
        // it is when it was decoded ahead and then asked for before it was ready.
        let other = key_of(&photo(dir.path(), "q.jpg", 64, 48, 2, vec![]), 64);
        service.request(1, vec![(0, other)]);
        assert_eq!(next(), (1, 0));
        service.request(2, vec![(1, key.clone()), (2, key)]);
        go.send(()).unwrap();
        assert_eq!((next(), next()), ((2, 1), (2, 2)));
        let stats = service.stats();
        assert_eq!((stats.decoded, stats.from_memory), (2, 1));
    }

    #[test]
    fn a_whole_picture_with_too_many_pixels_is_refused_and_still_shown_reduced() {
        let dir = tempfile::tempdir().unwrap();
        let path = photo(dir.path(), "long.jpg", 16_400, 16, 1, vec![]);
        let why = picture(&path, FULL).unwrap_err();
        assert!(
            why.message.contains("16400 × 16 pixels are too many"),
            "{}",
            why.message
        );
        assert_eq!(picture(&path, 2560).unwrap().width, 2560);
    }

    /// Adobe RGB (1998) to sRGB from the published definitions of both, as a reference that does
    /// not use the colour library.
    fn adobe_to_srgb(pixel: &[u8]) -> [f64; 3] {
        let [r, g, b] = [pixel[0], pixel[1], pixel[2]].map(|v| (f64::from(v) / 255.0).powf(2.19921875));
        let x = 0.57667 * r + 0.18556 * g + 0.18823 * b;
        let y = 0.29734 * r + 0.62736 * g + 0.07529 * b;
        let z = 0.02703 * r + 0.07069 * g + 0.99134 * b;
        [
            3.24045 * x - 1.53714 * y - 0.49853 * z,
            -0.96927 * x + 1.87601 * y + 0.04156 * z,
            0.05564 * x - 0.20403 * y + 1.05723 * z,
        ]
        .map(|linear| {
            let linear = linear.clamp(0.0, 1.0);
            let encoded = if linear <= 0.003_130_8 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            encoded * 255.0
        })
    }

    /// Asserts that `shown` is `stored` taken as Adobe RGB. (Dark colours outside sRGB may differ
    /// a little more: the steps of 8 bits are coarse there.)
    fn assert_converted(shown: &Picture, stored: &Picture, what: &str) {
        assert_eq!((shown.width, shown.height), (stored.width, stored.height), "{what}");
        for (shown, stored) in shown.rgb.chunks(3).zip(stored.rgb.chunks(3)) {
            for (channel, expected) in shown.iter().zip(adobe_to_srgb(stored)) {
                assert!(
                    (f64::from(*channel) - expected).abs() <= 6.0,
                    "{what}: {stored:?} is shown as {shown:?}, expected {:?}",
                    adobe_to_srgb(stored)
                );
            }
        }
    }

    fn adobe_profile() -> Vec<u8> {
        moxcms::ColorProfile::new_adobe_rgb().encode().unwrap()
    }

    /// The segments of a colour profile, split into `parts`.
    fn icc_segments(profile: &[u8], parts: usize) -> Vec<Vec<u8>> {
        profile
            .chunks(profile.len().div_ceil(parts))
            .enumerate()
            .map(|(place, part)| {
                let mut payload = b"ICC_PROFILE\0".to_vec();
                payload.extend([place as u8 + 1, parts as u8]);
                payload.extend(part);
                synth::segment(0xe2, &payload).unwrap()
            })
            .collect()
    }

    /// An EXIF segment whose EXIF directory has one SHORT or LONG entry, and after it a directory
    /// with the interoperability index.
    fn exif_colour_segment(tag: u16, kind: u16, value: u32, index: &[u8; 4]) -> Vec<u8> {
        let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
        let mut directory = |tag: u16, kind: u16, count: u32, value: [u8; 4]| {
            tiff.extend(1u16.to_le_bytes());
            tiff.extend(tag.to_le_bytes());
            tiff.extend(kind.to_le_bytes());
            tiff.extend(count.to_le_bytes());
            tiff.extend(value);
            tiff.extend(0u32.to_le_bytes());
        };
        // The directories are at 8, 26 and 44.
        directory(0x8769, 4, 1, 26u32.to_le_bytes());
        directory(tag, kind, 1, value.to_le_bytes());
        directory(0x0001, 2, 4, *index);
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend(tiff);
        synth::segment(0xe1, &payload).unwrap()
    }

    #[test]
    fn colours_are_converted_to_srgb_from_the_profile_or_from_what_exif_says() {
        let dir = tempfile::tempdir().unwrap();
        let shown = |name: &str, segments: Vec<Vec<u8>>| {
            picture(&photo(dir.path(), name, 160, 120, 21, segments), 4000).unwrap()
        };
        let stored = shown("plain.jpg", vec![]);
        let profile = adobe_profile();
        assert_converted(&shown("icc.jpg", icc_segments(&profile, 1)), &stored, "a profile");
        // In two segments, the second one first.
        let mut split = icc_segments(&profile, 2);
        split.reverse();
        let split = shown("split.jpg", split);
        assert_converted(&split, &stored, "a split profile");
        assert_ne!(split.rgb, stored.rgb);
        // Cameras say Adobe RGB in the EXIF block, and embed no profile.
        let marked = shown("space.jpg", vec![exif_colour_segment(0xa001, 3, 2, b"R98\0")]);
        assert_converted(&marked, &stored, "ColorSpace 2");
        let marked = shown("r03.jpg", vec![exif_colour_segment(0xa005, 4, 44, b"R03\0")]);
        assert_converted(&marked, &stored, "R03");
        // sRGB, however it is said, is shown as it is stored.
        let srgb = moxcms::ColorProfile::new_srgb().encode().unwrap();
        for (name, segments) in [
            ("srgb.jpg", vec![exif_colour_segment(0xa001, 3, 1, b"R98\0")]),
            ("r98.jpg", vec![exif_colour_segment(0xa005, 4, 44, b"R98\0")]),
            ("far.jpg", vec![exif_colour_segment(0xa005, 4, 0xffff_fff0, b"R03\0")]),
        ] {
            assert_eq!(shown(name, segments).rgb, stored.rgb, "{name}");
        }
        let srgb = shown("srgb-icc.jpg", icc_segments(&srgb, 1));
        assert!(srgb.rgb.iter().zip(&stored.rgb).all(|(a, b)| a.abs_diff(*b) <= 1));
        // A profile that cannot be used counts as none: a damaged one, one of another kind of
        // picture, one of which a part is missing.
        let grey = moxcms::ColorProfile::new_gray_with_gamma(2.2).encode().unwrap();
        for (name, segments) in [
            ("damaged.jpg", icc_segments(&profile[..profile.len() / 2], 1)),
            ("grey.jpg", icc_segments(&grey, 1)),
            ("half.jpg", icc_segments(&profile, 2)[..1].to_vec()),
        ] {
            assert_eq!(shown(name, segments).rgb, stored.rgb, "{name}");
        }
    }

    /// A JPEG with `between` put in front of each marker up to and with the scan's.
    fn with_between(jpeg: &[u8], between: &[u8]) -> Vec<u8> {
        let mut out = jpeg[..2].to_vec();
        let mut at = 2;
        loop {
            out.extend(between);
            let marker = jpeg[at + 1];
            if marker == 0xda {
                out.extend(&jpeg[at..]);
                return out;
            }
            let end = at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
            out.extend(&jpeg[at..end]);
            at = end;
        }
    }

    #[test]
    fn bytes_between_the_segments_do_not_hide_orientation_and_colours() {
        let dir = tempfile::tempdir().unwrap();
        let mut segments = vec![exif(6, None)];
        segments.extend(icc_segments(&adobe_profile(), 2));
        let spec = JpegSpec {
            width: 320,
            height: 240,
            seed: 17,
            segments,
            ..JpegSpec::default()
        };
        let plain = synth::jpeg(&spec).unwrap();
        let shown = |name: &str, bytes: &[u8], edge: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            picture(&path, edge).unwrap()
        };
        for edge in [100, 4000] {
            let expected = shown("plain.jpg", &plain, edge);
            assert!(expected.width < expected.height, "the orientation turns the picture");
            for (name, between) in [
                ("one fill byte", vec![0xff]),
                ("several fill bytes", vec![0xff; 7]),
                ("stray bytes", vec![0x12, 0x34, 0x56]),
                ("stray bytes and fill bytes", vec![0x07, 0xff, 0xff, 0xff]),
                ("an escaped 0xFF", vec![0xff, 0x00, 0xff]),
            ] {
                let bytes = with_between(&plain, &between);
                assert_ne!(bytes, plain);
                assert_eq!(shown("between.jpg", &bytes, edge), expected, "{name}, edge {edge}");
            }
        }
    }

    #[test]
    fn markers_without_contents_between_the_segments_do_not_hide_the_picture() {
        let dir = tempfile::tempdir().unwrap();
        let mut segments = vec![exif(6, None)];
        segments.extend(icc_segments(&adobe_profile(), 2));
        let plain = synth::jpeg(&JpegSpec {
            width: 320,
            height: 240,
            seed: 21,
            segments,
            ..JpegSpec::default()
        })
        .unwrap();
        let shown = |name: &str, bytes: &[u8], edge: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            picture(&path, edge)
        };
        for edge in [100, 4000] {
            let expected = shown("plain.jpg", &plain, edge).unwrap();
            for (name, between) in [
                ("TEM", vec![0xff, 0x01]),
                ("TEM and fill bytes", vec![0xff, 0xff, 0x01, 0xff]),
                ("RST", vec![0xff, 0xd3]),
                ("SOI", vec![0xff, 0xd8]),
                (
                    "a run of each",
                    vec![0x12, 0xff, 0x01, 0xff, 0xd0, 0xff, 0xff, 0xd7, 0xff, 0x00],
                ),
            ] {
                let bytes = with_between(&plain, &between);
                let result = shown("between.jpg", &bytes, edge);
                assert_eq!(result.as_ref().ok(), Some(&expected), "{name}, edge {edge}: {result:?}");
            }
        }
    }

    #[test]
    fn the_embedded_thumbnail_is_found_behind_each_kind_of_bytes_between_segments() {
        let dir = tempfile::tempdir().unwrap();
        let thumbnail = synth::jpeg(&JpegSpec {
            width: 160,
            height: 120,
            seed: 77,
            ..JpegSpec::default()
        })
        .unwrap();
        let plain = synth::jpeg(&JpegSpec {
            width: 640,
            height: 480,
            seed: 5,
            segments: vec![exif(6, Some(&thumbnail))],
            ..JpegSpec::default()
        })
        .unwrap();
        let shown = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            picture(&path, 120).unwrap()
        };
        let expected = shown("plain.jpg", &plain);
        assert!(expected.embedded);
        for between in [
            vec![0xff],
            vec![0x12, 0x34],
            vec![0xff, 0x00],
            vec![0xff, 0x01],
            vec![0xff, 0xd0],
            vec![0xff, 0xff, 0x01, 0x07, 0xff, 0xd7],
        ] {
            let bytes = with_between(&plain, &between);
            assert_eq!(shown("between.jpg", &bytes), expected, "{between:?}");
        }
    }

    #[test]
    fn a_head_that_is_cut_off_inside_bytes_between_segments_gives_an_answer() {
        let mut segments = vec![exif(6, None)];
        segments.extend(icc_segments(&adobe_profile(), 1));
        let plain = synth::jpeg(&JpegSpec {
            segments,
            ..JpegSpec::default()
        })
        .unwrap();
        let whole = with_between(&plain, &[0x12, 0xff, 0xff, 0xff]);
        let end = whole.len().min(1500);
        let mut seen = 0;
        for cut in 0..=end {
            let head = read_head(&whole[..cut]);
            seen += usize::from(head.exif.is_some());
        }
        assert!(seen > 0, "the EXIF block is found once it is complete");
        // The walk also passes markers without contents, and notes them for the decoder.
        for between in [
            vec![],
            vec![0x12, 0xff, 0xff, 0xff],
            vec![0xff, 0x01],
            vec![0xff, 0xd3, 0xff],
        ] {
            let head = read_head(&with_between(&plain, &between));
            assert!(
                head.exif.is_some() && head.icc.is_some() && head.frame.is_some(),
                "{between:?}"
            );
        }
    }

    #[test]
    fn an_embedded_thumbnail_has_the_colours_of_its_photo() {
        let dir = tempfile::tempdir().unwrap();
        let thumbnail = synth::jpeg(&JpegSpec {
            width: 160,
            height: 120,
            seed: 33,
            ..JpegSpec::default()
        })
        .unwrap();
        let plain = photo(dir.path(), "plain.jpg", 640, 480, 5, vec![exif(1, Some(&thumbnail))]);
        let stored = picture(&plain, 160).unwrap();
        let mut segments = vec![exif(1, Some(&thumbnail))];
        segments.extend(icc_segments(&adobe_profile(), 1));
        let shown = picture(&photo(dir.path(), "adobe.jpg", 640, 480, 5, segments), 160).unwrap();
        assert!(stored.embedded && shown.embedded);
        assert_converted(&shown, &stored, "the embedded thumbnail");
    }

    #[test]
    fn inks_and_greys_become_the_right_colours() {
        use jpeg_decoder::PixelFormat;
        let adobe = Colours {
            inverted_inks: true,
            ..Colours::default()
        };
        // No ink, all black, all cyan, half of every ink but black: as the decoder gives them for
        // a file of Adobe's kind.
        let inks = vec![0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 128, 128, 128, 0];
        let expected = [255, 255, 255, 0, 0, 0, 0, 255, 255, 127, 127, 127];
        assert_eq!(to_srgb(inks.clone(), PixelFormat::CMYK32, None, &adobe), expected);
        // Without Adobe's marker the numbers are stored as they are, and the decoder turns them.
        let turned: Vec<u8> = inks.iter().map(|ink| 255 - ink).collect();
        let plain = Colours::default();
        assert_eq!(to_srgb(turned, PixelFormat::CMYK32, None, &plain), expected);
        // Grey stays grey, with a profile too; of 16 bits the upper ones count.
        assert_eq!(
            to_srgb(vec![7, 200], PixelFormat::L8, None, &plain),
            [7, 7, 7, 200, 200, 200]
        );
        assert_eq!(
            to_srgb(vec![7, 1, 200, 2], PixelFormat::L16, None, &plain),
            [7, 7, 7, 200, 200, 200]
        );
        let linear = moxcms::ColorProfile::new_gray_with_gamma(1.0).encode().unwrap();
        let shown = to_srgb(vec![0, 55, 255], PixelFormat::L8, Some(linear), &plain);
        assert_eq!((shown[0], shown[8]), (0, 255));
        // A linear 55 of 255 is the sRGB value 128.
        assert!(shown[3..6].iter().all(|grey| grey.abs_diff(128) <= 2), "{shown:?}");
    }

    /// SPEC.md §14.1: no metadata input may panic the app.
    #[test]
    fn a_damaged_colour_profile_is_never_more_than_a_wrong_colour() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let pixels: Vec<u8> = (0..=255).cycle().take(240).collect();
        let profiles = [
            adobe_profile(),
            moxcms::ColorProfile::new_srgb().encode().unwrap(),
            moxcms::ColorProfile::new_gray_with_gamma(2.2).encode().unwrap(),
        ];
        for round in 0..6000 {
            let mut profile = profiles[round % profiles.len()].clone();
            for _ in 0..1 + next() % 5 {
                let at = next() as usize % profile.len();
                profile[at] = [0, 1, 0x7f, 0x80, 0xff, next() as u8][next() as usize % 6];
            }
            if next() % 8 == 0 {
                profile.truncate(next() as usize % profile.len());
            }
            let format = [
                jpeg_decoder::PixelFormat::RGB24,
                jpeg_decoder::PixelFormat::CMYK32,
                jpeg_decoder::PixelFormat::L8,
            ][next() as usize % 3];
            let shown = to_srgb(pixels.clone(), format, Some(profile), &Colours::default());
            assert_eq!(shown.len(), pixels.len() / format.pixel_bytes() * 3);
        }
    }

    /// Makes a file look as if it was changed an hour ago.
    fn age(path: &Path) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_secs(3600)))
            .unwrap();
    }

    /// Gives a folder this time of modification. On Windows a folder is opened only with "backup
    /// semantics", and its times are set with the right to write attributes alone.
    fn set_folder_modified(folder: &Path, time: SystemTime) {
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};
            std::fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(folder)
        };
        #[cfg(not(windows))]
        let opened = std::fs::File::open(folder);
        opened.and_then(|file| file.set_modified(time)).unwrap();
        assert_eq!(std::fs::metadata(folder).unwrap().modified().unwrap(), time);
    }

    fn key_of(path: &Path, edge: u32) -> ThumbKey {
        ThumbKey {
            path: path.to_path_buf(),
            revision: lightweight_revision(&std::fs::symlink_metadata(path).unwrap()),
            edge,
        }
    }

    /// Asks a new service for one picture after the other and returns them with the counters.
    fn serve(disk: &DiskBudget, keys: &[ThumbKey]) -> (Vec<Arc<Picture>>, ThumbStats) {
        let (sender, results) = std::sync::mpsc::channel();
        let service = ThumbnailService::start(1, 64 * 1024 * 1024, Some(disk.clone()), move |thumb: Thumb| {
            let _ = sender.send(thumb);
        })
        .unwrap();
        let mut pictures = Vec::new();
        for (generation, key) in (1..).zip(keys) {
            service.request(generation, vec![(0, key.clone())]);
            let thumb = results
                .recv_timeout(Duration::from_secs(60))
                .expect("a picture arrives");
            pictures.push(thumb.picture.unwrap());
        }
        (pictures, service.stats())
    }

    #[test]
    fn the_disk_cache_keeps_thumbnails_for_the_next_start_until_the_photo_changes() {
        let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let disk = DiskBudget {
            folder: data.path().join("app"),
            bytes: 1024 * 1024,
        };
        let file = photo(dir.path(), "secret-name.jpg", 320, 240, 1, vec![]);
        age(&file);
        let (first, stats) = serve(&disk, &[key_of(&file, 64)]);
        assert_eq!((stats.decoded, stats.from_disk), (1, 0));
        assert_eq!(stats.disk_bytes, Some(64 * 48 * 3));
        let (again, stats) = serve(&disk, &[key_of(&file, 64)]);
        assert_eq!((stats.decoded, stats.from_disk), (0, 1));
        assert_eq!(first, again);
        // Another size is another picture, and a large one is not kept on disk.
        for edge in [32, 1280] {
            serve(&disk, &[key_of(&file, edge)]);
        }
        let (_, stats) = serve(&disk, &[key_of(&file, 32), key_of(&file, 1280)]);
        assert_eq!((stats.decoded, stats.from_disk), (1, 1));

        // The photo changed: it is decoded again.
        let other = photo(dir.path(), "secret-name.jpg", 320, 240, 2, vec![]);
        age(&other);
        let (changed, stats) = serve(&disk, &[key_of(&file, 64)]);
        assert_eq!((stats.decoded, stats.from_disk), (1, 0));
        assert_ne!(changed, first);
        // A key of an earlier revision does not get the new picture kept under its name.
        let stale = ThumbKey {
            revision: LightweightRevision {
                size: 1,
                ..key_of(&file, 64).revision
            },
            ..key_of(&file, 64)
        };
        for _ in 0..2 {
            let (_, stats) = serve(&disk, &[stale.clone(), stale.clone()]);
            assert_eq!((stats.decoded, stats.from_disk, stats.from_memory), (2, 0, 0));
        }
        // A copy at another path, with the same time and size, is another photo.
        let copy = dir.path().join("copy.jpg");
        std::fs::copy(&file, &copy).unwrap();
        age(&copy);
        let mut twin = key_of(&copy, 64);
        twin.revision = key_of(&file, 64).revision;
        assert_eq!(serve(&disk, &[twin]).1.from_disk, 0);

        // Not kept: a photo that was changed a moment ago, and an embedded thumbnail.
        let fresh = photo(dir.path(), "fresh.jpg", 320, 240, 3, vec![]);
        let thumbnail = synth::jpeg(&JpegSpec {
            width: 160,
            height: 120,
            ..JpegSpec::default()
        })
        .unwrap();
        let camera = photo(dir.path(), "camera.jpg", 640, 480, 4, vec![exif(1, Some(&thumbnail))]);
        age(&camera);
        for _ in 0..2 {
            let (_, stats) = serve(&disk, &[key_of(&fresh, 64), key_of(&camera, 64)]);
            assert_eq!((stats.decoded, stats.from_disk), (2, 0));
        }
        // No name of a photo is in the cache, and only the user can read it (SPEC.md §14.2).
        for entry in std::fs::read_dir(&disk.folder).unwrap() {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            assert!(!bytes.windows(11).any(|part| part == b"secret-name"), "{path:?}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                    0,
                    "{path:?}"
                );
            }
        }
    }

    #[test]
    fn the_disk_cache_stays_within_its_budget_and_survives_damage() {
        let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let one = 64 * 48 * 3;
        let disk = DiskBudget {
            folder: data.path().to_path_buf(),
            bytes: 10 * one,
        };
        let keys: Vec<ThumbKey> = (0..25)
            .map(|i| {
                let path = photo(dir.path(), &format!("p{i}.jpg"), 320, 240, i, vec![]);
                age(&path);
                key_of(&path, 64)
            })
            .collect();
        let (_, stats) = serve(&disk, &keys);
        assert_eq!(stats.decoded, 25);
        let held = stats.disk_bytes.unwrap();
        assert!(held <= 10 * one && held >= 8 * one, "{held} bytes");
        // The latest pictures are the ones that were kept.
        let (_, stats) = serve(&disk, &keys[20..]);
        assert_eq!(stats.from_disk, 5);
        // A smaller budget holds from the start on.
        let smaller = DiskBudget {
            bytes: 3 * one,
            ..disk.clone()
        };
        let (_, stats) = serve(&smaller, &keys[24..]);
        assert!(stats.disk_bytes.unwrap() <= 3 * one);

        // A file that is no cache at all is made anew; one in the place of the folder is done
        // without. The pictures are there either way.
        std::fs::write(
            data.path().join(DISK_CACHE_FILE),
            b"this is not a database, but long enough".repeat(100),
        )
        .unwrap();
        let (_, stats) = serve(&disk, &keys[..1]);
        assert_eq!((stats.decoded, stats.disk_bytes), (1, Some(one)));
        assert_eq!(serve(&disk, &keys[..1]).1.from_disk, 1);
        let blocked = DiskBudget {
            folder: keys[0].path.clone(),
            bytes: one,
        };
        let (_, stats) = serve(&blocked, &keys[..1]);
        assert_eq!((stats.decoded, stats.disk_bytes), (1, None));
    }

    /// SPEC.md §8.3 "Journal location": where the store is refused, the disk cache makes nothing
    /// either. The folder could be made here, so a missing check would leave it.
    #[test]
    fn the_disk_cache_makes_nothing_where_the_store_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let disk = DiskBudget {
            folder: dir.path().join("app"),
            bytes: 1024 * 1024,
        };
        use crate::store::{protect, unsuitable};
        let on_a_share = |folder: &Path| {
            assert_eq!(folder, disk.folder);
            Ok(Some("on a share".to_string()))
        };
        let refused = DiskCache::open(&disk, on_a_share, protect);
        assert_eq!(refused.err().as_deref(), Some("on a share"));
        let not_asked = |_: &Path| Err(Error::internal("the folder cannot be asked"));
        assert!(DiskCache::open(&disk, not_asked, protect).is_err());
        assert!(!disk.folder.exists());
        // The folder itself is asked too once it is there: it does not stay.
        let once_there = |folder: &Path| Ok(folder.exists().then(|| "now on a share".to_string()));
        let refused = DiskCache::open(&disk, once_there, protect);
        assert_eq!(refused.err().as_deref(), Some("now on a share"));
        assert!(!disk.folder.exists());
        // Nor where the file system does not keep the permissions of the file.
        let not_kept = |_: &Path| Ok(Some("not kept".to_string()));
        let refused = DiskCache::open(&disk, unsuitable, not_kept).err().unwrap();
        assert!(refused.ends_with("not kept"), "{refused}");
        assert!(!disk.folder.exists());
        assert!(DiskCache::open(&disk, unsuitable, protect).is_ok());
        assert!(disk.folder.join(DISK_CACHE_FILE).exists());
    }

    /// The same through the service, in folders that can be written: the lock folder, or the
    /// cache's own file, is a link to a place that Linux does not vouch for.
    #[cfg(target_os = "linux")]
    #[test]
    fn thumbnails_are_made_without_a_disk_cache_where_the_store_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = photo(dir.path(), "a.jpg", 320, 240, 1, vec![]);
        age(&file);
        for (link, to) in [(crate::store::LOCK_FOLDER, "/proc"), (DISK_CACHE_FILE, "/proc/version")] {
            let data = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(to, data.path().join(link)).unwrap();
            let disk = DiskBudget {
                folder: data.path().to_path_buf(),
                bytes: 1024 * 1024,
            };
            let (_, stats) = serve(&disk, &[key_of(&file, 64)]);
            assert_eq!((stats.decoded, stats.disk_bytes), (1, None), "{link}");
            let names: Vec<_> = std::fs::read_dir(data.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, [link], "nothing was made there");
        }
    }

    struct Indexed {
        indexer: DirectoryIndexer,
        events: std::sync::mpsc::Receiver<FolderEvent>,
    }

    impl Indexed {
        fn start() -> Indexed {
            let (sender, events) = std::sync::mpsc::channel();
            let indexer = DirectoryIndexer::start(move |event| {
                let _ = sender.send(event);
            })
            .unwrap();
            Indexed { indexer, events }
        }

        fn open(&self, generation: u64, folder: &Path) {
            self.indexer.open(generation, vec![folder.to_path_buf()], false);
        }

        fn any(&self) -> FolderEvent {
            self.events
                .recv_timeout(Duration::from_secs(60))
                .expect("the indexer reports something")
        }

        /// The next event about what the folder holds.
        fn next(&self) -> FolderEvent {
            loop {
                let event = self.any();
                if !matches!(event, FolderEvent::Around { .. }) {
                    return event;
                }
            }
        }

        fn around(&self) -> Around {
            loop {
                if let FolderEvent::Around { around, .. } = self.any() {
                    return around;
                }
            }
        }

        /// The first listing, and the places of the chunks of revisions in the order they came.
        fn listing(&self, generation: u64) -> (FolderListing, Vec<usize>) {
            let mut listing: Option<FolderListing> = None;
            let mut chunks = Vec::new();
            loop {
                match self.next() {
                    FolderEvent::Reading { .. } => assert!(listing.is_none()),
                    FolderEvent::Listed {
                        generation: of,
                        listing: listed,
                    } if of == generation => {
                        listing = Some(listed);
                    }
                    FolderEvent::Revisions {
                        generation: of,
                        first,
                        revisions,
                    } if of == generation => {
                        let listed = listing.as_mut().expect("the names come first");
                        for (entry, revision) in listed.entries[first..].iter_mut().zip(revisions) {
                            entry.revision = revision;
                        }
                        chunks.push(first);
                    }
                    other => unreachable!("{other:?}"),
                }
                if let Some(listing) = &listing
                    && chunks.len() == listing.entries.len().div_ceil(CHUNK)
                {
                    return (listing.clone(), chunks);
                }
            }
        }

        /// The next new listing. It must be complete.
        fn changed(&self) -> FolderListing {
            match self.next() {
                FolderEvent::Changed { listing, .. } => {
                    assert!(listing.entries.iter().all(|entry| entry.revision.is_some()));
                    listing
                }
                other => unreachable!("{other:?}"),
            }
        }

        fn quiet(&self) {
            let event = self.events.recv_timeout(Duration::from_millis(1500));
            assert!(event.is_err(), "{event:?}");
        }
    }

    #[test]
    fn a_folder_is_listed_by_name_first_and_the_revisions_follow_from_what_is_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let count = 5 * CHUNK + 10;
        for i in 0..count {
            std::fs::write(dir.path().join(format!("{i}.jpg")), b"x").unwrap();
        }
        let indexed = Indexed::start();
        indexed.open(1, dir.path());
        let (listing, mut chunks) = indexed.listing(1);
        assert_eq!(listing, list_folder(dir.path()).unwrap(), "step by step or at once");
        assert_eq!(listing.entries.len(), count);
        chunks.sort_unstable();
        assert_eq!(chunks, (0..6).map(|chunk| chunk * CHUNK).collect::<Vec<_>>());

        // With the fourth chunk on screen, it comes first, then the rest, each chunk once.
        let (sender, order) = std::sync::mpsc::channel();
        let shared = IndexShared {
            requests: Mutex::new(IndexRequests {
                on_screen: 3 * CHUNK + 7,
                ..IndexRequests::default()
            }),
            wake: Condvar::new(),
            deliver: Box::new(move |event| {
                if let FolderEvent::Revisions { first, .. } = event {
                    let _ = sender.send(first / CHUNK);
                }
            }),
        };
        let names = || list_names(dir.path(), &mut |_| true).unwrap().unwrap().entries;
        assert!(read_revisions(&mut names(), &shared, Some(1)));
        assert_eq!(order.try_iter().collect::<Vec<_>>(), [3, 4, 5, 0, 1, 2]);
        // A request for another folder ends the work on this one.
        shared.requests.lock().unwrap().open = Some((2, vec![dir.path().to_path_buf()], false));
        assert!(!read_revisions(&mut names(), &shared, Some(1)));
        assert!(list_names(dir.path(), &mut |_| !shared.superseded()).unwrap().is_none());
    }

    fn names(listing: &FolderListing) -> Vec<String> {
        listing.entries.iter().map(|entry| entry.name.clone()).collect()
    }

    #[test]
    fn folders_are_grouped_with_a_folder_before_the_folders_in_it() {
        let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let given = paths(&["/p/d10", "/p/a b", "/p/d2", "/p/a/z", "/p/a", "/p/B", "/p/d2"]);
        assert_eq!(
            in_group_order(given),
            paths(&["/p/a", "/p/a/z", "/p/a b", "/p/B", "/p/d2", "/p/d10"])
        );
        let names = |names: &[&str]| -> Vec<FileEntry> {
            names
                .iter()
                .map(|name| FileEntry {
                    path: PathBuf::from(name),
                    name: name.rsplit('/').next().unwrap().to_string(),
                    revision: None,
                    sidecar_hint: false,
                    browse_only: None,
                })
                .collect()
        };
        let parts = [Part::new(Path::new("/p/a")), Part::new(Path::new("/p/B"))];
        let order = |grouped: bool| -> Vec<String> {
            let entries = names(&["/p/B/x1.jpg", "/p/a/x10.jpg", "/p/a/x2.jpg", "/p/B/x2.jpg"]);
            arrange(&parts, grouped, entries)
                .iter()
                .map(|entry| entry.path.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            order(true),
            ["/p/a/x2.jpg", "/p/a/x10.jpg", "/p/B/x1.jpg", "/p/B/x2.jpg"]
        );
        // Merged: by name, and one name in the order of the folders.
        assert_eq!(
            order(false),
            ["/p/B/x1.jpg", "/p/a/x2.jpg", "/p/B/x2.jpg", "/p/a/x10.jpg"]
        );
    }

    #[test]
    fn several_folders_are_one_listing_and_each_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let folders: Vec<PathBuf> = ["a", "b", "gone"].iter().map(|name| dir.path().join(name)).collect();
        for (folder, photos) in [(&folders[0], ["1.jpg", "3.jpg"]), (&folders[1], ["2.jpg", "3.jpg"])] {
            std::fs::create_dir(folder).unwrap();
            for photo in photos {
                std::fs::write(folder.join(photo), b"x").unwrap();
            }
        }
        // One that cannot be read is named; the others are there.
        let indexed = Indexed::start();
        indexed.indexer.open(3, folders.clone(), false);
        let (listing, _) = indexed.listing(3);
        assert_eq!(
            listing,
            list_folders(&folders, false).unwrap(),
            "step by step or at once"
        );
        assert_eq!(names(&listing), ["1.jpg", "2.jpg", "3.jpg", "3.jpg"]);
        assert_eq!(listing.entries[2].path, folders[0].join("3.jpg"));
        let gone = folders[2].to_string_lossy().into_owned();
        assert_eq!(
            listing.unreadable.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
            [Some(gone)]
        );
        // The same photos in groups, and merged again.
        indexed.indexer.arrange(true);
        let grouped = indexed.changed();
        assert_eq!(names(&grouped), ["1.jpg", "3.jpg", "2.jpg", "3.jpg"]);
        assert!(grouped.grouped && grouped.folders == folders);
        assert_eq!(grouped, list_folders(&folders, true).unwrap());
        indexed.indexer.arrange(false);
        assert_eq!(indexed.changed(), listing);
        // Each of the folders is followed, also the one that comes later.
        std::fs::write(folders[1].join("4.jpg"), b"x").unwrap();
        assert_eq!(names(&indexed.changed()), ["1.jpg", "2.jpg", "3.jpg", "3.jpg", "4.jpg"]);
        std::fs::remove_file(folders[0].join("1.jpg")).unwrap();
        assert_eq!(names(&indexed.changed()), ["2.jpg", "3.jpg", "3.jpg", "4.jpg"]);
        let made = dir.path().join("made");
        std::fs::create_dir(&made).unwrap();
        std::fs::write(made.join("5.jpg"), b"x").unwrap();
        std::fs::rename(&made, &folders[2]).unwrap();
        indexed.indexer.again();
        let listing = indexed.changed();
        assert_eq!(listing.entries.len(), 5);
        assert!(listing.unreadable.is_empty());
        // One of them goes away: what was listed of it stays.
        std::fs::rename(&folders[0], dir.path().join("away")).unwrap();
        indexed.indexer.again();
        let listing = indexed.changed();
        assert_eq!((listing.entries.len(), listing.unreadable.len()), (5, 1));
        // All of them: that is a failure, as with one folder.
        std::fs::rename(&folders[1], dir.path().join("away b")).unwrap();
        std::fs::rename(&folders[2], dir.path().join("away c")).unwrap();
        indexed.indexer.again();
        assert!(matches!(indexed.next(), FolderEvent::Failed { listed: true, .. }));
        assert!(list_folders(&folders, true).is_err());
    }

    #[test]
    fn ten_thousand_photos_of_several_folders_are_listed_in_both_orders() {
        let dir = tempfile::tempdir().unwrap();
        let folders: Vec<PathBuf> = (0..20).map(|n| dir.path().join(format!("f{n}"))).collect();
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
            for photo in 0..500 {
                std::fs::write(folder.join(format!("IMG_{photo}.jpg")), b"x").unwrap();
            }
        }
        let indexed = Indexed::start();
        indexed.indexer.open(1, folders.clone(), true);
        let (grouped, _) = indexed.listing(1);
        assert_eq!(grouped.entries.len(), 10_000);
        let place = |entry: usize| grouped.entries[entry].path.strip_prefix(dir.path()).unwrap();
        assert_eq!(place(499), Path::new("f0/IMG_499.jpg"));
        assert_eq!(place(500), Path::new("f1/IMG_0.jpg"));
        assert_eq!(place(5_000), Path::new("f10/IMG_0.jpg"));
        indexed.indexer.arrange(false);
        let merged = indexed.changed();
        assert_eq!(merged.entries.len(), 10_000);
        assert_eq!(merged.entries[19].path, folders[19].join("IMG_0.jpg"));
        assert_eq!(merged.entries[20].path, folders[0].join("IMG_1.jpg"));
    }

    #[test]
    fn the_subfolders_of_a_tree_are_the_folders_that_a_user_can_go_to_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["d10", "a-one", "B two", "d2", ".hidden", "d2/in 2"] {
            std::fs::create_dir(at(name)).unwrap();
        }
        // A file is no folder, and a link is not followed.
        std::fs::write(at("c.jpg"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(at("d2"), at("e-link")).unwrap();
        assert_eq!(
            subfolders(dir.path()).unwrap(),
            [at("a-one"), at("B two"), at("d2"), at("d10")],
            "by name without regard to case, numbers by their value; the folders in them are not read"
        );
        assert!(subfolders(&at("d2/in 2")).unwrap().is_empty());
        let missing = subfolders(&at("gone")).unwrap_err();
        assert!(missing.to_string().contains("gone"), "{missing}");
    }

    #[test]
    fn the_places_of_a_tree_begin_with_the_home_folder_and_hold_the_root_of_the_computer() {
        let found = places();
        let home = std::env::home_dir().filter(|home| home.is_absolute());
        if let Some(home) = home {
            assert_eq!(
                found[0],
                Place {
                    name: "Home".to_string(),
                    path: home
                }
            );
        }
        #[cfg(unix)]
        assert!(found.iter().any(|place| place.path == Path::new("/")), "{found:?}");
        #[cfg(windows)]
        assert!(
            found.iter().any(|place| place.path.to_string_lossy().ends_with(":\\")),
            "{found:?}"
        );
        let mut paths: Vec<&PathBuf> = found.iter().map(|place| &place.path).collect();
        paths.dedup();
        assert_eq!(paths.len(), found.len(), "each place once");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_desktop_and_the_pictures_are_where_the_xdg_list_says() {
        let home = Path::new("/srv/users/someone");
        let named = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Schreibtisch\"\nXDG_PICTURES_DIR=\"/srv/bilder\"\nXDG_MUSIC_DIR=\"$HOME/\"\n";
        assert_eq!(
            xdg_folder(named, "XDG_DESKTOP_DIR", home),
            Some(home.join("Schreibtisch"))
        );
        assert_eq!(
            xdg_folder(named, "XDG_PICTURES_DIR", home),
            Some(PathBuf::from("/srv/bilder"))
        );
        // The home folder is where XDG puts a folder that is not wanted; a relative path is no answer.
        assert_eq!(xdg_folder(named, "XDG_MUSIC_DIR", home), None);
        assert_eq!(xdg_folder("XDG_DESKTOP_DIR=\"Desk\"", "XDG_DESKTOP_DIR", home), None);
        assert_eq!(xdg_folder(named, "XDG_VIDEOS_DIR", home), None);
    }

    #[test]
    fn around_a_folder_are_the_folders_next_to_it_above_it_and_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in [
            "d10",
            "a-one",
            "B two",
            "d2",
            ".hidden",
            "d2/in 2",
            "d2/in 10",
            "d2/.fasttagger",
        ] {
            std::fs::create_dir(at(name)).unwrap();
        }
        // A file is no folder, and a link is not followed.
        std::fs::write(at("c.jpg"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(at("d2"), at("e-link")).unwrap();
        let indexed = Indexed::start();
        let mut generation = 0;
        let mut around = |name: &str| {
            generation += 1;
            indexed.open(generation, &at(name));
            indexed.around()
        };
        let up = Some(dir.path().to_path_buf());
        let all = |previous: &str, next: &str, down: Vec<PathBuf>| Around {
            previous: (!previous.is_empty()).then(|| at(previous)),
            next: (!next.is_empty()).then(|| at(next)),
            up: up.clone(),
            down,
        };
        // By name without regard to case, numbers by their value; nothing before the first one and
        // nothing after the last.
        assert_eq!(around("a-one"), all("", "B two", vec![]));
        assert_eq!(around("B two"), all("a-one", "d2", vec![]));
        assert_eq!(around("d2"), all("B two", "d10", vec![at("d2/in 2"), at("d2/in 10")]));
        assert_eq!(around("d10"), all("d2", "", vec![]));
        // From a folder that is hidden, or that is not there, its neighbours can be reached.
        assert_eq!(around("c three"), all("B two", "d2", vec![]));
        assert_eq!(around(".hidden"), all("", "a-one", vec![]));
        // From the top there is no way up.
        let top = dir.path().ancestors().last().unwrap().to_path_buf();
        assert_eq!(Around::of(&top, vec![]), Around::default());
        // A folder that comes into the open one can be gone to, also when it came in the step of the
        // clock in which the open folder changed before, so that its time did not move (NTFS in the
        // Windows VM moves a folder's time in steps of about 2 ms; the folders made at the top of
        // this test all had one time, and the new one came 2 to 9 ms after them). That takes the
        // system's notification (FSEvents on a Mac). Where there is none, the folder's time is all
        // it is told by, so the test makes sure that it moved, by more than a step of any file
        // system's clock.
        around("d10");
        let before = std::fs::metadata(at("d10")).unwrap().modified().unwrap();
        std::fs::create_dir(at("d10/new")).unwrap();
        let notified = cfg!(any(target_os = "linux", target_os = "macos", windows));
        set_folder_modified(
            &at("d10"),
            if notified {
                before
            } else {
                before + Duration::from_secs(2)
            },
        );
        assert_eq!(indexed.around(), all("d2", "", vec![at("d10/new")]));
        // Several folders that are open have nothing around them.
        indexed.indexer.open(99, vec![at("d2"), at("d10")], false);
        loop {
            match indexed.any() {
                FolderEvent::Around { generation, .. } => assert_ne!(generation, 99),
                FolderEvent::Listed { generation: 99, .. } => break,
                _ => {}
            }
        }
        indexed.quiet();
    }

    #[test]
    fn a_change_of_the_folder_is_noticed_and_reported_once() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let indexed = Indexed::start();
        indexed.open(7, dir.path());
        assert_eq!(indexed.listing(7).0.entries.len(), 2);
        // A photo that comes, one that goes, one that gets another name.
        std::fs::write(dir.path().join("c.jpg"), b"x").unwrap();
        assert_eq!(names(&indexed.changed()), ["a.jpg", "b.jpg", "c.jpg"]);
        std::fs::remove_file(dir.path().join("a.jpg")).unwrap();
        assert_eq!(names(&indexed.changed()), ["b.jpg", "c.jpg"]);
        std::fs::rename(dir.path().join("b.jpg"), dir.path().join("z.jpg")).unwrap();
        // Its old name counts as a photo that is missing until it is gone.
        assert_eq!(names(&indexed.changed()), ["b.jpg", "c.jpg", "z.jpg"]);
        assert_eq!(names(&indexed.changed()), ["c.jpg", "z.jpg"]);
        // A sidecar that comes is a change of the photo's entry.
        std::fs::write(dir.path().join("c.xmp"), b"x").unwrap();
        let listing = indexed.changed();
        assert!(listing.entries[0].sidecar_hint && listing.other_entries == 1);
        // A photo that is changed in place: the folder itself does not change, so this takes the
        // system's notification (FSEvents on a Mac).
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            std::fs::write(dir.path().join("c.jpg"), b"longer").unwrap();
            assert_eq!(indexed.changed().entries[0].revision.map(|r| r.size), Some(6));
        }
        // A hint that nothing follows from is not reported: here, a file is opened for writing.
        drop(
            std::fs::File::options()
                .write(true)
                .open(dir.path().join("c.jpg"))
                .unwrap(),
        );
        indexed.quiet();
        // Being asked to look again reports nothing new either.
        indexed.indexer.again();
        indexed.quiet();
    }

    #[test]
    fn a_photo_is_gone_only_when_it_stays_missing() {
        let folder = |names: &[&str]| -> Vec<FileEntry> {
            names
                .iter()
                .map(|name| FileEntry {
                    path: Path::new("photos").join(name),
                    name: name.to_string(),
                    revision: Some(LightweightRevision {
                        size: 1,
                        mtime_ns: 1,
                        identity: None,
                        read_only: false,
                    }),
                    sidecar_hint: false,
                    browse_only: None,
                })
                .collect()
        };
        let begin = Instant::now();
        let mut reported = folder(&["a.jpg", "b.jpg", "c.jpg"]);
        let mut missing = HashMap::new();
        // What is reported for a listing with these names, made so many seconds after the first:
        // the names, whether nothing changed, and the number of the missing photos.
        let mut listed = |names: &[&str], seconds: f64| {
            let mut listing = folder(names);
            let now = begin + Duration::from_secs_f64(seconds);
            keep_missing(&reported, &mut listing, &mut missing, now);
            let names: Vec<String> = listing.iter().map(|entry| entry.name.clone()).collect();
            let same = listing == reported;
            reported = listing;
            (names, same, missing.len())
        };
        // Missing for a moment (a replace): nothing changed, and nothing is remembered of it.
        assert_eq!(listed(&["a.jpg", "c.jpg"], 0.0), (words("a b c"), true, 1));
        assert_eq!(listed(&["a.jpg", "b.jpg", "c.jpg"], 0.1), (words("a b c"), true, 0));
        // Missing again later is another moment, not the same one. What is new is reported.
        assert_eq!(listed(&["a.jpg", "c.jpg"], 5.0), (words("a b c"), true, 1));
        assert_eq!(listed(&["a.jpg", "c.jpg", "d.jpg"], 6.9), (words("a b c d"), false, 1));
        // It stays missing: it is gone. Another one that is missing has its own time.
        assert_eq!(listed(&["c.jpg", "d.jpg"], 7.1), (words("a c d"), false, 1));
        assert_eq!(listed(&["c.jpg", "d.jpg"], 9.2), (words("c d"), false, 0));
        // A name of which only the case changed is not listed twice.
        assert_eq!(listed(&["C.jpg", "d.jpg"], 20.0).0, ["C.jpg", "d.jpg"]);

        fn words(stems: &str) -> Vec<String> {
            stems.split(' ').map(|stem| format!("{stem}.jpg")).collect()
        }
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_reported_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("photos");
        let indexed = Indexed::start();
        indexed.open(1, &folder);
        match indexed.next() {
            FolderEvent::Failed {
                generation: 1,
                error,
                listed: false,
            } => assert_eq!(error.kind, crate::model::ErrorKind::Io),
            other => unreachable!("{other:?}"),
        }
        // It comes: that is a first listing.
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.jpg"), b"x").unwrap();
        indexed.indexer.again();
        assert_eq!(indexed.listing(1).0.entries.len(), 1);
        // It goes (a drive that is taken out) and comes back.
        let away = dir.path().join("away");
        std::fs::rename(&folder, &away).unwrap();
        indexed.indexer.again();
        match indexed.next() {
            FolderEvent::Failed { listed: true, .. } => {}
            other => unreachable!("{other:?}"),
        }
        std::fs::rename(&away, &folder).unwrap();
        // Without being asked: it tries again by itself.
        assert_eq!(indexed.changed().entries.len(), 1);
    }
}
