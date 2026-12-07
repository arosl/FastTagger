//! File system operations of the transaction (SPEC.md §4, §8, §9), one function per need, with
//! `#[cfg]` bodies per platform instead of a trait (SPEC.md §1.4).
//!
//! There is no list of file systems that are written to (SPEC.md §4.2): what a destination folder
//! can do is tried out there, by the folder check of `commit.rs`, with the functions of this file.
//! [`filesystem`] only tells where a folder is, for FastTagger's own data and for reports.
//!
//! Windows needs calls that the standard library does not have, and so do the DOS flags of a file
//! on Linux and the creation time of a file on a Mac. They are in the modules `win`, `dos` and `mac`
//! at the end of this file, the only places of this file where `unsafe` is allowed.

use crate::model::{Error, ErrorKind, FileIdentity, Reason, Refusal, RefusalCode, Result, VerifiedRevision, hex};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// What the system says about the file system that holds a path. It does not say whether a write
/// is safe there: that is the folder check's answer, never the type's (SPEC.md §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Filesystem {
    /// The file system's own name for its type (`ext4`, `apfs`, `NTFS`, …). For reports only.
    pub kind: String,
    /// Why a program on another computer may change the files here too, or why the system does
    /// not rule that out, as the end of a sentence. `None` for a disk or the memory of this
    /// computer. FastTagger's own data is not kept in such a place (SPEC.md §8.3). For photos it
    /// decides nothing: a FastTagger on another computer is one more program that may change them
    /// (SPEC.md §8.7).
    pub shared: Option<String>,
    /// Whether the file system has permissions, as far as the system or the type says it. `false`
    /// is certain; on Unix a file system with `true` may still not keep what it is given.
    /// FastTagger's own data is not kept where there are none (SPEC.md §14.1). For photos it
    /// decides nothing.
    pub permissions: bool,
}

/// The identity and attributes of what is at `path`, without following a link. `None` when
/// nothing is there.
#[cfg(unix)]
pub fn identity(path: &Path) -> Result<Option<FileIdentity>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("examining the file", path, &e)),
    };
    Ok(Some(identity_in(&meta)))
}

/// The identity that the metadata of a file says, as [`identity`] gives it.
#[cfg(unix)]
fn identity_in(meta: &std::fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    FileIdentity {
        volume: meta.dev(),
        file: meta.ino(),
        links: meta.nlink(),
        size: meta.len(),
        mtime_ns: mtime_ns(meta),
        mode: meta.mode(),
        regular: meta.is_file(),
    }
}

/// The modification time of a file in nanoseconds since 1970, as its identity has it; 0 for a time
/// before 1970.
#[cfg(unix)]
fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0)
}

/// On Windows the identity is the volume's serial number and the file's index, and `mode` holds
/// the attribute flags. A link, any other reparse point and a file that a synchronisation
/// program manages are not plain files.
#[cfg(windows)]
pub fn identity(path: &Path) -> Result<Option<FileIdentity>> {
    let failed = |e: std::io::Error| Error::io("examining the file", path, &e);
    let file = match open_to_ask(path, false) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    identity_of(&file).map(Some).map_err(failed)
}

#[cfg(windows)]
fn identity_of(file: &File) -> std::io::Result<FileIdentity> {
    let found = win::information(file)?;
    Ok(FileIdentity {
        volume: u64::from(found.volume),
        file: found.index,
        links: u64::from(found.links),
        size: found.size,
        mtime_ns: ns_of_ticks(found.written),
        mode: found.attributes & !VOLATILE,
        regular: found.attributes & NOT_PLAIN == 0,
    })
}

/// A Windows file time (100 ns since 1601) as nanoseconds since 1970; 0 where it does not fit.
#[cfg(windows)]
fn ns_of_ticks(written: u64) -> i64 {
    i64::try_from(written)
        .map(|ticks| (ticks - UNIX_EPOCH_TICKS).saturating_mul(100))
        .unwrap_or(0)
}

/// The start of 1970 in the units of a Windows file time: 100 ns since the start of 1601.
#[cfg(windows)]
const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;

/// The marks of a file or folder that a synchronisation program manages (OneDrive "Files
/// On-Demand" and its kind): offline, recalled when opened or read, pinned or unpinned.
#[cfg(windows)]
const MANAGED: u32 = {
    use windows_sys::Win32::Storage::FileSystem as fs;
    fs::FILE_ATTRIBUTE_OFFLINE
        | fs::FILE_ATTRIBUTE_RECALL_ON_OPEN
        | fs::FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | fs::FILE_ATTRIBUTE_PINNED
        | fs::FILE_ATTRIBUTE_UNPINNED
};

/// Not a plain file: a folder, a device, a link or another reparse point, a managed file.
#[cfg(windows)]
const NOT_PLAIN: u32 = {
    use windows_sys::Win32::Storage::FileSystem as fs;
    fs::FILE_ATTRIBUTE_DIRECTORY | fs::FILE_ATTRIBUTE_DEVICE | fs::FILE_ATTRIBUTE_REPARSE_POINT | MANAGED
};

/// The two flags that Windows manages itself. "Archive" is set by every change of a file, a
/// replace among them, so that the next backup takes the file; a file with no other flag is
/// "normal". Neither is part of a file's identity, and neither is preserved or compared.
#[cfg(windows)]
const VOLATILE: u32 = {
    use windows_sys::Win32::Storage::FileSystem as fs;
    fs::FILE_ATTRIBUTE_ARCHIVE | fs::FILE_ATTRIBUTE_NORMAL
};

/// Opens what is at `path` to ask about it, not to read it: such a handle is given also while
/// another program has the file open for itself alone. With `follow`, a link leads to what it
/// names.
#[cfg(windows)]
fn open_to_ask(path: &Path, follow: bool) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    // "Backup semantics" is what lets a folder be opened at all.
    let flags = if follow {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    };
    std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path)
}

/// Whether the file's own attributes forbid changing it: no write permission for its owner
/// (Unix), or the read-only flag (Windows). Such a photo is not replaced.
pub fn write_protected(identity: &FileIdentity) -> bool {
    if cfg!(windows) {
        identity.mode & 0x1 != 0
    } else {
        identity.mode & 0o200 == 0
    }
}

/// Why the photo at `path` cannot be replaced, which the system says before anything is made for it
/// (SPEC.md §9.1: writability): it is write-protected ([`write_protected`]), it is locked, or
/// deleting it is denied. A replace deletes the old file, so the last two make the replace fail after the
/// prepared file and the retained copy were made. On Windows also: another program holds it,
/// its permissions deny changing it, or reading it ([`replace_denied`]). `None` when nothing that can be asked says
/// so, also when the question cannot be answered here: the replace itself is then the test, and its
/// outcome is looked at as before. `identity` is what was found at `path` a moment ago.
pub fn not_replaceable(path: &Path, identity: &FileIdentity) -> Option<Refusal> {
    let refused = |message: &str| Some(Refusal::new(RefusalCode::NotWritable, message));
    if write_protected(identity) {
        return refused("This photo is write-protected, so it is not replaced.");
    }
    match replace_denied(path) {
        #[cfg(unix)]
        Some(Denied::Locked) => refused("This photo is locked, so it is not replaced. Unlock it to edit it."),
        #[cfg(unix)]
        Some(Denied::AppendOnly) => {
            refused("This photo may only be added to (it is append-only), so it is not replaced.")
        }
        Some(Denied::Delete) => refused(
            "Deleting this photo is denied by its permissions or its folder's, and a replace deletes the old file, so it is not replaced.",
        ),
        #[cfg(windows)]
        Some(Denied::InUse) => Some(in_use()),
        #[cfg(windows)]
        Some(Denied::Change) => refused(
            "The permissions of this photo deny changing it (its content, its attributes or its extended attributes), so it is not replaced.",
        ),
        #[cfg(windows)]
        Some(Denied::Read) => Some(not_openable()),
        None => None,
    }
}

/// The refusal of a photo whose permissions deny opening it, or reading its content.
#[cfg(windows)]
fn not_openable() -> Refusal {
    Refusal::new(
        RefusalCode::NotWritable,
        "The permissions of this photo do not let FastTagger open it, so it is not changed.",
    )
}

/// The refusal of a photo that another program has open in a way that forbids its replace.
#[cfg(windows)]
fn in_use() -> Refusal {
    Refusal::new(
        RefusalCode::NotWritable,
        "Another program has this photo open and does not let it be replaced. Close it there. Then write again.",
    )
}

/// Why the photo at `path` cannot be opened at all, when that is what the system says: its permissions
/// deny it, or another program has it open for itself alone. For a photo whose lock or first reading
/// failed, so that the refusal names the reason (observed in the Windows test VM: a deny of
/// "write" denies every open, as it holds the right to wait for the file, and a deny of reading denies
/// the reading). `None` for every other answer, and elsewhere than on Windows, where reading a photo
/// and examining it are separate rights and the error itself says which was denied.
#[cfg(windows)]
pub fn open_refused(path: &Path) -> Option<Refusal> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    let code = opened.err()?.raw_os_error()?;
    if code == i32::try_from(ERROR_ACCESS_DENIED).ok()? {
        Some(not_openable())
    } else if code == i32::try_from(ERROR_SHARING_VIOLATION).ok()? {
        Some(in_use())
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn open_refused(_path: &Path) -> Option<Refusal> {
    None
}

/// What forbids a replace of a file whose own permissions allow writing it.
enum Denied {
    /// The file may not be changed or deleted at all: "locked" on a Mac (`uchg`, `schg`), "immutable"
    /// on Linux (`chattr +i`). On Windows the read-only flag is the lock ([`write_protected`]).
    #[cfg(unix)]
    Locked,
    /// Only adding to the end of the file is allowed (`uappnd`, `sappnd`, `chattr +a`).
    #[cfg(unix)]
    AppendOnly,
    /// An access control list or the folder denies deleting it.
    Delete,
    /// Another program has it open and does not share deleting it.
    #[cfg(windows)]
    InUse,
    /// Its access control list denies changing its content, its attributes or its extended
    /// attributes, which the photo's owner keeps for itself so.
    #[cfg(windows)]
    Change,
    /// Its access control list denies reading its content, which an earlier reading through a
    /// share was not told ([`replace_denied`]).
    #[cfg(windows)]
    Read,
}

/// On a Mac the system answers for the delete that a rename over the file is: its flags and its
/// access control list, and those of its folder, through `access` with `_DELETE_OK` (`<sys/unistd.h>`,
/// the bit that `accessx_np` takes too). The flags are read first, for the reason that the user sees.
/// This has not yet run on a Mac.
#[cfg(target_os = "macos")]
fn replace_denied(path: &Path) -> Option<Denied> {
    use rustix::fs::{Access, AtFlags, CWD};
    use rustix::io::Errno;
    use std::os::macos::fs::MetadataExt;
    // UF_IMMUTABLE, SF_IMMUTABLE; UF_APPEND, SF_APPEND (`<sys/stat.h>`).
    const LOCKED: u32 = 0x0000_0002 | 0x0002_0000;
    const APPEND_ONLY: u32 = 0x0000_0004 | 0x0004_0000;
    const DELETE_OK: i32 = 1 << 12;
    let flags = std::fs::symlink_metadata(path).ok()?.st_flags();
    if flags & LOCKED != 0 {
        return Some(Denied::Locked);
    }
    if flags & APPEND_ONLY != 0 {
        return Some(Denied::AppendOnly);
    }
    match rustix::fs::accessat(CWD, path, Access::from_bits_retain(DELETE_OK), AtFlags::empty()) {
        Err(Errno::PERM) => Some(Denied::Locked),
        Err(Errno::ACCESS) => Some(Denied::Delete),
        _ => None,
    }
}

/// On Linux what forbids a rename over the file besides the folder's permissions, which are the folder
/// check's question: the flags `immutable` and `append-only` (`chattr`), and a folder with the sticky bit
/// (like `/tmp`) where neither the file nor the folder is the user's. A file system without such flags
/// does not answer.
#[cfg(target_os = "linux")]
fn replace_denied(path: &Path) -> Option<Denied> {
    use rustix::fs::IFlags;
    use std::os::unix::fs::MetadataExt;
    if let Ok(flags) = open_itself(path).and_then(|file| Ok(rustix::fs::ioctl_getflags(file)?)) {
        if flags.contains(IFlags::IMMUTABLE) {
            return Some(Denied::Locked);
        }
        if flags.contains(IFlags::APPEND) {
            return Some(Denied::AppendOnly);
        }
    }
    let user = rustix::process::geteuid();
    let file = std::fs::symlink_metadata(path).ok()?;
    let folder = std::fs::symlink_metadata(path.parent()?).ok()?;
    let others = |owner: u32| owner != user.as_raw();
    (!user.is_root() && folder.mode() & 0o1000 != 0 && others(file.uid()) && others(folder.uid()))
        .then_some(Denied::Delete)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn replace_denied(_path: &Path) -> Option<Denied> {
    None
}

/// On Windows `ReplaceFileW` needs to delete the photo. The system decides that as it opens the
/// photo for deleting: a deny on the photo alone is outweighed by the folder's right to delete what
/// is in it, and both together deny it (observed in the test VM: then the open and the
/// replace both fail with "access denied"). The same open fails with a sharing violation while another
/// program has the photo open without sharing its deletion, and then the replace fails so too; a
/// program that shares it does not stop the replace (observed).
///
/// Then the photo is opened for changing it, which it is not: its access control list may deny
/// writing its content, its attributes or its extended attributes, which the replace does not do to
/// the photo, but the new photo gets that list, and the owner of the photo has said so that nobody
/// changes it. Without this question, such a photo is refused only when its prepared file cannot be
/// given the photo's times (observed). A sharing violation here says nothing: the replace
/// does not write the photo.
///
/// Last the photo is opened for reading its content alone. The photo was read just before, but on an
/// SMB share that reading may not have asked the server: Windows keeps a handle of the share open for
/// a while after it is closed, and answers a new open of the same kind (rights, sharing and options)
/// from it, also after the photo's list was changed to deny it. Each kind was answered so for 10 s and
/// more after its own open, and not at 30 s; another kind went to the server, and on NTFS every open
/// did (observed on a share of Samba). A photo whose list denies reading its content was
/// therefore read there, and its prepared file, which gets that list, could not be opened to flush it.
/// FastTagger opens a photo for reading its content alone nowhere else, so this open asks the server,
/// unless the same question was asked of the same photo within that while. Nothing is changed: the
/// file is only opened and closed.
///
/// That open is asked too where the open for deleting was denied: a list that denies "write" holds the
/// right to wait for the file, which every open asks for, and then no open at all is let through, which
/// is the reason to name. On such a share the photo's own readings may have been answered from a kept
/// handle; its spelling, which a write takes from its folder's listing, opens nothing.
#[cfg(windows)]
fn replace_denied(path: &Path) -> Option<Denied> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES,
        FILE_WRITE_DATA, FILE_WRITE_EA,
    };
    let refused = |access: u32| {
        std::fs::OpenOptions::new()
            .access_mode(access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .err()
            .and_then(|e| e.raw_os_error())
    };
    let (denied, in_use) = (
        i32::try_from(ERROR_ACCESS_DENIED).ok(),
        i32::try_from(ERROR_SHARING_VIOLATION).ok(),
    );
    match refused(DELETE) {
        code if code.is_some() && code == denied => {
            let read = refused(FILE_READ_DATA);
            return Some(if read.is_some() && read == denied {
                Denied::Read
            } else {
                Denied::Delete
            });
        }
        code if code.is_some() && code == in_use => return Some(Denied::InUse),
        _ => {}
    }
    let code = refused(FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA);
    if code.is_some() && code == denied {
        return Some(Denied::Change);
    }
    let code = refused(FILE_READ_DATA);
    (code.is_some() && code == denied).then_some(Denied::Read)
}

/// `path` with its last part spelled as the file system has it. On Windows one file answers to
/// many spellings (another letter case, its short name, a trailing dot), and a replace gives the
/// photo the spelling it is handed; elsewhere a name has one spelling.
#[cfg(windows)]
pub fn spelled(path: &Path) -> Result<PathBuf> {
    match identity(path)? {
        // Only a plain file with one name has one spelling to ask for: a link would answer
        // with the name of what it leads to, a file with several names with any of them.
        Some(found) if found.regular && found.links == 1 => {
            let real = std::fs::canonicalize(path).map_err(|e| Error::io("resolving the photo's name", path, &e))?;
            Ok(real
                .file_name()
                .map_or_else(|| path.to_path_buf(), |name| path.with_file_name(name)))
        }
        _ => Ok(path.to_path_buf()),
    }
}

/// Elsewhere a file system may ignore the case of letters, or the two ways of writing an accented
/// letter, or neither, and it may differ from one folder to the next: what the folder lists is
/// the spelling it has. A name that the file system takes and does not list is one of several
/// spellings; which of the listed files it means is told by the file's identity. Where that tells
/// nothing, the spelling is not known, and no write can be coordinated (SPEC.md §8.7).
#[cfg(not(windows))]
pub fn spelled(path: &Path) -> Result<PathBuf> {
    let (Some(found), Some(name)) = (identity(path)?, path.file_name()) else {
        return Ok(path.to_path_buf());
    };
    // Where Linux knows the file by the spelling that it is asked for with first ([`hold_name`]), that
    // was this one, and no name that is asked for below takes its place while the file is held.
    #[cfg(target_os = "linux")]
    let _held = open_path(path).ok();
    // Listing the folder for each photo of a large folder takes long, and is needed only where a
    // name can have another spelling. A plain name can differ in the case of its letters alone
    // (an accented letter could be written in two ways, `~` may be a short name of FAT, and a dot
    // or a space at the end may be ignored). Where the name in the other case is no file, the
    // folder tells the two apart, and the name has the one spelling it was asked for with. FAT is
    // the exception: it can be mounted so that case counts and a short name has no `~` (observed
    // with `iocharset=utf8,nonumtail`). It shows by ignoring a dot at the end.
    let plain = |name: &&str| name.is_ascii() && !name.contains('~') && !name.ends_with(['.', ' ']);
    if let Some(name) = name.to_str().filter(plain) {
        let other_case: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        // No answer (a name that is too long with its dot) is not the answer "no file".
        let free = |name: String| matches!(identity(&path.with_file_name(name)), Ok(None));
        if other_case != name && free(other_case) && free(format!("{name}.")) {
            return Ok(path.to_path_buf());
        }
    }
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let failed = |e: std::io::Error| Error::io("resolving the photo's name", path, &e);
    let mut listed = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(failed)? {
        let entry = entry.map_err(failed)?.file_name();
        if entry == name {
            return Ok(path.to_path_buf());
        }
        listed.push(entry);
    }
    let listed = listed
        .into_iter()
        .map(|entry| path.with_file_name(entry))
        .filter_map(|entry| identity(&entry).ok().flatten().map(|of| (entry, of)))
        .collect();
    only_spelling(&found, listed).ok_or_else(|| {
        Error::new(
            ErrorKind::Io,
            "the folder does not list the photo under this name, and which of its names the photo has cannot be told",
        )
        .at(path)
    })
}

/// The one of the listed files that `found` is, by its identity; `None` when no file or more
/// than one has that identity.
#[cfg(not(windows))]
fn only_spelling(found: &FileIdentity, listed: Vec<(PathBuf, FileIdentity)>) -> Option<PathBuf> {
    let mut same = listed
        .into_iter()
        .filter(|(_, of)| (of.volume, of.file) == (found.volume, found.file));
    let (only, _) = same.next()?;
    same.next().is_none().then_some(only)
}

/// The file system of an existing path.
///
/// On Linux, a file system that has a block device is on a disk of this computer. Of the others
/// the few that are known to live in this computer are told by their type; for every other one,
/// shares and programs that make up a file system among them, the system does not say whose it is.
#[cfg(target_os = "linux")]
pub fn filesystem(path: &Path) -> Result<Filesystem> {
    use std::os::unix::fs::MetadataExt;
    let failed = |e: std::io::Error| Error::io("examining the file system", path, &e);
    let stat = rustix::fs::statfs(path).map_err(|e| failed(e.into()))?;
    let device = std::fs::metadata(path).map_err(failed)?.dev();
    // The magic numbers of statfs(2).
    let kind = match stat.f_type as u64 & 0xffff_ffff {
        0xef53 => "ext4",
        0x9123_683e => "btrfs",
        0x5846_5342 => "xfs",
        0x0102_1994 => "tmpfs",
        0x8584_58f6 => "ramfs",
        0x2fc1_2fc1 => "zfs",
        0xca45_1a4e => "bcachefs",
        0xf2f5_2010 => "f2fs",
        0x794c_7630 => "overlayfs",
        0x6969 => "nfs",
        0xff53_4d42 | 0xfe53_4d42 => "smb",
        0x6573_5546 => "fuse",
        0x0102_1997 => "9p",
        0x00c3_6400 => "ceph",
        0x7461_636f => "ocfs2",
        0x0116_1970 => "gfs2",
        0x4d44 => "vfat",
        0x2011_bab0 => "exfat",
        0x5346_544e | 0x7366_746e => "ntfs",
        _ => "unknown",
    };
    // Memory, or disks that the file system puts together itself; and the file systems of a
    // cluster, whose one disk several computers use at the same time.
    let of_this_computer = matches!(kind, "tmpfs" | "ramfs" | "btrfs" | "zfs" | "bcachefs" | "overlayfs");
    let of_a_cluster = matches!(kind, "ocfs2" | "gfs2");
    let shared = match kind {
        "nfs" | "smb" | "9p" | "ceph" => Some(format!(
            "this folder is on a network share ({kind}), and programs on other computers may change it too"
        )),
        _ if of_a_cluster => Some(format!(
            "this folder is on a file system that several computers use at the same time ({kind})"
        )),
        _ if of_this_computer || rustix::fs::major(device) != 0 => None,
        _ => Some(format!(
            "the system does not say whether programs on other computers may change this folder too (file system: {kind})"
        )),
    };
    Ok(Filesystem {
        kind: kind.to_string(),
        shared,
        permissions: !matches!(kind, "vfat" | "exfat"),
    })
}

#[cfg(target_os = "macos")]
pub fn filesystem(path: &Path) -> Result<Filesystem> {
    let stat = rustix::fs::statfs(path).map_err(|e| Error::io("examining the file system", path, &e.into()))?;
    let name: Vec<u8> = stat
        .f_fstypename
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    let kind = String::from_utf8_lossy(&name).into_owned();
    // MNT_LOCAL: "file system is stored locally".
    let shared = (stat.f_flags & 0x0000_1000 == 0).then(|| {
        format!("this folder is on a network share ({kind}), and programs on other computers may change it too")
    });
    // MNT_IGNORE_OWNERSHIP: every user counts as the owner of every file.
    let ownership = stat.f_flags & 0x0020_0000 == 0;
    let permissions = ownership && !matches!(kind.as_str(), "msdos" | "exfat");
    Ok(Filesystem {
        kind,
        shared,
        permissions,
    })
}

/// On Windows the answer comes from the folder's own handle, through any link to it: the volume
/// that really holds the photos says what it is. A network share that reports `NTFS` is still a
/// network share.
#[cfg(windows)]
pub fn filesystem(path: &Path) -> Result<Filesystem> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_DEVICE_DISK};
    let failed = |e: std::io::Error| Error::io("examining the file system", path, &e);
    let folder = open_to_ask(path, true).map_err(failed)?;
    let volume = win::volume(&folder).map_err(failed)?;
    let attributes = win::information(&folder).map_err(failed)?.attributes;
    // FILE_REMOTE_DEVICE, and FILE_VIRTUAL_VOLUME: a drive that a program makes up.
    let (remote, made_up) = (0x10, 0x40);
    // A folder that is itself a reparse point after every link was followed, or that carries the
    // marks of a synchronisation program, belongs to that program.
    let managed = attributes & (FILE_ATTRIBUTE_REPARSE_POINT | MANAGED) != 0;
    let shared = if volume.characteristics & remote != 0 {
        Some("this folder is on a network share, and programs on other computers may change it too".to_string())
    } else if managed {
        Some(
            "a synchronisation program manages this folder, and it may change it on behalf of other computers"
                .to_string(),
        )
    } else if volume.device != FILE_DEVICE_DISK || volume.characteristics & made_up != 0 {
        Some(format!(
            "the system does not say whether programs on other computers may change this folder too (device type {}, characteristics {:#x})",
            volume.device, volume.characteristics
        ))
    } else {
        None
    };
    Ok(Filesystem {
        kind: volume.file_system,
        shared,
        permissions: volume.keeps_access_lists,
    })
}

/// Why FastTagger leaves its own leftovers on the file system of `folder` where they are, in
/// sentences; `None` where it may remove them (SPEC.md §4.1, §8.8).
///
/// FAT and exFAT keep no journal, and Windows writes their folders late and in any order. After a
/// power cut, or a drive pulled out during a write, two kinds of entries were found in power cuts:
/// the entry that a moved file left, on the clusters of the moved file, and a removed folder that is
/// back, on clusters that another folder uses now. To remove such an entry frees the clusters of
/// the other file, or removes the other folder's files. The flush of a folder did not prevent
/// either. Windows marks such a volume as one to check, and its scan and repair gives each file
/// clusters of its own. So FastTagger removes nothing there while the mark is set. On FAT and
/// exFAT it also removes nothing where Windows does not say.
#[cfg(windows)]
pub fn leftovers_stay(folder: &Path) -> Result<Option<String>> {
    let failed = |e: std::io::Error| Error::io("examining the file system", folder, &e);
    let handle = open_to_ask(folder, true).map_err(failed)?;
    Ok(match win::volume_dirty(&handle) {
        Ok(false) => None,
        Ok(true) => Some(
            "Windows marks the drive as one to check, for example after an interrupted write. Have Windows scan and fix the drive (its Properties, Tools, Check), then try again."
                .to_string(),
        ),
        Err(_) if matches!(win::volume(&handle).map_err(failed)?.file_system.as_str(), "FAT" | "FAT32" | "exFAT") => {
            Some("Windows does not say whether the drive needs a check. On a drive with FAT or exFAT, FastTagger then leaves its working files there.".to_string())
        }
        Err(_) => None,
    })
}

/// On macOS and Linux the system does not say whether a drive was checked after an interrupted
/// write. So on FAT and exFAT ([`keeps_no_journal`]) FastTagger leaves its leftovers there, as it
/// does on Windows where Windows does not say.
///
/// In power cuts of a virtual machine on Linux, FAT left the entries that Windows left: a file in
/// two folders on the same clusters, and removed files and folders back on clusters that the table
/// of the clusters had freed. Each such removal of FastTagger's own is now forced to the disk at
/// once, but a power cut while that is written, or a change that the system wrote in its own time
/// first, can still leave one. Linux mounts such a volume as it is, and the system says nothing of
/// it but in its log. On exFAT no such entry was found on Linux; there the flush of a file writes
/// the whole volume. macOS was not measured.
#[cfg(unix)]
pub fn leftovers_stay(folder: &Path) -> Result<Option<String>> {
    if !keeps_no_journal(folder) {
        return Ok(None);
    }
    Ok(Some(
        "The system does not say whether the drive was checked after an interrupted write. On a drive with FAT or exFAT, FastTagger then leaves its working files there. They never hold the only copy of a photo."
            .to_string(),
    ))
}

/// Why a folder that FastTagger made for its own files next to the photos is open to other users
/// (SPEC.md §14.1), as the end of a sentence; `None` when it is not. A file system without
/// permissions takes the request for a private folder and does not keep it.
#[cfg(unix)]
pub fn unprotected(dir: &Path) -> Result<Option<String>> {
    let meta = std::fs::symlink_metadata(dir).map_err(|e| Error::io("examining the folder", dir, &e))?;
    if !meta.is_dir() {
        return Ok(Some("what is there is not a folder of its own".to_string()));
    }
    Ok(open_to_others(&meta))
}

#[cfg(unix)]
fn open_to_others(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let open = meta.mode() & 0o077;
    (open != 0).then(|| {
        format!(
            "it cannot be protected, because this file system did not keep the permissions it was given (others have {open:03o})"
        )
    })
}

/// [`own_folder`] and then [`unprotected`] of a folder that FastTagger has just made, in one look on
/// Unix: an error where what is there is not a folder of its own, and otherwise why it is open to
/// other users. On a share each look is a round trip to the server.
pub fn made_folder_unprotected(dir: &Path) -> Result<Option<String>> {
    #[cfg(unix)]
    {
        let meta = std::fs::symlink_metadata(dir).map_err(|e| Error::io("examining the folder", dir, &e))?;
        if !meta.is_dir() {
            return Err(Error::new(ErrorKind::InvalidInput, "this is a link or a file, not a folder").at(dir));
        }
        Ok(open_to_others(&meta))
    }
    #[cfg(not(unix))]
    own_folder(dir).and_then(|_| unprotected(dir))
}

/// On Windows a folder next to the photos has the photos' access control list
/// (`store::create_private_dir`), so the question is whether the volume has such lists at all.
#[cfg(windows)]
pub fn unprotected(dir: &Path) -> Result<Option<String>> {
    let failed = |e: std::io::Error| Error::io("examining the folder", dir, &e);
    let folder = open_to_ask(dir, false).map_err(failed)?;
    let kept = win::volume(&folder).map_err(failed)?.keeps_access_lists;
    Ok((!kept).then(|| "it cannot be protected, because this file system has no permissions".to_string()))
}

/// Asks the file system to close a folder of FastTagger's own to other users. Whether it did is
/// for [`unprotected`] to say: a file system without permissions may take the request in silence.
pub fn close_to_others(folder: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = folder;
}

/// Who may read a file, as far as its file system says so. Where the file system has no
/// permissions, this is what says whether a copy of a photo is open to more than the photo is
/// (SPEC.md §14.1). What a server does with the files that it keeps, and does not show here,
/// is not in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Readers {
    /// The permission bits that let others than the owner read, and whose the file is.
    #[cfg(unix)]
    open: u32,
    #[cfg(unix)]
    of: (u32, u32),
    /// Readable for the account that encrypted it alone, wherever the file is.
    #[cfg(windows)]
    encrypted: bool,
}

/// What the file system says of the readers of a file.
#[cfg(unix)]
pub fn readers(file: &Path) -> Result<Readers> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(file).map_err(|e| Error::io("examining the file", file, &e))?;
    Ok(Readers {
        open: meta.mode() & 0o044,
        of: (meta.uid(), meta.gid()),
    })
}

#[cfg(windows)]
pub fn readers(file: &Path) -> Result<Readers> {
    let encrypted = windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_ENCRYPTED;
    let found = identity(file)?.ok_or_else(|| Error::new(ErrorKind::Io, "the file is not there any more").at(file))?;
    Ok(Readers {
        encrypted: found.mode & encrypted != 0,
    })
}

impl Readers {
    /// Whether a file with these readers may be read by somebody who may not read `photo`. Where
    /// the two belong to different owners or groups, the bits do not say the same of the same
    /// people: then only a photo that everybody may read has no reader less.
    #[cfg(unix)]
    pub fn more_than(&self, photo: &Readers) -> bool {
        if self.of == photo.of {
            self.open & !photo.open != 0
        } else {
            self.open != 0 && photo.open != 0o044
        }
    }

    #[cfg(windows)]
    pub fn more_than(&self, photo: &Readers) -> bool {
        photo.encrypted && !self.encrypted
    }
}

/// The bytes a user can still write to the file system of `dir`.
#[cfg(unix)]
pub fn free_bytes(dir: &Path) -> Result<u64> {
    let stat = rustix::fs::statvfs(dir).map_err(|e| Error::io("measuring the free space", dir, &e.into()))?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(windows)]
pub fn free_bytes(dir: &Path) -> Result<u64> {
    win::free_bytes(dir).map_err(|e| Error::io("measuring the free space", dir, &e))
}

/// The drives of Windows as their roots (`C:\`), network drives too, as the system knows them now:
/// none of them is read, so a drive that does not answer delays nothing.
#[cfg(windows)]
pub fn drives() -> Vec<PathBuf> {
    let mask = win::drive_letters();
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| PathBuf::from(format!("{}:\\", char::from(b'A' + bit))))
        .collect()
}

/// Forces the content of an open file to the disk (SPEC.md §9.2). On Windows this is
/// `FlushFileBuffers`, elsewhere `fsync`. An error means the write must be refused.
///
/// On macOS a plain `fsync` can return while the data is still in the drive's cache, so it is
/// `fcntl(F_FULLFSYNC)`, once: it "does the same thing as fsync(2) then asks the drive to flush all
/// buffered data to the permanent storage device" (Apple's fcntl(2)). `File::sync_all` is that call
/// on macOS already, so an `F_FULLFSYNC` after it was the same flush twice; on a share over SMB each
/// is a flush and a full flush on the server (Apple's SMBClient, `smbfs_vnop_ioctl`), and a trace of
/// a batch on a NAS from a Mac showed them in turn, 250-390 ms each.
pub fn flush(file: &File) -> std::io::Result<()> {
    // Asked again where a signal interrupted it, as `sync_all` does.
    #[cfg(target_os = "macos")]
    return rustix::io::retry_on_intr(|| rustix::fs::fcntl_fullfsync(file)).map_err(std::io::Error::from);
    #[cfg(not(target_os = "macos"))]
    file.sync_all()
}

/// [`flush`] for a path. Every file flushed by its path is one that FastTagger made, or one that it
/// has just put in the place of a photo.
pub fn flush_path(path: &Path) -> Result<()> {
    flush_path_by(path, &flush).map(drop)
}

/// [`flush_path`], and the handle through which the file was flushed, at its start: what is read
/// through it is what was flushed, and the file is opened once. On a share every open and close is a
/// round trip to the server.
pub fn open_flushed(path: &Path) -> Result<File> {
    flush_path_by(path, &flush)
}

/// [`open_flushed`] with the flush given, so that a test can refuse it as a file system does.
///
/// The flush goes through a handle that may write, which neither creates nor truncates, and through
/// which nothing is written. Through one that may only read, a flush is no flush on some file
/// systems: Windows flushes only through a handle that may write; on an SMB share macOS 26 refuses
/// `F_FULLFSYNC` with EACCES; and Linux cifs returns at once without asking the server, where
/// nothing else has the file open for writing (measured: 17 µs on a stand-in of a NAS whose
/// flush through a handle that may write takes two round trips). Where a file may not be opened for
/// writing (its permissions or its flags keep it from that), the flush is asked through a handle
/// that may only read (Unix), and what that says stands.
fn flush_path_by(path: &Path, flush: &dyn Fn(&File) -> std::io::Result<()>) -> Result<File> {
    let open = |write: bool| std::fs::OpenOptions::new().read(true).write(write).open(path);
    let flushed = |file: File| flush(&file).map(|()| file);
    let done = match open(true) {
        Ok(file) => flushed(file),
        #[cfg(unix)]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => open(false).and_then(flushed),
        Err(e) => Err(e),
    };
    done.map_err(|e| Error::io("flushing the file to the disk", path, &e))
}

/// Makes a directory's entries durable, where the platform can. Best effort (SPEC.md §8.4): the
/// result only says whether it worked.
pub fn sync_dir(dir: &Path) -> bool {
    open_dir_to_sync(dir).and_then(|d| flush_dir(&d)).is_ok()
}

/// Makes the entries of an open folder durable ([`open_dir_to_sync`]): its `fsync`, and on Linux on
/// FAT the flush of the whole volume (`syncfs`).
///
/// On Linux 7.0 the `fsync` of a folder on FAT (vfat) wrote none of the folder's changed entries
/// to the disk, unless the folder was the volume's top folder. Measured with power cuts of a
/// virtual machine: after a file was created, removed or renamed in a folder below the top one and
/// that folder was flushed, the cut left the folder as it was before. The flush wrote the FAT, so a
/// removed file's entry stayed on clusters that the FAT had freed. A `syncfs` wrote every such
/// change, and the volume was found clean after the cut. On exFAT the `fsync` of a folder writes
/// the whole volume already.
pub fn flush_dir(dir: &File) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    if rustix::fs::fstatfs(dir).is_ok_and(|stat| stat.f_type as u64 & 0xffff_ffff == MSDOS_MAGIC) {
        return rustix::fs::syncfs(dir).map_err(std::io::Error::from);
    }
    dir.sync_all()
}

/// The magic numbers of FAT (vfat and msdos) and exFAT in statfs(2).
#[cfg(target_os = "linux")]
const MSDOS_MAGIC: u64 = 0x4d44;
#[cfg(target_os = "linux")]
const EXFAT_MAGIC: u64 = 0x2011_bab0;

/// Whether the file system of `folder` keeps no journal: FAT and exFAT, as macOS and Linux name
/// them. A file system that cannot be asked counts as one that keeps a journal: the caller then does
/// what it does everywhere else.
///
/// A change of a folder on such a file system is two or more writes to the disk that the system
/// makes in any order: the folder's entry and the table of the clusters. A power cut between them
/// leaves an entry on clusters that the table has freed, or a file in two folders. In power cuts of
/// a virtual machine on Linux, FAT left such entries where FastTagger had removed or moved a file
/// and not forced the change to the disk.
#[cfg(unix)]
pub(crate) fn keeps_no_journal(folder: &Path) -> bool {
    let Ok(stat) = rustix::fs::statfs(folder) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    return matches!(stat.f_type as u64 & 0xffff_ffff, MSDOS_MAGIC | EXFAT_MAGIC);
    #[cfg(target_os = "macos")]
    {
        let name: Vec<u8> = stat
            .f_fstypename
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        matches!(name.as_slice(), b"msdos" | b"exfat")
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = stat;
        false
    }
}

/// Where the file system keeps no journal ([`keeps_no_journal`]), forces a removal of one of
/// FastTagger's own files or folders at `path` to the disk: the folder that held it is flushed
/// ([`flush_dir`]). So no entry on the disk leads to the clusters that the removal frees, when the
/// file system writes the table of the clusters with the next flush of anything else. Best effort.
#[cfg(unix)]
fn removal_written(path: &Path) {
    if let Some(folder) = path.parent().filter(|folder| keeps_no_journal(folder)) {
        let _ = open_dir_to_sync(folder).and_then(|d| flush_dir(&d));
    }
}

/// On Windows a removal is written by the system in its own time; [`remove_own_dir_written`] is
/// the one that forces it, and [`leftovers_stay`] says where a power cut may have taken one back.
#[cfg(windows)]
fn removal_written(_path: &Path) {}

/// The photo at `destination`, held open until the photo that takes its place is flushed, where the
/// file system keeps no journal (Linux): a file that is open keeps its clusters after its name went
/// to another file. Without it the replace frees the clusters of the replaced photo at once, and the
/// system may write that to the table of the clusters before the photo's new entry. A power cut
/// between the two leaves the photo's old entry on free clusters, which the next file written there
/// takes (measured on FAT in a virtual machine, where only the table was flushed). `None`
/// elsewhere, and where the photo cannot be opened.
pub fn hold_replaced(destination: &Path) -> Option<File> {
    #[cfg(target_os = "linux")]
    if destination.parent().is_some_and(keeps_no_journal) {
        return File::open(destination).ok();
    }
    let _ = destination;
    None
}

/// [`sync_dir`], where a file system that does not sync folders ([`folder_sync_unsupported`]) counts
/// as done: whether the folder is on the disk as far as its file system can force it there.
pub fn sync_dir_where_supported(dir: &Path) -> bool {
    match open_dir_to_sync(dir).and_then(|d| flush_dir(&d)) {
        Ok(()) => true,
        Err(e) => folder_sync_unsupported(&e),
    }
}

/// Whether the sync of a folder failed because its file system does not sync folders, and not
/// because something went wrong. macOS on a share over SMB answers `F_FULLFSYNC` of every folder with
/// ENOTSUP before it asks the server (Apple's SMBClient, `smbfs_vnop_ioctl`: "If not a regular file,
/// then not supported"); a file system without the call says ENOSYS or ENOTTY, or EINVAL as fsync(2)
/// says it of "a special file which does not support synchronization".
#[cfg(unix)]
pub fn folder_sync_unsupported(e: &std::io::Error) -> bool {
    use rustix::io::Errno;
    let Some(errno) = Errno::from_io_error(e) else {
        return false;
    };
    [
        Errno::NOTSUP,
        Errno::OPNOTSUPP,
        Errno::NOSYS,
        Errno::NOTTY,
        Errno::INVAL,
    ]
    .contains(&errno)
}

/// On Windows: what a redirector says of a call that it does not have ([`unsupported`]), and "Incorrect
/// function" (`ERROR_INVALID_FUNCTION`), which the SMB redirector answers to `FlushFileBuffers` of
/// every folder on a share: observed on a share of Windows itself and on one of Samba. A folder on a
/// disk of the machine (NTFS, exFAT) is flushed.
#[cfg(windows)]
pub fn folder_sync_unsupported(e: &std::io::Error) -> bool {
    use windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION;
    let code = e.raw_os_error().and_then(|code| u32::try_from(code).ok());
    unsupported(e) || code == Some(ERROR_INVALID_FUNCTION)
}

/// A folder opened so that [`sync_dir`] can make its entries durable through the handle, also
/// several times.
pub fn open_dir_to_sync(dir: &Path) -> std::io::Result<File> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        // A folder is opened with "backup semantics", and flushed through a handle that may write.
        use std::os::windows::fs::OpenOptionsExt;
        open.write(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS);
    }
    open.open(dir)
}

/// Whether there is a folder at `path`. A link to a folder is an error: FastTagger's own folder is
/// made by FastTagger next to the photos, and nothing in it is followed to another place.
pub fn own_folder(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(Error::new(ErrorKind::InvalidInput, "this is a link or a file, not a folder").at(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io("examining the folder", path, &e)),
    }
}

// ---------------------------------------------------------------------------------------------
// AppleDouble companions
//
// On a file system that keeps no extended attributes of its own (exFAT, FAT, many SMB shares),
// macOS keeps those of a file in a second file beside it, named `._` and the file's name. Such a
// companion is never a photo: no listing shows it as one, and it is no file of FastTagger's own
// either. macOS removes and renames it together with its file; whoever sees the disk from another
// system sees it as a plain file. FastTagger leaves the companion of a photo as the system does.
// Where it removes one of its own files or folders, it removes that one's companion as well, which
// the system may have left (FSKit's exFAT did, on macOS 26), so that its own folders can go.

/// Whether a name is the one of an AppleDouble companion.
pub fn is_apple_double(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"._")
}

/// The file that the companion at `path` belongs to. `None` for any other name, and for a name
/// that is not Unicode.
pub fn companion_owner(path: &Path) -> Option<PathBuf> {
    let owner = path.file_name()?.to_str()?.strip_prefix("._")?;
    (!owner.is_empty()).then(|| path.with_file_name(owner))
}

/// Whether `path` is the name of a companion whose file is not there any more.
pub(crate) fn owner_gone(path: &Path) -> bool {
    let gone =
        |owner: PathBuf| matches!(std::fs::symlink_metadata(owner), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    companion_owner(path).is_some_and(gone)
}

/// Whether `path` is a companion whose file is not there any more.
fn orphan_companion(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) && owner_gone(path)
}

/// The companion that the file or folder at `path` would have.
fn companion_of(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    let mut companion = std::ffi::OsString::from("._");
    companion.push(name);
    Some(path.with_file_name(companion))
}

/// Removes the companion of one of FastTagger's own files or folders, which is gone (among them the
/// photo that a Windows replace kept, which is FastTagger's recovery evidence and no photo of the
/// user's). Only a plain file goes. The companion of a photo is never removed here.
pub(crate) fn remove_companion(path: &Path) {
    if let Some(companion) = companion_of(path)
        && std::fs::symlink_metadata(&companion).is_ok_and(|meta| meta.is_file())
    {
        let _ = by_listed_name(&companion, |at| std::fs::remove_file(at));
    }
}

/// Removes one of FastTagger's own files, and its companion, also where the file itself is gone
/// already. On macOS and Linux, where the file system keeps no journal, the removal is forced to
/// the disk ([`removal_written`]).
pub(crate) fn remove_own_file(path: &Path) -> std::io::Result<()> {
    let removed = by_listed_name(path, |at| std::fs::remove_file(at));
    if !matches!(&removed, Err(e) if e.kind() != std::io::ErrorKind::NotFound) {
        remove_companion(path);
    }
    if removed.is_ok() {
        removal_written(path);
    }
    removed
}

/// Removes one of FastTagger's own folders when it is empty but for the companions of what was
/// in it and is not there any more, and its own companion. A folder that holds anything else
/// stays as it is, with everything in it. On macOS and Linux, where the file system keeps no
/// journal, the removal is forced to the disk ([`removal_written`]).
pub(crate) fn remove_own_dir(path: &Path) -> std::io::Result<()> {
    remove_empty_own_dir(path)?;
    removal_written(path);
    Ok(())
}

fn remove_empty_own_dir(path: &Path) -> std::io::Result<()> {
    if let Err(e) = by_listed_name(path, |at| std::fs::remove_dir(at)) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return Err(e);
        };
        let mut left = Vec::new();
        for entry in entries {
            let entry = entry?.path();
            if !orphan_companion(&entry) {
                return Err(e);
            }
            left.push(entry);
        }
        if left.is_empty() {
            return Err(e);
        }
        for companion in left {
            // One that went meanwhile is gone; one that is still there is never taken for gone
            // ([`by_listed_name`]).
            match by_listed_name(&companion, |at| std::fs::remove_file(at)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                done => done?,
            }
        }
        // What came in meanwhile stays, and so does the folder.
        by_listed_name(path, |at| std::fs::remove_dir(at))?;
    }
    remove_companion(path);
    Ok(())
}

/// Removes one of FastTagger's own empty folders, as [`remove_own_dir`], and on Windows has the
/// removal on the disk when this returns: the folder is removed through a handle that writes
/// through (`FILE_FLAG_WRITE_THROUGH`), which has the file system write the entry's removal at
/// once. A folder that holds anything stays.
///
/// FAT and exFAT keep no journal. In power cuts on Windows, a removal that waited for Windows to
/// write it was not on the disk 20 s later, and a flush of the folder above did not write it. A
/// removal through such a handle was there after the cut, on exFAT and on FAT32.
#[cfg(windows)]
pub(crate) fn remove_own_dir_written(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    by_listed_name(path, |at| {
        let folder = std::fs::OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
            .open(at)?;
        // FastTagger's own folders are no links: whatever else is there stays.
        let attributes = win::information(&folder)?.attributes;
        if attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != FILE_ATTRIBUTE_DIRECTORY {
            return Err(std::io::Error::other("this is not a folder of FastTagger's own"));
        }
        // A folder that is not empty refuses the mark. The folder goes when the handle is closed.
        win::delete(&folder)
    })?;
    remove_companion(path);
    Ok(())
}

/// On macOS and Linux, [`remove_own_dir`]: where the file system keeps no journal, the removal is
/// on the disk when it returns, as far as the flush of its folder puts it there ([`flush_dir`]).
#[cfg(unix)]
pub(crate) fn remove_own_dir_written(path: &Path) -> std::io::Result<()> {
    remove_own_dir(path)
}

/// Removes one of FastTagger's own folders with everything in it, and its companion. On macOS and
/// Linux, where the file system keeps no journal, the removal is forced to the disk
/// ([`removal_written`]).
pub(crate) fn remove_own_tree(path: &Path) -> std::io::Result<()> {
    remove_tree(path)?;
    remove_companion(path);
    removal_written(path);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Names that a listing gives and a removal does not take
//
// macOS's exFAT (FSKit, macOS 26) lists a name with an accented letter in its decomposed form, the
// letter followed by its mark, also where the name was given in one letter. A removal by the listed
// form fails there with "no such file or directory", and one by the composed form works (observed on
// an exFAT volume of a Mac). So whoever removes by the names of a listing, as the standard
// library's removal of a folder tree does, leaves such an entry and its folders behind. A removal
// that is told that there is no such entry therefore asks the folder: while the folder still lists
// the name, and lists no entry under the other form of it, the other form is the entry's, and the
// removal is done by that. A file system that keeps the two forms as two names lists both, and the
// other entry is never touched.

/// The other forms of the last name of `path`: in one letter and with the mark after it, where they
/// differ from it. None for a name that is not Unicode.
fn other_forms(path: &Path) -> Vec<PathBuf> {
    use unicode_normalization::UnicodeNormalization;
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let mut forms: Vec<String> = Vec::new();
    for form in [name.nfc().collect::<String>(), name.nfd().collect::<String>()] {
        if form != name && !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms.into_iter().map(|form| path.with_file_name(form)).collect()
}

/// The names that the folder of `path` lists.
fn names_beside(path: &Path) -> std::io::Result<Vec<std::ffi::OsString>> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    std::fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

/// Does `act` to the entry that is named `path` in a listing of its folder, and gives what it gave,
/// with the path that it was done by. When the system answers that there is no such entry, and the
/// folder still lists the name and lists no entry under another form of it ([`other_forms`]), `act`
/// is done by that form. When the entry is not found by any form while the folder still lists it,
/// the answer is an error of another kind than "not found": what is still there is never taken for
/// gone.
pub fn by_listed_name_at<T>(path: &Path, act: impl Fn(&Path) -> std::io::Result<T>) -> std::io::Result<(T, PathBuf)> {
    let not_found = match act(path) {
        Ok(done) => return Ok((done, path.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => e,
        Err(e) => return Err(e),
    };
    let others = other_forms(path);
    let Some(name) = path.file_name().filter(|_| !others.is_empty()) else {
        return Err(not_found);
    };
    let listed = |name: &std::ffi::OsStr| names_beside(path).is_ok_and(|names| names.iter().any(|n| n == name));
    let names = names_beside(path).unwrap_or_default();
    if !names.iter().any(|listed| listed == name) {
        // Gone: the folder does not list it any more.
        return Err(not_found);
    }
    for other in others {
        if other
            .file_name()
            .is_some_and(|other| names.iter().any(|listed| listed == other))
        {
            // An entry of its own.
            continue;
        }
        match act(&other) {
            Ok(done) => return Ok((done, other)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if listed(name) {
        return Err(std::io::Error::other(format!(
            "the folder lists it, but the system finds no entry by its name ({not_found})"
        )));
    }
    Err(not_found)
}

/// [`by_listed_name_at`], without the path that it was done by.
pub fn by_listed_name<T>(path: &Path, act: impl Fn(&Path) -> std::io::Result<T>) -> std::io::Result<T> {
    by_listed_name_at(path, act).map(|(done, _)| done)
}

/// Removes the file or the folder with everything in it at `path`, without following a link, also
/// on a file system that removes an entry only by another form of the name that its listing gives
/// ([`by_listed_name`]). The system's own removal goes first. What it leaves is removed entry by
/// entry, and the folder last, so that the folder goes only when nothing is left in it. For
/// FastTagger's own folders, and for the tests' temporary folders where the photos are.
pub fn remove_tree(path: &Path) -> std::io::Result<()> {
    let removed = std::fs::remove_dir_all(path);
    match &removed {
        // The standard library ends with the folder itself; on such a file system that can be by a
        // name that the system does not remove, and then it is still there.
        Ok(()) if matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound) => {
            return Ok(());
        }
        // An error (also for a file, which the standard library does not take here), or the folder
        // still there: entry by entry.
        _ => {}
    }
    remove_walk(path)
}

/// The removal of [`remove_tree`], entry by entry.
fn remove_walk(path: &Path) -> std::io::Result<()> {
    let (meta, here) = by_listed_name_at(path, |at| std::fs::symlink_metadata(at))?;
    if !meta.is_dir() {
        return by_listed_name(&here, |at| std::fs::remove_file(at));
    }
    for entry in std::fs::read_dir(&here)? {
        match remove_walk(&entry?.path()) {
            // It went with another one, as an AppleDouble companion goes with its file on macOS.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            done => done?,
        }
    }
    by_listed_name(&here, |at| std::fs::remove_dir(at))
}

/// The SHA-256 of a file's content as lower-case hex, and the number of bytes read.
pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let file = File::open(path).map_err(|e| Error::io("opening a file to hash it", path, &e))?;
    sha256_open(&file, path)
}

/// The same for a file that is open, from where its handle is. `path` is only for the message.
pub fn sha256_open(mut file: &File, path: &Path) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| Error::io("reading a file to hash it", path, &e))?;
        if n == 0 {
            break;
        }
        let Some(chunk) = buffer.get(..n) else {
            return Err(Error::internal("a read returned more bytes than the buffer holds"));
        };
        hasher.update(chunk);
        total += n as u64;
    }
    Ok((hex(&hasher.finalize()), total))
}

/// Copies `from` to the new file `to`, flushes it, reads it back and returns the SHA-256 and the
/// length of what is now on disk. `to` must not exist: nothing is ever overwritten.
pub fn copy_new_flushed(from: &Path, to: &Path) -> Result<(String, u64)> {
    let mut source = File::open(from).map_err(|e| Error::io("opening the file to copy", from, &e))?;
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| Error::io("creating the copy", to, &e))?;
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = source
            .read(&mut buffer)
            .map_err(|e| Error::io("reading the file to copy", from, &e))?;
        if n == 0 {
            break;
        }
        target
            .write_all(buffer.get(..n).unwrap_or(&[]))
            .map_err(|e| Error::io("writing the copy", to, &e))?;
    }
    flush(&target).map_err(|e| Error::io("flushing the copy to the disk", to, &e))?;
    drop(target);
    sha256_file(to)
}

/// [`copy_new_flushed`] of a file whose bytes are read already: `bytes` go into the new file `to`,
/// which is flushed and read back through the handle that wrote it. The file to copy is not read
/// again, and the copy is opened once: on a share every read, open and close is a round trip to the
/// server. `to` must not exist: nothing is ever overwritten.
pub fn write_new_flushed(to: &Path, bytes: &[u8]) -> Result<(String, u64)> {
    use std::io::Seek;
    let mut target = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(|e| Error::io("creating the copy", to, &e))?;
    target
        .write_all(bytes)
        .map_err(|e| Error::io("writing the copy", to, &e))?;
    flush(&target).map_err(|e| Error::io("flushing the copy to the disk", to, &e))?;
    target
        .rewind()
        .map_err(|e| Error::io("reading the copy back", to, &e))?;
    sha256_open(&target, to)
}

/// The modification time that goes with the attributes of a file (SPEC.md §4.4). It is the one
/// preservable attribute that a write does not carry over: FPT leaves the time of the write too,
/// and a program that compares times finds the photo changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modified {
    /// The file's own, like every other attribute: for an exact copy of it, such as a retained
    /// original or a restore.
    Kept,
    /// The time of a write, in nanoseconds since 1970: for a file with new content.
    Written(i64),
}

/// Gives `to` the preservable attributes of `from`: permission bits, owner and group, the times
/// (`modified` says which modification time), and extended attributes (which hold POSIX ACLs on
/// Linux), and on Linux the DOS flags where the file system has them. An error means that an
/// attribute could not be preserved; such a file stays read-only (SPEC.md §4.4).
pub fn copy_attributes(from: &Path, to: &Path, modified: Modified) -> Result<()> {
    give_attributes(from, &attributes(from)?, to, modified)
}

/// What [`copy_attributes`] carries over of a file and [`attribute_differences`] compares, read at
/// one moment. A transaction reads those of a photo once for each use and hands them on: on a share
/// every question is a round trip to the server.
#[derive(Debug, Clone)]
pub struct Attributes {
    /// The device of the file's file system ([`attributes_like`]).
    #[cfg(target_os = "linux")]
    device: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    owner: (u32, u32),
    /// Seconds and nanoseconds.
    #[cfg(unix)]
    accessed: (i64, i64),
    #[cfg(unix)]
    modified: (i64, i64),
    #[cfg(target_os = "macos")]
    created: Option<std::time::SystemTime>,
    /// Names and values, in the order of the names.
    #[cfg(unix)]
    extended: Vec<(String, Vec<u8>)>,
    #[cfg(target_os = "linux")]
    dos: Option<u32>,
    #[cfg(windows)]
    preserved: Preserved,
    /// The modification time as the file's identity has it.
    mtime_ns: i64,
}

impl Attributes {
    /// The modification time as [`identity`] gives it.
    pub fn mtime_ns(&self) -> i64 {
        self.mtime_ns
    }
}

/// The attributes of the file at `path`, without following a link.
pub fn attributes(path: &Path) -> Result<Attributes> {
    read_attributes(path, None)
}

/// The same of a file whose attributes are compared with `like`'s or given from them. On Linux the
/// DOS flags are the file system's: where `like`, on the same device, has none, this file is not
/// asked for them either (three calls fewer, each a round trip on a share).
pub fn attributes_like(path: &Path, like: &Attributes) -> Result<Attributes> {
    read_attributes(path, Some(like))
}

#[cfg(unix)]
fn read_attributes(path: &Path, like: Option<&Attributes>) -> Result<Attributes> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| Error::io("examining the file", path, &e))?;
    let mut extended = Vec::new();
    for name in list_xattrs(path)? {
        let value = get_xattr(path, &name)?;
        extended.push((name, value));
    }
    #[cfg(target_os = "linux")]
    let dos = || dos_flags(path);
    #[cfg(not(target_os = "linux"))]
    let dos = || Ok(None);
    attributes_from(&meta, extended, like, dos)
}

/// [`attributes_like`] of the file that `file` has open (at `path`, which is only for the messages):
/// read through that handle, and so of the very file whose content is read through it. A name that a
/// rename gave another file a moment ago can still lead to the replaced one in what a client of a
/// share keeps of names (observed on Linux cifs, while another photo in flight listed the folder).
#[cfg(unix)]
pub fn attributes_of_open(file: &File, path: &Path, like: &Attributes) -> Result<Attributes> {
    let meta = file.metadata().map_err(|e| Error::io("examining the file", path, &e))?;
    let names = xattr_bytes(
        |buffer| rustix::fs::flistxattr(file, buffer),
        || rustix::fs::flistxattr_query(file),
    )
    .map_err(|e| Error::io("listing the extended attributes", path, &e.into()))?;
    let mut extended = Vec::new();
    for name in xattr_names(&names) {
        let value = xattr_bytes(
            |buffer| rustix::fs::fgetxattr(file, name.as_str(), buffer),
            || rustix::fs::fgetxattr_query(file, name.as_str()),
        )
        .map_err(|e| Error::io("reading an extended attribute", path, &e.into()))?;
        extended.push((name, value));
    }
    #[cfg(target_os = "linux")]
    let dos = || dos_flags_of(file, path);
    #[cfg(not(target_os = "linux"))]
    let dos = || Ok(None);
    attributes_from(&meta, extended, Some(like), dos)
}

/// On Windows each look at a file opens it by its name anew ([`preserved`]).
#[cfg(windows)]
pub fn attributes_of_open(_file: &File, path: &Path, like: &Attributes) -> Result<Attributes> {
    read_attributes(path, Some(like))
}

/// The attributes that `meta`, the extended attributes and the DOS flags (`dos`, asked only where
/// they can differ from those of `like`) say.
#[cfg(unix)]
fn attributes_from(
    meta: &std::fs::Metadata,
    mut extended: Vec<(String, Vec<u8>)>,
    like: Option<&Attributes>,
    dos: impl FnOnce() -> Result<Option<u32>>,
) -> Result<Attributes> {
    use std::os::unix::fs::MetadataExt;
    extended.sort();
    #[cfg(target_os = "linux")]
    let dos = match like {
        Some(like) if like.dos.is_none() && like.device == meta.dev() => None,
        _ => dos()?,
    };
    #[cfg(not(target_os = "linux"))]
    let _ = (like, dos);
    Ok(Attributes {
        #[cfg(target_os = "linux")]
        device: meta.dev(),
        mode: meta.mode(),
        owner: (meta.uid(), meta.gid()),
        accessed: (meta.atime(), meta.atime_nsec()),
        modified: (meta.mtime(), meta.mtime_nsec()),
        #[cfg(target_os = "macos")]
        created: meta.created().ok(),
        extended,
        #[cfg(target_os = "linux")]
        dos,
        mtime_ns: mtime_ns(meta),
    })
}

/// Gives `to` the attributes `source` of the file at `from`, as [`copy_attributes`] does.
#[cfg(unix)]
pub fn give_attributes(from: &Path, source: &Attributes, to: &Path, modified: Modified) -> Result<()> {
    use rustix::fs::{AtFlags, CWD, Gid, Timespec, Timestamps, Uid, XattrFlags};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let failed = |what: &str, e: std::io::Error| Error::io(what, to, &e);
    let target = std::fs::symlink_metadata(to).map_err(|e| failed("examining the prepared file", e))?;
    let owned = (target.uid(), target.gid()) != source.owner;
    if owned {
        rustix::fs::chownat(
            CWD,
            to,
            Some(Uid::from_raw(source.owner.0)),
            Some(Gid::from_raw(source.owner.1)),
            AtFlags::empty(),
        )
        .map_err(|e| failed("giving the prepared file the original's owner", e.into()))?;
    }
    // Extended attributes first: setting some of them needs the write permission that the
    // original's mode may not grant. One that the file has already with the same value is left.
    if !source.extended.is_empty() {
        let has = list_xattrs(to)?;
        for (name, value) in &source.extended {
            if has.contains(name) && get_xattr(to, name).ok().as_ref() == Some(value) {
                continue;
            }
            rustix::fs::lsetxattr(to, name.as_str(), value, XattrFlags::empty())
                .map_err(|e| failed("copying an extended attribute to the prepared file", e.into()))?;
        }
    }
    // A change of the owner may take bits away from the mode.
    let mode = source.mode & 0o7777;
    if owned || target.mode() & 0o7777 != mode {
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode))
            .map_err(|e| failed("giving the prepared file the original's permissions", e))?;
    }
    // Before the times, which a change of the flags may touch.
    #[cfg(target_os = "linux")]
    if let Some(wanted) = source.dos
        && dos_flags(to)?.is_none_or(|has| dos::kept(has) != dos::kept(wanted))
    {
        open_itself(to)
            .and_then(|file| dos::set_flags(&file, dos::kept(wanted) | dos::ARCHIVE))
            .map_err(|e| failed("giving the prepared file the original's DOS flags", e))?;
    }
    let (seconds, nanoseconds) = match modified {
        Modified::Kept => source.modified,
        Modified::Written(ns) => (ns.div_euclid(1_000_000_000), ns.rem_euclid(1_000_000_000)),
    };
    let times = Timestamps {
        last_access: Timespec {
            tv_sec: source.accessed.0,
            tv_nsec: source.accessed.1 as _,
        },
        last_modification: Timespec {
            tv_sec: seconds,
            tv_nsec: nanoseconds as _,
        },
    };
    rustix::fs::utimensat(CWD, to, &times, AtFlags::empty())
        .map_err(|e| failed("giving the prepared file its times", e.into()))?;
    // A Mac also has a creation time that a program can set (Linux has none); without this the new
    // file would show the time of the write. It is set last and on its own, so that it does not
    // depend on what the other two times do to it. By path, as the two above: [`mac::set_created`].
    #[cfg(target_os = "macos")]
    {
        let created = source.created.ok_or_else(|| {
            Error::io(
                "examining the original",
                from,
                &std::io::Error::from(std::io::ErrorKind::Unsupported),
            )
        })?;
        mac::set_created(to, created)
            .map_err(|e| failed("giving the prepared file the original's creation time", e))?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = from;
    Ok(())
}

/// On NTFS: the named streams, the owner, the group, the access control list and the integrity
/// label, the three times (`modified` says which modification time), and the flags that a program
/// can set. `ReplaceFileW` carries some of these over by itself; FastTagger does not rely on it
/// (SPEC.md §9.2), so that the prepared file can be compared with the original before
/// the replace and the photo afterwards, and so that a copy made for a recovery has them too.
/// What cannot be given to `to` is an error: extended attributes, another owner without the right
/// to name one, compression or encryption that the folder does not hand down.
#[cfg(windows)]
fn read_attributes(path: &Path, _like: Option<&Attributes>) -> Result<Attributes> {
    let preserved = preserved(path)?;
    Ok(Attributes {
        mtime_ns: ns_of_ticks(preserved.written),
        preserved,
    })
}

#[cfg(windows)]
pub fn give_attributes(from: &Path, source: &Attributes, to: &Path, modified: Modified) -> Result<()> {
    use std::os::windows::fs::FileTimesExt;
    use windows_sys::Win32::Storage::FileSystem as fs;
    let failed = |what: &str, e: std::io::Error| Error::io(what, to, &e);
    let (source, target) = (&source.preserved, preserved(to)?);
    if source.extended != 0 {
        return Err(Error::new(
            ErrorKind::Io,
            "the original holds extended attributes, which FastTagger cannot copy",
        )
        .at(from));
    }
    let settable = fs::FILE_ATTRIBUTE_READONLY
        | fs::FILE_ATTRIBUTE_HIDDEN
        | fs::FILE_ATTRIBUTE_SYSTEM
        | fs::FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    // Compressed, encrypted, sparse and the like: a new file has these as its folder hands them
    // down, and no program sets them like a flag.
    if source.flags & !settable != target.flags & !settable {
        return Err(Error::new(
            ErrorKind::Io,
            format!(
                "the original is stored in another way (compressed, encrypted or the like: its attribute flags are {:#x}) than a new file of its folder ({:#x})",
                source.flags, target.flags
            ),
        )
        .at(from));
    }
    // The named streams first: writing one changes the file's modification time.
    for (name, _, sha256) in &source.streams {
        if target
            .streams
            .iter()
            .any(|(other, _, hash)| other == name && hash == sha256)
        {
            continue;
        }
        let mut reader = File::open(stream(from, name))
            .map_err(|e| Error::io("reading a named stream of the original", from, &e))?;
        let mut writer = File::create(stream(to, name)).map_err(|e| failed("creating a named stream", e))?;
        std::io::copy(&mut reader, &mut writer)
            .and_then(|_| flush(&writer))
            .map_err(|e| failed("copying a named stream", e))?;
    }
    for ((part, what), (wanted, has)) in SECURITY_PARTS.iter().zip(source.security.iter().zip(&target.security)) {
        if !same_security(wanted, has) {
            win::set_security(to, *part, wanted)
                .map_err(|e| failed(&format!("giving the file the original's {what}"), e))?;
        }
    }
    let time = |ticks: u64| {
        let since_1970 = i128::from(ticks) - i128::from(UNIX_EPOCH_TICKS);
        let length = std::time::Duration::new(
            u64::try_from(since_1970.unsigned_abs() / 10_000_000).unwrap_or(u64::MAX),
            u32::try_from(since_1970.unsigned_abs() % 10_000_000).unwrap_or(0) * 100,
        );
        let epoch = std::time::UNIX_EPOCH;
        if since_1970 < 0 {
            epoch.checked_sub(length)
        } else {
            epoch.checked_add(length)
        }
        .ok_or_else(|| Error::new(ErrorKind::Io, "a time of the original cannot be given to another file").at(from))
    };
    let written = match modified {
        Modified::Kept => time(source.written)?,
        Modified::Written(ns) => {
            std::time::UNIX_EPOCH + std::time::Duration::from_nanos(u64::try_from(ns).unwrap_or(0))
        }
    };
    let times = std::fs::FileTimes::new()
        .set_created(time(source.created)?)
        .set_accessed(time(source.accessed)?)
        .set_modified(written);
    std::fs::OpenOptions::new()
        .write(true)
        .open(to)
        .and_then(|file| file.set_times(times))
        .map_err(|e| failed("giving the file its times", e))?;
    // The flags last: every change above sets "archive", and a read-only file takes no change.
    win::set_attributes(to, source.flags & settable | fs::FILE_ATTRIBUTE_ARCHIVE)
        .map_err(|e| failed("giving the file the original's attribute flags", e))
}

/// Opens a file for reading, and nothing that a link in its place leads to.
#[cfg(target_os = "linux")]
fn open_itself(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(File::from(rustix::fs::open(path, flags, Mode::empty())?))
}

/// Holds what is at `path`, without opening it for reading or writing and without following a link.
#[cfg(target_os = "linux")]
fn open_path(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(File::from(rustix::fs::open(path, flags, Mode::empty())?))
}

/// The DOS flags of a file where the file system has them and gives them out (FAT, exFAT). `None`
/// where a file has none, or none that can be asked for; [`keeps_only_write_permission`] tells the
/// two apart.
#[cfg(target_os = "linux")]
pub fn dos_flags(path: &Path) -> Result<Option<u32>> {
    let file = open_itself(path).map_err(|e| Error::io("reading the DOS flags", path, &e))?;
    dos_flags_of(&file, path)
}

/// [`dos_flags`] of the file that `file` has open (at `path`, for the messages).
#[cfg(target_os = "linux")]
fn dos_flags_of(file: &File, path: &Path) -> Result<Option<u32>> {
    use rustix::io::Errno;
    match dos::flags(file) {
        Ok(flags) => Ok(Some(flags)),
        // What a file system without them answers.
        Err(Errno::NOTTY | Errno::INVAL | Errno::OPNOTSUPP | Errno::NOSYS) => Ok(None),
        Err(e) => Err(Error::io("reading the DOS flags", path, &e.into())),
    }
}

/// Whether `file`, which FastTagger made itself, keeps of its permissions only whether it may be
/// written. That is how Linux shows the DOS flag "read-only" of a file system that has no
/// permissions, so a file there has flags. The permissions are then the same as before.
#[cfg(target_os = "linux")]
fn keeps_only_write_permission(file: &Path) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let failed = |e: std::io::Error| Error::io("examining the file's permissions", file, &e);
    let mode = || -> Result<u32> {
        let meta = std::fs::symlink_metadata(file).map_err(failed)?;
        Ok(meta.permissions().mode() & 0o777)
    };
    let set = |mode: u32| std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode));
    let before = mode()?;
    // Whether a request is refused or taken in silence does not matter: what is there afterwards does.
    let _ = set(before ^ 0o040);
    let read_kept = mode()? != before;
    let _ = set(before);
    let _ = set(before & !0o222);
    let write_kept = mode()? != before;
    let _ = set(before);
    if mode()? != before {
        return Err(Error::new(ErrorKind::Io, "a file here does not keep its permissions").at(file));
    }
    Ok(write_kept && !read_kept)
}

/// What a new file has that FastTagger can neither list nor carry over, for the folder check (SPEC.md
/// §9.6), as the end of a sentence. Linux gives out some attributes of a file only to who asks for
/// them by name, and lists neither them nor the file's named streams, which no name reaches: the
/// access list and the DOS attributes of a file on an SMB server, the security descriptor and the
/// attributes of one on NTFS (both the kernel's driver and ntfs-3g). What cannot be seen of a photo
/// cannot be kept. DOS flags that the system does not give out are such an attribute too. An error
/// is no answer, and the folder is refused as well.
#[cfg(target_os = "linux")]
pub fn unlisted_attribute(new_file: &Path) -> Result<Option<String>> {
    let asked = unlisted_name(|name| rustix::fs::lgetxattr_query(new_file, name));
    if let Some(name) =
        asked.map_err(|e| Error::io("asking for an attribute that is not listed", new_file, &e.into()))?
    {
        return Ok(Some(name.to_string()));
    }
    if dos_flags(new_file)?.is_none() && keeps_only_write_permission(new_file)? {
        return Ok(Some("flags, such as hidden and system".to_string()));
    }
    Ok(None)
}

/// The first of the attributes that are given out and not listed that a file has. `ask` asks the file
/// for one by its name; a test answers itself.
#[cfg(target_os = "linux")]
fn unlisted_name(ask: impl Fn(&'static str) -> rustix::io::Result<usize>) -> rustix::io::Result<Option<&'static str>> {
    use rustix::io::Errno;
    for name in UNLISTED {
        match ask(name) {
            Ok(_) => return Ok(Some(name)),
            // The file system has no such attribute, or none of this kind.
            Err(Errno::NODATA | Errno::OPNOTSUPP) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// SMB (the kernel's client, under its old and its new name), then NTFS (the kernel's driver and
/// ntfs-3g).
#[cfg(target_os = "linux")]
const UNLISTED: [&str; 8] = [
    "system.cifs_acl",
    "system.smb3_acl",
    "user.cifs.dosattrib",
    "user.smb3.dosattrib",
    "system.ntfs_security",
    "system.ntfs_acl",
    "system.ntfs_attrib",
    "system.dos_attrib",
];

#[cfg(not(target_os = "linux"))]
pub fn unlisted_attribute(_new_file: &Path) -> Result<Option<String>> {
    Ok(None)
}

/// Gives a file that FastTagger made itself attributes that a new file does not have, so that the
/// folder check can see whether another new file takes them (SPEC.md §9.6). Permissions and an
/// extended attribute are given as far as the file system has them: what no file there can have,
/// no photo there has either, and nothing of it needs to be preserved. The times are needed
/// everywhere, so a file system that does not give a time back is an error.
pub fn set_unusual_attributes(file: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(file).map_err(|e| Error::io("examining the file", file, &e))?;
        let mode = (meta.permissions().mode() & 0o777) ^ 0o040;
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode));
        let _ = rustix::fs::lsetxattr(file, "user.fasttagger.check", b"kept", rustix::fs::XattrFlags::empty());
    }
    #[cfg(target_os = "linux")]
    if let Some(flags) = dos_flags(file)? {
        let _ = open_itself(file).and_then(|file| dos::set_flags(&file, flags | dos::HIDDEN));
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem as fs;
        let _ = std::fs::write(stream(file, "fasttagger-check"), b"kept");
        let _ = win::set_attributes(file, fs::FILE_ATTRIBUTE_HIDDEN | fs::FILE_ATTRIBUTE_ARCHIVE);
    }
    // 9 September 2001. The last: the changes above change the file's times.
    let (seconds, nanoseconds) = (1_000_000_001, 123_456_700);
    let then = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanoseconds);
    let failed = |e: std::io::Error| Error::io("giving the file a time", file, &e);
    // On Unix by path, as `copy_attributes` gives them, and on a Mac the creation time last and by
    // path too: [`mac::set_created`].
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps};
        let time = Timespec {
            tv_sec: seconds as _,
            tv_nsec: nanoseconds as _,
        };
        let times = Timestamps {
            last_access: time,
            last_modification: time,
        };
        rustix::fs::utimensat(CWD, file, &times, AtFlags::empty()).map_err(|e| failed(e.into()))?;
        #[cfg(target_os = "macos")]
        mac::set_created(file, then).map_err(failed)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        let times = std::fs::FileTimes::new()
            .set_accessed(then)
            .set_modified(then)
            .set_created(then);
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .and_then(|file| file.set_times(times))
            .map_err(failed)?;
    }
    let found = std::fs::symlink_metadata(file)
        .and_then(|meta| meta.modified())
        .map_err(failed)?;
    // A file system may store it coarsely: FAT in steps of two seconds.
    let off = found
        .duration_since(then)
        .or_else(|_| then.duration_since(found))
        .unwrap_or_default();
    if off > std::time::Duration::from_secs(2) {
        return Err(Error::new(ErrorKind::Io, "a file here does not keep the time that it is given").at(file));
    }
    Ok(())
}

/// How the attributes of `b` differ from what [`copy_attributes`] gives a file from `a` with the
/// same `modified`: an empty list when they do not (SPEC.md §9.4: content and file system metadata
/// are two separate invariants). The access time is not compared: reading a file changes it.
pub fn attribute_differences(a: &Path, b: &Path, modified: Modified) -> Result<Vec<String>> {
    let of_a = attributes(a)?;
    let of_b = attributes_like(b, &of_a)?;
    Ok(differences(&of_a, &of_b, modified))
}

/// How the attributes `b` differ from what [`give_attributes`] gives a file from `a`, as
/// [`attribute_differences`] says it.
#[cfg(unix)]
pub fn differences(a: &Attributes, b: &Attributes, modified: Modified) -> Vec<String> {
    let mut differences = Vec::new();
    if a.mode & 0o7777 != b.mode & 0o7777 {
        differences.push("permissions".to_string());
    }
    if a.owner != b.owner {
        differences.push("owner".to_string());
    }
    let same_time = match modified {
        Modified::Kept => a.modified == b.modified,
        Modified::Written(ns) => b.mtime_ns == ns,
    };
    if !same_time {
        differences.push("modification time".to_string());
    }
    #[cfg(target_os = "macos")]
    if !same_created(a.created, b.created) {
        differences.push("creation time".to_string());
    }
    if a.extended != b.extended {
        differences.push("extended attributes".to_string());
    }
    #[cfg(target_os = "linux")]
    if a.dos.map(dos::kept) != b.dos.map(dos::kept) {
        differences.push("DOS flags".to_string());
    }
    differences
}

#[cfg(windows)]
pub fn differences(a: &Attributes, b: &Attributes, modified: Modified) -> Vec<String> {
    let (pa, pb) = (&a.preserved, &b.preserved);
    let same_time = match modified {
        Modified::Kept => pa.written == pb.written,
        Modified::Written(ns) => b.mtime_ns == ns,
    };
    let mut differences = Vec::new();
    let mut compare = |same: bool, what: &str| {
        if !same {
            differences.push(what.to_string());
        }
    };
    compare(pa.flags == pb.flags, "attribute flags");
    compare(pa.created == pb.created, "creation time");
    compare(same_time, "modification time");
    for ((_, what), (x, y)) in SECURITY_PARTS.iter().zip(pa.security.iter().zip(&pb.security)) {
        compare(same_security(x, y), what);
    }
    compare(pa.streams == pb.streams, "named streams");
    compare(pa.extended == pb.extended, "extended attributes");
    differences
}

/// What FastTagger preserves of a file on NTFS (SPEC.md §4.4).
#[cfg(windows)]
#[derive(Debug, Clone)]
struct Preserved {
    /// The attribute flags without the two that Windows manages itself.
    flags: u32,
    created: u64,
    accessed: u64,
    written: u64,
    /// One security descriptor for each of [`SECURITY_PARTS`].
    security: Vec<Vec<u8>>,
    /// The named streams: name, length and SHA-256, in the order of the names.
    streams: Vec<(String, u64, String)>,
    /// The bytes of extended attributes.
    extended: u32,
}

/// The parts of a file's security descriptor, each read, compared and set on its own: naming
/// another owner needs a right that changing the access control list of one's own file does not.
#[cfg(windows)]
const SECURITY_PARTS: [(u32, &str); 4] = {
    use windows_sys::Win32::Security as security;
    [
        (security::OWNER_SECURITY_INFORMATION, "owner"),
        (security::GROUP_SECURITY_INFORMATION, "group"),
        (security::DACL_SECURITY_INFORMATION, "permissions"),
        (security::LABEL_SECURITY_INFORMATION, "integrity label"),
    ]
};

/// Whether two self-relative security descriptors that `win::security` returned are the same
/// state of a file: byte for byte, except for SE_DACL_AUTO_INHERIT_REQ (0x0100) and
/// SE_SACL_AUTO_INHERIT_REQ (0x0200) of the control word (bytes 2 and 3). Those two are requests
/// that come with a change, not a state of the file. NTFS stores neither, but a Samba share
/// stores the SACL one that `win::set_security` sends (measured: control 0x8e04 on the copy,
/// 0x8c04 on the photo, with the same owner, group and entries). Every other bit counts.
#[cfg(any(windows, test))]
fn same_security(a: &[u8], b: &[u8]) -> bool {
    const REQUESTS: u8 = 0x01 | 0x02;
    let without_requests = |descriptor: &[u8]| {
        let mut bytes = descriptor.to_vec();
        if let Some(high) = bytes.get_mut(3) {
            *high &= !REQUESTS;
        }
        bytes
    };
    without_requests(a) == without_requests(b)
}

#[cfg(windows)]
fn preserved(path: &Path) -> Result<Preserved> {
    let failed = |e: std::io::Error| Error::io("examining the file's attributes", path, &e);
    let file = open_to_ask(path, false).map_err(failed)?;
    let found = win::information(&file).map_err(failed)?;
    let extended = win::extended_attribute_bytes(&file).map_err(failed)?;
    let mut security = Vec::new();
    for (part, _) in SECURITY_PARTS {
        security.push(win::security(path, part).map_err(failed)?);
    }
    let mut streams = Vec::new();
    let listed = match win::streams(path) {
        // A file system without named streams answers the question with "the parameter is
        // incorrect". Only where the volume itself says that it has none is that an empty list.
        Err(e) if e.raw_os_error() == Some(87) && !win::volume(&file).map_err(failed)?.has_named_streams => Vec::new(),
        listed => listed.map_err(failed)?,
    };
    for name in listed {
        // A stream is listed as ":name:$DATA"; the photo itself is the one without a name.
        let Some(name) = name.strip_prefix(':').and_then(|rest| rest.strip_suffix(":$DATA")) else {
            return Err(Error::new(
                ErrorKind::Io,
                "the file holds a stream of a kind FastTagger does not know",
            )
            .at(path));
        };
        if !name.is_empty() {
            let (sha256, length) = sha256_file(&stream(path, name))?;
            streams.push((name.to_string(), length, sha256));
        }
    }
    streams.sort();
    Ok(Preserved {
        flags: found.attributes & !VOLATILE,
        created: found.created,
        accessed: found.accessed,
        written: found.written,
        security,
        streams,
        extended,
    })
}

/// The path of a named stream of a file.
#[cfg(windows)]
fn stream(file: &Path, name: &str) -> PathBuf {
    let mut path = file.as_os_str().to_os_string();
    path.push(":");
    path.push(name);
    PathBuf::from(path)
}

/// The room that a list of extended attributes, or the value of one, is first asked into. Most
/// photos have a few short ones or none, so one call answers; only a longer one is asked for its size
/// first, and then again. On a share each call is a round trip to the server.
#[cfg(unix)]
const XATTR_ROOM: usize = 4096;

/// The bytes that `ask` gives of a file's extended attributes (their list, or a value): into a buffer
/// of [`XATTR_ROOM`] first, and where they do not fit, into one of the size that `size` says.
#[cfg(unix)]
fn xattr_bytes(
    ask: impl Fn(&mut [u8]) -> rustix::io::Result<usize>,
    size: impl Fn() -> rustix::io::Result<usize>,
) -> rustix::io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; XATTR_ROOM];
    let used = match ask(buffer.as_mut_slice()) {
        Ok(used) => used,
        Err(rustix::io::Errno::RANGE) => {
            buffer = vec![0u8; size()?];
            ask(buffer.as_mut_slice())?
        }
        Err(e) => return Err(e),
    };
    buffer.truncate(used);
    Ok(buffer)
}

/// Extended attributes that the system sets itself and that no program can set or remove. They are
/// not preservable (SPEC.md §4.4), so FastTagger neither carries them over nor compares them. macOS
/// 15 and later gives each file that a process makes the `com.apple.provenance` of that process: a
/// prepared file gets FastTagger's, whatever the original has, and a removal of it reports success
/// and leaves it.
#[cfg(target_os = "macos")]
const SYSTEM_MANAGED: &[&str] = &["com.apple.provenance"];
#[cfg(all(unix, not(target_os = "macos")))]
const SYSTEM_MANAGED: &[&str] = &[];

/// The names in a list of extended attributes, as the system gives it, without those that the
/// system manages ([`SYSTEM_MANAGED`]). Every listing of a file's attributes comes through here, for
/// the copy and for the comparison alike.
#[cfg(unix)]
fn xattr_names(listed: &[u8]) -> Vec<String> {
    names_without(listed, SYSTEM_MANAGED)
}

/// The names in a list of extended attributes, without those in `left_out`.
#[cfg(unix)]
fn names_without(listed: &[u8], left_out: &[&str]) -> Vec<String> {
    let names = listed.split(|b| *b == 0).filter(|n| !n.is_empty());
    names
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .filter(|n| !left_out.contains(&n.as_str()))
        .collect()
}

#[cfg(unix)]
fn list_xattrs(path: &Path) -> Result<Vec<String>> {
    xattr_bytes(
        |buffer| rustix::fs::llistxattr(path, buffer),
        || rustix::fs::llistxattr_query(path),
    )
    .map(|listed| xattr_names(&listed))
    .map_err(|e| Error::io("listing the extended attributes", path, &e.into()))
}

#[cfg(unix)]
fn get_xattr(path: &Path, name: &str) -> Result<Vec<u8>> {
    xattr_bytes(
        |buffer| rustix::fs::lgetxattr(path, name, buffer),
        || rustix::fs::lgetxattr_query(path, name),
    )
    .map_err(|e| Error::io("reading an extended attribute", path, &e.into()))
}

/// Whether [`replace`] keeps the file that it replaces, under the name it is handed for it
/// (Windows), or lets go of it (a rename).
pub const REPLACE_KEEPS_REPLACED: bool = cfg!(windows);

/// Holds a photo under the name that Linux knows it by, until it is dropped (see [`hold_name`]).
pub struct HeldName(#[allow(dead_code)] Option<File>);

/// Makes sure that a replace leaves the photo the name that its folder lists, and keeps it so.
///
/// Where a file system ignores the case of letters, Linux remembers the spelling that a file was
/// first asked for with, for every program, and a rename on exFAT writes that spelling, whatever
/// spelling the rename is asked for (observed). FastTagger cannot make Linux forget it: that
/// takes the rights of an administrator, or moving the photo away, and then a power cut would find
/// no photo. So a photo that is known by a name that is not listed is refused. While the photo is
/// held, Linux forgets nothing about it. It is held without being opened for reading: a file system
/// that keeps an opened file beside its replacement has no reason to.
///
/// FAT keeps the listed name whatever Linux remembers (observed), so nothing is asked there.
#[cfg(target_os = "linux")]
pub fn hold_name(photo: &Path) -> Result<HeldName> {
    hold_name_as(photo, None)
}

/// [`hold_name`] with the names that the photo's folder listed a moment before
/// ([`WriterLock::listed`]): a name that Linux knows the photo by and that the folder lists is the
/// photo's spelling, and neither the file system nor the folder is asked again (on a share each
/// question is a round trip to the server).
#[cfg(target_os = "linux")]
pub fn hold_name_listed(photo: &Path, listed: &[std::ffi::OsString]) -> Result<HeldName> {
    hold_name_as(photo, Some(listed))
}

#[cfg(target_os = "linux")]
fn hold_name_as(photo: &Path, listed: Option<&[std::ffi::OsString]>) -> Result<HeldName> {
    use std::os::fd::AsRawFd;
    let failed = |e: std::io::Error| Error::io("asking for the photo's name", photo, &e);
    let held = |held: File| -> Result<Option<File>> {
        let known = std::fs::read_link(format!("/proc/self/fd/{}", held.as_raw_fd())).map_err(failed)?;
        let known = known.file_name().unwrap_or_default();
        Ok(listed
            .is_some_and(|listed| listed.iter().any(|name| name == known))
            .then_some(held))
    };
    if listed.is_some()
        && let Some(held) = held(open_path(photo).map_err(failed)?)?
    {
        return Ok(HeldName(Some(held)));
    }
    if filesystem(photo)?.kind == "vfat" {
        return Ok(HeldName(None));
    }
    let held = open_path(photo).map_err(failed)?;
    let known = std::fs::read_link(format!("/proc/self/fd/{}", held.as_raw_fd())).map_err(failed)?;
    let known = known.file_name().unwrap_or_default();
    let listed = spelled(&photo.with_file_name(known))?;
    if listed.file_name() == Some(known) {
        return Ok(HeldName(Some(held)));
    }
    let name = |name: &std::ffi::OsStr| name.to_string_lossy().into_owned();
    Err(Error::new(
        ErrorKind::Io,
        format!(
            "a program has used it under the name \"{}\", and the system remembers that spelling. A write could give that name to the photo, which is listed as \"{}\". Eject the drive and connect it again, or restart the computer. Then write again",
            name(known),
            name(listed.file_name().unwrap_or_default()),
        ),
    )
    .at(photo))
}

/// Nothing like it is known of the other systems.
#[cfg(not(target_os = "linux"))]
pub fn hold_name(_photo: &Path) -> Result<HeldName> {
    Ok(HeldName(None))
}

#[cfg(not(target_os = "linux"))]
pub fn hold_name_listed(_photo: &Path, _listed: &[std::ffi::OsString]) -> Result<HeldName> {
    Ok(HeldName(None))
}

/// Puts the prepared file in the place of the destination, atomically (SPEC.md §9.4):
/// a rename inside one file system. After it, the path holds the complete new file; until it,
/// the complete old one.
#[cfg(unix)]
pub fn replace(prepared: &Path, destination: &Path, _moved_aside: Option<&Path>) -> Result<()> {
    std::fs::rename(prepared, destination)
        .map_err(|e| Error::io("replacing the photo with the prepared file", destination, &e))
}

/// On Windows the replace is `ReplaceFileW` without flags. The replaced file is not deleted: it
/// gets the name `moved_aside`, which must be on the same volume and must be free. Whatever the
/// call returns, the caller looks at the files before it decides anything (SPEC.md §9.4).
#[cfg(windows)]
pub fn replace(prepared: &Path, destination: &Path, moved_aside: Option<&Path>) -> Result<()> {
    let Some(moved_aside) = moved_aside else {
        return Err(Error::internal(
            "a replace on Windows needs a name for the replaced file",
        ));
    };
    // `ReplaceFileW` overwrites what is at that name without a word (observed on NTFS).
    if identity(moved_aside)?.is_some() {
        return Err(Error::new(
            ErrorKind::Io,
            "the name that the replaced photo would be kept under is taken",
        )
        .at(moved_aside));
    }
    // The call gives the destination the spelling it is handed. The photo keeps the one it has.
    win::replace_file(&spelled(destination)?, prepared, moved_aside).map_err(|e| {
        let error = Error::io("replacing the photo with the prepared file", destination, &e);
        // ERROR_UNABLE_TO_REMOVE_REPLACED and ERROR_UNABLE_TO_MOVE_REPLACEMENT: the system refused
        // one of the two renames, and both files kept their names (the caller looks). A Samba
        // server refuses the rename of a file while another program has one of its named streams
        // open, as Microsoft Defender has a new file's for a few milliseconds (observed): a refusal
        // for a moment. Both renames give a name in the photo's folder, so a folder whose
        // permissions deny making a file in it refuses them as long as they do: that is
        // no refusal for a moment, and the reason is said.
        if matches!(e.raw_os_error(), Some(1175 | 1176)) {
            if destination.parent().is_some_and(denies_new_files) {
                return Error {
                    message: format!(
                        "{} (the permissions of the photo's folder deny making files in it, and the replace gives the photo and its new version new names there)",
                        error.message
                    ),
                    ..error
                };
            }
            Error {
                kind: ErrorKind::Busy,
                message: format!(
                    "{} (a network server refuses this while another program, such as a virus scanner, reads a stream of one of the files)",
                    error.message
                ),
                ..error
            }
        } else {
            error
        }
    })
}

/// Whether the permissions of `folder` deny this program making a file in it: an open of the folder
/// for that right alone is denied. FastTagger opens a folder for it nowhere else, so on an SMB share
/// the server is asked, not a handle that Windows kept of an earlier open of the same kind.
#[cfg(windows)]
fn denies_new_files(folder: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS};
    let code = std::fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .err()
        .and_then(|e| e.raw_os_error());
    code.is_some() && code == i32::try_from(ERROR_ACCESS_DENIED).ok()
}

/// Sets right what a [`replace`] itself changed of the new photo's attributes: the photo gets
/// the access control list of `reference` again, byte for byte. A rename changes nothing, so
/// there is nothing to do on Unix.
///
/// `ReplaceFileW` hands the replaced file's list to the new file in its own way, although the
/// new file has the same list already. Observed on NTFS: a list of the old kind (its entries
/// came from the folder but are not marked as inherited, as in a folder whose own list is not
/// marked "inherited automatically") comes out in the new form, with every entry marked. Who
/// may do what is the same, but the photo would no longer have what it had (SPEC.md §9.4:
/// attributes merged by the platform are explained differences; the policy is the original's
/// list). Nothing else is touched here: any other difference is left for the caller to find.
#[cfg(windows)]
pub fn after_replace(reference: &Path, photo: &Path) -> Result<()> {
    let part = windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
    let wanted =
        win::security(reference, part).map_err(|e| Error::io("examining the file's attributes", reference, &e))?;
    let has = win::security(photo, part).map_err(|e| Error::io("examining the file's attributes", photo, &e))?;
    if !same_security(&wanted, &has) {
        win::set_security(photo, part, &wanted)
            .map_err(|e| Error::io("giving the photo the original's permissions again", photo, &e))?;
    }
    Ok(())
}

#[cfg(unix)]
pub fn after_replace(_reference: &Path, _photo: &Path) -> Result<()> {
    Ok(())
}

/// Whether a rename may give a file another number on the file system of `folder`. Windows numbers a
/// file on FAT and exFAT by the place of its entry in the folder, and a rename can write the entry
/// in another place. Observed on exFAT: the photo that a replace kept under its longer name had
/// another number than the photo had before, and the same size, time and flags. NTFS keeps the
/// number of a file whatever its name.
pub fn renames_renumber(folder: &Path) -> Result<bool> {
    Ok(matches!(filesystem(folder)?.kind.as_str(), "exFAT" | "FAT" | "FAT32"))
}

/// A file that may be removed, held open: until this value is gone no other program can write to
/// the file, rename it or delete it. What is found out about it through this value is true of the
/// very file that [`Held::remove`] removes.
#[cfg(windows)]
pub struct Held {
    file: File,
    path: PathBuf,
}

/// Holds the file at `path`. `None` when nothing is there; an error when another program has it
/// open for more than reading, or does not let it be removed.
#[cfg(windows)]
pub fn hold(path: &Path) -> Result<Option<Held>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::GENERIC_READ;
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let opened = std::fs::OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    match opened {
        Ok(file) => Ok(Some(Held {
            file,
            path: path.to_path_buf(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("holding the file", path, &e)),
    }
}

#[cfg(windows)]
impl Held {
    /// What the file is and holds, through the handle that holds it.
    pub fn revision(&self) -> Result<VerifiedRevision> {
        let identity = identity_of(&self.file).map_err(|e| Error::io("examining the file", &self.path, &e))?;
        let (sha256, _) = sha256_open(&self.file, &self.path)?;
        Ok(VerifiedRevision { identity, sha256 })
    }

    /// Removes the file that is held, whatever its name is by now.
    pub fn remove(self) -> Result<()> {
        win::delete(&self.file).map_err(|e| Error::io("removing the file", &self.path, &e))
    }
}

/// A rename keeps nothing, so nothing is ever held to be removed on Unix.
#[cfg(unix)]
pub enum Held {}

#[cfg(unix)]
pub fn hold(path: &Path) -> Result<Option<Held>> {
    Err(Error::internal("a rename keeps no replaced file").at(path))
}

#[cfg(unix)]
impl Held {
    pub fn revision(&self) -> Result<VerifiedRevision> {
        match *self {}
    }

    pub fn remove(self) -> Result<()> {
        match self {}
    }
}

/// Moves `prepared` to `destination` only if nothing is there (SPEC.md §9.8): an atomic
/// no-overwrite rename. It never uses a rename that could replace a file that has appeared
/// meanwhile. Where the system does not have that rename, the error is
/// [`ErrorKind::Unsupported`] ([`unsupported`]).
pub fn publish_new(prepared: &Path, destination: &Path) -> Result<()> {
    rename_new(prepared, destination).map_err(|e| {
        let error = Error::io("publishing the file where no file may be overwritten", destination, &e);
        if unsupported(&e) {
            Error {
                kind: ErrorKind::Unsupported,
                ..error
            }
        } else {
            error
        }
    })
}

/// Whether the system said of [`rename_new`] that it does not have that call there, and nothing
/// else. ENOTSUP is the answer of macOS on a NAS over SMB and on exFAT through FSKit (observed);
/// EINVAL is Linux's for a file system that lacks the flag (renameat2(2): "The
/// filesystem does not support one of the flags in flags"), as a file is no directory and the
/// flag alone is valid; ENOSYS a kernel without the call.
#[cfg(unix)]
pub fn unsupported(e: &std::io::Error) -> bool {
    use rustix::io::Errno;
    let Some(errno) = Errno::from_io_error(e) else {
        return false;
    };
    let linux_flag = cfg!(any(target_os = "linux", target_os = "android")) && errno == Errno::INVAL;
    errno == Errno::NOTSUP || errno == Errno::OPNOTSUPP || errno == Errno::NOSYS || linux_flag
}

/// On Windows: the move without overwriting is the plain `MoveFileExW`, which every file system
/// has; a redirector that does not have it says so with these.
#[cfg(windows)]
pub fn unsupported(e: &std::io::Error) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_NOT_SUPPORTED};
    let code = e.raw_os_error().and_then(|code| u32::try_from(code).ok());
    matches!(code, Some(ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED))
}

/// The same rename, with the system's own error: one that a file is in the way, or that the two
/// places are on different file systems, is told by its kind.
#[cfg(unix)]
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags};
    Ok(rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

/// On Windows: `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, and without the permission to
/// copy instead of renaming.
#[cfg(windows)]
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    win::move_new(from, to)
}

/// Removes the file at `path` if it is this revision: the same file with the same content. False
/// when it is another one, which stays. On Windows it is held from the look at it to its removal;
/// elsewhere the look is the last thing before the removal, and where the file system keeps no
/// journal the removal is forced to the disk ([`removal_written`]).
pub fn remove_revision(path: &Path, revision: &VerifiedRevision) -> Result<bool> {
    #[cfg(windows)]
    {
        let Some(held) = hold(path)? else { return Ok(false) };
        if held.revision()? != *revision {
            return Ok(false);
        }
        held.remove()?;
    }
    #[cfg(unix)]
    {
        let same = |found: Option<FileIdentity>| found.as_ref() == Some(&revision.identity);
        if !same(identity(path)?) || sha256_file(path)?.0 != revision.sha256 || !same(identity(path)?) {
            return Ok(false);
        }
        // By the name of a listing, the system may remove it only by another form of the name
        // ([`by_listed_name`]); what is there by that form is still asked to be this file.
        let removed = by_listed_name(path, |at| {
            if at != path && !identity(at).is_ok_and(same) {
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
            }
            std::fs::remove_file(at)
        });
        removed.map_err(|e| Error::io("removing the file", path, &e))?;
        // A photo that went to another disk: no entry of it is to stay on clusters that are free.
        removal_written(path);
    }
    Ok(true)
}

// ---------------------------------------------------------------------------------------------
// The trash (FPT's Delete, SPEC.md §3.2): the one of the system, or a refusal. Nothing here deletes a file.

/// A hard refusal: the system has no trash for the place where a file is.
fn no_trash(why: &str) -> Reason {
    Refusal::new(
        RefusalCode::NoTrash,
        format!("There is no trash for this photo, so it is not deleted: {why}."),
    )
    .into()
}

/// Puts a file into the trash, from which the user can put it back. Where there is none, the file
/// stays, with the reason.
///
/// `test_trash` is a trash folder of a test's own. When it is given, the file goes there on every
/// platform, in the layout of the Trash specification of freedesktop.org (`files/` and `info/`), and
/// never into a trash of the user's; where that folder is on another disk than the file, the file
/// stays. Only tests and a `ui-test` build name one (`WorkerConfig::home_trash`). The product gives
/// `None`: the file goes into the trash of the system.
pub fn trash(file: &Path, test_trash: Option<&Path>) -> std::result::Result<(), Reason> {
    match test_trash {
        Some(trash) => {
            let (folder, name) = folder_and_name(file)?;
            put_in_trash(file, name, trash, &folder)
        }
        None => system_trash(file),
    }
}

/// The resolved folder of a file to trash, and its name.
fn folder_and_name(file: &Path) -> std::result::Result<(PathBuf, &std::ffi::OsStr), Reason> {
    let folder = file
        .parent()
        .ok_or_else(|| Error::internal("a file to trash has no folder"))?;
    let name = file
        .file_name()
        .ok_or_else(|| Error::internal("a file to trash has no name"))?;
    let folder = std::fs::canonicalize(folder).map_err(|e| Error::io("resolving the photo's folder", folder, &e))?;
    Ok((folder, name))
}

/// On Linux the trash of the system is the one of the Trash specification of freedesktop.org: the
/// trash in the user's folder for files of the same file system, and for the others the one at the
/// top of theirs.
#[cfg(target_os = "linux")]
fn system_trash(file: &Path) -> std::result::Result<(), Reason> {
    let (folder, name) = folder_and_name(file)?;
    let (trash, recorded) = trash_for(&folder)?;
    put_in_trash(file, name, &trash, &recorded)
}

/// Puts `file` into the trash folder `trash` of the specification, as the file `name` of the folder
/// `recorded`, with its note.
fn put_in_trash(file: &Path, name: &std::ffi::OsStr, trash: &Path, recorded: &Path) -> std::result::Result<(), Reason> {
    let failed = |what: &str, path: &Path, e: &std::io::Error| Reason::from(Error::io(what, path, e));
    let recorded = recorded.join(name);
    let (files, info) = (trash.join("files"), trash.join("info"));
    for dir in [&files, &info] {
        crate::store::create_private_dir(dir).map_err(|e| no_trash(&e.message))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &Path| std::fs::symlink_metadata(path).map(|meta| meta.dev());
        if device(&files).ok() != device(file).ok() {
            return Err(no_trash("its trash is on another disk"));
        }
    }
    // What the specification wants to know of a file, in the order of its example.
    let mut place = String::new();
    for byte in recorded.as_os_str().as_encoded_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                place.push(char::from(*byte));
            }
            other => place.push_str(&format!("%{other:02X}")),
        }
    }
    let note = format!(
        "[Trash Info]\nPath={place}\nDeletionDate={}\n",
        civil_time(crate::model::now_ms() / 1000)
    );
    let shown = Path::new(name);
    for attempt in 1..=10_000u32 {
        let mut as_name = std::ffi::OsString::new();
        match (attempt, shown.file_stem(), shown.extension()) {
            (1, ..) => as_name.push(name),
            (_, Some(stem), Some(extension)) => {
                as_name.push(stem);
                as_name.push(format!(".{attempt}."));
                as_name.push(extension);
            }
            _ => {
                as_name.push(name);
                as_name.push(format!(".{attempt}"));
            }
        }
        let mut note_name = as_name.clone();
        note_name.push(".trashinfo");
        let note_file = info.join(note_name);
        // The note is made first, and only by the one who gets the name.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&note_file)
        {
            Ok(mut made) => made
                .write_all(note.as_bytes())
                .map_err(|e| failed("writing the trash's note of the photo", &note_file, &e))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(no_trash(&format!("its trash cannot be written to ({e})"))),
        }
        match rename_new(file, &files.join(as_name)) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // The note is of a file that did not come.
                let _ = std::fs::remove_file(&note_file);
                match e.kind() {
                    std::io::ErrorKind::AlreadyExists => {}
                    std::io::ErrorKind::CrossesDevices => return Err(no_trash("its trash is on another disk")),
                    _ => return Err(failed("putting the photo into the trash", file, &e)),
                }
            }
        }
    }
    Err(no_trash("its trash is full of files of this name"))
}

/// The trash folder for what is in `folder`, and what the folder is called in it: absolute in the
/// user's own trash, relative to the top of the file system in the one that is there.
#[cfg(target_os = "linux")]
fn trash_for(folder: &Path) -> std::result::Result<(PathBuf, PathBuf), Reason> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let device = |path: &Path| std::fs::metadata(path).map(|meta| meta.dev());
    let here = device(folder).map_err(|e| no_trash(&format!("its folder cannot be examined ({e})")))?;
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("XDG_DATA_HOME")
        .filter(|base| base.is_absolute())
        .or_else(|| var("HOME").map(|home| home.join(".local").join("share")))
        .map(|base| base.join("Trash"));
    if let Some(home) = home {
        let there = home.ancestors().find_map(|place| device(place).ok());
        if there == Some(here) {
            return Ok((home, folder.to_path_buf()));
        }
    }
    let top = folder
        .ancestors()
        .take_while(|place| device(place).ok() == Some(here))
        .last()
        .unwrap_or(folder);
    let recorded = folder.strip_prefix(top).unwrap_or(folder).to_path_buf();
    let uid = rustix::process::getuid().as_raw();
    // The administrator's folder counts only when it is no link and has the sticky bit.
    let shared = top.join(".Trash");
    let usable =
        std::fs::symlink_metadata(&shared).is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o1000 != 0);
    let mine = match usable {
        true => shared.join(uid.to_string()),
        false => top.join(format!(".Trash-{uid}")),
    };
    crate::store::create_private_dir(&mine).map_err(|e| no_trash(&e.message))?;
    match own_folder(&mine) {
        Ok(true) if device(&mine).ok() == Some(here) => Ok((mine, recorded)),
        _ => Err(no_trash("its disk has no trash folder")),
    }
}

/// A time as `YYYY-MM-DDThh:mm:ss`, in UTC.
pub fn civil_time(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // The days since 1 March of the year 0, in cycles of 400 years.
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let of_year = day - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let date = of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    )
}

/// On Windows it is the recycle bin, and only where the system says beforehand that it takes the
/// file: what it would delete for good (on a share, on a stick, a file larger than the bin) stays.
#[cfg(windows)]
fn system_trash(file: &Path) -> std::result::Result<(), Reason> {
    match win::recycle(file) {
        Ok(true) => Ok(()),
        Ok(false) => Err(no_trash("the recycle bin does not take it")),
        Err(e) => Err(Error::io("putting the photo into the recycle bin", file, &e).into()),
    }
}

/// On macOS it is the trash of the file's volume; the system refuses where a volume has none.
#[cfg(target_os = "macos")]
fn system_trash(file: &Path) -> std::result::Result<(), Reason> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let path = file.to_str().ok_or_else(|| no_trash("its name is not valid Unicode"))?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| no_trash(&e.localizedDescription().to_string()))
}

/// The lock of the one active writer of a destination (SPEC.md §8.7). It is an operating-system
/// lock on a persistent file in the application's own area, keyed by where the destination is,
/// never by the photo's own file: after a replace the path names another file. Dropping the
/// value releases the lock at once, also where a child process has a copy of the open lock file.
/// The lock file itself is never removed.
#[derive(Debug)]
pub struct WriterLock {
    file: File,
    /// The photo's folder, kept open. Some file systems of Linux (FAT, exFAT) number a folder
    /// anew when nobody has used it for a while; an open folder keeps its number, and with it
    /// the key that every other writer finds.
    #[cfg(unix)]
    folder_handle: File,
    folder_path: PathBuf,
    /// The identity of the destination's folder: device or volume, and file.
    folder: (u64, u64),
    /// The destination's name as its folder spells it ([`spelled`]).
    spelled: PathBuf,
    /// The names that the folder listed when the lock was taken ([`lock_writer_listed`]).
    listed: Option<Vec<std::ffi::OsString>>,
}

impl WriterLock {
    /// The identity (device or volume, and file) of the destination's folder when the lock was taken.
    pub fn folder(&self) -> (u64, u64) {
        self.folder
    }

    /// The destination as its folder spells its name.
    pub fn spelled(&self) -> &Path {
        &self.spelled
    }

    /// The names that the destination's folder listed when the lock was taken, where it was listed.
    pub fn listed(&self) -> Option<&[std::ffi::OsString]> {
        self.listed.as_deref()
    }

    /// The names that the destination's folder lists now, read again through the folder that the
    /// lock keeps open (on Windows, by its path).
    pub fn list_again(&self) -> Result<Vec<std::ffi::OsString>> {
        #[cfg(unix)]
        return names_in(&self.folder_handle, &self.folder_path);
        #[cfg(windows)]
        names_at(&self.folder_path)
    }

    /// Makes the entries of the destination's folder durable through the folder that the lock
    /// keeps open, as [`sync_dir`] does by its path: what the system said. `None` where the lock
    /// keeps no folder open (Windows).
    pub fn sync_folder(&self) -> Option<std::io::Result<()>> {
        #[cfg(unix)]
        return Some(flush_dir(&self.folder_handle));
        #[cfg(not(unix))]
        None
    }
}

impl Drop for WriterLock {
    /// The lock is released by its own call before the file is closed. Closing alone does not
    /// release it on Unix while a child process that another thread started a moment before has
    /// not run its own program yet: the child has a copy of the open file, and the lock is held
    /// until every copy is closed. The call releases it for every copy (`flock(2)`). On Windows,
    /// the system releases the lock of a closed file only when it gets to it, and recommends the
    /// call (`LockFileEx`).
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// The folder of a destination; `.` for a bare name.
fn folder_of(destination: &Path) -> &Path {
    match destination.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

/// The names that the folder open as `folder` lists, read through that handle: on a share a new open
/// would be one more round trip to the server. `.` and `..` are not names.
#[cfg(unix)]
fn names_in(folder: &File, path: &Path) -> Result<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt;
    let failed = |e: std::io::Error| Error::io("listing the photo's folder", path, &e);
    // A second descriptor of the same open folder: `Dir` takes and closes it, and the server is not
    // asked to open the folder again. It reads from the start, also where the folder was read before.
    let handle = std::os::fd::OwnedFd::from(folder.try_clone().map_err(failed)?);
    let mut dir = rustix::fs::Dir::new(handle).map_err(|e| failed(e.into()))?;
    dir.rewind();
    let mut names = Vec::new();
    while let Some(entry) = dir.read() {
        let entry = entry.map_err(|e| failed(e.into()))?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(std::ffi::OsStr::from_bytes(name).to_os_string());
        }
    }
    Ok(names)
}

/// The names that the folder at `path` lists.
#[cfg(windows)]
fn names_at(path: &Path) -> Result<Vec<std::ffi::OsString>> {
    let failed = |e: std::io::Error| Error::io("listing the photo's folder", path, &e);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(path).map_err(failed)? {
        names.push(entry.map_err(failed)?.file_name());
    }
    Ok(names)
}

/// `path` with its last part spelled as the file system has it ([`spelled`]), told by the names that
/// its folder lists (`listed`, read a moment before): a name that the folder lists is spelled so.
/// Only a name that it does not list is asked for as [`spelled`] asks.
pub fn spelled_listed(path: &Path, listed: &[std::ffi::OsString]) -> Result<PathBuf> {
    match path.file_name() {
        Some(name) if listed.iter().any(|listed| listed == name) => Ok(path.to_path_buf()),
        _ => spelled(path),
    }
}

/// How long a held writer lock is waited for before the answer is "another writer is active".
const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_millis(250);

/// Takes the writer lock of `destination`, whose lock files live in `lock_dir`. `Ok(None)` means
/// that another process (or another handle of this one) holds it. An error means that no
/// coordination is possible; the write is then refused.
///
/// The lock is the standard library's: `flock` on Unix, `LockFileEx` on Windows. Both are seen by
/// the programs of this computer, and the rule is about them. A FastTagger on another computer is
/// an external writer, also where the two open the same share: what it has finished writing is
/// seen by the check right before the replace (SPEC.md §8.7, §9.4).
pub fn lock_writer(lock_dir: &Path, destination: &Path) -> Result<Option<WriterLock>> {
    lock_writer_as(lock_dir, destination, false)
}

/// [`lock_writer`], and with the lock the names that the destination's folder lists at that moment
/// ([`WriterLock::listed`]), read through the folder that the lock keeps open. A transaction spells
/// the photo's name by them ([`spelled_listed`]) and looks for its sidecars among them, and lists
/// the folder for neither anew: on a share every listing is several round trips to the server.
pub fn lock_writer_listed(lock_dir: &Path, destination: &Path) -> Result<Option<WriterLock>> {
    lock_writer_as(lock_dir, destination, true)
}

fn lock_writer_as(lock_dir: &Path, destination: &Path, list: bool) -> Result<Option<WriterLock>> {
    let folder = folder_of(destination);
    let opening = |e: std::io::Error| Error::io("opening the photo's folder", folder, &e);
    #[cfg(unix)]
    let open_folder = File::open(folder).map_err(opening)?;
    #[cfg(unix)]
    let listed = if list {
        Some(names_in(&open_folder, folder)?)
    } else {
        None
    };
    #[cfg(windows)]
    let listed = if list { Some(names_at(folder)?) } else { None };
    // On Unix the folder is the one held open, which an open finds through any links in its path,
    // as `canonicalize` does: its identity is asked of the handle, and the server of a share is not
    // asked again.
    #[cfg(unix)]
    let folder_identity = {
        use std::os::unix::fs::MetadataExt;
        let found = open_folder.metadata().map_err(opening)?;
        (found.dev(), found.ino())
    };
    #[cfg(windows)]
    let folder_identity = {
        let _ = opening;
        resolved_folder(folder)?
    };
    let spelled = match &listed {
        Some(names) => spelled_listed(destination, names)?,
        None => spelled(destination)?,
    };
    let key = key_of(&spelled, folder_identity)?;
    crate::store::create_private_dir(lock_dir)?;
    let path = lock_dir.join(format!("{key}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| Error::io("opening the writer lock", &path, &e))?;
    // "Locked" is believed only after a short wait. A writer that finishes releases its lock itself
    // ([`WriterLock`]'s drop), but a process that ended without that keeps it a moment longer: on
    // Unix in a child process that one of its threads started and that has not run its own program
    // yet (the child has a copy of every open file), and on Windows until the system releases the
    // locks of the ended process. Both last an instant. A real writer holds the lock for its whole
    // transaction.
    let since = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(Some(WriterLock {
                    file,
                    #[cfg(unix)]
                    folder_handle: open_folder,
                    folder_path: folder.to_path_buf(),
                    folder: folder_identity,
                    spelled,
                    listed,
                }));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                if since.elapsed() >= LOCK_PATIENCE {
                    return Ok(None);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(Error::io("taking the writer lock", &path, &e)),
        }
    }
}

/// The lock key of a destination: the identity of its folder plus its name. Different spellings
/// of the folder (links, relative parts, another letter case) give the same key because the
/// folder is identified by what it is, not by how it was written. The name is the one the file
/// system has for the photo ([`spelled`]); if that cannot be told, there is no key, and no write.
/// The name is then folded, on every platform, because any of them may have a file system that
/// ignores case or the way an accented letter is written, and a photo that is missing has only
/// the spelling it is asked for with. Two
/// different files that fold to one key only wait for each other.
pub fn lock_key(destination: &Path) -> Result<String> {
    let destination = spelled(destination)?;
    let folder = destination.parent().filter(|p| !p.as_os_str().is_empty());
    let (Some(folder), Some(_)) = (folder, destination.file_name()) else {
        return Err(
            Error::new(ErrorKind::InvalidInput, "a destination needs a folder and a file name").at(&destination),
        );
    };
    key_of(&destination, resolved_folder(folder)?)
}

/// The identity of a folder where it really is: resolved through any links in its path. (The photo
/// itself is never resolved; a photo that is a link is refused elsewhere.)
fn resolved_folder(folder: &Path) -> Result<(u64, u64)> {
    let resolved = std::fs::canonicalize(folder).map_err(|e| Error::io("resolving the photo's folder", folder, &e))?;
    match identity(&resolved)? {
        Some(found) => Ok((found.volume, found.file)),
        None => Err(Error::new(ErrorKind::Io, "the photo's folder does not exist").at(folder)),
    }
}

/// The key of [`lock_key`] for a destination whose name is spelled as its folder spells it, in the
/// folder with the identity `folder` (device or volume, and file).
fn key_of(destination: &Path, folder: (u64, u64)) -> Result<String> {
    use sha2::{Digest, Sha256};
    use unicode_normalization::UnicodeNormalization;
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty());
    let (Some(_), Some(name)) = (parent, destination.file_name()) else {
        return Err(
            Error::new(ErrorKind::InvalidInput, "a destination needs a folder and a file name").at(destination),
        );
    };
    // To upper case and back: also two lower-case letters with one capital fold together. That is
    // more than file systems fold, and never less: the whole table of an exFAT volume was compared.
    // The two ways of writing an accented letter, in one letter or with a mark after it, fold
    // together too, before and after the case: APFS takes them for one name (observed on
    // macOS 26), and a photo that is missing has only the one that it is asked for with.
    let name: String = name
        .to_string_lossy()
        .nfd()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .nfd()
        .collect();
    let mut hasher = Sha256::new();
    hasher.update(folder.0.to_le_bytes());
    hasher.update(folder.1.to_le_bytes());
    hasher.update(name.as_bytes());
    Ok(crate::model::hex(&hasher.finalize()))
}

/// The DOS flags of a file on Linux (SPEC.md §4.4), which the kernel gives out by an `ioctl` alone and
/// only for the file systems that have them.
///
/// An exception to the workspace rule `unsafe_code = "deny"`: no safe function of the standard library
/// or of rustix asks for them.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod dos {
    use rustix::ioctl::{Opcode, Setter, Updater, ioctl, opcode};
    use std::fs::File;

    pub const HIDDEN: u32 = 0x02;
    /// Set by every change of a file, so that the next backup takes it: neither preserved nor
    /// compared, as on Windows.
    pub const ARCHIVE: u32 = 0x20;

    /// `FAT_IOCTL_GET_ATTRIBUTES` and `FAT_IOCTL_SET_ATTRIBUTES` of `linux/msdos_fs.h`.
    const GET: Opcode = opcode::read::<u32>(b'r', 0x10);
    const SET: Opcode = opcode::write::<u32>(b'r', 0x11);

    /// The flags that a copy of a file must have: read-only, hidden, system.
    pub fn kept(flags: u32) -> u32 {
        flags & 0x07
    }

    pub fn flags(file: &File) -> rustix::io::Result<u32> {
        let mut flags = 0u32;
        // SAFETY: the file stays open during the call. The call writes a u32 through the pointer
        // that it is given, and `flags` is one that is initialised, so that also a file system that
        // answers without writing to it leaves a value.
        unsafe { ioctl(file, Updater::<GET, u32>::new(&mut flags)) }?;
        Ok(flags)
    }

    pub fn set_flags(file: &File, flags: u32) -> std::io::Result<()> {
        // SAFETY: the file stays open during the call, which reads a u32 through the pointer that
        // it is given and writes to nothing.
        Ok(unsafe { ioctl(file, Setter::<SET, u32>::new(flags)) }?)
    }
}

/// Whether a file has the creation time `original` as far as its file system lets a program give it
/// one: the same time, or that time cut to whole seconds with no fraction of its own. macOS's exFAT
/// driver (FSKit) gives a new file a creation time in hundredths of a second, but takes one that a
/// program sets in whole seconds only, so a copy can never hold the original's fraction, and an
/// exact comparison refused every write there. Nothing else is taken as the same: another second, or
/// another fraction, is a difference. [`attribute_differences`] compares by it on macOS, and so do
/// the tests that look at what a write and a restore keep of a photo.
pub fn same_created(original: Option<std::time::SystemTime>, copy: Option<std::time::SystemTime>) -> bool {
    let whole = |time: std::time::SystemTime| match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => Some((after.as_secs(), after.subsec_nanos())),
        Err(_) => None,
    };
    match (original, copy) {
        (a, b) if a == b => true,
        (Some(a), Some(b)) => match (whole(a), whole(b)) {
            (Some((seconds, _)), Some((copied, 0))) => seconds == copied,
            _ => false,
        },
        _ => false,
    }
}

/// The creation time of a file on a Mac, set by path with `setattrlist`.
///
/// Not through a handle: set with `fsetattrlist` (the standard library's `File::set_times`), the SMB
/// client of macOS shows the old creation time for about two seconds after the handle is closed,
/// and the folder check, which reads it at once, refuses every write there. Set by path,
/// it shows the new one at once.
///
/// An exception to the workspace rule `unsafe_code = "deny"`: neither the standard library nor
/// rustix sets a creation time by path. One call with a list and a buffer that the function owns.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Gives the file at `path` the creation time `time`, and nothing that a link in its place
    /// leads to.
    pub fn set_created(path: &Path, time: SystemTime) -> io::Result<()> {
        let out_of_range = || io::Error::new(io::ErrorKind::InvalidInput, "the time is out of range");
        let (seconds, nanoseconds) = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => (
                i64::try_from(after.as_secs()).map_err(|_| out_of_range())?,
                after.subsec_nanos(),
            ),
            Err(e) => {
                let before = e.duration();
                let seconds = i64::try_from(before.as_secs()).map_err(|_| out_of_range())?;
                match before.subsec_nanos() {
                    0 => (-seconds, 0),
                    n => (-seconds - 1, 1_000_000_000 - n),
                }
            }
        };
        let name = CString::new(path.as_os_str().as_bytes())?;
        let mut list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_CRTIME,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut value = libc::timespec {
            tv_sec: seconds,
            tv_nsec: i64::from(nanoseconds),
        };
        // SAFETY: `name` is a NUL-terminated string, and `list` and `value` live during the call,
        // which reads them only. The list names one attribute, the creation time, whose value is one
        // `timespec`, and that is the buffer and its length.
        let done = unsafe {
            libc::setattrlist(
                name.as_ptr(),
                (&raw mut list).cast(),
                (&raw mut value).cast(),
                std::mem::size_of::<libc::timespec>(),
                libc::FSOPT_NOFOLLOW,
            )
        };
        if done == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// The Windows calls of the transaction that the standard library does not have (SPEC.md §9.4).
///
/// An exception to the workspace rule `unsafe_code = "deny"`: nothing else can
/// call `ReplaceFileW`, and nothing else tells what a file on NTFS is, holds and is protected
/// by. Each function is one or two calls of the Windows API with buffers that the function
/// itself owns, and it returns plain Rust data. The paths go through [`wide`], the files are
/// borrowed `std::fs::File`s that stay open during the call.
#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Storage::FileSystem::{
        FileEaInformation, FileFsDeviceInformation, NtQueryInformationFile, NtQueryVolumeInformationFile,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_HANDLE_EOF, HANDLE, INVALID_HANDLE_VALUE, RtlNtStatusToDosError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{
        GetFileSecurityW, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_SACL_AUTO_INHERIT_REQ,
        SE_SACL_AUTO_INHERITED, SetFileSecurityW,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_DISPOSITION_INFO, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, FindClose, FindCloseChangeNotification,
        FindFirstChangeNotificationW, FindFirstStreamW, FindNextChangeNotification, FindNextStreamW,
        FindStreamInfoStandard, GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
        GetLogicalDrives, GetVolumeInformationByHandleW, MOVEFILE_WRITE_THROUGH, MoveFileExW, ReplaceFileW,
        SetFileAttributesW, SetFileInformationByHandle, VOLUME_NAME_GUID, WIN32_FIND_STREAM_DATA,
    };
    use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    /// A path as the wide-character functions take it: absolute, in the `\\?\` form that has no
    /// length limit, and ended by a NUL. The standard library does the same for its own calls.
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        use std::path::{Component, Prefix};
        // No file system access: `.` and `..`, `/` and trailing dots and spaces are resolved as
        // Windows resolves them for a path without the `\\?\` prefix.
        let absolute = std::path::absolute(path)?;
        let units = absolute.as_os_str().encode_wide();
        let mut text: Vec<u16> = match absolute.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(_) => r"\\?\".encode_utf16().chain(units).collect(),
                // `\\server\share\…` becomes `\\?\UNC\server\share\…`.
                Prefix::UNC(..) => r"\\?\UNC\".encode_utf16().chain(units.skip(2)).collect(),
                _ => units.collect(),
            },
            _ => units.collect(),
        };
        if text.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a path holds a NUL"));
        }
        text.push(0);
        Ok(text)
    }

    fn from_status(status: i32) -> io::Error {
        // SAFETY: the function only translates a number.
        let code = unsafe { RtlNtStatusToDosError(status) };
        io::Error::from_raw_os_error(i32::try_from(code).unwrap_or(i32::MAX))
    }

    /// What `GetFileInformationByHandle` tells about an open file or folder. The times are in
    /// 100 ns since 1601.
    pub struct Information {
        pub attributes: u32,
        pub created: u64,
        pub accessed: u64,
        pub written: u64,
        pub volume: u32,
        pub index: u64,
        pub links: u32,
        pub size: u64,
    }

    pub fn information(file: &File) -> io::Result<Information> {
        let mut found = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` keeps its handle open during the call, and `found` is a writable
        // structure of the type that the call fills.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut found) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let wide = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        Ok(Information {
            attributes: found.dwFileAttributes,
            created: wide(found.ftCreationTime.dwHighDateTime, found.ftCreationTime.dwLowDateTime),
            accessed: wide(
                found.ftLastAccessTime.dwHighDateTime,
                found.ftLastAccessTime.dwLowDateTime,
            ),
            written: wide(
                found.ftLastWriteTime.dwHighDateTime,
                found.ftLastWriteTime.dwLowDateTime,
            ),
            volume: found.dwVolumeSerialNumber,
            index: wide(found.nFileIndexHigh, found.nFileIndexLow),
            links: found.nNumberOfLinks,
            size: wide(found.nFileSizeHigh, found.nFileSizeLow),
        })
    }

    /// The volume that holds an open folder: the name of its file system, and the type and the
    /// characteristics of its device (`FILE_FS_DEVICE_INFORMATION`).
    pub struct Volume {
        pub file_system: String,
        /// The flag `FILE_PERSISTENT_ACLS`: the file system stores and enforces access lists.
        pub keeps_access_lists: bool,
        /// The flag `FILE_NAMED_STREAMS`.
        pub has_named_streams: bool,
        pub device: u32,
        pub characteristics: u32,
    }

    pub fn volume(folder: &File) -> io::Result<Volume> {
        let mut name = [0u16; 64];
        let mut flags = 0u32;
        // SAFETY: the handle is open during the call. `name` is passed with its true length and
        // `flags` is writable; the outputs that are not wanted are null with the length 0, which
        // the call allows.
        let found = unsafe {
            GetVolumeInformationByHandleW(
                folder.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        if found == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
        let mut status = IO_STATUS_BLOCK::default();
        // The two 32-bit fields of FILE_FS_DEVICE_INFORMATION: DeviceType and Characteristics.
        let mut device = [0u32; 2];
        // SAFETY: the handle is open during the call; `status` and `device` are writable and
        // `device` is passed with its true size in bytes.
        let asked = unsafe {
            NtQueryVolumeInformationFile(
                folder.as_raw_handle(),
                &mut status,
                device.as_mut_ptr().cast(),
                size_of_val(&device) as u32,
                FileFsDeviceInformation,
            )
        };
        if asked < 0 {
            return Err(from_status(asked));
        }
        Ok(Volume {
            file_system: String::from_utf16_lossy(name.get(..length).unwrap_or(&[])),
            keeps_access_lists: flags & 0x8 != 0,
            has_named_streams: flags & 0x4_0000 != 0,
            device: device[0],
            characteristics: device[1],
        })
    }

    /// The bytes that the calling user can still write below `folder` (a quota counts).
    pub fn free_bytes(folder: &Path) -> io::Result<u64> {
        let name = wide(folder)?;
        let mut free = 0u64;
        // SAFETY: `name` is NUL-terminated and lives through the call; `free` is writable; the
        // two outputs that are not wanted are null, which the call allows.
        if unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }

    /// `GetLogicalDrives`: one bit for each drive letter that is there, `A:` in the lowest.
    pub fn drive_letters() -> u32 {
        // SAFETY: the call takes nothing and returns a number.
        unsafe { GetLogicalDrives() }
    }

    /// `ReplaceFileW` with `dwReplaceFlags = 0`: `replacement` takes the place and the name of
    /// `replaced`, which is kept under the name `moved_aside`.
    pub fn replace_file(replaced: &Path, replacement: &Path, moved_aside: &Path) -> io::Result<()> {
        let (replaced, replacement, moved_aside) = (wide(replaced)?, wide(replacement)?, wide(moved_aside)?);
        // SAFETY: the three names are NUL-terminated and live through the call; the two reserved
        // arguments are null, as the call demands.
        let done = unsafe {
            ReplaceFileW(
                replaced.as_ptr(),
                replacement.as_ptr(),
                moved_aside.as_ptr(),
                0,
                null(),
                null(),
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// `MoveFileExW` with `MOVEFILE_WRITE_THROUGH` alone: a rename on one volume that fails when
    /// `to` exists, and that never becomes a copy.
    pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (wide(from)?, wide(to)?);
        // SAFETY: both names are NUL-terminated and live through the call.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Puts a file into the recycle bin. `false` when the system would delete it for good instead:
    /// then nothing is done. The system says so to the object that watches an operation, right
    /// before the operation, and takes its refusal.
    pub fn recycle(file: &Path) -> io::Result<bool> {
        use std::cell::Cell;
        use std::rc::Rc;
        use windows::Win32::Foundation::E_ABORT;
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        };
        use windows::Win32::UI::Shell::{
            FOF_ALLOWUNDO, FOF_NO_UI, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
            TSF_DELETE_RECYCLE_IF_POSSIBLE,
        };
        use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};

        /// Lets a file go only into the recycle bin.
        #[implement(IFileOperationProgressSink)]
        struct OnlyTheBin {
            refused: Rc<Cell<bool>>,
            /// The system has named what the file is in the bin.
            in_bin: Rc<Cell<bool>>,
        }

        impl IFileOperationProgressSink_Impl for OnlyTheBin_Impl {
            fn PreDeleteItem(&self, flags: u32, _item: Ref<IShellItem>) -> Result<()> {
                if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                    self.refused.set(true);
                    return Err(E_ABORT.into());
                }
                Ok(())
            }
            fn StartOperations(&self) -> Result<()> {
                Ok(())
            }
            fn FinishOperations(&self, _: HRESULT) -> Result<()> {
                Ok(())
            }
            fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
                Ok(())
            }
            fn PostRenameItem(
                &self,
                _: u32,
                _: Ref<IShellItem>,
                _: &PCWSTR,
                _: HRESULT,
                _: Ref<IShellItem>,
            ) -> Result<()> {
                Ok(())
            }
            fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
                Ok(())
            }
            fn PostMoveItem(
                &self,
                _: u32,
                _: Ref<IShellItem>,
                _: Ref<IShellItem>,
                _: &PCWSTR,
                _: HRESULT,
                _: Ref<IShellItem>,
            ) -> Result<()> {
                Ok(())
            }
            fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
                Ok(())
            }
            fn PostCopyItem(
                &self,
                _: u32,
                _: Ref<IShellItem>,
                _: Ref<IShellItem>,
                _: &PCWSTR,
                _: HRESULT,
                _: Ref<IShellItem>,
            ) -> Result<()> {
                Ok(())
            }
            fn PostDeleteItem(&self, _: u32, _: Ref<IShellItem>, _: HRESULT, in_bin: Ref<IShellItem>) -> Result<()> {
                self.in_bin.set(in_bin.is_some());
                Ok(())
            }
            fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
                Ok(())
            }
            fn PostNewItem(
                &self,
                _: u32,
                _: Ref<IShellItem>,
                _: &PCWSTR,
                _: &PCWSTR,
                _: u32,
                _: HRESULT,
                _: Ref<IShellItem>,
            ) -> Result<()> {
                Ok(())
            }
            fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
                Ok(())
            }
            fn ResetTimer(&self) -> Result<()> {
                Ok(())
            }
            fn PauseTimer(&self) -> Result<()> {
                Ok(())
            }
            fn ResumeTimer(&self) -> Result<()> {
                Ok(())
            }
        }

        // The shell takes no `\\?\` form.
        let name = HSTRING::from(std::path::absolute(file)?.as_os_str());
        // SAFETY: this thread may have a COM apartment already; the call then says so, and it is
        // left again as often as it was entered.
        let entered = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let (refused, in_bin) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let outcome = (|| -> Result<bool> {
            let sink: IFileOperationProgressSink = OnlyTheBin {
                refused: refused.clone(),
                in_bin: in_bin.clone(),
            }
            .into();
            // SAFETY: the objects are used in the apartment of this thread and dropped before it is
            // left. The name is NUL-terminated and lives through the call.
            unsafe {
                let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
                operation.SetOperationFlags(FOF_NO_UI | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
                let item: IShellItem = SHCreateItemFromParsingName(&name, None)?;
                operation.DeleteItem(&item, &sink)?;
                operation.PerformOperations()?;
                Ok(!operation.GetAnyOperationsAborted()?.as_bool())
            }
        })();
        if entered.is_ok() {
            // SAFETY: pairs with the call above that entered the apartment.
            unsafe { CoUninitialize() };
        }
        match outcome {
            _ if refused.get() => Ok(false),
            Ok(true) if in_bin.get() => Ok(true),
            Ok(true) => Err(io::Error::other("the system does not say that the file is in the bin")),
            Ok(false) => Err(io::Error::other("the system stopped the operation")),
            Err(e) => Err(io::Error::other(e.message())),
        }
    }

    /// Marks an open file to be deleted: it is gone when its last handle is closed, whatever its
    /// name is by then. The handle must have been opened with the right to delete.
    pub fn delete(file: &File) -> io::Result<()> {
        let request = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: `file` keeps its handle open during the call, and `request` is the structure
        // that this information class reads, passed with its true size.
        let done = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const request).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether Windows marks the volume that holds the open `folder` as one to check
    /// (`FSCTL_IS_VOLUME_DIRTY`). The volume is opened for reading by its name of the form
    /// `\\?\Volume{…}`. That fails on a share, and where the user may not read the volume.
    pub fn volume_dirty(folder: &File) -> io::Result<bool> {
        // The codes of `FSCTL_IS_VOLUME_DIRTY` and of its answer `VOLUME_IS_DIRTY` (winioctl.h).
        const FSCTL_IS_VOLUME_DIRTY: u32 = 0x0009_0078;
        const VOLUME_IS_DIRTY: u32 = 0x1;
        let mut path = vec![0u16; 512];
        loop {
            // SAFETY: the handle is open during the call, and `path` is passed with its true length.
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    folder.as_raw_handle(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    VOLUME_NAME_GUID,
                )
            } as usize;
            match length {
                0 => return Err(io::Error::last_os_error()),
                // Too short: the length that the path needs, its NUL counted.
                n if n >= path.len() => path.resize(n + 1, 0),
                n => {
                    path.truncate(n);
                    break;
                }
            }
        }
        // `\\?\Volume{…}\folder…`: the volume is the part up to the backslash after the prefix.
        let prefix = r"\\?\".len();
        let end = path
            .iter()
            .skip(prefix)
            .position(|unit| *unit == u16::from(b'\\'))
            .map_or(path.len(), |at| at + prefix);
        let name = std::ffi::OsString::from_wide(path.get(..end).unwrap_or(&[]));
        let volume = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(name)?;
        let (mut flags, mut returned) = (0u32, 0u32);
        // SAFETY: the volume's handle is open during the call; the call has no input, and `flags`
        // is a writable buffer of the size that is passed.
        let asked = unsafe {
            DeviceIoControl(
                volume.as_raw_handle(),
                FSCTL_IS_VOLUME_DIRTY,
                null(),
                0,
                (&raw mut flags).cast(),
                size_of::<u32>() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if asked == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(flags & VOLUME_IS_DIRTY != 0)
    }

    /// A security descriptor is a structure of 32-bit fields, so its buffer is one of 32-bit words.
    fn words(bytes: usize) -> Vec<u32> {
        vec![0u32; bytes.div_ceil(4)]
    }

    /// One part of a file's security descriptor (`part` is one of the `…_SECURITY_INFORMATION`
    /// flags), as a self-relative descriptor.
    pub fn security(path: &Path, part: u32) -> io::Result<Vec<u8>> {
        let name = wide(path)?;
        let mut needed = 0u32;
        // SAFETY: `name` is NUL-terminated; a null buffer of length 0 only asks for the length,
        // which is written to `needed`.
        unsafe { GetFileSecurityW(name.as_ptr(), part, null_mut(), 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // The length that counts is this one. What the call below says of it when it succeeds is
        // 0 for a file on a network share (observed): a descriptor cut to that length would be
        // empty, and every file would seem to have the same one.
        let length = needed;
        let mut buffer = words(length as usize);
        // SAFETY: `buffer` is writable, aligned for the structure and at least `length` bytes long.
        if unsafe { GetFileSecurityW(name.as_ptr(), part, buffer.as_mut_ptr().cast(), length, &mut needed) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut descriptor: Vec<u8> = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
        descriptor.truncate(length as usize);
        // Its header is 20 bytes long and begins with the revision, which has always been 1.
        if descriptor.len() < 20 || descriptor.first() != Some(&1) {
            let what = "the system gave no security descriptor of the file";
            return Err(io::Error::new(io::ErrorKind::InvalidData, what));
        }
        Ok(descriptor)
    }

    /// Gives a file one part of a security descriptor that [`security`] returned.
    pub fn set_security(path: &Path, part: u32, descriptor: &[u8]) -> io::Result<()> {
        let name = wide(path)?;
        let mut bytes = descriptor.to_vec();
        // Bytes 2 and 3 are the control word. The mark "this list was inherited automatically"
        // is stored only when the request to do so comes with it; without the request the file
        // would get the same entries and another mark (observed on NTFS).
        if let Some(control) = bytes.get_mut(2..4) {
            let mut word = u16::from_le_bytes([control[0], control[1]]);
            if word & SE_DACL_AUTO_INHERITED != 0 {
                word |= SE_DACL_AUTO_INHERIT_REQ;
            }
            if word & SE_SACL_AUTO_INHERITED != 0 {
                word |= SE_SACL_AUTO_INHERIT_REQ;
            }
            control.copy_from_slice(&word.to_le_bytes());
        }
        let mut buffer = words(bytes.len());
        for (word, chunk) in buffer.iter_mut().zip(bytes.chunks(4)) {
            let mut four = [0u8; 4];
            four.get_mut(..chunk.len()).unwrap_or(&mut []).copy_from_slice(chunk);
            *word = u32::from_ne_bytes(four);
        }
        // SAFETY: `name` is NUL-terminated; `buffer` holds a complete self-relative descriptor,
        // as `GetFileSecurityW` wrote it, aligned for the structure. The call only reads it.
        if unsafe { SetFileSecurityW(name.as_ptr(), part, buffer.as_mut_ptr().cast()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
        let name = wide(path)?;
        // SAFETY: `name` is NUL-terminated and lives through the call.
        if unsafe { SetFileAttributesW(name.as_ptr(), attributes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The names of the streams of a file, as the system lists them: `::$DATA` is the file's
    /// content, `:name:$DATA` a named stream.
    pub fn streams(path: &Path) -> io::Result<Vec<String>> {
        let name = wide(path)?;
        let mut found = WIN32_FIND_STREAM_DATA::default();
        let data: *mut WIN32_FIND_STREAM_DATA = &mut found;
        // SAFETY: `name` is NUL-terminated; `data` points to a writable structure of the type
        // that this information level fills, and it stays valid for the whole search.
        let search = unsafe { FindFirstStreamW(name.as_ptr(), FindStreamInfoStandard, data.cast(), 0) };
        if search == INVALID_HANDLE_VALUE {
            let e = io::Error::last_os_error();
            // A file without any stream ends the search before its first result.
            let none = e.raw_os_error() == i32::try_from(ERROR_HANDLE_EOF).ok();
            return if none { Ok(Vec::new()) } else { Err(e) };
        }
        let mut names = Vec::new();
        let ended = loop {
            let length = found
                .cStreamName
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(found.cStreamName.len());
            names.push(String::from_utf16_lossy(found.cStreamName.get(..length).unwrap_or(&[])));
            // SAFETY: `search` is the open search handle, and `data` is still valid.
            if unsafe { FindNextStreamW(search, data.cast()) } == 0 {
                break io::Error::last_os_error();
            }
        };
        // SAFETY: `search` is a search handle that this function opened and closes once.
        unsafe { FindClose(search) };
        if ended.raw_os_error() == i32::try_from(ERROR_HANDLE_EOF).ok() {
            Ok(names)
        } else {
            Err(ended)
        }
    }

    /// The size of the extended attributes of an open file; 0 when it has none.
    pub fn extended_attribute_bytes(file: &File) -> io::Result<u32> {
        let mut status = IO_STATUS_BLOCK::default();
        // FILE_EA_INFORMATION is one 32-bit field, EaSize.
        let mut size = 0u32;
        let place: *mut u32 = &mut size;
        // SAFETY: the handle is open during the call; `status` and `size` are writable, and
        // `size` is passed with its true size in bytes.
        let asked = unsafe {
            NtQueryInformationFile(
                file.as_raw_handle(),
                &mut status,
                place.cast(),
                size_of::<u32>() as u32,
                FileEaInformation,
            )
        };
        if asked < 0 {
            return Err(from_status(asked));
        }
        Ok(size)
    }

    /// Gives an open file one extended attribute. Only the tests need one.
    #[cfg(test)]
    pub fn set_extended_attribute(file: &File, name: &str, value: &[u8]) -> io::Result<()> {
        use windows_sys::Wdk::Storage::FileSystem::NtSetEaFile;
        // FILE_FULL_EA_INFORMATION: the offset of the next entry (none), flags, the lengths of
        // the name and the value, then the name, a NUL and the value.
        let mut entry: Vec<u8> = vec![0, 0, 0, 0, 0, name.len() as u8];
        entry.extend_from_slice(&(value.len() as u16).to_le_bytes());
        entry.extend_from_slice(name.as_bytes());
        entry.push(0);
        entry.extend_from_slice(value);
        let mut buffer = words(entry.len());
        for (word, chunk) in buffer.iter_mut().zip(entry.chunks(4)) {
            let mut four = [0u8; 4];
            four[..chunk.len()].copy_from_slice(chunk);
            *word = u32::from_ne_bytes(four);
        }
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: the handle is open during the call; `buffer` holds one complete entry, aligned
        // for the structure, and is passed with its size in bytes. The call only reads it.
        let set = unsafe {
            NtSetEaFile(
                file.as_raw_handle(),
                &mut status,
                buffer.as_ptr().cast(),
                (buffer.len() * 4) as u32,
            )
        };
        if set < 0 { Err(from_status(set)) } else { Ok(()) }
    }

    /// A notification of the system that the entries of a folder, or their contents, changed.
    /// It is closed when it is dropped.
    pub struct ChangeNotification(HANDLE);

    impl ChangeNotification {
        /// Files and folders that come, go or are renamed, and files that are written or change
        /// their attributes. Folders are asked for apart (`DIR_NAME`): without it a new subfolder
        /// is told only by the folder's time of modification, and not at all when it comes in the
        /// step of the clock of the change before; NTFS moves a folder's time in steps of about
        /// 2 ms (measured in a Windows VM).
        pub fn open(folder: &Path) -> io::Result<ChangeNotification> {
            let path = wide(folder)?;
            let what = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_ATTRIBUTES;
            // SAFETY: `path` ends with a NUL and lives during the call.
            let handle = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 0, what) };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok(ChangeNotification(handle))
        }

        /// Whether something changed since the last look. Never waits.
        pub fn changed(&mut self) -> bool {
            // SAFETY: the handle is open until `self` is dropped; the wait is for no time.
            let signalled = unsafe { WaitForSingleObject(self.0, 0) } == WAIT_OBJECT_0;
            if signalled {
                // A refusal leaves the handle signalled or silent; both are only a hint.
                // SAFETY: the handle is open until `self` is dropped.
                unsafe { FindNextChangeNotification(self.0) };
            }
            signalled
        }
    }

    impl Drop for ChangeNotification {
        fn drop(&mut self) {
            // SAFETY: the handle came from FindFirstChangeNotificationW and is closed once.
            unsafe { FindCloseChangeNotification(self.0) };
        }
    }
}

/// Whether an event of FSEvents about `path`, with the event's `flags`, is a hint that the folder
/// `folder` changed: the folder itself or one of its entries (a file or a subfolder that comes,
/// goes, is renamed, written or given other attributes). What happens deeper in a subfolder is
/// not, as on Linux (inotify) and Windows (no subtree) it is not told at all: FSEvents watches the
/// whole tree. An event that says that events were lost or that the folder itself was moved or
/// mounted over is a hint whatever its path, and so is a path that is not under `folder` as it was
/// written (another spelling of the same place, such as a firm link): better a look too many.
#[cfg(any(target_os = "macos", test))]
fn fsevent_concerns(folder: &Path, path: &Path, flags: u32) -> bool {
    /// kFSEventStreamEventFlagMustScanSubDirs, UserDropped, KernelDropped, RootChanged, Mount and
    /// Unmount (FSEvents.h).
    const LOST_OR_MOVED: u32 = 0x01 | 0x02 | 0x04 | 0x20 | 0x40 | 0x80;
    if flags & LOST_OR_MOVED != 0 {
        return true;
    }
    match path.strip_prefix(folder) {
        Ok(inside) => inside.components().count() <= 1,
        Err(_) => true,
    }
}

/// The notification of macOS that a folder or one of its files changed: an FSEvents stream with
/// events of single files, whose callback runs on a queue of the system and only marks that
/// something changed. Without it a Mac is told only by the folder's time of modification, which
/// shows no photo that is changed in place.
///
/// An exception to the workspace rule `unsafe_code = "deny"`: FSEvents (CoreServices) and the
/// queue that it calls back on (libdispatch) are C interfaces, and neither the standard library nor
/// a dependency of FastTagger has them. The calls take what they are documented to take; the
/// callback's data is shared by reference counting that the stream itself does (its context's
/// retain and release), so it outlives every call of the callback.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod fsevents {
    use std::ffi::{CStr, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    type CFIndex = isize;
    type FSEventStreamRef = *mut c_void;

    #[repr(C)]
    struct CFArrayCallBacks {
        version: CFIndex,
        retain: *const c_void,
        release: *const c_void,
        copy_description: *const c_void,
        equal: *const c_void,
    }

    #[repr(C)]
    struct FSEventStreamContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<extern "C" fn(*const c_void)>,
        copy_description: Option<extern "C" fn(*const c_void) -> *const c_void>,
    }

    type Callback = extern "C" fn(
        stream: *const c_void,
        info: *mut c_void,
        count: usize,
        paths: *mut c_void,
        flags: *const u32,
        ids: *const u64,
    );

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: CFArrayCallBacks;
        fn CFStringCreateWithBytes(
            allocator: *const c_void,
            bytes: *const u8,
            count: CFIndex,
            encoding: u32,
            external: u8,
        ) -> *const c_void;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            count: CFIndex,
            callbacks: *const CFArrayCallBacks,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: *const c_void,
            callback: Callback,
            context: *const FSEventStreamContext,
            paths: *const c_void,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> FSEventStreamRef;
        fn FSEventStreamSetDispatchQueue(stream: FSEventStreamRef, queue: *mut c_void);
        fn FSEventStreamStart(stream: FSEventStreamRef) -> u8;
        fn FSEventStreamStop(stream: FSEventStreamRef);
        fn FSEventStreamInvalidate(stream: FSEventStreamRef);
        fn FSEventStreamRelease(stream: FSEventStreamRef);
    }

    // libdispatch is part of libSystem, which every program links.
    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut c_void;
    }

    /// kCFStringEncodingUTF8.
    const UTF8: u32 = 0x0800_0100;
    /// kFSEventStreamEventIdSinceNow: only what happens from now on.
    const SINCE_NOW: u64 = u64::MAX;
    /// kFSEventStreamCreateFlagNoDefer (the first event of a quiet time at once), WatchRoot (told
    /// when the folder itself is moved) and FileEvents (one event for each file, so that a photo
    /// written in place is told, and not only its folder).
    const FLAGS: u32 = 0x02 | 0x04 | 0x10;
    /// Events that come within this time of each other are told together (seconds).
    const LATENCY: f64 = 0.05;

    /// What the callback has: the folder, and whether it changed.
    struct Seen {
        folder: PathBuf,
        changed: AtomicBool,
    }

    /// One serial queue of the system for the callbacks of all streams, made once and kept.
    fn queue() -> *mut c_void {
        struct Queue(*mut c_void);
        // SAFETY: a dispatch queue may be used from any thread.
        unsafe impl Send for Queue {}
        // SAFETY: as above.
        unsafe impl Sync for Queue {}
        static QUEUE: OnceLock<Queue> = OnceLock::new();
        QUEUE
            .get_or_init(|| {
                // SAFETY: the label is a NUL-terminated string that lives forever; no attributes
                // make a serial queue.
                Queue(unsafe { dispatch_queue_create(c"fasttagger.folder-watch".as_ptr(), std::ptr::null()) })
            })
            .0
    }

    extern "C" fn retain(info: *const c_void) -> *const c_void {
        // SAFETY: `info` is the pointer of an `Arc<Seen>` that the stream holds a count of.
        unsafe { Arc::increment_strong_count(info.cast::<Seen>()) };
        info
    }

    extern "C" fn release(info: *const c_void) {
        // SAFETY: `info` is the pointer of an `Arc<Seen>` with a count that `retain` gave.
        unsafe { Arc::decrement_strong_count(info.cast::<Seen>()) };
    }

    extern "C" fn told(
        _stream: *const c_void,
        info: *mut c_void,
        count: usize,
        paths: *mut c_void,
        flags: *const u32,
        _ids: *const u64,
    ) {
        // SAFETY: `info` is the `Seen` that the stream holds a count of during the call; without
        // kFSEventStreamCreateFlagUseCFTypes, `paths` is an array of `count` NUL-terminated
        // strings and `flags` one of `count` numbers, both valid during the call.
        let (seen, paths, flags) = unsafe {
            (
                &*info.cast::<Seen>(),
                std::slice::from_raw_parts(paths.cast::<*const c_char>(), count),
                std::slice::from_raw_parts(flags, count),
            )
        };
        let concerns = paths.iter().zip(flags).any(|(&path, &flags)| {
            // SAFETY: as above, one of the strings.
            let path = unsafe { CStr::from_ptr(path) };
            let path = Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
            super::fsevent_concerns(&seen.folder, path, flags)
        });
        if concerns {
            seen.changed.store(true, Ordering::Release);
        }
    }

    /// A stream that watches one folder. It is stopped and released when it is dropped.
    pub struct Stream {
        stream: FSEventStreamRef,
        seen: Arc<Seen>,
    }

    // SAFETY: the stream is only made and started in `open` and stopped and released in `drop`;
    // with a dispatch queue (not a run loop) these calls are not bound to a thread. Between them only
    // `seen` is used, which is shared safely.
    unsafe impl Send for Stream {}

    impl Stream {
        /// Starts to watch `folder`. `None` when FSEvents refuses.
        pub fn open(folder: &Path) -> Option<Stream> {
            // FSEvents tells the paths as they are, without links: /var is /private/var.
            let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
            let seen = Arc::new(Seen {
                folder,
                changed: AtomicBool::new(false),
            });
            let bytes = seen.folder.as_os_str().as_bytes();
            let length = CFIndex::try_from(bytes.len()).ok()?;
            // SAFETY: `bytes` lives during the call and is passed with its length.
            let name = unsafe { CFStringCreateWithBytes(std::ptr::null(), bytes.as_ptr(), length, UTF8, 0) };
            if name.is_null() {
                return None;
            }
            // SAFETY: one value that lives during the call; the array retains it.
            let paths = unsafe { CFArrayCreate(std::ptr::null(), &name, 1, &kCFTypeArrayCallBacks) };
            // SAFETY: `name` was made above, and the array holds its own count.
            unsafe { CFRelease(name) };
            if paths.is_null() {
                return None;
            }
            let context = FSEventStreamContext {
                version: 0,
                info: Arc::as_ptr(&seen).cast_mut().cast(),
                retain: Some(retain),
                release: Some(release),
                copy_description: None,
            };
            // SAFETY: the context is copied by the call, and its `info` retained through `retain`;
            // `paths` is an array of one string.
            let stream =
                unsafe { FSEventStreamCreate(std::ptr::null(), told, &context, paths, SINCE_NOW, LATENCY, FLAGS) };
            // SAFETY: `paths` was made above; the stream holds its own copy.
            unsafe { CFRelease(paths) };
            if stream.is_null() {
                return None;
            }
            // SAFETY: the stream was made above and is not started yet; the queue lives forever.
            let started = unsafe {
                FSEventStreamSetDispatchQueue(stream, queue());
                FSEventStreamStart(stream)
            };
            if started == 0 {
                // SAFETY: the stream was made above, did not start, and is released once, here.
                unsafe {
                    FSEventStreamInvalidate(stream);
                    FSEventStreamRelease(stream);
                }
                return None;
            }
            Some(Stream { stream, seen })
        }

        /// Whether something changed since the last look. Never waits.
        pub fn changed(&self) -> bool {
            self.seen.changed.swap(false, Ordering::Acquire)
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream was made and started in `open`, and is stopped and released once,
            // here.
            unsafe {
                FSEventStreamStop(self.stream);
                FSEventStreamInvalidate(self.stream);
                FSEventStreamRelease(self.stream);
            }
        }
    }
}

/// Tells that a folder changed (SPEC.md §11.1). **Only a hint**: a change can be missed, and one
/// that is reported can be nothing. Whoever gets a hint looks at the folder itself.
///
/// The system's own notification where there is one (Linux, Windows, macOS), and the folder's time
/// of modification everywhere: that one also shows entries that came or went on a network drive,
/// whose changes by another computer the system does not tell, but not a file that was changed in
/// place, nor an entry that came in the same tick of the file system's clock as the change before,
/// which leaves the time where it was.
pub struct FolderWatch {
    folder: PathBuf,
    modified: Option<std::time::SystemTime>,
    looked: std::time::Instant,
    #[cfg(target_os = "linux")]
    inotify: Option<std::os::fd::OwnedFd>,
    #[cfg(windows)]
    notification: Option<win::ChangeNotification>,
    #[cfg(target_os = "macos")]
    stream: Option<fsevents::Stream>,
}

impl FolderWatch {
    /// How often the folder's time of modification is looked at.
    const LOOK: std::time::Duration = std::time::Duration::from_secs(1);

    /// Starts to watch. Changes before this call are not reported.
    pub fn open(folder: &Path) -> FolderWatch {
        FolderWatch {
            folder: folder.to_path_buf(),
            modified: Self::modified(folder),
            looked: std::time::Instant::now(),
            #[cfg(target_os = "linux")]
            inotify: {
                use rustix::fs::inotify::{CreateFlags, WatchFlags, add_watch, init};
                let what = WatchFlags::CREATE
                    | WatchFlags::DELETE
                    | WatchFlags::MOVED_FROM
                    | WatchFlags::MOVED_TO
                    | WatchFlags::CLOSE_WRITE
                    | WatchFlags::ATTRIB
                    | WatchFlags::DELETE_SELF
                    | WatchFlags::MOVE_SELF
                    | WatchFlags::ONLYDIR;
                init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)
                    .ok()
                    .filter(|inotify| add_watch(inotify, folder, what).is_ok())
            },
            #[cfg(windows)]
            notification: win::ChangeNotification::open(folder).ok(),
            #[cfg(target_os = "macos")]
            stream: fsevents::Stream::open(folder),
        }
    }

    fn modified(folder: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(folder).and_then(|meta| meta.modified()).ok()
    }

    /// Whether the folder changed since the last call, as far as it is known. It never waits for
    /// a change.
    pub fn changed(&mut self) -> bool {
        let mut changed = false;
        #[cfg(target_os = "linux")]
        if let Some(inotify) = &self.inotify {
            // What the events say is not looked at. Their number is bounded by the system's
            // queue; what is left over is there at the next look.
            let mut events = [0u8; 16 * 1024];
            for _ in 0..64 {
                match rustix::io::read(inotify, &mut events) {
                    Ok(read) if read > 0 => changed = true,
                    _ => break,
                }
            }
        }
        #[cfg(windows)]
        if let Some(notification) = &mut self.notification {
            changed |= notification.changed();
        }
        #[cfg(target_os = "macos")]
        if let Some(stream) = &self.stream {
            changed |= stream.changed();
        }
        if self.looked.elapsed() >= Self::LOOK {
            self.looked = std::time::Instant::now();
            let modified = Self::modified(&self.folder);
            changed |= modified != self.modified;
            self.modified = modified;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The time of a write, for the tests: one that every file system here stores as it is.
    const WRITTEN: Modified = Modified::Written(1_600_000_000_123_456_700);

    /// A name with accented letters, with each mark after its letter, as macOS's exFAT lists it, and
    /// the same name in single letters.
    const DECOMPOSED: &str = "u\u{308}ni\u{308} code\u{301}.jpg";
    const COMPOSED: &str = "\u{fc}n\u{ef} cod\u{e9}.jpg";

    fn not_found<T>() -> std::io::Result<T> {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    }

    /// A system that lists the decomposed name and removes the entry only by the composed one, as
    /// macOS's exFAT does (FSKit, macOS 26): the removal by the listed name goes by the other form.
    #[test]
    fn a_listed_name_that_the_system_does_not_remove_by_is_removed_by_its_other_form() {
        let dir = tempfile::tempdir().unwrap();
        let listed = dir.path().join(DECOMPOSED);
        std::fs::write(&listed, b"x").unwrap();
        let tried = std::cell::RefCell::new(Vec::new());
        let system = |at: &Path| {
            tried.borrow_mut().push(at.to_path_buf());
            if at == dir.path().join(COMPOSED) {
                std::fs::remove_file(&listed)
            } else {
                not_found()
            }
        };
        let (_, by) = by_listed_name_at(&listed, system).unwrap();
        assert_eq!(by, dir.path().join(COMPOSED));
        assert_eq!(*tried.borrow(), [listed.clone(), dir.path().join(COMPOSED)]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// What the system finds by no form while the folder still lists it is not gone, and the answer
    /// is no "not found" that a clean-up would take for done.
    #[test]
    fn a_listed_entry_that_is_found_by_no_form_is_not_taken_for_gone() {
        let dir = tempfile::tempdir().unwrap();
        let listed = dir.path().join(DECOMPOSED);
        std::fs::write(&listed, b"x").unwrap();
        let e = by_listed_name(&listed, |_| not_found::<()>()).unwrap_err();
        assert_ne!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
        assert!(e.to_string().contains("the folder lists it"), "{e}");
        assert!(listed.exists());
    }

    /// An entry that the folder does not list any more is gone (an AppleDouble companion that went
    /// with its file), and no other form is tried.
    #[test]
    fn an_entry_that_is_not_listed_is_gone_without_another_try() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(COMPOSED), b"x").unwrap();
        let tried = std::cell::Cell::new(0);
        let e = by_listed_name(&dir.path().join(DECOMPOSED), |_| {
            tried.set(tried.get() + 1);
            not_found::<()>()
        })
        .unwrap_err();
        // Where the system takes the two forms for one name (APFS), the folder lists it under the
        // other form only, and it is still not tried.
        assert_eq!((e.kind(), tried.get()), (std::io::ErrorKind::NotFound, 1));
        assert!(dir.path().join(COMPOSED).exists());
    }

    /// On a file system that keeps the two forms as two names, each is an entry of its own: the
    /// other one is never removed for the one that is asked for.
    #[test]
    fn the_other_form_is_never_taken_where_it_is_an_entry_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(DECOMPOSED), b"asked").unwrap();
        let second = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.path().join(COMPOSED));
        match second {
            Ok(_) => {}
            // APFS takes them for one name: there is no second entry to keep.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return,
            Err(e) => panic!("{e}"),
        }
        let tried = std::cell::RefCell::new(Vec::new());
        let e = by_listed_name(&dir.path().join(DECOMPOSED), |at| {
            tried.borrow_mut().push(at.to_path_buf());
            not_found::<()>()
        })
        .unwrap_err();
        assert_ne!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
        assert_eq!(*tried.borrow(), [dir.path().join(DECOMPOSED)]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    /// The removal entry by entry takes a whole tree, with names of every form, and the folder last;
    /// a link in it is removed and not followed.
    #[test]
    fn a_tree_is_removed_entry_by_entry() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("kept.jpg"), b"kept").unwrap();
        let tree = dir.path().join(COMPOSED.trim_end_matches(".jpg"));
        let inner = tree.join(DECOMPOSED.trim_end_matches(".jpg"));
        std::fs::create_dir_all(&inner).unwrap();
        for folder in [&tree, &inner] {
            std::fs::write(folder.join(COMPOSED), b"x").unwrap();
            std::fs::write(folder.join("._a.jpg"), b"x").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), inner.join("link")).unwrap();
        remove_walk(&tree).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(std::fs::read(outside.path().join("kept.jpg")).unwrap(), b"kept");
        // A file, and what is not there.
        let file = dir.path().join(COMPOSED);
        std::fs::write(&file, b"x").unwrap();
        remove_tree(&file).unwrap();
        assert!(!file.exists());
        assert_eq!(remove_tree(&file).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    /// Two descriptors that differ only in the two auto-inherit requests are the same state of a
    /// file; each other control bit, and each other byte, is still a difference.
    #[test]
    fn security_descriptors_differ_in_all_but_the_two_requests() {
        // A self-relative descriptor as a Samba share gave it: revision 1, control 0x8c04
        // (self-relative, SACL auto-inherited, DACL auto-inherited, DACL present), the offsets,
        // then an owner SID S-1-1-0.
        let mut photo = vec![1u8, 0, 0x04, 0x8c, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        photo.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        let with_control = |word: u16| {
            let mut copy = photo.clone();
            copy.get_mut(2..4).unwrap().copy_from_slice(&word.to_le_bytes());
            copy
        };
        assert!(same_security(&photo, &photo));
        // What the share stored of the copy: 0x8e04, with SE_SACL_AUTO_INHERIT_REQ.
        assert!(same_security(&photo, &with_control(0x8e04)));
        assert!(same_security(&with_control(0x8f04), &photo));
        assert!(same_security(&with_control(0x8d04), &with_control(0x8e04)));
        // Every other control bit still differs, on either side.
        for bit in (0..16).map(|n| 1u16 << n).filter(|bit| !matches!(bit, 0x0100 | 0x0200)) {
            let other = with_control(0x8c04 ^ bit);
            assert!(!same_security(&photo, &other), "control bit {bit:#06x}");
            assert!(!same_security(&other, &photo), "control bit {bit:#06x}");
        }
        // Every other byte too, the two request bits' byte included in its other bits.
        for index in 0..photo.len() {
            for bit in 0..8 {
                if index == 3 && matches!(bit, 0 | 1) {
                    continue;
                }
                let mut other = photo.clone();
                other[index] ^= 1 << bit;
                assert!(!same_security(&photo, &other), "byte {index}, bit {bit}");
            }
        }
        // A descriptor that is longer or shorter by one entry is no match.
        let mut longer = photo.clone();
        longer.push(0);
        assert!(!same_security(&photo, &longer));
        assert!(!same_security(&photo, &photo[..photo.len() - 1]));
    }

    /// Which events of FSEvents tell that the folder changed: its own and its entries', and
    /// whatever says that events were lost or the folder moved; never one deeper in a subfolder.
    #[test]
    fn fsevents_tell_of_the_folder_and_its_entries() {
        let folder = Path::new("/private/var/folders/x/photos");
        let concerns = |path: &str, flags| fsevent_concerns(folder, Path::new(path), flags);
        // kFSEventStreamEventFlagItemModified | ItemIsFile, ItemCreated | ItemIsDir, ItemRenamed.
        let (modified, made_folder, renamed) = (0x1000 | 0x10000, 0x100 | 0x20000, 0x800);
        for flags in [0, modified, made_folder, renamed] {
            assert!(concerns("/private/var/folders/x/photos", flags));
            assert!(concerns("/private/var/folders/x/photos/", flags));
            assert!(concerns("/private/var/folders/x/photos/IMG_1.jpg", flags));
            assert!(concerns("/private/var/folders/x/photos/new", flags));
            assert!(concerns("/private/var/folders/x/photos/new/", flags));
            assert!(!concerns("/private/var/folders/x/photos/new/IMG_1.jpg", flags));
            assert!(!concerns("/private/var/folders/x/photos/a/b/c", flags));
            // Another spelling of the place, or another place, is looked at.
            assert!(concerns("/var/folders/x/photos/new/IMG_1.jpg", flags));
            assert!(concerns("/private/var/folders/x/photos2/IMG_1.jpg", flags));
        }
        // Lost events, the folder moved, a volume mounted or unmounted: whatever the path.
        for flags in [0x01, 0x02, 0x04, 0x20, 0x40, 0x80, 0x01 | modified] {
            assert!(concerns("/private/var/folders/x/photos/new/IMG_1.jpg", flags));
        }
    }

    /// After a write of `b` in the place of `a`: `b` has the time of the write and everything
    /// else of `a`, and no other time passes for it.
    fn has_the_time_of_the_write(a: &Path, b: &Path) {
        let Modified::Written(ns) = WRITTEN else { unreachable!() };
        assert_eq!(identity(b).unwrap().unwrap().mtime_ns, ns);
        assert_eq!(attribute_differences(a, b, WRITTEN).unwrap(), Vec::<String>::new());
        for other in [Modified::Kept, Modified::Written(ns + 100), Modified::Written(ns - 100)] {
            assert_eq!(attribute_differences(a, b, other).unwrap(), ["modification time"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn identity_tells_files_links_and_nothing_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"12345").unwrap();
        let id = identity(&file).unwrap().unwrap();
        assert!(id.regular && id.size == 5 && id.links == 1);
        std::fs::hard_link(&file, dir.path().join("b.jpg")).unwrap();
        assert_eq!(identity(&file).unwrap().unwrap().links, 2);
        std::os::unix::fs::symlink(&file, dir.path().join("link.jpg")).unwrap();
        assert!(!identity(&dir.path().join("link.jpg")).unwrap().unwrap().regular);
        assert_eq!(identity(&dir.path().join("missing.jpg")).unwrap(), None);
    }

    /// The creation time is set by path, read back at once to the nanosecond, and a link in the
    /// file's place gets it itself: what it leads to keeps its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_creation_time_is_set_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("a"), dir.path().join("link"));
        std::fs::write(&file, b"12345").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let before = std::fs::metadata(&file).unwrap().created().unwrap();
        let then = std::time::UNIX_EPOCH + std::time::Duration::new(1_000_000_001, 123_456_789);
        mac::set_created(&file, then).unwrap();
        assert_eq!(std::fs::symlink_metadata(&file).unwrap().created().unwrap(), then);
        let other = then - std::time::Duration::from_secs(86_400);
        mac::set_created(&link, other).unwrap();
        assert_eq!(std::fs::symlink_metadata(&link).unwrap().created().unwrap(), other);
        assert_eq!(std::fs::metadata(&file).unwrap().created().unwrap(), then);
        assert_ne!(before, then);
    }

    /// A creation time that the file system kept only to the second is the same, and nothing else
    /// is: macOS exFAT sets whole seconds only (its own are in hundredths).
    #[test]
    fn a_creation_time_cut_to_the_second_is_the_same() {
        use std::time::{Duration, UNIX_EPOCH};
        let at = |seconds, nanoseconds| Some(UNIX_EPOCH + Duration::new(seconds, nanoseconds));
        assert!(same_created(
            at(1_795_724_067, 540_000_000),
            at(1_795_724_067, 540_000_000)
        ));
        assert!(same_created(at(1_795_724_067, 540_000_000), at(1_795_724_067, 0)));
        assert!(same_created(None, None));
        assert!(!same_created(at(1_795_724_067, 540_000_000), at(1_795_724_066, 0)));
        assert!(!same_created(at(1_795_724_067, 540_000_000), at(1_795_724_068, 0)));
        assert!(!same_created(
            at(1_795_724_067, 540_000_000),
            at(1_795_724_067, 500_000_000)
        ));
        assert!(!same_created(at(1_795_724_067, 0), at(1_795_724_067, 540_000_000)));
        assert!(!same_created(at(1_795_724_067, 0), None));
        assert!(!same_created(None, at(1_795_724_067, 0)));
    }

    #[cfg(unix)]
    #[test]
    fn attributes_follow_the_original() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, b"original").unwrap();
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o640)).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(1_500_000_000_123_456_789);
        File::options().write(true).open(&a).unwrap().set_modified(old).unwrap();
        // Extended attributes need a file system that has them; ext4 does.
        let with_xattr =
            rustix::fs::lsetxattr(&a, "user.fasttagger.test", b"value", rustix::fs::XattrFlags::empty()).is_ok();

        std::fs::write(&b, b"prepared").unwrap();
        assert!(!attribute_differences(&a, &b, Modified::Kept).unwrap().is_empty());
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );
        let meta = std::fs::metadata(&b).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(meta.modified().unwrap(), old);
        if with_xattr {
            assert_eq!(get_xattr(&b, "user.fasttagger.test").unwrap(), b"value");
        }

        // For a write: the time of the write, and everything else as before.
        copy_attributes(&a, &b, WRITTEN).unwrap();
        has_the_time_of_the_write(&a, &b);
        let meta = std::fs::metadata(&b).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::metadata(&a).unwrap().modified().unwrap(), old);
        #[cfg(target_os = "macos")]
        assert_eq!(
            meta.created().unwrap(),
            std::fs::metadata(&a).unwrap().created().unwrap()
        );
        // And back, as a restore does it.
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(std::fs::metadata(&b).unwrap().modified().unwrap(), old);
    }

    /// Of a file's extended attributes, only those that the system manages are left out: on macOS
    /// exactly `com.apple.provenance`, elsewhere none. The quarantine flag and the others stay.
    #[cfg(unix)]
    #[test]
    fn only_the_extended_attributes_that_the_system_manages_are_left_out() {
        let listed = b"com.apple.quarantine\0com.apple.provenance\0user.fasttagger.test\0\0com.apple.lastuseddate#PS\0";
        let all = [
            "com.apple.quarantine",
            "com.apple.provenance",
            "user.fasttagger.test",
            "com.apple.lastuseddate#PS",
        ];
        assert_eq!(names_without(listed, &[]), all);
        assert_eq!(
            names_without(listed, &["com.apple.provenance"]),
            [all[0], all[2], all[3]]
        );
        // Only the whole name is left out.
        assert_eq!(
            names_without(
                b"com.apple.provenance.copy\0com.apple.provenanc\0",
                &["com.apple.provenance"]
            ),
            ["com.apple.provenance.copy", "com.apple.provenanc"]
        );
        let here: &[&str] = if cfg!(target_os = "macos") {
            &["com.apple.provenance"]
        } else {
            &[]
        };
        assert_eq!(SYSTEM_MANAGED, here);
        assert_eq!(xattr_names(listed), names_without(listed, here));
    }

    /// The attributes read through a handle are those of the file that it has open, as those read by
    /// the name are while the name leads to that file; and they stay so when a rename gives the name
    /// another file meanwhile.
    #[cfg(unix)]
    #[test]
    fn the_attributes_of_an_open_file_are_its_own_whatever_its_name_leads_to_now() {
        let dir = tempfile::tempdir().unwrap();
        let (photo, other) = (dir.path().join("photo"), dir.path().join("other"));
        std::fs::write(&photo, b"what was written").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(1_500_000_000_123_456_700);
        File::options()
            .write(true)
            .open(&photo)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let with_xattr = rustix::fs::lsetxattr(
            &photo,
            "user.fasttagger.test",
            b"value",
            rustix::fs::XattrFlags::empty(),
        )
        .is_ok();
        let by_name = attributes(&photo).unwrap();
        let open = File::open(&photo).unwrap();
        let by_handle = attributes_of_open(&open, &photo, &by_name).unwrap();
        assert_eq!(differences(&by_name, &by_handle, Modified::Kept), Vec::<String>::new());
        // The system may add attributes of its own to a new file, so the test looks for its own by name.
        assert_eq!(
            by_handle
                .extended
                .iter()
                .any(|(name, _)| name == "user.fasttagger.test"),
            with_xattr
        );

        // Another file takes the name: the handle still reads the file that it has open.
        std::fs::write(&other, b"another file").unwrap();
        copy_attributes(&photo, &other, WRITTEN).unwrap();
        std::fs::rename(&other, &photo).unwrap();
        let named_now = attributes(&photo).unwrap();
        assert!(!differences(&by_name, &named_now, Modified::Kept).is_empty());
        let still = attributes_of_open(&open, &photo, &by_name).unwrap();
        assert_eq!(differences(&by_name, &still, Modified::Kept), Vec::<String>::new());
        assert_eq!(still.mtime_ns(), by_name.mtime_ns());
    }

    /// What is asked for by name and how the answers are taken. No such file system is at hand, so the
    /// test answers; what the system here answers about its own files is asked below.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_attribute_that_is_given_out_and_not_listed_is_found_by_its_name() {
        use rustix::io::Errno;
        for wanted in UNLISTED {
            let has = |name: &str| if name == wanted { Ok(4) } else { Err(Errno::NODATA) };
            assert_eq!(unlisted_name(has), Ok(Some(wanted)));
        }
        assert_eq!(unlisted_name(|_| Err(Errno::NODATA)), Ok(None));
        assert_eq!(unlisted_name(|_| Err(Errno::OPNOTSUPP)), Ok(None));
        // An answer that says neither is no answer.
        for other in [Errno::PERM, Errno::ACCESS, Errno::IO] {
            assert_eq!(unlisted_name(|_| Err(other)), Err(other));
        }
    }

    /// A file system that is one of this computer's own has nothing that is not listed, and the
    /// question leaves the file as it was.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_here_has_nothing_that_is_not_listed() {
        use std::os::unix::fs::PermissionsExt;
        let mut dirs = vec![tempfile::tempdir().unwrap()];
        // In memory too, where this machine has that.
        dirs.extend(tempfile::tempdir_in("/dev/shm").ok());
        for dir in &dirs {
            let file = dir.path().join("new");
            for mode in [0o644, 0o600, 0o640, 0o444] {
                std::fs::write(&file, b"new").unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
                assert_eq!(unlisted_attribute(&file).unwrap(), None, "{mode:o}");
                assert_eq!(dos_flags(&file).unwrap(), None, "{mode:o}");
                let after = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
                assert_eq!(after, mode, "the permissions are the same afterwards");
            }
        }
    }

    /// The DOS flags of a photo, where the file system has them (FAT, exFAT): the run is told a
    /// folder there in FASTTAGGER_TEST_PHOTOS_IN.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_gets_the_dos_flags_of_the_photo() {
        let told = std::env::var_os("FASTTAGGER_TEST_PHOTOS_IN").filter(|folder| !folder.is_empty());
        let dir = match &told {
            Some(folder) => tempfile::tempdir_in(folder).unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let set = |file: &Path, flags: u32| dos::set_flags(&open_itself(file).unwrap(), flags).unwrap();
        std::fs::write(&a, b"original").unwrap();
        std::fs::write(&b, b"prepared").unwrap();
        if dos_flags(&a).unwrap().is_none() {
            eprintln!("FSOPS NOT_RUN: the DOS flags of a file (this file system does not give them out)");
            return;
        }
        // Nothing but the flags is there that a folder there would be refused for.
        assert_eq!(unlisted_attribute(&a).unwrap(), None);
        set(&a, dos::HIDDEN | dos::ARCHIVE);
        for modified in [Modified::Kept, WRITTEN] {
            set(&b, dos::ARCHIVE);
            let differences = attribute_differences(&a, &b, modified).unwrap();
            assert!(differences.contains(&"DOS flags".to_string()), "{differences:?}");
            copy_attributes(&a, &b, modified).unwrap();
            assert_eq!(dos_flags(&b).unwrap().map(dos::kept), Some(dos::HIDDEN));
            let differences = attribute_differences(&a, &b, modified).unwrap();
            // A write's time may be stored coarsely, and is then another one than was asked for.
            let coarse = differences.iter().all(|what| what == "modification time");
            assert!(
                coarse && (differences.is_empty() || modified == WRITTEN),
                "{differences:?}"
            );
        }
        // The archive flag is neither carried over nor compared: it says that a file has changed.
        set(&a, dos::HIDDEN);
        assert_eq!(dos_flags(&b).unwrap().unwrap() & dos::ARCHIVE, dos::ARCHIVE);
        // And the flags are taken back when the original has none.
        set(&a, 0);
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(dos_flags(&b).unwrap().map(dos::kept), Some(0));
        // A flag that this user may not set ("system", on exFAT without administrator rights) is
        // an error, never dropped. The run is told a file that another system gave such flags.
        if let Some(special) = std::env::var_os("FASTTAGGER_TEST_DOS_SYSTEM_FILE").filter(|file| !file.is_empty()) {
            let special = PathBuf::from(special);
            let wanted = dos_flags(&special).unwrap().map(dos::kept);
            assert_eq!(wanted, Some(0x06), "hidden and system, as it was told");
            let done = copy_attributes(&special, &b, Modified::Kept);
            let has = dos_flags(&b).unwrap().map(dos::kept);
            eprintln!("FSOPS hidden and system: {done:?}");
            assert_eq!(done.is_ok(), has == wanted);
            if done.is_ok() {
                assert!(attribute_differences(&special, &b, Modified::Kept).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn a_copy_is_new_flushed_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, vec![7u8; 200_000]).unwrap();
        let (sha, length) = copy_new_flushed(&a, &b).unwrap();
        assert_eq!((sha, length), sha256_file(&a).unwrap());
        // An existing target is never overwritten.
        let e = copy_new_flushed(&a, &b).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert_eq!(std::fs::read(&b).unwrap().len(), 200_000);
        // What was flushed through one handle can be flushed again by its path, and so can its folder.
        flush_path(&b).unwrap();
        assert!(sync_dir(dir.path()));

        // A copy of bytes that were read already: written, flushed and read back by one handle,
        // never over a file that is there.
        let c = dir.path().join("c");
        let bytes = std::fs::read(&a).unwrap();
        assert_eq!(write_new_flushed(&c, &bytes).unwrap(), sha256_file(&a).unwrap());
        assert_eq!(write_new_flushed(&c, b"other").unwrap_err().kind, ErrorKind::Io);
        assert_eq!(std::fs::read(&c).unwrap(), bytes);
    }

    /// The handle that flushed a file reads it from its start, all of it: the reading
    /// that a transaction verifies is of what was flushed.
    #[test]
    fn a_flushed_file_is_read_whole_through_the_handle_that_flushed_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prepared");
        let bytes: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&file, &bytes).unwrap();
        let mut flushed = open_flushed(&file).unwrap();
        let mut read = Vec::new();
        flushed.read_to_end(&mut read).unwrap();
        assert_eq!(read, bytes);
        assert!(open_flushed(&dir.path().join("missing")).is_err());
    }

    /// The lock that lists the photo's folder: it holds the folder, keys the photo as
    /// `lock_key` does, spells the name as the folder lists it, and lists the folder again through
    /// the folder that it holds, with what came in meanwhile.
    #[cfg(unix)]
    #[test]
    fn a_lock_that_lists_the_folder_keys_and_spells_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let locks = dir.path().join("locks");
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::os::unix::fs::symlink(&photos, dir.path().join("alias")).unwrap();
        let photo = photos.join("a.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        let through_link = dir.path().join("alias").join("a.jpg");

        let held = lock_writer_listed(&locks, &through_link).unwrap().unwrap();
        let folder = identity(&photos).unwrap().unwrap();
        assert_eq!(held.folder(), (folder.volume, folder.file));
        assert_eq!(held.spelled(), through_link.as_path());
        assert_eq!(held.listed().unwrap(), [std::ffi::OsString::from("a.jpg")]);
        assert_eq!(spelled_listed(&photo, held.listed().unwrap()).unwrap(), photo);
        // One key with the lock that does not list: a second writer waits, whichever way it comes.
        assert!(lock_writer(&locks, &photo).unwrap().is_none());
        assert!(lock_writer_listed(&locks, &photo).unwrap().is_none());
        let lock_files: Vec<_> = std::fs::read_dir(&locks)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            lock_files,
            [std::ffi::OsString::from(format!("{}.lock", lock_key(&photo).unwrap()))]
        );

        std::fs::write(photos.join("a.xmp"), b"sidecar").unwrap();
        let mut again = held.list_again().unwrap();
        again.sort();
        assert_eq!(again, ["a.jpg", "a.xmp"].map(std::ffi::OsString::from));
        assert_eq!(held.list_again().unwrap().len(), 2, "each listing is whole");
        assert!(matches!(held.sync_folder(), Some(Ok(()))));
    }

    /// A flush that answers by the handle it is asked through: through a handle that may only read
    /// it gives `through_read_only` (EACCES as on an SMB share on macOS 26; `None`: it says that
    /// it flushed and did nothing, as Linux cifs does), through one that may write
    /// it flushes, or gives `through_writable` where that is a refusal. `handles` gets, for each
    /// call, whether its handle may write.
    #[cfg(unix)]
    fn flush_by_handle<'a>(
        through_read_only: Option<rustix::io::Errno>,
        through_writable: Option<rustix::io::Errno>,
        handles: &'a std::cell::RefCell<Vec<bool>>,
    ) -> impl Fn(&File) -> std::io::Result<()> + 'a {
        move |file| {
            use rustix::fs::OFlags;
            let writable = rustix::fs::fcntl_getfl(file)?.intersects(OFlags::WRONLY | OFlags::RDWR);
            handles.borrow_mut().push(writable);
            match (writable, through_read_only, through_writable) {
                (true, _, Some(refusal)) | (false, Some(refusal), _) => Err(refusal.into()),
                (true, _, None) => flush(file),
                (false, None, _) => Ok(()),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_is_flushed_through_a_handle_that_may_write_and_left_as_it_was() {
        use rustix::io::Errno;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prepared");
        std::fs::write(&file, b"the new version").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = identity(&file).unwrap().unwrap();
        let handles = std::cell::RefCell::new(Vec::new());

        // A file system that refuses the flush through a handle that may only read, and one that
        // says it flushed through it without doing so: both are asked through one that may write,
        // once.
        for through_read_only in [Some(Errno::ACCESS), None] {
            handles.borrow_mut().clear();
            flush_path_by(&file, &flush_by_handle(through_read_only, None, &handles)).unwrap();
            assert_eq!(*handles.borrow(), [true], "one handle, and it may write");
            assert_eq!(std::fs::read(&file).unwrap(), b"the new version");
            assert_eq!(
                identity(&file).unwrap().unwrap(),
                before,
                "opening it for writing changed nothing"
            );
        }

        // A refusal through the handle that may write is the file system's answer, and is not asked
        // again through another.
        handles.borrow_mut().clear();
        let enotsup = flush_by_handle(None, Some(Errno::OPNOTSUPP), &handles);
        let e = flush_path_by(&file, &enotsup).unwrap_err();
        assert_eq!(*handles.borrow(), [true]);
        assert!(
            e.message.starts_with("flushing the file to the disk: "),
            "{}",
            e.message
        );
        assert!(e.message.contains(&std::io::Error::from(Errno::OPNOTSUPP).to_string()));

        // A file that may not be opened for writing is asked through a handle that may only read, and
        // what that says stands (root may open it for writing).
        if !rustix::process::geteuid().is_root() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
            handles.borrow_mut().clear();
            let e = flush_path_by(&file, &flush_by_handle(Some(Errno::ACCESS), None, &handles)).unwrap_err();
            assert_eq!(*handles.borrow(), [false], "no handle that may write was opened");
            assert!(e.message.contains("Permission denied"), "{}", e.message);
            handles.borrow_mut().clear();
            flush_path_by(&file, &flush_by_handle(None, None, &handles)).unwrap();
            assert_eq!(*handles.borrow(), [false]);
            assert_eq!(std::fs::read(&file).unwrap(), b"the new version");
        }
    }

    #[test]
    fn only_a_system_that_does_not_have_the_rename_is_unsupported() {
        use std::io::Error as IoError;
        // What a NAS over SMB and exFAT on macOS answer (ENOTSUP), and the other ways to say it.
        #[cfg(unix)]
        let (said, other): (Vec<i32>, Vec<i32>) = {
            use rustix::io::Errno;
            let mut said = vec![Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS];
            let mut other = vec![Errno::EXIST, Errno::XDEV, Errno::ACCESS, Errno::NOENT, Errno::IO];
            if cfg!(target_os = "linux") {
                said.push(Errno::INVAL);
            } else {
                other.push(Errno::INVAL);
            }
            let raw = |all: Vec<Errno>| all.into_iter().map(Errno::raw_os_error).collect();
            (raw(said), raw(other))
        };
        #[cfg(windows)]
        let (said, other): (Vec<i32>, Vec<i32>) = (vec![50, 120], vec![5, 17, 80, 183]);
        for code in said {
            assert!(unsupported(&IoError::from_raw_os_error(code)), "{code}");
        }
        for code in other {
            assert!(!unsupported(&IoError::from_raw_os_error(code)), "{code}");
        }
        assert!(!unsupported(&IoError::other("no number")));

        // And a publish that fails for another reason is no such answer.
        let dir = tempfile::tempdir().unwrap();
        let (new, taken) = (dir.path().join("new"), dir.path().join("taken"));
        std::fs::write(&new, b"new").unwrap();
        std::fs::write(&taken, b"taken").unwrap();
        assert_eq!(publish_new(&new, &taken).unwrap_err().kind, ErrorKind::Io);
        assert_eq!(
            publish_new(&dir.path().join("gone"), &new).unwrap_err().kind,
            ErrorKind::Io
        );
    }

    #[test]
    fn publishing_never_overwrites_and_replacing_always_does() {
        let dir = tempfile::tempdir().unwrap();
        let (new, taken, free, aside) = (
            dir.path().join("new"),
            dir.path().join("taken"),
            dir.path().join("free"),
            dir.path().join("taken.aside"),
        );
        std::fs::write(&new, b"new").unwrap();
        std::fs::write(&taken, b"taken").unwrap();
        assert!(publish_new(&new, &taken).is_err());
        assert_eq!(std::fs::read(&taken).unwrap(), b"taken");
        assert!(new.exists(), "a refused publish leaves the prepared file where it was");
        publish_new(&new, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"new");
        assert!(!new.exists());
        replace(&free, &taken, Some(&aside)).unwrap();
        assert_eq!(std::fs::read(&taken).unwrap(), b"new");
        assert!(!free.exists());
        // Where the replace keeps what it replaced, that is the old file under the given name.
        assert_eq!(aside.exists(), REPLACE_KEEPS_REPLACED);
        if REPLACE_KEEPS_REPLACED {
            assert_eq!(std::fs::read(&aside).unwrap(), b"taken");
        }
    }

    #[cfg(unix)]
    #[test]
    fn one_writer_per_destination_whatever_the_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let locks = dir.path().join("locks");
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        std::os::unix::fs::symlink(&photos, dir.path().join("alias")).unwrap();
        let direct = photos.join("a.jpg");
        let through_link = dir.path().join("alias").join("a.jpg");
        let with_dots = photos.join("..").join("photos").join("a.jpg");
        assert_eq!(lock_key(&direct).unwrap(), lock_key(&through_link).unwrap());
        assert_eq!(lock_key(&direct).unwrap(), lock_key(&with_dots).unwrap());
        assert_ne!(lock_key(&direct).unwrap(), lock_key(&photos.join("b.jpg")).unwrap());
        // A mount may ignore case on any platform, and a missing photo has only the spelling it
        // is asked for with. (Here the two would be two photos, which then wait for each other.)
        assert_eq!(
            lock_key(&photos.join("Missing.JPG")).unwrap(),
            lock_key(&photos.join("missing.jpg")).unwrap()
        );
        one_key_however_an_accent_is_written(&photos);

        let held = lock_writer(&locks, &direct).unwrap().unwrap();
        assert!(
            lock_writer(&locks, &through_link).unwrap().is_none(),
            "a second writer must wait"
        );
        assert!(
            lock_writer(&locks, &photos.join("b.jpg")).unwrap().is_some(),
            "another photo is free"
        );
        drop(held);
        assert!(lock_writer(&locks, &through_link).unwrap().is_some());
        // The lock does not depend on the photo existing or on which file is at the path.
        assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 2);
    }

    /// APFS takes a letter with its accent in one and the letter followed by the accent for one
    /// name. Both give one key, to a photo that is missing and to one that is there; and
    /// where the file system takes both for the one photo, both have the spelling that its folder
    /// lists. Elsewhere they are two photos, which then wait for each other.
    fn one_key_however_an_accent_is_written(photos: &Path) {
        let composed = photos.join("Caf\u{e9}.jpg");
        let decomposed = photos.join("Cafe\u{301}.jpg");
        assert_eq!(lock_key(&composed).unwrap(), lock_key(&decomposed).unwrap(), "missing");
        assert_eq!(
            lock_key(&photos.join("CAF\u{c9}.JPG")).unwrap(),
            lock_key(&photos.join("cafe\u{301}.jpg")).unwrap(),
            "missing, in the other case"
        );
        std::fs::write(&composed, b"photo").unwrap();
        let key = lock_key(&composed).unwrap();
        assert_eq!(lock_key(&decomposed).unwrap(), key, "there");
        assert_ne!(lock_key(&photos.join("Cafe.jpg")).unwrap(), key, "another name");
        let one_file = identity(&decomposed)
            .unwrap()
            .zip(identity(&composed).unwrap())
            .is_some_and(|(a, b)| (a.volume, a.file) == (b.volume, b.file));
        if one_file {
            let listed: Vec<_> = std::fs::read_dir(photos)
                .unwrap()
                .map(|entry| photos.join(entry.unwrap().file_name()))
                .filter(|entry| {
                    identity(entry)
                        .unwrap()
                        .is_some_and(|of| of.file == identity(&composed).unwrap().unwrap().file)
                })
                .collect();
            assert_eq!(listed.len(), 1, "{listed:?}");
            assert_eq!(spelled(&decomposed).unwrap(), listed[0]);
            assert_eq!(spelled(&composed).unwrap(), listed[0]);
        }
        std::fs::remove_file(&composed).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn a_photo_has_the_spelling_that_its_folder_lists() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        assert_eq!(spelled(&photo).unwrap(), photo);
        // Names that may have another spelling, and two photos whose names differ in case only:
        // the folder is listed, and lists them as they are. (A file system that ignores case has
        // one file under the last two.)
        for name in ["Ölbild.jpg", "LONGNA~1.JPG", "1234", "b.jpg", "B.JPG"] {
            let photo = dir.path().join(name);
            let known = photo.exists();
            std::fs::write(&photo, b"photo").unwrap();
            if !known {
                assert_eq!(spelled(&photo).unwrap(), photo);
            }
        }
        // The longest name there can be: with a dot behind it, it is no name that can be asked for.
        let longest = dir.path().join(format!("{}.jpg", "n".repeat(251)));
        std::fs::write(&longest, b"photo").unwrap();
        assert_eq!(spelled(&longest).unwrap(), longest);

        // A photo that is not there has the spelling it is asked for with.
        let missing = dir.path().join("C.JPG");
        assert_eq!(spelled(&missing).unwrap(), missing);

        // Where the file system takes a name that the folder does not list, the file's identity
        // tells which of the listed files it is, and if it does not, the spelling is not known.
        let found = identity(&photo).unwrap().unwrap();
        let other = FileIdentity {
            file: found.file.wrapping_add(1),
            ..found.clone()
        };
        let (a, b) = (PathBuf::from("A.jpg"), PathBuf::from("b.jpg"));
        let listed = vec![(b.clone(), other.clone()), (a.clone(), found.clone())];
        assert_eq!(only_spelling(&found, listed), Some(a.clone()));
        assert_eq!(only_spelling(&found, vec![(b.clone(), other)]), None);
        assert_eq!(
            only_spelling(&found, vec![(a, found.clone()), (b, found.clone())]),
            None
        );
    }

    /// A real case of it: Linux takes the number of a thread as a name in /proc, and does not list it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_taken_and_not_listed_has_no_spelling_and_no_lock() {
        let thread = std::fs::read_link("/proc/thread-self").unwrap();
        let number = thread.file_name().unwrap().to_owned();
        if number.to_string_lossy() == std::process::id().to_string() {
            return; // The main thread has the number of the process, and that one is listed.
        }
        let unlisted = Path::new("/proc").join(number);
        assert!(identity(&unlisted).unwrap().is_some());
        assert!(spelled(&unlisted).is_err());
        assert!(
            lock_key(&unlisted).is_err(),
            "no key that another spelling may not give"
        );
    }

    /// A photo keeps its name only if the system knows it by the name that its folder lists. Where
    /// that name cannot be told, there is no write. (The other spelling needs exFAT: recovery.rs.)
    #[cfg(target_os = "linux")]
    #[test]
    fn a_photo_is_held_by_a_name_that_its_folder_lists() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        assert!(hold_name(&photo).unwrap().0.is_some());
        // Through a link to its folder it has the same name.
        std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
        assert!(hold_name(&dir.path().join("link/a.jpg")).unwrap().0.is_some());
        assert!(hold_name(&dir.path().join("b.jpg")).is_err(), "nothing is there");

        let thread = std::fs::read_link("/proc/thread-self").unwrap();
        let number = thread.file_name().unwrap().to_owned();
        if number.to_string_lossy() == std::process::id().to_string() {
            return; // The main thread has the number of the process, and that one is listed.
        }
        assert!(hold_name(&Path::new("/proc").join(&number)).is_err());
    }

    #[test]
    fn the_system_says_whether_a_folder_is_of_this_computer_alone() {
        let dir = tempfile::tempdir().unwrap();
        let own = filesystem(dir.path()).unwrap();
        assert!(!own.kind.is_empty());
        assert_eq!(own.shared, None, "{own:?}");
        assert!(own.permissions, "{own:?}");
        assert!(free_bytes(dir.path()).unwrap() > 0);
        // A place of which Linux does not say it: not a disk, and none of the few known kinds. The
        // writer lock is for the programs of this computer, and they have one there too.
        #[cfg(target_os = "linux")]
        {
            let unknown = filesystem(Path::new("/proc")).unwrap();
            let why = unknown.shared.expect("a reason");
            assert!(why.contains("does not say"), "{why}");
            let locks = dir.path().join("locks");
            let held = lock_writer(&locks, Path::new("/proc/version")).unwrap();
            assert!(held.is_some());
            let by_another_way = Path::new("/proc/../proc/version");
            assert!(lock_writer(&locks, by_another_way).unwrap().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_others_can_enter_is_not_protected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("own");
        crate::store::create_private_dir(&own).unwrap();
        assert_eq!(unprotected(&own).unwrap(), None);
        for mode in [0o755, 0o750, 0o701, 0o777] {
            std::fs::set_permissions(&own, std::fs::Permissions::from_mode(mode)).unwrap();
            let why = unprotected(&own).unwrap().expect("a reason");
            assert!(why.contains("cannot be protected"), "{mode:o}: {why}");
        }
        // Neither is a link to another place, whatever that place is like.
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&own, dir.path().join("link")).unwrap();
        assert!(unprotected(&dir.path().join("link")).unwrap().is_some());
        assert!(unprotected(&dir.path().join("missing")).is_err());
    }

    /// Where the file system has no permissions, a copy of a photo must be open to nobody who may
    /// not read the photo (SPEC.md §14.1).
    #[cfg(unix)]
    #[test]
    fn the_readers_of_a_copy_are_compared_with_those_of_the_photo() {
        let file = |mode: u32, uid: u32, gid: u32| Readers {
            open: mode & 0o044,
            of: (uid, gid),
        };
        // (the copy, the photo, whether the copy has a reader more)
        let cases = [
            (file(0o644, 1, 1), file(0o644, 1, 1), false),
            (file(0o600, 1, 1), file(0o644, 1, 1), false),
            (file(0o755, 1, 1), file(0o666, 1, 1), false),
            (file(0o644, 1, 1), file(0o640, 1, 1), true),
            (file(0o640, 1, 1), file(0o600, 1, 1), true),
            (file(0o604, 1, 1), file(0o640, 1, 1), true),
            // Another owner or group: the bits are about other people.
            (file(0o640, 1, 2), file(0o640, 1, 1), true),
            (file(0o640, 2, 1), file(0o640, 1, 1), true),
            (file(0o644, 2, 2), file(0o644, 1, 1), false),
            (file(0o640, 2, 2), file(0o604, 1, 1), true),
            (file(0o600, 2, 2), file(0o600, 1, 1), false),
        ];
        for (copy, photo, more) in cases {
            assert_eq!(copy.more_than(&photo), more, "{copy:?} and {photo:?}");
        }
        // As a file has them.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (photo, copy) = (dir.path().join("photo"), dir.path().join("copy"));
        for (file, mode) in [(&photo, 0o640), (&copy, 0o644)] {
            std::fs::write(file, b"").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let (photo, copy) = (readers(&photo).unwrap(), readers(&copy).unwrap());
        assert!(copy.more_than(&photo) && !photo.more_than(&copy));
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_of_an_encrypted_photo_has_a_reader_more_unless_it_is_encrypted_too() {
        let (encrypted, plain) = (Readers { encrypted: true }, Readers { encrypted: false });
        assert!(plain.more_than(&encrypted) && !encrypted.more_than(&plain));
        assert!(!plain.more_than(&plain) && !encrypted.more_than(&encrypted));
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo");
        std::fs::write(&photo, b"").unwrap();
        assert_eq!(readers(&photo).unwrap(), plain);
        assert!(readers(&dir.path().join("missing")).is_err());
    }

    /// Runs a Windows tool on a file and expects it to succeed. The tools are the four that are
    /// named here: nothing is started under a name that comes from somewhere else.
    #[cfg(windows)]
    fn tool(program: &str, before: &[&str], file: &Path, after: &[&str]) {
        let mut command = match program {
            "attrib" => std::process::Command::new("attrib"),
            "icacls" => std::process::Command::new("icacls"),
            "compact" => std::process::Command::new("compact"),
            "cmd" => std::process::Command::new("cmd"),
            other => unreachable!("{other} is not a tool of these tests"),
        };
        let done = command.args(before).arg(file).args(after).output().unwrap();
        assert!(
            done.status.success(),
            "{program} {before:?} {after:?}: {}",
            String::from_utf8_lossy(&done.stderr)
        );
    }

    #[cfg(windows)]
    fn attributes_of(path: &Path) -> u32 {
        win::information(&open_to_ask(path, false).unwrap()).unwrap().attributes
    }

    #[cfg(windows)]
    #[test]
    fn identity_tells_files_links_and_nothing_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jpg");
        std::fs::write(&file, b"12345").unwrap();
        let id = identity(&file).unwrap().unwrap();
        assert!(id.regular && id.size == 5 && id.links == 1 && id.file != 0);
        assert!(!write_protected(&id));
        assert_eq!(identity(&dir.path().join("missing.jpg")).unwrap(), None);
        assert_eq!(identity(&dir.path().join("no folder").join("a.jpg")).unwrap(), None);
        // The identity is of the file, whatever the spelling; another file has another one.
        assert_eq!(identity(&dir.path().join("A.JPG")).unwrap().unwrap(), id);
        std::fs::write(dir.path().join("other.jpg"), b"12345").unwrap();
        assert_ne!(identity(&dir.path().join("other.jpg")).unwrap().unwrap().file, id.file);
        // Reading changes nothing of it, and neither does the archive flag that Windows manages.
        std::fs::read(&file).unwrap();
        tool("attrib", &["-A"], &file, &[]);
        assert_eq!(identity(&file).unwrap().unwrap(), id);

        std::fs::hard_link(&file, dir.path().join("b.jpg")).unwrap();
        assert_eq!(identity(&file).unwrap().unwrap().links, 2);
        // A folder, a junction to it, and (where this account may make one) a link to the file.
        assert!(!identity(dir.path()).unwrap().unwrap().regular);
        let junction = dir.path().join("junction");
        tool(
            "cmd",
            &["/c", "mklink", "/J"],
            &junction,
            &[dir.path().to_str().unwrap()],
        );
        assert!(!identity(&junction).unwrap().unwrap().regular);
        let link = dir.path().join("link.jpg");
        if std::os::windows::fs::symlink_file(&file, &link).is_ok() {
            assert!(!identity(&link).unwrap().unwrap().regular);
            assert_eq!(spelled(&link).unwrap(), link, "a link's name is not resolved");
        }
        // A file with the marks of a synchronisation program is not a plain file, and a
        // write-protected one says so.
        for (flag, plain) in [("+P", false), ("+U", false), ("+O", false), ("+H", true), ("+R", true)] {
            let marked = dir.path().join(format!("marked{flag}.jpg"));
            std::fs::write(&marked, b"m").unwrap();
            tool("attrib", &[flag], &marked, &[]);
            let found = identity(&marked).unwrap().unwrap();
            assert_eq!(found.regular, plain, "{flag}");
            assert_eq!(write_protected(&found), flag == "+R", "{flag}");
            tool("attrib", &["-R"], &marked, &[]);
        }
    }

    #[cfg(windows)]
    #[test]
    fn attributes_follow_the_original() {
        use std::os::windows::fs::FileTimesExt;
        use windows_sys::Win32::Storage::FileSystem as fs;
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.jpg"), dir.path().join("sub").join("b.jpg"));
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(&a, b"original").unwrap();
        std::fs::write(&b, b"prepared").unwrap();
        // The original: a mark of where it came from and another stream, a permission of its
        // own, old times, hidden and not indexed, and without the archive flag.
        std::fs::write(stream(&a, "Zone.Identifier"), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        std::fs::write(stream(&a, "second"), vec![9u8; 70_000]).unwrap();
        tool("icacls", &[], &a, &["/grant", "*S-1-1-0:(R)"]);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_000_000_000, 123_456_700);
        let older = old - std::time::Duration::from_secs(86_400);
        let times = std::fs::FileTimes::new()
            .set_created(older)
            .set_accessed(old)
            .set_modified(old);
        File::options().write(true).open(&a).unwrap().set_times(times).unwrap();
        win::set_attributes(&a, fs::FILE_ATTRIBUTE_HIDDEN | fs::FILE_ATTRIBUTE_NOT_CONTENT_INDEXED).unwrap();

        let before = attribute_differences(&a, &b, Modified::Kept).unwrap();
        for what in [
            "attribute flags",
            "creation time",
            "modification time",
            "permissions",
            "named streams",
        ] {
            assert!(before.iter().any(|found| found == what), "{what}: {before:?}");
        }
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );
        // Each of them, looked at on its own.
        let meta = std::fs::metadata(&b).unwrap();
        assert_eq!((meta.created().unwrap(), meta.modified().unwrap()), (older, old));
        assert_eq!(
            attributes_of(&b) & !fs::FILE_ATTRIBUTE_ARCHIVE,
            fs::FILE_ATTRIBUTE_HIDDEN | fs::FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        );
        assert_eq!(
            std::fs::read(stream(&b, "Zone.Identifier")).unwrap(),
            b"[ZoneTransfer]\r\nZoneId=3\r\n"
        );
        assert_eq!(std::fs::read(stream(&b, "second")).unwrap(), vec![9u8; 70_000]);
        let part = |path: &Path, index: usize| win::security(path, SECURITY_PARTS[index].0).unwrap();
        assert_eq!(part(&b, 2), part(&a, 2), "the access control list, byte for byte");
        assert_eq!(
            std::fs::read(&b).unwrap(),
            b"prepared",
            "the content is not an attribute"
        );
        // A second time changes nothing and fails at nothing.
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );

        // For a write: the time of the write, and everything else as before.
        copy_attributes(&a, &b, WRITTEN).unwrap();
        has_the_time_of_the_write(&a, &b);
        let meta = std::fs::metadata(&b).unwrap();
        assert_eq!(meta.created().unwrap(), older);
        assert_eq!(std::fs::metadata(&a).unwrap().modified().unwrap(), old);
        // And back, as a restore does it.
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(std::fs::metadata(&b).unwrap().modified().unwrap(), old);

        // A list that takes nothing from its folder is carried over as such.
        tool("icacls", &[], &a, &["/inheritance:d"]);
        assert_eq!(attribute_differences(&a, &b, Modified::Kept).unwrap(), ["permissions"]);
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );

        // What the other file has beyond the original is found, not removed.
        std::fs::write(stream(&b, "extra"), b"x").unwrap();
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            ["named streams"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_photo_has_its_own_access_list_again_after_a_replace() {
        /// The entries of the access control list in a descriptor that `win::security` returned:
        /// where each starts, and the identifier it is for. (The descriptor holds the list's
        /// offset at byte 16. The list starts with 8 bytes, the number of its entries at byte 4.
        /// An entry is its type, its flags, its length in two bytes, the rights in four bytes,
        /// and the identifier.)
        fn entries(descriptor: &[u8]) -> Vec<(usize, Vec<u8>)> {
            let word = |at: usize| usize::from(u16::from_le_bytes([descriptor[at], descriptor[at + 1]]));
            let list = word(16);
            let mut at = list + 8;
            let mut found = Vec::new();
            for _ in 0..word(list + 4) {
                let length = word(at + 2);
                found.push((at, descriptor[at + 8..at + length].to_vec()));
                at += length;
            }
            found
        }
        let part = windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let dir = tempfile::tempdir().unwrap();
        // A folder whose list is of the old kind: without the mark "inherited automatically"
        // (0x0400 of the control word in bytes 2 and 3) and with no entry marked as inherited
        // (0x10 of its flags). New files in it get its entries without a mark either. The
        // profile folders of the test machine are like that.
        let mut old_kind = win::security(dir.path(), part).unwrap();
        old_kind[3] &= !0x04;
        for (at, _) in entries(&old_kind) {
            old_kind[at + 1] &= !0x10;
        }
        win::set_security(dir.path(), part, &old_kind).unwrap();

        let mut merged = Vec::new();
        for case in [
            "handed down, old kind",
            "its own, old kind",
            "one more entry",
            "handed down no longer",
        ] {
            let folder = dir.path().join(case);
            let staging = folder.join(".fasttagger").join("staging").join("t");
            let originals = folder.join(".fasttagger").join("originals").join("b");
            std::fs::create_dir_all(&staging).unwrap();
            std::fs::create_dir_all(&originals).unwrap();
            let (photo, prepared) = (folder.join("a.jpg"), staging.join("prepared.jpg"));
            let (aside, retained) = (folder.join("a.jpg.aside"), originals.join("id.jpg"));
            std::fs::write(&photo, b"original").unwrap();
            std::fs::write(&prepared, b"prepared").unwrap();
            let handed_down = win::security(&photo, part).unwrap();
            assert_eq!(handed_down[3] & 0x04, 0, "{case}: the folder's list is of the old kind");
            match case {
                "its own, old kind" => {
                    // The system's entry (S-1-5-18) with other rights than the folder hands down:
                    // reading instead of everything, or the other way round.
                    let system = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
                    let Some((at, _)) = entries(&handed_down).into_iter().find(|(_, who)| who == &system) else {
                        println!("{case}: not run, the folder hands down no entry for the system");
                        continue;
                    };
                    let (read, everything) = (0x0012_00a9_u32.to_le_bytes(), 0x001f_01ff_u32.to_le_bytes());
                    let rights = if handed_down[at + 4..at + 8] == read {
                        everything
                    } else {
                        read
                    };
                    let mut own = handed_down.clone();
                    own[at + 4..at + 8].copy_from_slice(&rights);
                    win::set_security(&photo, part, &own).unwrap();
                    assert_eq!(win::security(&photo, part).unwrap(), own);
                }
                "one more entry" => tool("icacls", &[], &photo, &["/grant", "*S-1-1-0:(R)"]),
                "handed down no longer" => tool("icacls", &[], &photo, &["/inheritance:d"]),
                _ => {}
            }
            let list = win::security(&photo, part).unwrap();
            copy_new_flushed(&photo, &retained).unwrap();
            copy_attributes(&photo, &retained, Modified::Kept).unwrap();
            copy_attributes(&photo, &prepared, WRITTEN).unwrap();
            assert_eq!(
                attribute_differences(&photo, &prepared, WRITTEN).unwrap(),
                Vec::<String>::new(),
                "{case}"
            );

            replace(&prepared, &photo, Some(&aside)).unwrap();
            // The replace may have made another list of it, and nothing else.
            let differences = attribute_differences(&retained, &photo, WRITTEN).unwrap();
            assert!(
                differences.iter().all(|name| name == "permissions"),
                "{case}: {differences:?}"
            );
            merged.push((case, !differences.is_empty()));

            after_replace(&retained, &photo).unwrap();
            assert_eq!(win::security(&photo, part).unwrap(), list, "{case}");
            assert_eq!(
                attribute_differences(&retained, &photo, WRITTEN).unwrap(),
                Vec::<String>::new(),
                "{case}"
            );
            assert_eq!(
                attribute_differences(&aside, &photo, WRITTEN).unwrap(),
                Vec::<String>::new(),
                "{case}"
            );
            // The two that keep the original keep its time too.
            assert_eq!(
                attribute_differences(&aside, &retained, Modified::Kept).unwrap(),
                Vec::<String>::new(),
                "{case}"
            );
            assert_eq!(std::fs::read(&photo).unwrap(), b"prepared", "{case}");
            assert_eq!(std::fs::read(&aside).unwrap(), b"original", "{case}");
        }
        // For the record of the run: which lists this machine's `ReplaceFileW` changed.
        println!("ReplaceFileW changed the access control list: {merged:?}");
    }

    #[cfg(windows)]
    #[test]
    fn what_cannot_be_carried_over_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.jpg"), dir.path().join("b.jpg"));
        std::fs::write(&a, b"original").unwrap();
        std::fs::write(&b, b"prepared").unwrap();
        copy_attributes(&a, &b, Modified::Kept).unwrap();
        assert_eq!(
            attribute_differences(&a, &b, Modified::Kept).unwrap(),
            Vec::<String>::new()
        );
        // An extended attribute: `ReplaceFileW` drops it (observed), and FastTagger cannot write one.
        let file = File::options().write(true).open(&a).unwrap();
        win::set_extended_attribute(&file, "FASTTAGGER.TEST", b"value").unwrap();
        drop(file);
        assert!(win::extended_attribute_bytes(&open_to_ask(&a, false).unwrap()).unwrap() > 0);
        let differences = attribute_differences(&a, &b, Modified::Kept).unwrap();
        assert!(
            differences.iter().any(|name| name == "extended attributes"),
            "{differences:?}"
        );
        let e = copy_attributes(&a, &b, Modified::Kept).unwrap_err();
        assert!(e.message.contains("extended attributes"), "{}", e.message);

        // A file that is compressed on its own, in a folder that is not: no flag makes another
        // file compressed.
        let (c, d) = (dir.path().join("c.jpg"), dir.path().join("d.jpg"));
        std::fs::write(&c, vec![0u8; 100_000]).unwrap();
        std::fs::write(&d, b"prepared").unwrap();
        tool("compact", &["/c"], &c, &[]);
        let e = copy_attributes(&c, &d, Modified::Kept).unwrap_err();
        assert!(e.message.contains("stored in another way"), "{}", e.message);
        assert_eq!(std::fs::read(&d).unwrap(), b"prepared");

        // An owner that this account may not name: the system itself. (Its descriptor: revision
        // 1, self-relative, the owner at offset 20, the identifier S-1-5-18.)
        let mut system = vec![1u8, 0, 0, 0x80, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        system.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]);
        let refused = win::set_security(&b, SECURITY_PARTS[0].0, &system).is_err();
        if !refused {
            // An account with the right to restore files may name any owner.
            assert_eq!(win::security(&b, SECURITY_PARTS[0].0).unwrap(), system);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_replace_keeps_the_replaced_photo_and_what_ntfs_holds_of_it() {
        use windows_sys::Win32::Storage::FileSystem as fs;
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join(".fasttagger").join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let (photo, prepared) = (dir.path().join("IMG_1.jpg"), staging.join("prepared.jpg"));
        let aside = dir
            .path()
            .join("IMG_1.jpg.fasttagger-api-0123456789abcdef0123456789abcdef");
        std::fs::write(&photo, b"original").unwrap();
        std::fs::write(&prepared, b"prepared, and longer").unwrap();
        std::fs::write(stream(&photo, "Zone.Identifier"), b"[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        tool("icacls", &[], &photo, &["/grant", "*S-1-1-0:(R)"]);
        win::set_attributes(&photo, fs::FILE_ATTRIBUTE_HIDDEN).unwrap();
        let before = identity(&photo).unwrap().unwrap();

        // A name that is taken: nothing is touched, and what has the name is not overwritten.
        // (The test does not use this name again: for some seconds NTFS gives a file that takes
        // the name of a deleted one that file's creation time.)
        let taken = dir
            .path()
            .join("IMG_1.jpg.fasttagger-api-ffffffffffffffffffffffffffffffff");
        std::fs::write(&taken, b"in the way").unwrap();
        copy_attributes(&photo, &prepared, WRITTEN).unwrap();
        let e = replace(&prepared, &photo, Some(&taken)).unwrap_err();
        assert!(e.message.contains("is taken"), "{}", e.message);
        assert_eq!(std::fs::read(&taken).unwrap(), b"in the way");
        assert_eq!(std::fs::read(&photo).unwrap(), b"original");
        std::fs::remove_file(&taken).unwrap();

        // The photo is open in another program that does not allow it to be moved: the replace
        // fails, and both files are where and what they were.
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _viewer = File::options().read(true).share_mode(1).open(&photo).unwrap();
            assert!(replace(&prepared, &photo, Some(&aside)).is_err());
        }
        assert_eq!(std::fs::read(&photo).unwrap(), b"original");
        assert_eq!(std::fs::read(&prepared).unwrap(), b"prepared, and longer");
        assert!(!aside.exists());
        assert_eq!(
            attribute_differences(&photo, &prepared, WRITTEN).unwrap(),
            Vec::<String>::new()
        );

        // The replace, asked for with another spelling of the photo's name.
        replace(&prepared, &dir.path().join("img_1.JPG"), Some(&aside)).unwrap();
        assert_eq!(std::fs::read(&photo).unwrap(), b"prepared, and longer");
        assert!(!prepared.exists());
        assert_eq!(std::fs::read(&aside).unwrap(), b"original");
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|name| name == "IMG_1.jpg"),
            "the name is spelled as before: {names:?}"
        );
        // The photo is another file now, with everything that the old one had and the time of the
        // write; the old one is intact under the other name, with its own time.
        let after = identity(&photo).unwrap().unwrap();
        assert_ne!(after.file, before.file);
        assert_eq!(Modified::Written(after.mtime_ns), WRITTEN);
        let kept = identity(&aside).unwrap().unwrap();
        assert_eq!((kept.file, kept.mtime_ns), (before.file, before.mtime_ns));
        assert_eq!(
            attribute_differences(&aside, &photo, WRITTEN).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            attribute_differences(&aside, &photo, Modified::Kept).unwrap(),
            ["modification time"]
        );
        assert_eq!(
            std::fs::read(stream(&photo, "Zone.Identifier")).unwrap(),
            b"[ZoneTransfer]\r\nZoneId=3\r\n"
        );
        assert_ne!(attributes_of(&photo) & fs::FILE_ATTRIBUTE_HIDDEN, 0);
        // Windows marks the replaced photo as changed, for the next backup.
        assert_ne!(attributes_of(&photo) & fs::FILE_ATTRIBUTE_ARCHIVE, 0);
    }

    #[cfg(windows)]
    #[test]
    fn what_is_held_cannot_become_another_file_before_it_is_removed() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, b"replaced").unwrap();
        std::fs::write(stream(&a, "note"), b"kept").unwrap();
        let before = identity(&a).unwrap().unwrap();

        let held = hold(&a).unwrap().unwrap();
        let revision = held.revision().unwrap();
        assert_eq!(revision.identity, before);
        assert_eq!(revision.sha256, sha256_file(&a).unwrap().0);
        // Everybody may read it, also what the checks read. Nobody may change it, move it, delete
        // it or put another file in its place.
        assert_eq!(std::fs::read(&a).unwrap(), b"replaced");
        assert_eq!(std::fs::read(stream(&a, "note")).unwrap(), b"kept");
        assert!(attribute_differences(&a, &a, Modified::Kept).unwrap().is_empty());
        assert!(File::options().write(true).open(&a).is_err());
        assert!(std::fs::rename(&a, &b).is_err());
        assert!(std::fs::remove_file(&a).is_err());
        std::fs::write(&b, b"another").unwrap();
        assert!(std::fs::rename(&b, &a).is_err());
        held.remove().unwrap();
        assert!(!a.exists());
        assert_eq!(identity(&a).unwrap(), None);

        // Given up, it is as it was.
        std::fs::write(&a, b"again").unwrap();
        drop(hold(&a).unwrap().unwrap());
        assert_eq!(std::fs::read(&a).unwrap(), b"again");
        // What another program has open for writing, or does not let anybody delete, is not held.
        let writer = File::options().write(true).share_mode(7).open(&a).unwrap();
        assert!(hold(&a).is_err());
        drop(writer);
        let reader = File::options().read(true).share_mode(1).open(&a).unwrap();
        assert!(hold(&a).is_err());
        drop(reader);
        let sharing = File::options().read(true).share_mode(7).open(&a).unwrap();
        hold(&a).unwrap().unwrap().remove().unwrap();
        drop(sharing);
        assert!(!a.exists());

        assert!(hold(&a).unwrap().is_none(), "nothing is there");
        assert!(hold(dir.path()).is_err(), "a folder is never held");
        // Only the read-only flag can make the removal itself fail; the file stays.
        std::fs::write(&a, b"protected").unwrap();
        win::set_attributes(&a, 0x1).unwrap();
        assert!(hold(&a).unwrap().is_some_and(|held| held.remove().is_err()));
        assert_eq!(std::fs::read(&a).unwrap(), b"protected");
        win::set_attributes(&a, 0x80).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn on_unix_no_replaced_file_is_ever_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jpg.fasttagger-api-0123456789abcdef0123456789abcdef");
        std::fs::write(&file, b"replaced").unwrap();
        assert!(hold(&file).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"replaced");
    }

    #[cfg(windows)]
    #[test]
    fn one_writer_per_destination_whatever_the_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let locks = dir.path().join("locks");
        let photos = dir.path().join("Photos");
        std::fs::create_dir(&photos).unwrap();
        let direct = photos.join("A long name for a photo.jpg");
        std::fs::write(&direct, b"photo").unwrap();
        let key = lock_key(&direct).unwrap();
        let other_case = dir.path().join("PHOTOS").join("a LONG name FOR a photo.JPG");
        let with_dots = photos.join("..").join("photos").join("A long name for a photo.jpg");
        let trailing_dot = photos.join("A long name for a photo.jpg.");
        let whole_stream = photos.join("A long name for a photo.jpg::$DATA");
        for spelling in [&other_case, &with_dots, &trailing_dot, &whole_stream] {
            assert_eq!(lock_key(spelling).unwrap(), key, "{}", spelling.display());
        }
        assert_eq!(
            spelled(&other_case).unwrap(),
            dir.path().join("PHOTOS").join(direct.file_name().unwrap())
        );
        assert_ne!(lock_key(&photos.join("b.jpg")).unwrap(), key);
        // A photo that is not there has only the spelling it is given, without regard to case.
        assert_eq!(
            lock_key(&photos.join("Missing.JPG")).unwrap(),
            lock_key(&photos.join("missing.jpg")).unwrap()
        );
        // Two lower-case letters with one capital fold together, though NTFS keeps them apart.
        assert_eq!(
            lock_key(&photos.join("\u{3c3}.jpg")).unwrap(),
            lock_key(&photos.join("\u{3c2}.jpg")).unwrap()
        );
        one_key_however_an_accent_is_written(&photos);

        let held = lock_writer(&locks, &direct).unwrap().unwrap();
        assert!(
            lock_writer(&locks, &other_case).unwrap().is_none(),
            "a second writer must wait"
        );
        assert!(
            lock_writer(&locks, &photos.join("b.jpg")).unwrap().is_some(),
            "another photo is free"
        );
        drop(held);
        assert!(lock_writer(&locks, &trailing_dot).unwrap().is_some());
        assert_eq!(std::fs::read_dir(&locks).unwrap().count(), 2);
    }

    /// What FastTagger reads of a photo over a network share is what the server has of it, and what
    /// it gives a copy over the share the server has of the copy too (SPEC.md §4.4). The server is
    /// asked by its own way to the folder, which the test is told (`tools/wintest.sh`).
    #[cfg(windows)]
    #[test]
    fn over_a_share_a_copy_gets_what_the_server_has_of_the_photo() {
        use std::io::Write as _;
        let told = std::env::var_os("FASTTAGGER_TEST_SHARE").unwrap_or_default();
        let told: Vec<PathBuf> = std::env::split_paths(&told).collect();
        let [share, folder] = told.as_slice() else {
            let _ = writeln!(
                std::io::stderr(),
                "FSOPS NOT_RUN: a copy over a network share (no FASTTAGGER_TEST_SHARE)"
            );
            return;
        };
        let dir = tempfile::tempdir_in(folder).unwrap();
        let here = |name: &str| dir.path().join(name);
        let over_the_share = |name: &str| share.join(dir.path().file_name().unwrap()).join(name);
        std::fs::create_dir(here("staging")).unwrap();

        // A photo with everything of its own, as the server has it.
        std::fs::write(here("a.jpg"), b"original").unwrap();
        std::fs::write(
            stream(&here("a.jpg"), "Zone.Identifier"),
            b"[ZoneTransfer]\r\nZoneId=3\r\n",
        )
        .unwrap();
        tool("icacls", &[], &here("a.jpg"), &["/grant", "*S-1-1-0:(R)"]);
        tool("icacls", &[], &here("a.jpg"), &["/setintegritylevel", "L"]);
        tool("attrib", &["+H"], &here("a.jpg"), &[]);
        let (own, seen) = (
            preserved(&here("a.jpg")).unwrap(),
            preserved(&over_the_share("a.jpg")).unwrap(),
        );
        assert_eq!(
            (own.flags, own.created, own.written),
            (seen.flags, seen.created, seen.written)
        );
        assert_eq!(own.streams, seen.streams);
        // Not one of the parts of the descriptor is an empty answer.
        for ((_, what), (own, seen)) in SECURITY_PARTS.iter().zip(own.security.iter().zip(&seen.security)) {
            assert!(own.len() > 20, "the {what}: {}", hex(own));
            assert_eq!(hex(own), hex(seen), "the {what}");
        }

        // The photo's copy, made over the share alone, and what the server has of it.
        std::fs::write(over_the_share("staging").join("b.jpg"), b"prepared").unwrap();
        let (photo, copy) = (over_the_share("a.jpg"), over_the_share("staging").join("b.jpg"));
        copy_attributes(&photo, &copy, Modified::Kept).unwrap();
        let none = Vec::<String>::new();
        assert_eq!(attribute_differences(&photo, &copy, Modified::Kept).unwrap(), none);
        let of_the_server = |name: &str| attribute_differences(&here("a.jpg"), &here(name), Modified::Kept).unwrap();
        assert_eq!(of_the_server(r"staging\b.jpg"), none, "what the server has of the copy");
        // A difference that the server has is seen over the share: each kind that is compared.
        let differs = |name: &str| {
            attribute_differences(&over_the_share("a.jpg"), &over_the_share(name), Modified::Kept).unwrap()
        };
        tool("icacls", &[], &here(r"staging\b.jpg"), &["/grant", "*S-1-1-0:(F)"]);
        assert_eq!(differs(r"staging\b.jpg"), ["permissions"]);
        copy_attributes(&photo, &copy, Modified::Kept).unwrap();
        tool("icacls", &[], &here(r"staging\b.jpg"), &["/setintegritylevel", "M"]);
        assert_eq!(differs(r"staging\b.jpg"), ["integrity label"]);
        copy_attributes(&photo, &copy, Modified::Kept).unwrap();
        std::fs::write(stream(&here(r"staging\b.jpg"), "note"), b"one more").unwrap();
        assert!(differs(r"staging\b.jpg").contains(&"named streams".to_string()));
        std::fs::remove_file(stream(&here(r"staging\b.jpg"), "note")).unwrap();
        copy_attributes(&photo, &copy, Modified::Kept).unwrap();
        assert_eq!(of_the_server(r"staging\b.jpg"), none);

        // The rename into the photo's folder keeps all of it. (A file that takes the name of one
        // that has just been deleted gets that one's creation time: a new name here.)
        publish_new(&copy, &over_the_share("c.jpg")).unwrap();
        assert_eq!(differs("c.jpg"), none);
        assert_eq!(of_the_server("c.jpg"), none);

        // Extended attributes cannot be carried over, so a photo that has them is refused.
        let file = File::options().write(true).open(here("a.jpg")).unwrap();
        win::set_extended_attribute(&file, "FASTTAGGER.TEST", b"value").unwrap();
        drop(file);
        assert!(preserved(&here("a.jpg")).unwrap().extended > 0);
        assert!(
            preserved(&photo).unwrap().extended > 0,
            "extended attributes over the share"
        );
        assert!(copy_attributes(&photo, &over_the_share("c.jpg"), Modified::Kept).is_err());
        let _ = writeln!(std::io::stderr(), "FSOPS RUN: a copy over a network share");
    }

    #[cfg(windows)]
    #[test]
    fn paths_beyond_the_old_limit_of_260_characters_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut deep = dir.path().to_path_buf();
        for _ in 0..7 {
            deep = deep.join("a folder name of forty characters 012345");
        }
        std::fs::create_dir_all(&deep).unwrap();
        assert!(deep.as_os_str().len() > 300);
        let (photo, prepared, aside) = (deep.join("a.jpg"), deep.join("prepared.jpg"), deep.join("a.jpg.aside"));
        std::fs::write(&photo, b"original").unwrap();
        std::fs::write(&prepared, b"prepared").unwrap();
        std::fs::write(stream(&photo, "note"), b"kept").unwrap();
        assert!(filesystem(&deep).unwrap().shared.is_none() && free_bytes(&deep).unwrap() > 0);
        assert_eq!(unprotected(&deep).unwrap(), None);
        copy_attributes(&photo, &prepared, WRITTEN).unwrap();
        assert_eq!(
            attribute_differences(&photo, &prepared, WRITTEN).unwrap(),
            Vec::<String>::new()
        );
        replace(&prepared, &photo, Some(&aside)).unwrap();
        assert_eq!(std::fs::read(&photo).unwrap(), b"prepared");
        assert_eq!(std::fs::read(stream(&photo, "note")).unwrap(), b"kept");
        publish_new(&aside, &deep.join("b.jpg")).unwrap();
        assert_eq!(std::fs::read(deep.join("b.jpg")).unwrap(), b"original");
        assert!(lock_writer(&dir.path().join("locks"), &photo).unwrap().is_some());
    }
}
