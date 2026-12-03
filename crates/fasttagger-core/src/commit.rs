//! The CommitCoordinator (SPEC.md §8, §9): the per-file transaction that every backend shares,
//! its recovery, and restore.
//!
//! A backend only ever creates a *new* file. This module decides whether that file may take the
//! place of the photo, and does the replacing:
//!
//! 1. **Preflight**: identity, writer lock, the source revision, the plan and its refusals, and
//!    the check of the photo's folder ([`check_folder`]).
//! 2. **Prepare**: the backend writes a new file into the transaction's own staging folder next
//!    to the photo; it gets the photo's attributes, with the time of the write as its modification
//!    time, and is flushed to the disk.
//! 3. **Verify**: the prepared file is read back and compared with the plan's footprint, and its
//!    structure with the original's. Anything outside the footprint fails the write.
//! 4. **Commit**: a verified copy of the original is retained, the journal says `COMMITTING`,
//!    the original is checked one last time, and the prepared file replaces it atomically.
//! 5. **Confirm**: the destination is read back; only then is the transaction `COMMITTED`.
//!
//! A **restore** is a new transaction through steps 4 and 5 of the same code: its prepared file
//! is an exact copy of a retained original instead of a backend's output.
//!
//! The journal (SQLite) is written before every step that creates a file, but it is only advice.
//! **Recovery** looks at what is on disk and decides by one table ([`decide`]).

use crate::fsops::{self, Modified, Readers, sha256_file};
use crate::inspect::{self, Structure};
use crate::model::{
    Conflict, ConflictCode, Error, ErrorKind, FileIdentity, Reason, Refusal, RefusalCode, Result, Snapshot,
    VerifiedRevision, hex, new_id, now_ms, now_ns,
};
use crate::plan::{self, FOOTPRINT_VERSION, FieldDefinition, FileFacts, Footprint, Plan, PlanState, PlannedOperation};
use crate::store::{BackupRecord, StagedOperation, Store, TransactionRecord, TxState, create_private_dir};
use crate::thumbs::sidecar_names;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// FastTagger's own folder inside a photo folder: staging folders and retained originals. It
/// is on the photos' file system by construction, so a replace is one rename, and what it
/// holds can be found without the database.
pub const WORK_FOLDER: &str = ".fasttagger";
const STAGING: &str = "staging";
const ORIGINALS: &str = "originals";
/// The marker in the name of a Windows replace-backup (SPEC.md §9.4): `IMG_1.jpg` becomes
/// `IMG_1.jpg.fasttagger-api-<transaction id>`, from which the original name can be read again.
const API_BACKUP_MARK: &str = ".fasttagger-api-";
/// How the names of the files begin that the folder check makes among the photos. They are not
/// photos, and no name of theirs leads to one.
const CHECK_MARK: &str = ".fasttagger-check-";

/// The most bytes of a photo: more is read by nobody here (SPEC.md §10.2 "Bounded").
pub const LARGEST_PHOTO: u64 = 512 * 1024 * 1024;

/// Reads a whole photo into memory, and gives it together with the SHA-256 of what was read.
pub fn read_photo(path: &Path) -> Result<(Vec<u8>, String)> {
    let file = std::fs::File::open(path).map_err(|e| Error::io("reading the photo", path, &e))?;
    read_open(&file, path)
}

/// [`read_photo`] of a file that is open, from where its handle is. `path` is only for the messages.
fn read_open(file: &std::fs::File, path: &Path) -> Result<(Vec<u8>, String)> {
    let failed = |e: std::io::Error| Error::io("reading the photo", path, &e);
    let expected = file.metadata().map_err(failed)?.len().min(LARGEST_PHOTO);
    let mut bytes = Vec::with_capacity(usize::try_from(expected).unwrap_or(0));
    // One byte over the limit tells, whatever the length said: the file may grow meanwhile.
    file.take(LARGEST_PHOTO + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() as u64 > LARGEST_PHOTO {
        return Err(Error::invalid(format!(
            "the photo is larger than {} MiB",
            LARGEST_PHOTO / (1024 * 1024)
        ))
        .at(path));
    }
    let sha256 = hex(&Sha256::digest(&bytes));
    Ok((bytes, sha256))
}

/// Reads the start of a JPEG, with at least every segment in front of its first scan; all of a
/// small one, and of one without a scan. Of a PNG everything but the data of its picture; of a HEIC
/// its tables and its metadata, with zeros in the place of everything else.
///
/// Many photos are read so, for the labels, the sorting and the suggestions (SPEC.md §11), so each
/// byte is read once and only about what the segments need: the first bytes say what the file is,
/// and the length of the segment that the bytes read so far end in says how much more is wanted.
pub fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    /// What tells a PNG and a HEIC (whose file type box may be that long) from a JPEG.
    const KIND: usize = 4096;
    /// The segments in front of the image data of a small photo; the length of a longer one says
    /// how much more it takes.
    const FIRST: usize = 16 * 1024;
    /// Behind the segment that was cut: the tables in front of the scan are a few hundred bytes.
    const BEHIND: usize = 4096;
    let most = usize::try_from(LARGEST_PHOTO + 1).unwrap_or(usize::MAX);
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    let mut ended = fill(&mut file, &mut bytes, KIND)?;
    let png = crate::native_png::is_png(&bytes);
    if png || crate::native_heic::is_heic(&bytes) {
        use std::io::Seek;
        file.rewind()?;
        let kept = if png {
            crate::native_png::without_picture(&file)?
        } else {
            crate::native_heic::without_picture(&file)?
        };
        if let Some(kept) = kept {
            return Ok(kept);
        }
        // The file changed meanwhile, and is at its start again: it is read as what it is now.
        bytes.clear();
        ended = false;
    }
    let mut want = FIRST;
    loop {
        if ended || fill(&mut file, &mut bytes, want)? || bytes.len() as u64 > LARGEST_PHOTO {
            return Ok(bytes);
        }
        let Some(wanted) = crate::native::head_wants(&bytes) else {
            return Ok(bytes);
        };
        // A quarter more at least, so that a head of many short segments is not walked too often.
        want = (wanted + BEHIND).max(bytes.len() + bytes.len() / 4).min(most);
    }
}

/// Reads `file` on until `bytes` is `want` long, and says whether the file ended before.
fn fill(file: &mut std::fs::File, bytes: &mut Vec<u8>, want: usize) -> std::io::Result<bool> {
    let mut at = bytes.len();
    bytes.resize(want.max(at), 0);
    let ended = loop {
        let Some(room) = bytes.get_mut(at..).filter(|room| !room.is_empty()) else {
            break false;
        };
        match file.read(room) {
            Ok(0) => break true,
            Ok(read) => at += read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    };
    bytes.truncate(at);
    Ok(ended)
}

/// One reading of a file: its bytes, with the hash and the structure of these bytes and no others.
#[derive(Debug, Clone)]
pub struct Reading {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub structure: Structure,
}

impl Reading {
    pub fn of(path: &Path) -> Result<Reading> {
        let (bytes, sha256) = read_photo(path)?;
        Ok(Reading {
            path: path.to_path_buf(),
            structure: Structure::of(&bytes),
            bytes,
            sha256,
        })
    }

    /// The same of a photo up to its image data ([`read_head`]), for display only: the labels under
    /// the thumbnails and the sorting. What lies in the rest of the photo is not seen.
    pub fn of_head(path: &Path) -> Result<Reading> {
        let bytes = read_head(path).map_err(|e| Error::io("reading the photo", path, &e))?;
        Ok(Reading {
            path: path.to_path_buf(),
            structure: Structure::of(&bytes),
            sha256: hex(&Sha256::digest(&bytes)),
            bytes,
        })
    }
}

/// What a backend is asked to prepare.
#[derive(Debug, Clone, Copy)]
pub struct PrepareRequest<'a> {
    /// The photo. It is only read.
    pub source: &'a Path,
    /// The SHA-256 of the revision of the photo that the footprint was made for.
    pub source_sha256: &'a str,
    /// The photo's bytes, where the coordinator has read them already: a backend that works on
    /// bytes takes these, which it checks against `source_sha256`, and does not read the photo once
    /// more (on a share every read is a round trip to the server). `None`: it reads the
    /// photo itself.
    pub source_bytes: Option<&'a [u8]>,
    /// The staging folder of this attempt, relative to the photo's folder, with `/` between
    /// its parts. It exists and is empty.
    pub staging: &'a str,
    /// The name of the new file inside the staging folder. It keeps the photo's extension.
    pub output_name: &'a str,
    pub footprint: &'a Footprint,
}

impl PrepareRequest<'_> {
    /// The staging folder.
    pub fn staging_folder(&self) -> PathBuf {
        let folder = self.source.parent().unwrap_or(Path::new("")).to_path_buf();
        self.staging.split('/').fold(folder, |path, part| path.join(part))
    }

    /// The new file.
    pub fn output(&self) -> PathBuf {
        self.staging_folder().join(self.output_name)
    }
}

/// What a backend says of itself, for the window and the self-test (SPEC.md §14.3, §18.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendDiagnostics {
    pub name: String,
    pub version: String,
}

/// The one project-defined trait (SPEC.md §1.4): what metadata backends have in common. The product
/// has one, [`crate::native::NativeBackend`]; the other is the oracle of the tests, test support
/// code over the pinned ExifTool (SPEC.md §10.11).
///
/// Every call works in the thread that makes it. So the reads of a transaction (preflight,
/// verification) run in the thread that writes, behind nothing else; and who reads many photos for
/// display asks between two of them whether to go on.
pub trait MetadataBackend: Send + Sync {
    /// The physical read of one file: every occurrence of every tag, with its location. Native
    /// code takes the bytes of the reading and opens no file; the oracle opens the file itself.
    fn read(&self, reading: &Reading) -> Result<Snapshot>;

    /// Whether the backend can prepare this photo (its bytes) with this footprint, as far as that
    /// can be told without writing anything (SPEC.md §13 "capabilities(file profile)", §5.9: per
    /// operation and file profile). An empty footprint asks for the photo as such. What a backend
    /// learns only by preparing the file is refused then.
    fn capabilities(&self, photo: &[u8], footprint: &Footprint) -> std::result::Result<(), Refusal> {
        let _ = (photo, footprint);
        Ok(())
    }

    /// Creates a new file from the source with the footprint's effects. It never changes the
    /// source, and it never writes anywhere but into the staging folder.
    fn prepare(&self, request: &PrepareRequest<'_>) -> Result<()>;

    /// The toolkit note that this backend leaves in every XMP packet, if it writes a whole new XMP
    /// packet and a whole new IPTC block for each edit. Only the oracle of the tests does; its
    /// prepared files are checked by the footprint alone (SPEC.md §9.3). No backend of the
    /// product may (`tests/repository.rs`). Every other backend edits its containers in place: it
    /// signs only a packet that it creates, with [`crate::xmp::TOOLKIT`], and the inside of its
    /// containers is compared as well ([`inspect::compare_inside`]). Nothing else turns that off.
    fn rewrites_whole_packets(&self) -> Option<String> {
        None
    }

    fn diagnostics(&self) -> BackendDiagnostics;
}

/// The names of the XMP sidecars associated with a photo (SPEC.md §2, §5.4): files in the same folder
/// whose name, without regard to case, is the photo's name or stem plus `.xmp`.
pub fn sidecars_of(photo: &Path) -> Result<Vec<String>> {
    let (Some(folder), Some(name)) = (photo.parent(), photo.file_name()) else {
        return Ok(Vec::new());
    };
    let entries = std::fs::read_dir(folder).map_err(|e| Error::io("looking for sidecar files", folder, &e))?;
    let mut listed = Vec::new();
    for entry in entries {
        listed.push(
            entry
                .map_err(|e| Error::io("looking for sidecar files", folder, &e))?
                .file_name(),
        );
    }
    Ok(sidecars_in(name, &listed))
}

/// The names among those that a folder lists (`listed`) that are XMP sidecars of the photo named
/// `name` in it, as [`sidecars_of`] finds them.
fn sidecars_in(name: &std::ffi::OsStr, listed: &[std::ffi::OsString]) -> Vec<String> {
    let wanted = sidecar_names(&name.to_string_lossy());
    let mut found: Vec<String> = listed
        .iter()
        .map(|entry| entry.to_string_lossy().into_owned())
        .filter(|candidate| wanted.contains(&candidate.to_lowercase()))
        .collect();
    found.sort();
    found
}

/// Reads everything the planner needs about one photo: its verified revision, its structure,
/// its physical metadata, its sidecars and its file system. The file must not change while it
/// is read.
pub fn examine(backend: &dyn MetadataBackend, photo: &Path) -> Result<FileFacts> {
    examine_bytes(backend, photo).map(|(facts, _)| facts)
}

/// The same, with the bytes that all of it was read from.
pub(crate) fn examine_bytes(backend: &dyn MetadataBackend, photo: &Path) -> Result<(FileFacts, Vec<u8>)> {
    examine_listed(backend, photo, None)
}

/// [`examine_bytes`] by the names that the photo's folder listed a moment before (`listed`, from
/// [`fsops::WriterLock::listed`]): the photo's spelling and its sidecars are read from them, and the
/// folder is not listed again (on a share each listing is a round trip to the server). `None`: it is
/// listed for each of them.
fn examine_listed(
    backend: &dyn MetadataBackend,
    photo: &Path,
    listed: Option<&[std::ffi::OsString]>,
) -> Result<(FileFacts, Vec<u8>)> {
    let gone = || Error::new(ErrorKind::Io, "the photo is not there any more").at(photo);
    // The photo's name as the file system spells it: every record of this photo uses that
    // spelling, whatever spelling it was asked for with.
    let spelled = match listed {
        Some(listed) => fsops::spelled_listed(photo, listed)?,
        None => fsops::spelled(photo)?,
    };
    let path = spelled
        .to_str()
        .ok_or_else(|| Error::invalid("the photo's name is not valid Unicode").at(photo))?;
    let before = fsops::identity(photo)?.ok_or_else(gone)?;
    let reading = Reading::of(photo)?;
    let snapshot = backend.read(&reading)?;
    if fsops::identity(photo)?.as_ref() != Some(&before) {
        return Err(Error::new(ErrorKind::Io, "the photo changed while it was read").at(photo));
    }
    let Reading {
        bytes,
        sha256,
        structure,
        ..
    } = reading;
    let sidecars = match (listed, photo.file_name()) {
        (Some(listed), Some(name)) => sidecars_in(name, listed),
        _ => sidecars_of(photo)?,
    };
    let profile = plan::profile(&structure, &snapshot, sidecars);
    let facts = FileFacts {
        path: path.to_string(),
        revision: VerifiedRevision {
            identity: before,
            sha256,
        },
        structure,
        snapshot,
        profile,
        refusal: backend.capabilities(&bytes, &Footprint::nothing()).err(),
        rewrites_whole_packets: backend.rewrites_whole_packets(),
    };
    Ok((facts, bytes))
}

/// What the staged operations of one photo amount to now, with the facts that it was planned from:
/// what the planner makes of them, and whether the backend can write it. A photo that is not the
/// revision that the edits were staged for is a conflict. Nothing is written.
pub fn plan_photo(
    backend: &dyn MetadataBackend,
    photo: &Path,
    fields: &[FieldDefinition],
    operations: &[StagedOperation],
) -> Result<(FileFacts, Plan)> {
    plan_listed(backend, photo, fields, operations, None).map(|(facts, plan, _)| (facts, plan))
}

/// [`plan_photo`] by the names that the photo's folder listed a moment before ([`examine_listed`]),
/// with the bytes of the photo that it was planned from: the transaction works on them and does not
/// read the photo for them again (on a share every read is a round trip to the server).
fn plan_listed(
    backend: &dyn MetadataBackend,
    photo: &Path,
    fields: &[FieldDefinition],
    operations: &[StagedOperation],
    listed: Option<&[std::ffi::OsString]>,
) -> Result<(FileFacts, Plan, Vec<u8>)> {
    let (facts, bytes) = examine_listed(backend, photo, listed)?;
    let planned: Vec<PlannedOperation> = operations
        .iter()
        .map(|op| PlannedOperation {
            id: op.id.clone(),
            field_id: op.field_id.clone(),
            field_fingerprint: op.field_fingerprint.clone(),
            action: op.action.clone(),
        })
        .collect();
    let plan = if operations.iter().any(|op| !op.source.same_content(&facts.revision)) {
        let mut plan = plan::plan_for(&facts, fields, &[]);
        plan.operation_ids = planned.into_iter().map(|op| op.id).collect();
        plan.state = PlanState::Conflict(Conflict::new(
            ConflictCode::SourceChanged,
            "This photo changed after the edits were staged. Review them: skip, discard, or stage them again.",
        ));
        plan
    } else {
        let mut plan = plan::plan_for(&facts, fields, &planned);
        if plan.state == PlanState::Change
            && let Err(refusal) = backend.capabilities(&bytes, &plan.footprint)
        {
            plan.state = PlanState::Refused(refusal);
        }
        plan
    };
    Ok((facts, plan, bytes))
}

/// A point of the transaction, named for failure injection (SPEC.md §17.3). `ctx.fault` is
/// called at each; in the application it is `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// A transaction of a write or a restore begins, on the thread that it runs on: nothing
    /// has been looked at. An error ends it as a failure before the photo is. Not in [`Step::ALL`].
    Begun,
    /// The folder check makes a platform call, before the transaction begins. An error stands for
    /// the call's own.
    FolderCall(FolderCheck),
    /// The folder check looks at what the calls have left on disk. An error stands for a look
    /// that gives no answer.
    FolderLook(FolderCheck),
    /// The journal says `PREPARING`; no file has been created.
    Recorded,
    /// The prepared file exists (written by the backend, or copied for a restore).
    Prepared,
    /// The prepared file has its attributes and is flushed.
    PreparedFlushed,
    /// The journal says `PREPARED`.
    PreparedRecorded,
    Verified,
    /// Right before the retained copy, written, flushed and read back, is given the photo's
    /// attributes. An error here is no interruption: it stands for the error of that call, and the
    /// transaction goes on as after it. Not in [`Step::ALL`].
    BackupAttributesCall,
    /// The record of the copy that a failed transaction of the photo retained says that it is given
    /// up; the copy is still in its place, and this transaction takes it next ([`taken_over`]). Not in
    /// [`Step::ALL`]: only a photo with such a copy comes here.
    TakeoverRecorded,
    /// The retained copy of what is being replaced exists, flushed and verified.
    BackupCreated,
    /// The journal says `COMMITTING`.
    CommittingRecorded,
    /// The last check of the destination has passed; the replace is next.
    BeforeReplace,
    /// Right before the replace call itself. An error here is no interruption: it stands for the
    /// error of the call, as the system gives it, and the transaction goes on as after a replace
    /// that failed. Not in [`Step::ALL`].
    ReplaceCall,
    /// The prepared file is at the destination.
    Replaced,
    /// The folder that the prepared file left is removed, and on the disk without it
    /// ([`remove_left_staging`]).
    StagingRemoved,
    /// The destination has been flushed, under its own name.
    PhotoFlushed,
    /// The destination and its folder have been synced.
    DestinationSynced,
    /// The journal says `COMMITTED`.
    CommittedRecorded,
    /// The journal says that the photo which the replace kept is removed next; the file is still
    /// there. (Windows; after the transaction: see [`remove_moved_aside`].)
    ReplacedRemovalRecorded,
    /// The photo that the replace kept is gone.
    ReplacedRemoved,
    /// The record of a retained original says that the user asked to remove it; its file is
    /// still there. (Not a step of a transaction: see [`remove_retained`].)
    RemovalRecorded,
    /// The file of that retained original is gone.
    RetainedRemoved,
    /// The journal says that a photo gets a new place (`files.rs`); it is in its old one.
    MoveRecorded,
    /// The copy on another disk is in the new place, and the photo still in the old one.
    MoveCopied,
    /// The photo is in its new place alone; the records name the old one.
    MoveDone,
    /// The records name the new place; what is kept in files next to the photo is in the old folder.
    MoveRecordsDone,
}

impl Step {
    /// The steps of the transaction itself, in their order.
    pub const ALL: [Step; 13] = [
        Step::Recorded,
        Step::Prepared,
        Step::PreparedFlushed,
        Step::PreparedRecorded,
        Step::Verified,
        Step::BackupCreated,
        Step::CommittingRecorded,
        Step::BeforeReplace,
        Step::Replaced,
        Step::StagingRemoved,
        Step::PhotoFlushed,
        Step::DestinationSynced,
        Step::CommittedRecorded,
    ];
    /// The steps of the removal of the photo that a Windows replace kept, in their order.
    pub const REPLACED_REMOVAL: [Step; 2] = [Step::ReplacedRemovalRecorded, Step::ReplacedRemoved];
    /// The steps of the removal of a retained original, in their order.
    pub const REMOVAL: [Step; 2] = [Step::RemovalRecorded, Step::RetainedRemoved];
    /// The steps of a rename or move, in their order; `MoveCopied` only between two disks.
    pub const MOVE: [Step; 4] = [
        Step::MoveRecorded,
        Step::MoveCopied,
        Step::MoveDone,
        Step::MoveRecordsDone,
    ];
}

/// What the coordinator works with.
pub struct CommitContext<'a> {
    pub store: &'a Store,
    pub backend: &'a dyn MetadataBackend,
    /// Where the writer lock files are (in the application's data folder).
    pub lock_dir: &'a Path,
    /// What the folder check said about the folders of the photos.
    pub folders: &'a FolderAnswers,
    /// Held through the backend's preparation of a file, which is serial per process (SPEC.md §10.2):
    /// the photos that a write has in flight prepare one at a time.
    pub preparing: &'a Mutex<()>,
    /// A write keeps its copy of the original after the commit (the settings, SPEC.md §8.8). Off:
    /// the copy goes once the commit is on the disk ([`not_kept`]).
    pub keep_originals: bool,
    /// Failure injection for the tests: called at every [`Step`]. An error stops the
    /// transaction right there, as a crash would, without any tidying up. (At a step of the
    /// folder check, which comes before the transaction, it makes that check fail.)
    pub fault: Option<&'a (dyn Fn(Step) -> Result<()> + Sync)>,
}

impl CommitContext<'_> {
    pub(crate) fn at(&self, step: Step) -> Result<()> {
        match self.fault {
            Some(fault) => fault(step),
            None => Ok(()),
        }
    }
}

/// How the transaction of one file ended. Atomicity is per file (SPEC.md §8.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "detail", rename_all = "snake_case")]
pub enum FileOutcome {
    /// The destination now holds the prepared file, and what it replaced is retained.
    Committed { transaction_id: String, backup_id: String },
    /// The photo already held what was asked for. Nothing was written, no copy made.
    NoOp,
    /// A hard refusal. The photo is untouched and the staged operations stay.
    Refused(Refusal),
    /// The photo or its surroundings changed. The photo is untouched by FastTagger and the
    /// staged operations stay for a review.
    Conflict(Conflict),
    /// It did not happen for a reason that may pass (the backend failed). The photo is
    /// untouched and the staged operations stay.
    Failed(Error),
    /// The transaction was interrupted at a point where only recovery can say what is on disk.
    NeedsRecovery { transaction_id: String, message: String },
}

pub(crate) fn extension_of(photo: &Path) -> String {
    photo
        .extension()
        .map_or_else(|| "jpg".to_string(), |e| e.to_string_lossy().into_owned())
}

pub(crate) fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Where the staging folders next to the photos of `folder` are.
pub(crate) fn staging_in(folder: &Path) -> PathBuf {
    folder.join(WORK_FOLDER).join(STAGING)
}

/// Where the retained originals of the photos of `folder` are, by batch.
pub(crate) fn originals_in(folder: &Path) -> PathBuf {
    folder.join(WORK_FOLDER).join(ORIGINALS)
}

/// The writer lock of a photo, with what its folder lists ([`fsops::lock_writer_listed`]), or the
/// outcome of the transaction that cannot take it.
fn locked_listed(ctx: &CommitContext<'_>, photo: &Path) -> std::result::Result<fsops::WriterLock, FileOutcome> {
    match fsops::lock_writer_listed(ctx.lock_dir, photo) {
        Ok(Some(lock)) => Ok(lock),
        Ok(None) => Err(FileOutcome::Conflict(Conflict::new(
            ConflictCode::WriterActive,
            "Another FastTagger is writing this photo right now.",
        ))),
        // A photo that may not be opened at all cannot be examined for its lock either; that is
        // the reason to name.
        Err(e) => Err(FileOutcome::Refused(
            fsops::open_refused(photo).unwrap_or_else(|| not_the_only_writer(&e.message)),
        )),
    }
}

/// The outcome of a reading of the photo that failed: a refusal with the reason when the system does
/// not let the photo be opened (its permissions, another program that has it for itself alone), and a
/// failure otherwise.
fn unreadable(photo: &Path, e: Error) -> FileOutcome {
    fsops::open_refused(photo).map_or(FileOutcome::Failed(e), FileOutcome::Refused)
}

/// A hard refusal: no lock can be relied on for this photo (SPEC.md §8.7).
pub fn not_the_only_writer(why: &str) -> Refusal {
    Refusal::new(
        RefusalCode::LockUnavailable,
        format!("FastTagger cannot be certain that it is the only writer of this photo: {why}."),
    )
}

/// How what FastTagger makes next to the photos of a folder is kept from those who may not read the
/// photos (SPEC.md §14.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// FastTagger's own folder is closed to other users.
    Closed,
    /// The file system has no permissions. A new file has these readers, which are held against
    /// each photo's (SPEC.md §14.1).
    NoPermissions(Readers),
}

impl Protection {
    /// Refuses where a new file would be open to more users than `photo` is.
    fn covers(self, photo: &Path) -> Result<()> {
        match self {
            Protection::NoPermissions(new_file) if new_file.more_than(&fsops::readers(photo)?) => Err(Error::new(
                ErrorKind::Io,
                "this file system has no permissions, and a new file would be open to more users than the photo is",
            )
            .at(photo)),
            _ => Ok(()),
        }
    }
}

/// Creates one of FastTagger's own folders next to the photos, and makes sure that it is protected
/// as the check of the photos' folder found that it can be (SPEC.md §14.1).
pub(crate) fn create_work_dir(dir: &Path, protection: Protection) -> Result<()> {
    create_private_dir(dir)?;
    let made = match fsops::made_folder_unprotected(dir) {
        Ok(Some(why)) if protection == Protection::Closed => Err(Error::new(ErrorKind::Io, why).at(dir)),
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    };
    if made.is_err() {
        // A folder that held something before stays: this removes only an empty one.
        let _ = fsops::remove_own_dir(dir);
    }
    made
}

/// [`create_work_dir`] in one of the user's actions: a folder that the action has made or found
/// already is taken as it was then. Should it be gone since, the file that is created in it fails,
/// and with it the transaction, before the photo is touched. On a share each look at the folder
/// would be a round trip to the server.
fn work_dir_in(ctx: &CommitContext<'_>, dir: &Path, protection: Protection) -> Result<()> {
    if ctx.folders.action().made.contains(dir) {
        return Ok(());
    }
    // Two photos in flight may make it at once: the second finds it made (`create_dir_all`).
    create_work_dir(dir, protection)?;
    ctx.folders.action().made.insert(dir.to_path_buf());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The folder check (SPEC.md §4.2, §9.6)

/// What the folder check finds out about a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderCheck {
    /// A new file takes the attributes that a photo keeps, and gives them back unchanged.
    Attributes,
    /// The content of a new file can be flushed to the disk, and is then what was written.
    Flush,
    /// The replace puts the complete new file in the place of the old one, which is kept under
    /// the name it is to be kept under where the replace keeps it (Windows).
    Replace,
    /// The rename of the missing-destination recovery publishes a file where nothing is, and
    /// touches nothing where something is. Where the system does not have that rename, the folder
    /// is written all the same ([`Publishing::Unsupported`]).
    Publish,
}

/// What a folder that is written has of the rename that overwrites nothing (SPEC.md §9.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Publishing {
    /// It publishes where nothing is, and touches nothing where something is.
    Works,
    /// The system does not have it here (a NAS over SMB, exFAT on macOS), and the call changed
    /// nothing: what the system said. Photos are written and restored here, because a replace
    /// needs no such rename; what does need it is refused: the put-back of a missing photo
    /// ([`no_put_back`]) and a photo or a copy in a new place ([`no_new_place`]).
    Unsupported(String),
}

/// Why something is refused that needs the rename that overwrites nothing, in a folder that has
/// none.
fn without_publish(what: &str, why: &str) -> Refusal {
    Refusal::new(
        RefusalCode::FolderCheck,
        format!(
            "FastTagger {what}, because {} does not work here: {why}.",
            FolderCheck::Publish.name()
        ),
    )
}

/// The put-back of a missing photo, in a folder without the rename that overwrites nothing. The
/// retained copy stays as it is (SPEC.md §9.8).
pub fn no_put_back(why: &str) -> Refusal {
    let mut refusal = without_publish(
        "writes photos in this folder. But it does not restore a missing photo here",
        why,
    );
    refusal.message.push_str(
        " The retained original stays as it is, under Retained Originals. You can copy it to the photo's place by hand.",
    );
    refusal
}

/// A photo or a copy put into a folder without the rename that overwrites nothing (files.rs).
pub fn no_new_place(why: &str) -> Refusal {
    without_publish(
        "writes photos in this folder. But it does not put a photo or a copy into it",
        why,
    )
}

impl FolderCheck {
    pub const ALL: [FolderCheck; 4] = [
        FolderCheck::Attributes,
        FolderCheck::Flush,
        FolderCheck::Replace,
        FolderCheck::Publish,
    ];

    /// What the check is about, in the words of its messages.
    pub fn name(self) -> &'static str {
        match self {
            FolderCheck::Attributes => "keeping a photo's attributes",
            FolderCheck::Flush => "forcing a file to the disk",
            FolderCheck::Replace => "replacing a file safely",
            FolderCheck::Publish => "putting a file in its place without overwriting another",
        }
    }

    /// The refusal when the check fails: a call did not work, or left something else than it must.
    fn failed(self, detail: &str) -> Refusal {
        Refusal::new(
            RefusalCode::FolderCheck,
            format!(
                "FastTagger changes no photo in this folder, because {} does not work here: {detail}.",
                self.name()
            ),
        )
    }

    /// The refusal when the check gives no answer. It refuses as a failure does.
    fn unanswered(self, e: &Error) -> Refusal {
        Refusal::new(
            RefusalCode::FolderCheck,
            format!(
                "FastTagger changes no photo in this folder. It could not check whether {} works here: {}.",
                self.name(),
                e.message
            ),
        )
    }
}

/// The files of one folder check. Dropping it removes them, and the folders that it made.
struct Trial {
    /// Takes the place of a photo, in the photos' own folder.
    photo: PathBuf,
    /// Where the replace keeps the replaced file (Windows).
    moved_aside: PathBuf,
    /// A name that nothing has.
    free: PathBuf,
    /// The new version, and a copy of the old one, in a staging folder as in a transaction.
    prepared: PathBuf,
    kept: PathBuf,
    /// The staging folder and the folders above it that were not there before, the innermost first.
    made: Vec<PathBuf>,
}

impl Trial {
    fn begin(folder: &Path) -> Result<Trial> {
        let id = new_id()?;
        let name = |end: &str| folder.join(format!("{CHECK_MARK}{id}{end}"));
        let work = folder.join(WORK_FOLDER);
        let staging = work.join(STAGING).join(format!("check-{id}"));
        let mut trial = Trial {
            photo: name(""),
            moved_aside: name(".old"),
            free: name(".new"),
            prepared: staging.join("prepared"),
            kept: staging.join("kept"),
            made: Vec::new(),
        };
        for dir in [&staging, &work.join(STAGING), &work] {
            if fsops::identity(dir)?.is_none() {
                trial.made.push(dir.clone());
            }
        }
        create_private_dir(&staging)?;
        Ok(trial)
    }

    /// How FastTagger's own folder is protected here, asked of the staging folder, which has just
    /// been made under a name that nobody knew. A file system has no permissions when it keeps
    /// them neither from the beginning nor when they are set. One that has them, and left the
    /// folder open all the same, is refused. `unprotected` is [`fsops::unprotected`]; a test says
    /// it itself.
    fn protection(&self, unprotected: &dyn Fn(&Path) -> Result<Option<String>>) -> Result<Protection> {
        let staging = match self.made.first() {
            Some(staging) if fsops::own_folder(staging)? => staging,
            _ => return Err(Error::internal("the folder check made no folder")),
        };
        let Some(why) = unprotected(staging)? else {
            return Ok(Protection::Closed);
        };
        fsops::close_to_others(staging);
        if unprotected(staging)?.is_none() {
            return Err(Error::new(ErrorKind::Io, why).at(staging));
        }
        write_new(&self.prepared, b"")?;
        let readers = fsops::readers(&self.prepared);
        // The check that follows in the same files makes its own prepared file there.
        fsops::remove_own_file(&self.prepared)
            .map_err(|e| Error::io("removing a file of the folder check", &self.prepared, &e))?;
        readers.map(Protection::NoPermissions)
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        // Their AppleDouble companions too, where the system left them (macOS on exFAT, FAT and SMB
        // makes `._` files). Only a replace that keeps the replaced file (Windows) makes one under
        // the name that it is kept under.
        let kept_aside = fsops::REPLACE_KEEPS_REPLACED.then_some(&self.moved_aside);
        for file in [
            Some(&self.photo),
            kept_aside,
            Some(&self.free),
            Some(&self.prepared),
            Some(&self.kept),
        ]
        .into_iter()
        .flatten()
        {
            let _ = fsops::remove_own_file(file);
        }
        // Only empty folders go: another transaction may have begun in them meanwhile.
        for dir in &self.made {
            let _ = fsops::remove_own_dir(dir);
        }
    }
}

/// Creates a file with these bytes. A file that is there already is an error and stays as it is.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes))
        .map_err(|e| Error::io("creating a file", path, &e))
}

/// Whether the file at `path` holds exactly `bytes`. A missing file holds nothing.
fn holds(path: &Path, bytes: &[u8]) -> Result<bool> {
    match fsops::identity(path)? {
        None => Ok(false),
        Some(_) => std::fs::read(path)
            .map(|found| found == bytes)
            .map_err(|e| Error::io("reading a file back", path, &e)),
    }
}

/// The pauses after which the folder check tries a rename of its own files again that the system
/// refused, while those files are found as they were: about 0.6 s together. A program
/// that reads a file's named stream for a moment, as a virus scanner reads a new file, makes a
/// Samba server refuse the rename of that file ("Access is denied"; from `ReplaceFileW` error
/// 1176) while it reads, and nothing else: the server has no lease to break on that stream's
/// open. The check gives its own files such a stream. Measured from Windows 11 with Microsoft
/// Defender, which held one for 4 to 20 ms, on Samba 4.23: the rename worked within 50 ms after
/// the stream was closed. A write tries no replace again (SPEC.md §9.4: a prepared file is not
/// used again after a failed replace); its photo has such a stream only where the original has.
const TRIED_AGAIN_AFTER_MS: [u64; 5] = [20, 40, 80, 160, 320];

/// A rename of the folder check's own files: `at` (the hook of its step) and then `rename`. Where
/// the system refused it and `as_before` finds the files as they were, it is tried again after
/// each of [`TRIED_AGAIN_AFTER_MS`], with `at` before each try. An error of `at` and an answer
/// that the system does not have the call ([`ErrorKind::Unsupported`]) end it at once. The error
/// of the last try says how often it was tried.
fn tried_again(
    at: &dyn Fn() -> Result<()>,
    rename: &dyn Fn() -> Result<()>,
    as_before: &dyn Fn() -> bool,
) -> Result<()> {
    at()?;
    let Err(mut failed) = rename() else {
        return Ok(());
    };
    let begun = std::time::Instant::now();
    let mut tries = 1;
    for pause in TRIED_AGAIN_AFTER_MS {
        if failed.kind == ErrorKind::Unsupported || !as_before() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(pause));
        at()?;
        tries += 1;
        match rename() {
            Ok(()) => return Ok(()),
            Err(e) => failed = e,
        }
    }
    if tries > 1 {
        failed.message = format!(
            "{}, each of {tries} times in {} ms",
            failed.message,
            begun.elapsed().as_millis()
        );
    }
    Err(failed)
}

/// A hard refusal: FastTagger cannot make the files of a transaction, or not protect them.
fn no_working_folder(e: Error) -> Refusal {
    Refusal::new(
        RefusalCode::NotWritable,
        format!(
            "FastTagger cannot create its working folder next to this photo: {}",
            e.message
        ),
    )
}

/// What a folder in which photos are written was found to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub protection: Protection,
    pub publishing: Publishing,
}

/// Everything that a folder is asked before something is written in it: how FastTagger's own
/// folders are protected there (SPEC.md §14.1), and the folder check.
pub fn admit_folder(folder: &Path, at: &dyn Fn(Step) -> Result<()>) -> std::result::Result<Admitted, Refusal> {
    // One set of the check's files for both questions: on a share each file and folder that is made
    // and removed is a round trip to the server.
    let trial = Trial::begin(folder).map_err(no_working_folder)?;
    let protection = trial.protection(&fsops::unprotected).map_err(no_working_folder)?;
    let publishing = check_in(&trial, at)?;
    Ok(Admitted { protection, publishing })
}

/// Finds out whether a folder can do what a write needs, by doing it there with files of its own:
/// never with a photo, with the calls that a write uses, and by what is on disk afterwards. A
/// check that fails or gives no answer is a hard refusal (SPEC.md §9.6). An answer
/// is about this folder and this moment. It does not say that a photo survives a power cut: no
/// check can show that (SPEC.md §4.2).
///
/// The one answer that is no refusal is that the system does not have the rename that overwrites
/// nothing here, while that call changed nothing (SPEC.md §9.6): it is given back.
///
/// The replace and the publish that must work are tried again for a moment where the system
/// refused them while their files stayed as they were ([`tried_again`]): another program that
/// reads one of the check's new files can make a network server refuse them.
///
/// `at` is called at every [`Step::FolderCall`] and [`Step::FolderLook`]; those of
/// [`FolderCheck::Attributes`] come twice, first for the times that the file system stamped itself
/// on a new file, then for what the check gives a file. The `FolderCall` of the replace
/// and of the publish comes again before each new try of a call that the system refused. An error at
/// `FolderCall(Publish)` stands for the error of each of the two publishes, as the system gives it:
/// one of [`ErrorKind::Unsupported`] for a system that does not have the call.
pub fn check_folder(folder: &Path, at: &dyn Fn(Step) -> Result<()>) -> std::result::Result<Publishing, Refusal> {
    let trial = Trial::begin(folder).map_err(no_working_folder)?;
    check_in(&trial, at)
}

/// [`check_folder`] with the files of `trial`, which nothing has used but [`Trial::protection`].
fn check_in(trial: &Trial, at: &dyn Fn(Step) -> Result<()>) -> std::result::Result<Publishing, Refusal> {
    let call = |check| at(Step::FolderCall(check)).map_err(|e| FolderCheck::failed(check, &e.message));
    let look = |check| at(Step::FolderLook(check)).map_err(|e| FolderCheck::unanswered(check, &e));
    let failed = |check: FolderCheck| move |e: Error| check.failed(&e.message);
    let unanswered = |check: FolderCheck| move |e: Error| check.unanswered(&e);
    use FolderCheck::{Attributes, Flush, Publish, Replace};

    let Trial {
        photo,
        moved_aside,
        free,
        prepared,
        kept,
        ..
    } = trial;
    let (old, new) = ("the old version\n".repeat(400), "the new version, longer\n".repeat(400));
    let (old, new) = (old.as_bytes(), new.as_bytes());
    write_new(photo, old)
        .and_then(|()| write_new(prepared, new))
        .map_err(no_working_folder)?;

    let same_attributes = |reference: &Path, file: &Path, modified: Modified| {
        let differences = fsops::attribute_differences(reference, file, modified).map_err(unanswered(Attributes))?;
        if differences.is_empty() {
            Ok(())
        } else {
            let what = format!(
                "a new file does not take these from another: {}",
                differences.join(", ")
            );
            Err(Attributes.failed(&what))
        }
    };

    // As a write keeps the attributes of a photo whose times the file system stamped itself when
    // it made it. A file system may stamp a time with more digits than it keeps of one that a
    // program sets (macOS's exFAT: hundredths against whole seconds), and a write copies
    // the photo's own times. A time that the check set itself would be compared with itself.
    call(Attributes)?;
    if let Some(more) = fsops::unlisted_attribute(photo).map_err(unanswered(Attributes))? {
        let what = format!("the file system keeps more of a file than this system lists of it ({more})");
        return Err(Attributes.failed(&what));
    }
    fsops::copy_attributes(photo, prepared, Modified::Kept).map_err(failed(Attributes))?;
    look(Attributes)?;
    same_attributes(photo, prepared, Modified::Kept)?;

    // As a write prepares its file: attributes that a new file does not have, so that a file that
    // only seems to take them is found, and the time of the write.
    call(Attributes)?;
    fsops::set_unusual_attributes(photo)
        .and_then(|()| fsops::copy_attributes(photo, prepared, Modified::Written(now_ns())))
        .map_err(failed(Attributes))?;
    let written = match fsops::identity(prepared).map_err(unanswered(Attributes))? {
        Some(found) => Modified::Written(found.mtime_ns),
        None => return Err(Attributes.failed("a new file is not there any more")),
    };
    call(Flush)?;
    fsops::flush_path(prepared).map_err(failed(Flush))?;
    // As a write retains the original.
    fsops::copy_new_flushed(photo, kept).map_err(failed(Flush))?;
    fsops::copy_attributes(photo, kept, Modified::Kept).map_err(failed(Attributes))?;
    look(Flush)?;
    for (file, bytes) in [(prepared, new), (kept, old)] {
        if !holds(file, bytes).map_err(unanswered(Flush))? {
            return Err(Flush.failed("a flushed file does not hold what was written"));
        }
    }
    look(Attributes)?;
    same_attributes(photo, prepared, written)?;
    same_attributes(photo, kept, Modified::Kept)?;

    // As a write replaces the photo.
    let there = |file: &Path| fsops::identity(file).map(|found| found.is_some());
    tried_again(
        &|| at(Step::FolderCall(Replace)),
        &|| fsops::replace(prepared, photo, Some(moved_aside)),
        &|| {
            holds(photo, old).unwrap_or(false)
                && holds(prepared, new).unwrap_or(false)
                && !there(moved_aside).unwrap_or(true)
        },
    )
    .map_err(failed(Replace))?;
    fsops::after_replace(kept, photo).map_err(failed(Attributes))?;
    fsops::flush_path(photo).map_err(failed(Flush))?;
    look(Replace)?;
    let replaced = holds(photo, new).map_err(unanswered(Replace))?;
    let left = there(prepared).map_err(unanswered(Replace))?;
    let aside = if fsops::REPLACE_KEEPS_REPLACED {
        holds(moved_aside, old).map_err(unanswered(Replace))?
    } else {
        true
    };
    if !replaced || left {
        return Err(Replace.failed("the new file is not complete in the place of the old one"));
    }
    if !aside {
        return Err(Replace.failed("the old file is not complete under the name that it is kept under"));
    }
    same_attributes(kept, photo, written)?;

    // As a recovery puts a missing photo back: never over a file that is there. Where the system
    // does not have that rename at all, the folder is written all the same, and only what needs the
    // rename is refused (SPEC.md §9.6). A rename that overwrote or took a file away, or
    // that says it is not there and changed something all the same, refuses the folder.
    let publish = |from: &Path, to: &Path| at(Step::FolderCall(Publish)).and_then(|()| fsops::publish_new(from, to));
    let overwrote = publish(kept, photo).is_ok();
    look(Publish)?;
    let untouched = holds(photo, new).map_err(unanswered(Publish))? && holds(kept, old).map_err(unanswered(Publish))?;
    if overwrote || !untouched {
        return Err(Publish.failed("a file that was there was not left alone"));
    }
    let moved = tried_again(
        &|| at(Step::FolderCall(Publish)),
        &|| fsops::publish_new(kept, free),
        &|| holds(kept, old).unwrap_or(false) && !there(free).unwrap_or(true),
    );
    match moved {
        Ok(()) => {}
        Err(e) if e.kind == ErrorKind::Unsupported => {
            look(Publish)?;
            let unchanged =
                holds(kept, old).map_err(unanswered(Publish))? && !there(free).map_err(unanswered(Publish))?;
            if !unchanged {
                return Err(Publish.failed(&format!(
                    "the system says that it does not have this rename ({}), and a file changed all the same",
                    e.message
                )));
            }
            return Ok(Publishing::Unsupported(e.message));
        }
        Err(e) => return Err(Publish.failed(&e.message)),
    }
    let published = holds(free, old).map_err(unanswered(Publish))?;
    if !published || there(kept).map_err(unanswered(Publish))? {
        return Err(Publish.failed("the file is not complete in its new place"));
    }
    Ok(Publishing::Works)
}

/// How long a passed folder check holds for the same folder on the same file system (SPEC.md §9.6),
/// on a monotonic clock.
pub const FOLDER_CHECK_HOLDS: Duration = Duration::from_secs(10 * 60);

/// The answers of the folder check, each for its own folder and never for another one, and what a
/// user's action has found out about the folders that it writes in, for its own photos and no others
/// ([`FolderAnswers::begin_action`] forgets that).
///
/// A passed answer holds for [`FOLDER_CHECK_HOLDS`] for the folder with the identity that it was made
/// for; a failed or unanswered one is kept for display only and never stands for a check; a failed or
/// uncertain write in the folder drops a passed one at once ([`FolderAnswers::doubt`]), and a refused
/// one keeps it for the present action only ([`FolderAnswers::refused_in`]).
///
/// The photos that a write or a restore has in flight share them: each lock is held for a
/// look or a change, and through a call of the file system only where the answer must not change in
/// between: `checking` through a folder check, so that a folder is checked once at a time and its
/// other photos take the answer, and `action` through a question of the free space
/// ([`enough_space_in`]).
#[derive(Debug, Default)]
pub struct FolderAnswers {
    answers: Mutex<HashMap<FolderKey, FolderAnswer>>,
    action: Mutex<ThisAction>,
    checking: Mutex<()>,
    /// The time that a test has moved the clock on by ([`FolderAnswers::pass_time`]).
    passed: Mutex<Duration>,
}

/// What an action has found out about its folders, so that it is not asked again for each photo: on a
/// share every question is a round trip to the server.
#[derive(Debug, Default)]
struct ThisAction {
    /// A folder's key, by the path that the action writes it by. It stands for the folder as long as
    /// the folder that the path leads to has the identity in the key.
    keys: HashMap<PathBuf, FolderKey>,
    /// The free space of a folder's file system when it was asked, and what the action has reserved
    /// of it since ([`enough_space_in`]).
    space: HashMap<PathBuf, Space>,
    /// FastTagger's own folders that the action made or found, protected as their photos' folder
    /// can protect them ([`create_work_dir`]).
    made: HashSet<PathBuf>,
    /// FastTagger's own folders that the action keeps open to sync them ([`sync_dir_in`]).
    #[cfg(unix)]
    held: HashMap<PathBuf, std::sync::Arc<std::fs::File>>,
    /// Folders whose file system said that it does not sync folders ([`synced_in`]).
    unsynced: HashSet<PathBuf>,
}

/// [`fsops::sync_dir`] of one of FastTagger's own folders in one of the user's actions: on Unix through
/// a handle that the action keeps open for it, so that each photo after the first costs one call
/// there and not three. Best effort, as `sync_dir`, and only where the file system syncs folders
/// ([`synced_in`]).
fn sync_dir_in(ctx: &CommitContext<'_>, dir: &Path) -> FolderSync {
    #[cfg(unix)]
    {
        let known = ctx.folders.action().held.get(dir).cloned();
        let held = match known {
            Some(held) => held,
            None => {
                let opened = match fsops::open_dir_to_sync(dir) {
                    Ok(opened) => opened,
                    Err(e) => return synced_in(ctx.folders, dir, || Err(e)),
                };
                // A photo in flight beside this one may have opened it too: one is kept.
                let opened = std::sync::Arc::new(opened);
                std::sync::Arc::clone(ctx.folders.action().held.entry(dir.to_path_buf()).or_insert(opened))
            }
        };
        synced_in(ctx.folders, dir, || fsops::flush_dir(&held))
    }
    #[cfg(not(unix))]
    synced_in(ctx.folders, dir, || {
        fsops::open_dir_to_sync(dir).and_then(|d| d.sync_all())
    })
}

/// Makes the entries of the folder `dir` durable with `sync` in one of the user's actions, where its
/// file system syncs folders (SPEC.md §9.4: "Flush the destination and its directory where
/// supported"; best effort, §8.4): what became of it. A folder whose file system answered that it
/// does not ([`fsops::folder_sync_unsupported`]: macOS and Windows on a share over SMB, for every folder) is not
/// asked again in the action. Any other failure is asked again for the next photo. With photos in
/// flight, a refusal that the system gives without asking the server still waited for the others'
/// calls in the folder: 66-78 ms each in a trace of a batch on a share from a Mac.
fn synced_in(folders: &FolderAnswers, dir: &Path, sync: impl FnOnce() -> std::io::Result<()>) -> FolderSync {
    if folders.action().unsynced.contains(dir) {
        return FolderSync::Unsupported;
    }
    match sync() {
        Ok(()) => FolderSync::Done,
        Err(e) if fsops::folder_sync_unsupported(&e) => {
            folders.action().unsynced.insert(dir.to_path_buf());
            FolderSync::Unsupported
        }
        Err(_) => FolderSync::Failed,
    }
}

/// What became of the sync of a folder ([`synced_in`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderSync {
    /// Its entries were forced to the disk.
    Done,
    /// Its file system does not sync folders. There, what can be forced to the disk are the files.
    Unsupported,
    /// The sync failed.
    Failed,
}

impl FolderSync {
    /// Whether the folder is on the disk as far as its file system can force it there (SPEC.md §8.8,
    /// §9.4: what a committed write removes goes then).
    fn as_far_as_supported(self) -> bool {
        self != FolderSync::Failed
    }
}

/// A folder: where it really is, and what is there.
type FolderKey = (PathBuf, u64, u64);

#[derive(Debug)]
struct FolderAnswer {
    admitted: std::result::Result<Admitted, Refusal>,
    /// When the check was made ([`FolderAnswers::now`]).
    made: Instant,
    /// A write in the folder was refused: the answer is not kept for the next action
    /// ([`FolderAnswers::refused_in`]).
    this_action_only: bool,
}

impl FolderAnswer {
    /// What a passed check found, while it still holds at `now`.
    fn holding(&self, now: Instant) -> Option<&Admitted> {
        let fresh = now.saturating_duration_since(self.made) < FOLDER_CHECK_HOLDS;
        self.admitted.as_ref().ok().filter(|_| fresh)
    }
}

impl FolderAnswers {
    fn key(folder: &Path) -> Result<FolderKey> {
        let real = std::fs::canonicalize(folder).map_err(|e| Error::io("resolving the photo's folder", folder, &e))?;
        match fsops::identity(&real)? {
            Some(found) => Ok((real, found.volume, found.file)),
            None => Err(Error::new(ErrorKind::Io, "the photo's folder is not there any more").at(folder)),
        }
    }

    fn answers(&self) -> MutexGuard<'_, HashMap<FolderKey, FolderAnswer>> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn action(&self) -> MutexGuard<'_, ThisAction> {
        self.action.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user begins something new: nothing that the last action found out about a folder (its
    /// path's identity, its free space, FastTagger's own folders there) stands for this one. A passed
    /// folder check still holds for its time, unless a refusal there kept it for the last action only
    /// ([`FolderAnswers::refused_in`]).
    pub fn begin_action(&self) {
        self.answers()
            .retain(|_, answer| answer.admitted.is_err() || !answer.this_action_only);
        *self.action() = ThisAction::default();
    }

    /// The monotonic clock of the answers.
    fn now(&self) -> Instant {
        let passed = *self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        now.checked_add(passed).unwrap_or(now)
    }

    /// Moves the clock of the answers on by `by`, as if that time had passed. For tests.
    pub fn pass_time(&self, by: Duration) {
        let mut passed = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        *passed = passed.saturating_add(by);
    }

    /// A write, a restore or a file operation in `folder` failed or ended uncertain, so that a step
    /// that the check vouches for may have failed or behaved unlike its answer: a passed check of the
    /// folder holds no longer, whatever identity it was made for, and the next photo there is checked
    /// again (SPEC.md §9.6). What a failed check said is kept for display.
    pub fn doubt(&self, folder: &Path) {
        let of_folder = FolderAnswers::of_folder(folder);
        self.answers()
            .retain(|(path, ..), answer| answer.admitted.is_err() || !of_folder(path));
    }

    /// A write, a restore or a file operation in `folder` was refused: a passed check of the folder is
    /// kept no longer, and the next action there checks again (SPEC.md §9.6). For the other photos of
    /// this action it stands as before: the refusal is one photo's (FastTagger touched nothing), and
    /// a batch with many refused photos is not checked again before each of the others.
    pub fn refused_in(&self, folder: &Path) {
        let of_folder = FolderAnswers::of_folder(folder);
        for ((path, ..), answer) in self.answers().iter_mut() {
            if of_folder(path) {
                answer.this_action_only = true;
            }
        }
    }

    /// Whether a key's path is `folder`'s, by the folder's real path where it has one.
    fn of_folder(folder: &Path) -> impl Fn(&PathBuf) -> bool {
        let real = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let given = folder.to_path_buf();
        move |path| path == &real || path == &given
    }

    /// Forgets what was said about a folder (it is opened anew).
    pub fn forget(&self, folder: &Path) {
        if let Ok(key) = FolderAnswers::key(folder) {
            self.answers().remove(&key);
        }
        let mut action = self.action();
        action.keys.remove(folder);
        action.space.remove(folder);
        action.unsynced.remove(folder);
    }

    /// The key of `folder`, which a writer lock found to have the identity `held` a moment ago
    /// ([`fsops::WriterLock::folder`]): the one that this action found for the same path where the
    /// identity is the same, and otherwise a new one, which then stands for the path.
    fn key_held(&self, folder: &Path, held: Option<(u64, u64)>) -> Result<FolderKey> {
        let known = self.action().keys.get(folder).cloned();
        if let (Some(key), Some(held)) = (known, held)
            && (key.1, key.2) == held
        {
            return Ok(key);
        }
        let key = FolderAnswers::key(folder)?;
        self.action().keys.insert(folder.to_path_buf(), key.clone());
        Ok(key)
    }

    /// Why the folder was refused when it was checked last, for display. Nothing is checked.
    pub fn last_refusal(&self, folder: &Path) -> Option<Refusal> {
        if self.answers().values().all(|answer| answer.admitted.is_ok()) {
            return None;
        }
        let key = FolderAnswers::key(folder).ok()?;
        self.answers().get(&key)?.admitted.clone().err()
    }

    /// What the user is told of a folder whose photos are written although it has no rename that
    /// overwrites nothing, from its last check, for display where the folder's state is shown
    /// (SPEC.md §9.6). Nothing is checked.
    pub fn note(&self, folder: &Path) -> Option<String> {
        let unsupported = |answer: &FolderAnswer| match &answer.admitted {
            Ok(Admitted {
                publishing: Publishing::Unsupported(why),
                ..
            }) => Some(why.clone()),
            _ => None,
        };
        if !self.answers().values().any(|answer| unsupported(answer).is_some()) {
            return None;
        }
        let key = FolderAnswers::key(folder).ok()?;
        let why = unsupported(self.answers().get(&key)?)?;
        Some(format!(
            "FastTagger writes photos in this folder. But it does not restore a photo that goes missing here, because {} does not work here ({why}). Its retained original would stay under Retained Originals.",
            FolderCheck::Publish.name()
        ))
    }
}

/// How FastTagger's own files are protected in this folder, or why nothing may be written there for
/// this photo. The folder is checked before its first write, and a passed check is not repeated for
/// the other photos of that action, nor in a later action while it holds ([`FOLDER_CHECK_HOLDS`],
/// [`FolderAnswers::doubt`]). The readers are asked of every photo: of itself, or of the copy that is
/// put back where it is missing.
pub fn admit(ctx: &CommitContext<'_>, folder: &Path, photo: &Path) -> std::result::Result<Protection, Refusal> {
    admit_held(ctx, folder, photo, None)
}

/// [`admit`] of the folder of a photo whose writer lock holds that folder: the lock's look at it
/// (`held`, [`fsops::WriterLock::folder`]) says that it is still the folder that the action found
/// before, which is then not resolved again (on a share that would be a round trip to the server).
fn admit_held(
    ctx: &CommitContext<'_>,
    folder: &Path,
    photo: &Path,
    held: Option<(u64, u64)>,
) -> std::result::Result<Protection, Refusal> {
    let Admitted { protection, .. } = checked_folder(ctx, folder, held)?;
    protection.covers(photo).map_err(no_working_folder)?;
    Ok(protection)
}

/// The same for what puts a file where nothing is with the rename that overwrites nothing: a
/// missing photo put back ([`no_put_back`]) and a photo or a copy in a new place ([`no_new_place`]).
/// Where the folder has no such rename, `refused` says why, before anything is made there.
pub fn admit_placing(
    ctx: &CommitContext<'_>,
    folder: &Path,
    photo: &Path,
    refused: fn(&str) -> Refusal,
) -> std::result::Result<Protection, Refusal> {
    let Admitted { protection, publishing } = checked_folder(ctx, folder, None)?;
    if let Publishing::Unsupported(why) = publishing {
        return Err(refused(&why));
    }
    protection.covers(photo).map_err(no_working_folder)?;
    Ok(protection)
}

/// Holds the photo under its name until the replace (SPEC.md §9.4), or says why a write could give
/// it another one ([`fsops::hold_name`]).
pub fn hold_name(photo: &Path) -> std::result::Result<fsops::HeldName, Refusal> {
    fsops::hold_name(photo).map_err(name_not_held)
}

/// [`hold_name`] with the names that the photo's folder listed a moment before
/// ([`fsops::hold_name_listed`]).
fn hold_name_listed(photo: &Path, listed: &[std::ffi::OsString]) -> std::result::Result<fsops::HeldName, Refusal> {
    fsops::hold_name_listed(photo, listed).map_err(name_not_held)
}

fn name_not_held(e: Error) -> Refusal {
    Refusal::new(
        RefusalCode::NotWritable,
        format!("FastTagger does not change this photo now: {}.", e.message),
    )
}

fn checked_folder(
    ctx: &CommitContext<'_>,
    folder: &Path,
    held: Option<(u64, u64)>,
) -> std::result::Result<Admitted, Refusal> {
    let key = match ctx.folders.key_held(folder, held) {
        Ok(key) => key,
        Err(e) => {
            return Err(Refusal::new(
                RefusalCode::FolderCheck,
                format!(
                    "FastTagger changes no photo in this folder, because the folder cannot be checked: {}.",
                    e.message
                ),
            ));
        }
    };
    // Only a passed check stands for the next photo, and for the next action in the folder while it
    // holds (SPEC.md §9.6). A refusal may be over: a program that held one of the files for a moment
    // is enough to cause one.
    let passed = || {
        let now = ctx.folders.now();
        ctx.folders.answers().get(&key)?.holding(now).cloned()
    };
    if let Some(admitted) = passed() {
        return Ok(admitted);
    }
    // One check at a time: a photo in flight that comes to the folder while it is checked
    // waits, and then takes the answer where it is a pass.
    let _checking = ctx.folders.checking.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(admitted) = passed() {
        return Ok(admitted);
    }
    // The answer holds from when the check began: what it found may have changed since then.
    let made = ctx.folders.now();
    let admitted = admit_folder(folder, &|step| ctx.at(step));
    let answer = FolderAnswer {
        admitted: admitted.clone(),
        made,
        this_action_only: false,
    };
    ctx.folders.answers().insert(key, answer);
    admitted
}

// ---------------------------------------------------------------------------------------------
// The transaction

struct Transaction<'a> {
    ctx: &'a CommitContext<'a>,
    /// How its files are protected in the photo's folder.
    protection: Protection,
    record: TransactionRecord,
}

impl Transaction<'_> {
    fn save(&mut self, state: TxState, detail: &str) -> Result<()> {
        self.save_with(state, detail, None)
    }

    /// [`Transaction::save`], with the record of a retained copy (`copy`) in the same database
    /// transaction.
    fn save_with(&mut self, state: TxState, detail: &str, copy: Option<&BackupRecord>) -> Result<()> {
        self.record.state = state;
        self.record.detail = detail.to_string();
        self.ctx.store.save_transaction(&self.record, copy, None)
    }

    /// Ends the transaction in `state` and returns `outcome`. A transaction that failed without
    /// having touched the destination leaves no staging folder behind; what it retained stays.
    /// A conflict keeps everything (SPEC.md §9.4 "keep the evidence"): the prepared file, the
    /// retained copy and the record, which the Recovery view shows until the user dismisses it.
    /// If even the journal cannot be written, the outcome says so and nothing is tidied up.
    fn end(&mut self, state: TxState, detail: &str, outcome: FileOutcome) -> FileOutcome {
        self.end_with(state, detail, outcome, None)
    }

    /// [`Transaction::end`] of a transaction that retained `copy`, whole, before the journal's
    /// `COMMITTING` recorded it. The copy stays, as every retained original does (SPEC.md §8.8),
    /// and gets its record in the save that ends the transaction: the user finds it with its batch
    /// and can have it removed. Its record says `reserved`, so it is offered for no restore.
    fn end_with(
        &mut self,
        state: TxState,
        detail: &str,
        outcome: FileOutcome,
        copy: Option<&BackupRecord>,
    ) -> FileOutcome {
        match self.save_with(state, detail, copy) {
            Ok(()) => {
                if matches!(state, TxState::Failed | TxState::PreparationFailed) {
                    let _ = fsops::remove_own_tree(Path::new(&self.record.staging_dir));
                }
                outcome
            }
            Err(e) => FileOutcome::NeedsRecovery {
                transaction_id: self.record.id.clone(),
                message: format!(
                    "the journal could not be written ({}); before that: {detail}",
                    e.message
                ),
            },
        }
    }

    fn interrupted(&self, e: Error) -> FileOutcome {
        FileOutcome::NeedsRecovery {
            transaction_id: self.record.id.clone(),
            message: format!("the transaction stopped: {}", e.message),
        }
    }

    /// `None` when the destination is still the revision this transaction replaces (by
    /// identity). Another file there, or none, ends the transaction as a conflict; a photo that
    /// cannot be examined ends it as a failure ([`Transaction::unexamined`]).
    fn unchanged(&mut self, photo: &Path) -> Option<FileOutcome> {
        match fsops::identity(photo) {
            Ok(Some(now)) if now == self.record.source.identity => None,
            Ok(_) => Some(self.changed_meanwhile()),
            Err(e) => Some(self.unexamined(e)),
        }
    }

    /// The same by the content: another program may save a photo so that its identity stays.
    fn unchanged_content(&mut self, photo: &Path) -> Option<FileOutcome> {
        match sha256_file(photo) {
            Ok((now, _)) if now == self.record.source.sha256 => None,
            Ok(_) => Some(self.changed_meanwhile()),
            Err(e) => Some(self.unexamined(e)),
        }
    }

    /// A photo that cannot be examined (its share is gone, the system does not let it be looked
    /// at) is not one that changed. The transaction ends `FAILED` with the reason, and the
    /// staged operations stay: FastTagger has not touched the destination, so recovery has nothing
    /// to decide, and the next write examines the photo anew. What was retained stays, as after a
    /// replace that failed with the photo as it was.
    fn unexamined(&mut self, e: Error) -> FileOutcome {
        let detail = format!("the photo could not be examined before the replace: {}", e.message);
        let failure = Error {
            message: detail.clone(),
            ..e
        };
        self.end(TxState::Failed, &detail, FileOutcome::Failed(failure))
    }

    fn changed_meanwhile(&mut self) -> FileOutcome {
        self.end(
            TxState::Conflict,
            "the photo changed during the transaction",
            FileOutcome::Conflict(Conflict::new(
                ConflictCode::SourceChanged,
                "This photo changed while FastTagger was working on it. Nothing was replaced.",
            )),
        )
    }
}

/// The modification time that the transaction's prepared file has, and that the photo must have
/// after the replace: the same answer for the verification, the confirmation and the recovery.
fn expected_time(record: &TransactionRecord) -> Modified {
    record.written_ns.map_or(Modified::Kept, Modified::Written)
}

/// What steps 4 and 5 need beyond the transaction record.
struct Commit<'a> {
    photo: &'a Path,
    /// The photo's writer lock, which keeps its folder open: the folder is synced through it.
    lock: &'a fsops::WriterLock,
    prepared: PathBuf,
    prepared_sha256: String,
    /// The bytes of the photo that the transaction replaces, as read and hashed (the source
    /// revision): the retained copy is made of them, and the photo is not read for it again. The
    /// check right before the replace reads the photo whole and finds it changed if it is not these
    /// bytes any more.
    source_bytes: &'a [u8],
    /// The photo's attributes, read during the transaction: the retained copy gets them. `None`:
    /// they are read when the copy is made.
    photo_attributes: Option<&'a fsops::Attributes>,
    /// The record of the copy that will be retained of what is at the destination now.
    backup: BackupRecord,
    /// The ID of the copy that an earlier transaction of the same write or restore retained before
    /// a replace that the system refused for a moment ([`made_anew`]). This transaction takes it and
    /// retains that copy again where it can ([`retained_again`]), and leaves the ID of its own here
    /// when its replace is refused so too.
    earlier: &'a Cell<Option<String>>,
    /// The file whose attributes the destination must have afterwards, and those attributes as read
    /// during the transaction. `None`: the photo's own, which the retained copy gets.
    reference: Option<(&'a Path, &'a fsops::Attributes)>,
    /// The staged operations that this commit writes (none for a restore).
    operations: &'a [String],
    /// For a restore: the retained original that is being put back.
    restored: Option<&'a BackupRecord>,
}

/// Makes the retained copy of a photo from its bytes in the folder `dir` of the action's retained
/// originals ([`work_dir_in`]): written, flushed and read back ([`fsops::write_new_flushed`]). A
/// folder that the action found before and that is gone since is made again, once.
fn retain(
    ctx: &CommitContext<'_>,
    protection: Protection,
    dir: &Path,
    copy: &Path,
    bytes: &[u8],
) -> Result<(String, u64)> {
    work_dir_in(ctx, dir, protection)?;
    match fsops::write_new_flushed(copy, bytes) {
        Err(e) if !matches!(fsops::own_folder(dir), Ok(true)) => {
            ctx.folders.action().made.remove(dir);
            work_dir_in(ctx, dir, protection).map_err(|_| e)?;
            fsops::write_new_flushed(copy, bytes)
        }
        written => written,
    }
}

/// Steps 4 and 5 of the transaction (SPEC.md §9.4, §9.5), shared by a write and a restore.
fn commit_prepared(tx: &mut Transaction<'_>, commit: Commit<'_>) -> FileOutcome {
    let ctx = tx.ctx;
    let Commit {
        photo,
        lock,
        prepared,
        prepared_sha256,
        source_bytes,
        photo_attributes,
        mut backup,
        earlier,
        reference,
        operations,
        restored,
    } = commit;
    let source = tx.record.source.clone();

    // ---- 4. Commit ----------------------------------------------------------------------
    if let Some(conflict) = tx.unchanged(photo) {
        return conflict;
    }
    let read_now;
    let photo_attributes = match photo_attributes {
        Some(known) => known,
        None => match fsops::attributes(photo) {
            Ok(found) => {
                read_now = found;
                &read_now
            }
            Err(e) => {
                return tx.end(
                    TxState::Failed,
                    "the copy to retain could not be made",
                    FileOutcome::Refused(Refusal::new(
                        RefusalCode::BackupFailed,
                        format!(
                            "A copy of this photo could not be retained, so the photo stays as it is: {}",
                            e.message
                        ),
                    )),
                );
            }
        },
    };
    // The copy that the transaction before this one retained, where it is still what a new copy
    // would be, is retained again, and no other copy is made. Its path takes the place of the one
    // reserved, which then never comes to be; the journal names it before the replace.
    let again = earlier.take().and_then(|id| retained_again(ctx, photo, &id, &backup));
    let new_copy = again.is_none();
    if let Some(copy) = again {
        tx.record.backup_id = Some(copy.id.clone());
        tx.record.backup_path = Some(copy.backup_path.clone());
        backup = copy;
    }
    let backup_path = PathBuf::from(&backup.backup_path);
    let Some((folder, backup_dir)) = photo.parent().zip(backup_path.parent()) else {
        return tx.end(
            TxState::Failed,
            "a path has no folder",
            FileOutcome::Failed(Error::internal("a path has no folder")),
        );
    };
    // A new copy is made of the bytes that the transaction read of the photo, which are the source
    // revision; the check right before the replace reads the photo whole, and so the photo that is
    // replaced is the one that is retained, and the photo is not read for the copy again. The copy
    // is read back, and then given the photo's attributes. A new copy that reads back whole has no
    // record until the journal's `COMMITTING`: where the transaction ends before that, the copy gets
    // its record then ([`Transaction::end_with`]). The copy that a failed transaction of the photo
    // retained of this revision is taken over into that place in its stead, where it can be
    // ([`taken_over`]): from there on it is this transaction's new copy in every respect.
    let taken = if new_copy {
        match taken_over(ctx, tx.protection, &tx.record.id, photo, &backup) {
            Ok(taken) => taken,
            Err(e) => return tx.interrupted(e),
        }
    } else {
        false
    };
    let mut whole = taken;
    let retained = if taken {
        Ok((backup.sha256.clone(), backup.size))
    } else if new_copy {
        retain(ctx, tx.protection, backup_dir, &backup_path, source_bytes).and_then(|copy| {
            whole = copy.0 == source.sha256;
            ctx.at(Step::BackupAttributesCall)
                .and_then(|()| fsops::give_attributes(photo, photo_attributes, &backup_path, Modified::Kept))
                .map(|()| copy)
        })
    } else {
        Ok((backup.sha256.clone(), backup.size))
    };
    // As the transaction leaves the retained copy: the confirmation finds it so after the replace.
    let retained = retained.and_then(|copy| match fsops::identity(&backup_path)? {
        Some(found) => Ok((copy, found)),
        None => Err(Error::new(ErrorKind::Io, "the retained original is not there").at(&backup_path)),
    });
    let retained_as = match retained {
        Ok(((sha256, _), found)) if sha256 == source.sha256 => found,
        // What was written does not read back as it was written.
        Ok(_) => {
            return tx.end(
                TxState::Failed,
                "the retained original does not read back as it was written",
                FileOutcome::Refused(Refusal::new(
                    RefusalCode::BackupFailed,
                    "A copy of this photo could not be retained (it does not read back as it was written), so the photo stays as it is.",
                )),
            );
        }
        Err(e) => {
            // A copy that was written whole and is still there stays, with its record.
            let there = whole && matches!(fsops::identity(&backup_path), Ok(Some(_)));
            return tx.end_with(
                TxState::Failed,
                "the copy to retain could not be made",
                FileOutcome::Refused(Refusal::new(
                    RefusalCode::BackupFailed,
                    format!(
                        "A copy of this photo could not be retained, so the photo stays as it is: {}",
                        e.message
                    ),
                )),
                there.then_some(&backup),
            );
        }
    };
    // Best effort (SPEC.md §8.4): if a power cut loses this entry, only the restore is lost. Where
    // it failed, the photo that a Windows replace keeps is not removed afterwards.
    let retained_synced = sync_dir_in(ctx, backup_dir);
    tx.record.backup_sha256 = Some(source.sha256.clone());
    if let Err(e) = ctx.at(Step::BackupCreated) {
        return tx.interrupted(e);
    }
    tx.record.state = TxState::Committing;
    tx.record.detail = "a copy is retained; the replace is next".to_string();
    if let Err(e) = ctx.store.save_transaction(&tx.record, Some(&backup), None) {
        // Without the record of intent the destination is not touched. The end tries once more to
        // record a new copy; one that is retained again has its record already.
        return tx.end_with(
            TxState::Failed,
            "the journal could not record the write",
            FileOutcome::Failed(e),
            new_copy.then_some(&backup),
        );
    }
    if let Err(e) = ctx.at(Step::CommittingRecorded) {
        return tx.interrupted(e);
    }
    // The last check, immediately before the replace: identity, link count, attributes, the
    // complete content hash, and the sidecar precondition. It closes the window in which
    // another program could have saved the photo while the copy was being made. A photo that is
    // not there any more has changed; one that cannot be examined has not, as far as can be told.
    let last_check = || -> Result<Option<(ConflictCode, &'static str)>> {
        if fsops::identity(photo)?.as_ref() != Some(&source.identity) || sha256_file(photo)?.0 != source.sha256 {
            return Ok(Some((
                ConflictCode::SourceChanged,
                "This photo changed just before the replace. Nothing was replaced.",
            )));
        }
        // The folder is listed again, through the folder that the writer lock keeps open.
        let sidecars = match photo.file_name() {
            Some(name) => sidecars_in(name, &lock.list_again()?),
            None => Vec::new(),
        };
        if !sidecars.is_empty() {
            return Ok(Some((
                ConflictCode::SidecarAppeared,
                "An XMP sidecar appeared next to this photo. Nothing was replaced.",
            )));
        }
        Ok(None)
    };
    match last_check() {
        Ok(None) => {}
        Ok(Some((code, message))) => {
            return tx.end(
                TxState::Conflict,
                message,
                FileOutcome::Conflict(Conflict::new(code, message)),
            );
        }
        Err(e) => return tx.unexamined(e),
    }
    if let Err(e) = ctx.at(Step::BeforeReplace) {
        return tx.interrupted(e);
    }
    let moved_aside = tx.record.api_backup_path.clone().map(PathBuf::from);
    // The photo that is replaced keeps its clusters until the new one is flushed (FAT and exFAT on
    // Linux, [`fsops::hold_replaced`]).
    let held = fsops::hold_replaced(photo);
    let replaced = ctx
        .at(Step::ReplaceCall)
        .and_then(|()| fsops::replace(&prepared, photo, moved_aside.as_deref()));
    if let Err(e) = replaced {
        // Whatever the call said, what is on disk decides (SPEC.md §9.4): the destination, the
        // prepared file, the retained copy and, where the replace keeps it, the replaced photo
        // under its other name. A rename happened or did not; `ReplaceFileW` can also stop
        // between its two renames, and then the photo's name is free.
        return match observe(&tx.record) {
            // The photo is as it was and nothing was moved aside. The prepared file goes with
            // its folder: the replace may have changed it, so it is never used again. Where the
            // system refused the replace for a moment ([`ErrorKind::Busy`]), the write or the
            // restore is made anew, with a new prepared file ([`made_anew`]), and the copy retained
            // here, which stays, is handed to it.
            Ok(seen) if seen.destination == Seen::Original && !seen.moved_aside_valid => {
                let ended = tx.end(
                    TxState::Failed,
                    "the replace failed; the photo is as it was",
                    FileOutcome::Failed(e),
                );
                if seen.backup_valid && matches!(ended, FileOutcome::Failed(_)) {
                    earlier.set(Some(backup.id.clone()));
                }
                ended
            }
            _ => {
                let outcome = tx.interrupted(e);
                tx.end(
                    TxState::NeedsRecovery,
                    "the replace failed and the destination is uncertain",
                    outcome,
                )
            }
        };
    }
    if let Err(e) = ctx.at(Step::Replaced) {
        return tx.interrupted(e);
    }
    // The staging folder goes before anything of the photo is flushed ([`remove_left_staging`]).
    let staging_dir = PathBuf::from(&tx.record.staging_dir);
    let staging_gone = remove_left_staging(&staging_dir, prepared.parent());
    if let Err(e) = ctx.at(Step::StagingRemoved) {
        return tx.interrupted(e);
    }
    // What the replace itself changed of the photo's attributes is set right before the flush
    // (Windows). What is different after that, the confirmation finds.
    let (reference, wanted) = reference.unwrap_or((&backup_path, photo_attributes));
    let settled = fsops::after_replace(reference, photo);
    let destination_synced = fsops::flush_path(photo).is_ok();
    drop(held);
    if let Err(e) = ctx.at(Step::PhotoFlushed) {
        return tx.interrupted(e);
    }
    // Through the folder that the writer lock keeps open, where it keeps one.
    let folder_synced = synced_in(ctx.folders, folder, || {
        lock.sync_folder()
            .unwrap_or_else(|| fsops::open_dir_to_sync(folder).and_then(|d| fsops::flush_dir(&d)))
    });
    if let Err(e) = ctx.at(Step::DestinationSynced) {
        return tx.interrupted(e);
    }

    // ---- 5. Confirm ---------------------------------------------------------------------
    // The same look at the files after a replace that reported success: its word alone is not
    // taken for it. The photo is read whole; its attributes, read through the same handle, are
    // compared with those that it must have, as they were read during the transaction.
    let (seen, now) = match observe_replaced(&tx.record, &retained_as, wanted) {
        Ok((seen, now)) => (Ok(seen), now),
        Err(e) => (Err(e), None),
    };
    let attributes = settled.map(|()| {
        now.map_or_else(Vec::new, |now| {
            fsops::differences(wanted, &now, expected_time(&tx.record))
        })
    });
    let problem = match (seen, attributes, destination_synced) {
        (Err(e), _, _) | (Ok(_), Err(e), _) => Some(format!("the files cannot be read back: {}", e.message)),
        (Ok(seen), _, _) if seen.destination != Seen::Prepared => {
            Some("the destination does not hold the prepared file".to_string())
        }
        (Ok(seen), _, _) if !seen.backup_valid => Some("the retained original is not intact any more".to_string()),
        (Ok(seen), _, _) if fsops::REPLACE_KEEPS_REPLACED && !seen.moved_aside_valid => {
            Some("the replaced photo is not under the name that the replace was to keep it under".to_string())
        }
        (Ok(_), _, false) => Some("the photo could not be flushed to the disk".to_string()),
        (Ok(_), Ok(differences), true) if !differences.is_empty() => Some(format!(
            "the photo's attributes are not the expected ones: {}",
            differences.join(", ")
        )),
        (Ok(_), Ok(_), true) => None,
    };
    if let Some(problem) = problem {
        let outcome = FileOutcome::NeedsRecovery {
            transaction_id: tx.record.id.clone(),
            message: problem.clone(),
        };
        return tx.end(TxState::NeedsRecovery, &problem, outcome);
    }
    backup.committed_sha256 = Some(prepared_sha256);
    backup.state = "retained".to_string();
    tx.record.state = TxState::Committed;
    tx.record.detail = "written and read back".to_string();
    let recorded = ctx
        .store
        .save_transaction(&tx.record, Some(&backup), Some(operations))
        .and_then(|()| match restored {
            Some(old) => ctx.store.set_backup_state(&old.id, "restored"),
            None => Ok(()),
        });
    if let Err(e) = recorded {
        // The photo is committed, but the journal does not say so: recovery will find the
        // destination equal to the prepared revision and finalise.
        return tx.interrupted(e);
    }
    if let Err(e) = ctx.at(Step::CommittedRecorded) {
        return tx.interrupted(e);
    }
    // The staging folder held only this transaction's files: what an attempt before this one left
    // in it goes now.
    if !staging_gone {
        let _ = fsops::remove_own_tree(&staging_dir);
    }
    // The photo is committed, whatever becomes of the one that a Windows replace kept: what is not
    // removed here stays where it is, for the user's own clean-up. A folder counts as forced to the
    // disk where its file system does not sync folders (a share): there the files are what can be
    // forced (SPEC.md §9.4).
    let durable = destination_synced && folder_synced.as_far_as_supported();
    let _ = remove_moved_aside(ctx, &mut tx.record, durable && retained_synced.as_far_as_supported());
    // Where the settings keep no copy after a write, the copy of this one goes now that the new
    // photo is on the disk, in its folder (SPEC.md §8.8), after the photo that the replace kept. A
    // restore keeps its copy (§9.7), and so does a write whose photo or folder could not be forced
    // to the disk. What is not removed stays, as every retained original does.
    if !ctx.keep_originals && restored.is_none() && durable {
        let _ = not_kept(ctx, &backup, &retained_as);
    }
    FileOutcome::Committed {
        transaction_id: tx.record.id.clone(),
        backup_id: backup.id,
    }
}

/// Removes the staging folder of a transaction right after its replace took the prepared file from
/// the folder of its attempt (`attempt`), which is empty now: where that is the staging folder
/// itself (the first attempt), one call; where it is a folder in it, that one and then the staging
/// folder, two calls instead of a walk through both (fewer round trips on a share). Returns whether
/// the staging folder is gone. Where anything else is left in it (what an attempt before left), the
/// walk after the commit removes the rest. Best effort.
///
/// The removals are on the disk when they return ([`fsops::remove_own_dir_written`]), and that is
/// before anything of the photo is flushed. FAT and exFAT keep no journal, and Windows writes the
/// folder that a file left late: in power cuts on exFAT the entry of the prepared file stayed on the
/// disk for more than 20 s after the replace, on the clusters that the photo has now. A flush of
/// that folder did not write it. With the folder removed in this way first, a power cut leaves no
/// entry of the prepared file that leads to the photo's clusters. Linux left the same entry on FAT,
/// and there the removal is forced to the disk by a flush of the whole volume.
fn remove_left_staging(staging_dir: &Path, attempt: Option<&Path>) -> bool {
    match attempt {
        Some(attempt) if attempt == staging_dir => fsops::remove_own_dir_written(staging_dir).is_ok(),
        Some(attempt) if attempt.parent() == Some(staging_dir) => {
            fsops::remove_own_dir_written(attempt).is_ok() && fsops::remove_own_dir_written(staging_dir).is_ok()
        }
        _ => false,
    }
}

/// The paths a transaction reserves next to the photo, recorded before any of them exists.
struct Reserved {
    transaction_id: String,
    staging_dir: PathBuf,
    backup: BackupRecord,
    /// Where the replace keeps the replaced photo (Windows): the name it will have.
    moved_aside: Option<String>,
}

/// A hard refusal: where the replace keeps the replaced photo next to its place, a name without
/// room for the mark and the transaction ID cannot be replaced safely (SPEC.md §9.4).
pub fn name_too_long() -> Refusal {
    Refusal::new(
        RefusalCode::NotWritable,
        "The name of this photo is too long. FastTagger keeps the replaced photo next to it under the same name with 48 more characters. A name can have no more than 255 characters. Give the photo a shorter name to edit it.",
    )
}

fn reserve(
    photo: &Path,
    path: &str,
    batch_id: &str,
    size: u64,
    sha256: &str,
) -> std::result::Result<Reserved, FileOutcome> {
    let folder = photo
        .parent()
        .ok_or_else(|| FileOutcome::Failed(Error::internal("the photo has no folder")))?;
    let id = || new_id().map_err(FileOutcome::Failed);
    let (transaction_id, backup_id) = (id()?, id()?);
    let moved_aside = if fsops::REPLACE_KEEPS_REPLACED {
        let name = api_backup_path(photo, &transaction_id).ok_or_else(|| FileOutcome::Refused(name_too_long()))?;
        Some(text(&name))
    } else {
        None
    };
    let work = folder.join(WORK_FOLDER);
    let backup_path = work
        .join(ORIGINALS)
        .join(batch_id)
        .join(format!("{backup_id}.{}", extension_of(photo)));
    Ok(Reserved {
        moved_aside,
        staging_dir: work.join(STAGING).join(&transaction_id),
        backup: BackupRecord {
            id: backup_id,
            transaction_id: transaction_id.clone(),
            batch_id: batch_id.to_string(),
            original_path: path.to_string(),
            backup_path: text(&backup_path),
            sha256: sha256.to_string(),
            size,
            committed_sha256: None,
            state: "reserved".to_string(),
            created_ms: now_ms(),
            removed_ms: None,
        },
        transaction_id,
    })
}

pub(crate) fn enough_space(folder: &Path, size: u64) -> std::result::Result<(), FileOutcome> {
    match fsops::free_bytes(folder) {
        Ok(free) if free >= space_for(size) => Ok(()),
        Ok(_) => Err(not_enough_space()),
        Err(e) => Err(FileOutcome::Failed(e)),
    }
}

/// The space that a write or a restore of a photo of `size` bytes needs next to it: its prepared
/// file and its retained copy, and a margin.
fn space_for(size: u64) -> u64 {
    2 * size + 16 * 1024 * 1024
}

fn not_enough_space() -> FileOutcome {
    FileOutcome::Refused(Refusal::new(
        RefusalCode::InsufficientSpace,
        "There is not enough free space next to this photo for the prepared file and the retained original.",
    ))
}

/// [`enough_space`] in one of the user's actions: the file system is asked for its free space once,
/// and then each photo of the action is counted against that answer with all that the photos before
/// it may have used ([`space_for`] each, more than they keep). Only where that count says too little
/// is the file system asked again, and that answer decides. On a share each question is a round trip
/// to the server.
///
/// The photos in flight beside this one are counted with all that they may use still, also
/// against a new answer, which does not show what they have not written yet. The look and the count
/// are one step for them: the action's lock is held through both, and through the question where it
/// is asked. What a photo counted stays counted until its transaction ends ([`SpaceHeld`]).
fn enough_space_in<'a>(
    ctx: &CommitContext<'a>,
    folder: &Path,
    size: u64,
) -> std::result::Result<SpaceHeld<'a>, FileOutcome> {
    let needed = space_for(size);
    let mut action = ctx.folders.action();
    let known = action.space.get(folder).copied().unwrap_or_default();
    let space = if known.free.saturating_sub(known.used) >= needed {
        Space {
            used: known.used + needed,
            ..known
        }
    } else {
        let free = fsops::free_bytes(folder).map_err(FileOutcome::Failed)?;
        let asked = Space {
            free,
            used: known.in_flight,
            in_flight: known.in_flight,
        };
        if free.saturating_sub(asked.used) < needed {
            action.space.insert(folder.to_path_buf(), asked);
            return Err(not_enough_space());
        }
        Space {
            used: asked.used + needed,
            ..asked
        }
    };
    action.space.insert(
        folder.to_path_buf(),
        Space {
            in_flight: space.in_flight + needed,
            ..space
        },
    );
    Ok(SpaceHeld {
        folders: ctx.folders,
        folder: folder.to_path_buf(),
        bytes: needed,
    })
}

/// What a user's action has found out about the free space next to the photos of a folder
/// ([`enough_space_in`]).
#[derive(Debug, Default, Clone, Copy)]
struct Space {
    /// The free space when the file system was asked last.
    free: u64,
    /// What the photos since then may use of it ([`space_for`] each).
    used: u64,
    /// Of that, what the photos still in flight may use.
    in_flight: u64,
}

/// The space that a photo in flight has counted next to it: when its transaction ends, it is counted
/// as used and not as in flight any more.
struct SpaceHeld<'a> {
    folders: &'a FolderAnswers,
    folder: PathBuf,
    bytes: u64,
}

impl Drop for SpaceHeld<'_> {
    fn drop(&mut self) {
        if let Some(space) = self.folders.action().space.get_mut(&self.folder) {
            space.in_flight = space.in_flight.saturating_sub(self.bytes);
        }
    }
}

/// How often a write or a restore of one photo is made at most, when the system refused its
/// replace for a moment ([`ErrorKind::Busy`]) and the photo stayed as it was; and the pause before
/// it is made anew. Measured in a Windows VM (Windows 11 with Microsoft Defender, Samba 4.23 with
/// streams_xattr): Defender reads a new file's named streams on a share about one second after
/// they were written, twice for 3 to 5 ms, and the server refuses the rename of a file while one
/// of its named streams is open, so `ReplaceFileW` fails with error 1176. The prepared
/// file of a photo that has a named stream (a downloaded photo's Zone.Identifier) gets it
/// (`fsops::copy_attributes`); a replace that came in those milliseconds was refused, 2 times of
/// 120 that were aimed at them, and none outside them. A new transaction prepares a new file at a
/// fresh path and checks everything again (SPEC.md §9.4: a prepared file is never reused after a
/// failed replace), and its replace comes at another moment of the scan. The copy that it retains of
/// the photo is the one that the transaction before it retained, as long as that is still what a new
/// copy would be ([`retained_again`]).
const MADE_TIMES: u32 = 3;
const MADE_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(200);

/// Runs `once`, one transaction of a write or a restore (`what`), and makes it anew as long as it
/// fails because the system refused its replace for a moment ([`ErrorKind::Busy`]; only a replace
/// that left the photo as it was and moved nothing aside ends so), [`MADE_TIMES`] in all. Each try
/// is a whole transaction of its own; what it hands to the next one is the ID of the copy that it
/// retained ([`Commit::earlier`]). The failure of the last try says how often it was made.
fn made_anew(what: &str, once: &dyn Fn(&Cell<Option<String>>) -> FileOutcome) -> FileOutcome {
    let begun = std::time::Instant::now();
    let earlier = Cell::new(None);
    let mut made = 1;
    loop {
        match once(&earlier) {
            FileOutcome::Failed(e) if e.kind == ErrorKind::Busy => {
                if made == MADE_TIMES {
                    let message = format!(
                        "{}. FastTagger made the {what} anew, each time with a new prepared file, {made} times in {} ms. The photo is as it was",
                        e.message,
                        begun.elapsed().as_millis()
                    );
                    return FileOutcome::Failed(Error { message, ..e });
                }
            }
            outcome => return outcome,
        }
        std::thread::sleep(MADE_AGAIN_AFTER);
        made += 1;
    }
}

/// The copy `id` that the transaction before this one retained of the photo ([`made_anew`]), as this
/// transaction's retained copy in place of the one that it reserved (`backup`), when it is still what
/// a new copy would be: recorded for this photo, this batch and this revision, of no finished write,
/// not asked to be removed, in its place with the recorded content, read whole again
/// ([`retained_copy`]), and with the photo's attributes of now, compared as the confirmation compares
/// them. A write or a restore that is made anew thus retains one copy, however often it is made:
/// retained copies are full-size, nothing removes them by itself, and the peak-space estimate counts
/// one for each photo (SPEC.md §8.8). Nothing is changed here. `None` where any of it
/// does not hold or cannot be found out, and a new copy is made as always.
fn retained_again(ctx: &CommitContext<'_>, photo: &Path, id: &str, backup: &BackupRecord) -> Option<BackupRecord> {
    let recorded = ctx.store.backup(id).ok()??;
    let same = recorded.original_path == backup.original_path
        && recorded.batch_id == backup.batch_id
        && recorded.sha256 == backup.sha256
        && recorded.committed_sha256.is_none()
        && recorded.removed_ms.is_none();
    if !same {
        return None;
    }
    retained_copy(&recorded).ok()?.ok()?;
    let differences = fsops::attribute_differences(photo, Path::new(&recorded.backup_path), Modified::Kept).ok()?;
    differences.is_empty().then(|| BackupRecord {
        id: recorded.id,
        backup_path: recorded.backup_path,
        created_ms: recorded.created_ms,
        ..backup.clone()
    })
}

/// Takes the copy that a failed transaction of the photo retained ([`failed_copy`]) over as the
/// new copy of this transaction (`own`), in the place that it reserved for one (`backup`), instead
/// of making another (SPEC.md §8.8: one revision of a photo has one retained copy, however often its
/// writes fail after the copy is made). True when the copy is in that place now: the transaction then
/// goes on as after a new copy of its own, and the copy gets its record with the journal's
/// `COMMITTING`, or at the end of the transaction where that comes first ([`Transaction::end_with`]).
///
/// The earlier record gives the copy up before the file leaves its place, and that is forced to the
/// disk ([`Store::set_backup_removed`]), as before a removal: an interruption then leaves a copy that
/// no record offers for a restore, which the user removes in Retained Originals, and never a record
/// that offers a copy which is gone. The place that the copy goes to is recorded already (the
/// journal's `PREPARED`), and the rename never overwrites a file. Where the rename fails, the copy
/// stays where it was, with its record as before, and a new copy is made as always; so too on a
/// drive where FastTagger leaves its leftovers ([`fsops::leftovers_stay`]). An error is an
/// interruption ([`CommitContext::at`]).
fn taken_over(
    ctx: &CommitContext<'_>,
    protection: Protection,
    own: &str,
    photo: &Path,
    backup: &BackupRecord,
) -> Result<bool> {
    let Some(earlier) = failed_copy(ctx, own, photo, backup) else {
        return Ok(false);
    };
    // Where FastTagger leaves its leftovers (a drive without a journal that may need a check), the
    // copy does not move: after a power cut, the entry that it left could be back on the clusters of
    // the copy, and its removal would free them.
    if !matches!(photo.parent().map(fsops::leftovers_stay), Some(Ok(None))) {
        return Ok(false);
    }
    let (from, to) = (Path::new(&earlier.backup_path), Path::new(&backup.backup_path));
    let (Some(from_dir), Some(to_dir)) = (from.parent(), to.parent()) else {
        return Ok(false);
    };
    if work_dir_in(ctx, to_dir, protection).is_err()
        || ctx.store.set_backup_removed(&earlier.id, Some(now_ms())).is_err()
    {
        return Ok(false);
    }
    ctx.at(Step::TakeoverRecorded)?;
    if fsops::rename_new(from, to).is_err() {
        // Still there, it is retained as before. Where it is not, its record does not offer it.
        if matches!(fsops::identity(from), Ok(Some(_))) {
            let _ = ctx.store.set_backup_removed(&earlier.id, None);
        }
        return Ok(false);
    }
    // The entry that the copy left is on the disk before the copy is used: where the file system
    // keeps no journal, no second entry then leads to its clusters after a power cut. The folder it
    // went to is synced with the copy's as always.
    fsops::sync_dir(from_dir);
    // A batch that has ended leaves no empty folder behind, as after the removal of its last copy.
    if from_dir != to_dir && matches!(ctx.store.batch(&earlier.batch_id), Ok(Some(batch)) if batch.finished) {
        let _ = fsops::remove_own_dir(from_dir);
    }
    Ok(true)
}

/// The copy that a failed transaction of the photo retained and that is still what a new copy for
/// `backup` would be: recorded for this photo and this revision, of a transaction that ended
/// `FAILED` (one that left the photo as it was, so recovery needs nothing of it), of no finished
/// write, never offered for a restore, not given up, next to the photo where `backup` will be, in
/// its place with the recorded content, read whole again ([`retained_copy`]), and with the photo's
/// attributes of now, compared as the confirmation compares them. Nothing else of the photo may be
/// open or wait for a review but this transaction (`own`): cleanup "can't remove evidence that an
/// unresolved transaction needs" (SPEC.md §8.8), and the copy leaves its record. The latest such
/// copy, where there are several. Nothing is changed here; `None` where any of it does not hold or
/// cannot be found out.
fn failed_copy(ctx: &CommitContext<'_>, own: &str, photo: &Path, backup: &BackupRecord) -> Option<BackupRecord> {
    let recorded = ctx
        .store
        .backups_of_photo(std::slice::from_ref(&backup.original_path))
        .ok()?;
    let mut candidates: Vec<BackupRecord> = recorded
        .into_iter()
        .filter(|found| found.sha256 == backup.sha256 && found.committed_sha256.is_none() && found.state == "reserved")
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let unsettled = Unsettled::load(ctx.store, None).ok()?;
    let key = fsops::lock_key(photo).ok()?;
    let others = unsettled.records.iter().filter(|record| record.id != own);
    let open = others.clone().any(|record| {
        record.path == backup.original_path || fsops::lock_key(Path::new(&record.path)).is_ok_and(|other| other == key)
    });
    if open {
        return None;
    }
    let originals = Path::new(&backup.backup_path).parent()?.parent()?;
    candidates.reverse();
    candidates.into_iter().find(|found| {
        let named = others.clone().any(|record| {
            record.backup_id.as_ref() == Some(&found.id) || record.restores_backup.as_ref() == Some(&found.id)
        });
        let failed =
            matches!(ctx.store.transaction(&found.transaction_id), Ok(Some(record)) if record.state == TxState::Failed);
        !named
            && failed
            && retained_in(found).and_then(Path::parent) == Some(originals)
            && matches!(retained_copy(found), Ok(Ok(_)))
            && fsops::attribute_differences(photo, Path::new(&found.backup_path), Modified::Kept)
                .is_ok_and(|differences| differences.is_empty())
    })
}

/// Writes the staged operations of one photo (SPEC.md §9). `operations` are all staged
/// operations of this photo, in staging order. A write whose replace the system refused for a
/// moment is made anew ([`made_anew`]).
pub fn write_file(
    ctx: &CommitContext<'_>,
    batch_id: &str,
    photo: &Path,
    fields: &[FieldDefinition],
    operations: &[StagedOperation],
) -> FileOutcome {
    let outcome = made_anew("write", &|earlier| {
        write_once(ctx, batch_id, photo, fields, operations, earlier)
    });
    doubt_after(ctx, photo, &outcome);
    outcome
}

/// A failed or uncertain write or restore of `photo` drops the passed check of its folder at once: a
/// step that the check vouches for may have failed or behaved unlike its answer. A refused one keeps
/// it for the present action only. (SPEC.md §9.6, [`FolderAnswers::doubt`],
/// [`FolderAnswers::refused_in`].) A conflict is about the photo, not the folder, and keeps it.
fn doubt_after(ctx: &CommitContext<'_>, photo: &Path, outcome: &FileOutcome) {
    match outcome {
        FileOutcome::Failed(_) | FileOutcome::NeedsRecovery { .. } => doubt_folder_of(ctx, photo),
        FileOutcome::Refused(_) => {
            if let Some(folder) = photo.parent() {
                ctx.folders.refused_in(folder);
            }
        }
        FileOutcome::Committed { .. } | FileOutcome::NoOp | FileOutcome::Conflict(_) => {}
    }
}

/// [`FolderAnswers::doubt`] of the folder of `photo`.
fn doubt_folder_of(ctx: &CommitContext<'_>, photo: &Path) {
    if let Some(folder) = photo.parent() {
        ctx.folders.doubt(folder);
    }
}

/// One transaction of [`write_file`].
fn write_once(
    ctx: &CommitContext<'_>,
    batch_id: &str,
    photo: &Path,
    fields: &[FieldDefinition],
    operations: &[StagedOperation],
    earlier: &Cell<Option<String>>,
) -> FileOutcome {
    if let Err(e) = ctx.at(Step::Begun) {
        return FileOutcome::Failed(e);
    }
    // ---- 1. Preflight -------------------------------------------------------------------
    // The lock lists the photo's folder once, through the folder that it keeps open: the photo's
    // spelling and its sidecars are read from that listing, which saves round trips on a share.
    let lock = match locked_listed(ctx, photo) {
        Ok(lock) => lock,
        Err(outcome) => return outcome,
    };
    let names = lock.listed().unwrap_or_default();
    // Under the lock, the store says which of these operations are still to be written. Another
    // FastTagger on the same store may have written or discarded some of them since the list
    // was read; what it has done is not done again.
    let listed: Vec<String> = operations.iter().map(|op| op.id.clone()).collect();
    let still = match ctx.store.still_staged(&listed) {
        Ok(still) => still,
        Err(e) => return FileOutcome::Failed(e),
    };
    let operations: Vec<StagedOperation> = operations.iter().filter(|op| still.contains(&op.id)).cloned().collect();
    if operations.is_empty() {
        return FileOutcome::NoOp;
    }
    // The bytes that the photo was planned from are the ones that the transaction works on: the
    // backend's, the verification's and the retained copy's. The photo is not read again for them.
    let (facts, plan, source_bytes) = match plan_listed(ctx.backend, photo, fields, &operations, Some(names)) {
        Ok(planned) => planned,
        Err(e) => return unreadable(photo, e),
    };
    let operation_ids = plan.operation_ids.clone();
    match &plan.state {
        PlanState::Change => {}
        PlanState::NoOp => {
            // The photo already holds the result: the operations are done without a write.
            return match ctx.store.set_operation_state(&operation_ids, "written", None) {
                Ok(_) => FileOutcome::NoOp,
                Err(e) => FileOutcome::Failed(e),
            };
        }
        PlanState::Refused(refusal) => return FileOutcome::Refused(refusal.clone()),
        PlanState::Conflict(conflict) => return FileOutcome::Conflict(conflict.clone()),
    }
    let source = facts.revision.clone();
    if let Some(refusal) = fsops::not_replaceable(photo, &source.identity) {
        return FileOutcome::Refused(refusal);
    }
    let Some(folder) = photo.parent() else {
        return FileOutcome::Failed(Error::internal("the photo has no folder"));
    };
    let _space = match enough_space_in(ctx, folder, source.identity.size) {
        Ok(held) => held,
        Err(outcome) => return outcome,
    };
    let protection = match admit_held(ctx, folder, photo, Some(lock.folder())) {
        Ok(protection) => protection,
        Err(refusal) => return FileOutcome::Refused(refusal),
    };
    let _name = match hold_name_listed(photo, names) {
        Ok(held) => held,
        Err(refusal) => return FileOutcome::Refused(refusal),
    };

    // ---- The transaction: every path it may create is in the journal first ---------------
    let reserved = match reserve(photo, &facts.path, batch_id, source.identity.size, &source.sha256) {
        Ok(reserved) => reserved,
        Err(outcome) => return outcome,
    };
    let Reserved {
        transaction_id,
        staging_dir,
        backup,
        moved_aside,
    } = reserved;
    let extension = extension_of(photo);
    let mut tx = Transaction {
        ctx,
        protection,
        record: TransactionRecord {
            id: transaction_id.clone(),
            batch_id: batch_id.to_string(),
            kind: "write".to_string(),
            path: facts.path.clone(),
            state: TxState::Preparing,
            source: source.clone(),
            staging_dir: text(&staging_dir),
            prepared_path: None,
            prepared_sha256: None,
            written_ns: None,
            backup_id: Some(backup.id.clone()),
            backup_path: Some(backup.backup_path.clone()),
            backup_sha256: None,
            api_backup_path: moved_aside,
            api_backup_removed_ms: None,
            operation_ids: operation_ids.clone(),
            backend: ctx.backend.diagnostics().name,
            footprint_version: FOOTPRINT_VERSION,
            plan: Some(plan.clone()),
            restores_backup: None,
            detail: String::new(),
            created_ms: now_ms(),
        },
    };
    if let Err(e) = tx.save(TxState::Preparing, "the transaction is recorded") {
        // A failed journal write before anything was created: nothing to recover.
        return FileOutcome::Failed(e);
    }
    if let Err(e) = ctx.at(Step::Recorded) {
        return tx.interrupted(e);
    }

    // ---- 2. Prepare ---------------------------------------------------------------------
    let mut prepared: Option<PathBuf> = None;
    let mut last_failure = Error::internal("no preparation was attempted");
    for attempt in 1..=2 {
        // Each attempt has a fresh folder: an uncertain output is never reused or retried over.
        // The first is the transaction's own, which is new; the second is made in it, beside what
        // the first left. A write makes one folder, and on a share each is several round trips to
        // the server.
        let (attempt_dir, staging) = match attempt {
            1 => (staging_dir.clone(), format!("{WORK_FOLDER}/{STAGING}/{transaction_id}")),
            _ => (
                staging_dir.join(attempt.to_string()),
                format!("{WORK_FOLDER}/{STAGING}/{transaction_id}/{attempt}"),
            ),
        };
        if let Err(e) = create_work_dir(&attempt_dir, protection) {
            return tx.end(
                TxState::Failed,
                "the staging folder could not be created",
                FileOutcome::Refused(no_working_folder(e)),
            );
        }
        let output_name = format!("prepared.{extension}");
        let request = PrepareRequest {
            source: photo,
            source_sha256: &source.sha256,
            source_bytes: Some(&source_bytes),
            staging: &staging,
            output_name: &output_name,
            footprint: &plan.footprint,
        };
        let made = {
            let _serial = ctx.preparing.lock().unwrap_or_else(PoisonError::into_inner);
            ctx.backend.prepare(&request)
        };
        match made {
            Ok(()) => {
                prepared = Some(attempt_dir.join(output_name));
                break;
            }
            Err(e) => {
                // Not a commit candidate. The source must be untouched, its content too; then one
                // more attempt.
                let _ = tx.save(
                    TxState::PreparationFailed,
                    &format!("preparation attempt {attempt} failed"),
                );
                if let Some(conflict) = tx.unchanged(photo) {
                    return conflict;
                }
                if let Some(conflict) = tx.unchanged_content(photo) {
                    return conflict;
                }
                last_failure = e;
            }
        }
    }
    let Some(prepared) = prepared else {
        return tx.end(
            TxState::PreparationFailed,
            "the preparation failed twice",
            FileOutcome::Failed(last_failure),
        );
    };
    tx.record.prepared_path = Some(text(&prepared));
    if let Err(e) = ctx.at(Step::Prepared) {
        return tx.interrupted(e);
    }
    // The prepared file gets the original's attributes before it is verified: a rename does
    // not carry them over. Its modification time is the time of the write (SPEC.md §4.4); what the file
    // system made of that time is what the photo must have after the replace.
    let attributes = fsops::attributes(photo).and_then(|of_photo| {
        fsops::give_attributes(photo, &of_photo, &prepared, Modified::Written(now_ns()))?;
        let found = fsops::identity(&prepared)?
            .ok_or_else(|| Error::new(ErrorKind::Io, "the prepared file is not there any more").at(&prepared))?;
        Ok((found, of_photo))
    });
    let given = match attributes {
        Ok((found, of_photo)) => {
            tx.record.written_ns = Some(found.mtime_ns);
            of_photo
        }
        Err(e) => {
            // A photo that cannot be examined now (its share went away) or that changed is not one
            // whose attributes cannot be preserved: the photo decides the outcome first.
            if let Some(outcome) = tx.unchanged(photo) {
                return outcome;
            }
            return tx.end(
                TxState::Failed,
                "an attribute of the original could not be preserved",
                FileOutcome::Refused(Refusal::new(
                    RefusalCode::NotWritable,
                    format!(
                        "An attribute of this photo (owner, permissions, times or extended attributes) cannot be preserved: {}",
                        e.message
                    ),
                )),
            );
        }
    };
    if let Some(conflict) = tx.unchanged(photo) {
        return conflict;
    }
    // The mandatory flush: without it a power cut after the replace could leave a partial photo.
    // Then the file is read whole through the handle that flushed it: its fingerprint, and the one
    // reading of it as it is on disk that the verification checks. What is checked is what was
    // flushed, and the file is opened once.
    let flushed = fsops::open_flushed(&prepared).and_then(|file| read_open(&file, &prepared));
    let reading = match flushed {
        Ok((bytes, sha256)) => Reading {
            path: prepared.clone(),
            structure: Structure::of(&bytes),
            bytes,
            sha256,
        },
        Err(e) => {
            return tx.end(
                TxState::Failed,
                "the prepared file could not be flushed to the disk",
                FileOutcome::Refused(Refusal::new(
                    RefusalCode::FolderCheck,
                    format!(
                        "The prepared file cannot be made durable here, so the photo stays as it is: {}",
                        e.message
                    ),
                )),
            );
        }
    };
    let prepared_sha256 = reading.sha256.clone();
    tx.record.prepared_sha256 = Some(prepared_sha256.clone());
    if let Err(e) = ctx.at(Step::PreparedFlushed) {
        return tx.interrupted(e);
    }
    if let Err(e) = tx.save(TxState::Prepared, "the prepared file is flushed") {
        return tx.interrupted(e);
    }
    if let Err(e) = ctx.at(Step::PreparedRecorded) {
        return tx.interrupted(e);
    }

    // ---- 3. Verify ----------------------------------------------------------------------
    let mut violations = Vec::new();
    let whole_packets = ctx.backend.rewrites_whole_packets();
    // The reading of the prepared file as it is on disk, parsed from scratch: what is checked is
    // what was flushed.
    let structure = &reading.structure;
    violations.extend(inspect::compare(
        &facts.structure,
        structure,
        &plan.footprint.containers,
    ));
    if whole_packets.is_none() {
        // The content that the photo's structure was read from, and no other: the bytes that it was
        // planned from, whose hash is the source revision.
        violations.extend(inspect::compare_inside(
            (&facts.structure, &source_bytes),
            (structure, &reading.bytes),
            &plan.footprint,
        ));
    }
    match ctx.backend.read(&reading) {
        Ok(snapshot) => violations.extend(plan::verify_snapshot(
            &facts.snapshot,
            &snapshot,
            &plan.footprint,
            whole_packets.as_deref(),
            inspect::moves(&facts.structure, structure),
        )),
        Err(e) => violations.push(format!(
            "the prepared file's metadata cannot be read back: {}",
            e.message
        )),
    }
    // The attributes are compared with the photo's own. A photo that another program has saved
    // meanwhile is a conflict, not a prepared file with wrong attributes. The photo's, as read here,
    // are the ones that its retained copy gets and that it must have after the replace.
    if let Some(conflict) = tx.unchanged(photo) {
        return conflict;
    }
    let compared = fsops::attributes_like(photo, &given).and_then(|of_photo| {
        let of_prepared = fsops::attributes_like(&prepared, &of_photo)?;
        Ok((
            fsops::differences(&of_photo, &of_prepared, expected_time(&tx.record)),
            of_photo,
        ))
    });
    let photo_attributes = match compared {
        Ok((differences, of_photo)) => {
            if !differences.is_empty() {
                violations.push(format!("file attributes differ: {}", differences.join(", ")));
            }
            Some(of_photo)
        }
        Err(e) => {
            violations.push(format!("the file attributes cannot be compared: {}", e.message));
            None
        }
    };
    let (true, Some(photo_attributes)) = (violations.is_empty(), photo_attributes) else {
        let detail = violations.join("; ");
        return tx.end(
            TxState::Failed,
            &format!("verification failed: {detail}"),
            FileOutcome::Refused(Refusal::new(
                RefusalCode::VerificationFailed,
                format!("The prepared file is not exactly what was planned, so the photo stays as it is ({detail})."),
            )),
        );
    };
    if let Err(e) = ctx.at(Step::Verified) {
        return tx.interrupted(e);
    }
    // The photo holds the planned values already, in a form that the plan did not take for them:
    // the new file is the photo, byte for byte. There is nothing to replace and to retain.
    if prepared_sha256 == source.sha256 {
        let detail = "the prepared file is the photo as it is; nothing was replaced";
        let ended = tx.end(TxState::Failed, detail, FileOutcome::NoOp);
        return match ctx.store.set_operation_state(&operation_ids, "written", None) {
            Err(e) if ended == FileOutcome::NoOp => FileOutcome::Failed(e),
            _ => ended,
        };
    }

    commit_prepared(
        &mut tx,
        Commit {
            photo,
            lock: &lock,
            prepared,
            prepared_sha256,
            source_bytes: &source_bytes,
            photo_attributes: Some(&photo_attributes),
            backup,
            earlier,
            reference: None,
            operations: &operation_ids,
            restored: None,
        },
    )
}

/// Restores a retained original (SPEC.md §9.7): a new transaction through the same
/// commit. The destination must still be what the write left there; what is there now is
/// retained first; the prepared file is an exact copy of the retained original, never a
/// rebuilt one; and the restore is complete only when the destination has those bytes. A restore
/// whose replace the system refused for a moment is made anew ([`made_anew`]).
pub fn restore_file(ctx: &CommitContext<'_>, batch_id: &str, original: &BackupRecord) -> FileOutcome {
    let outcome = made_anew("restore", &|earlier| restore_once(ctx, batch_id, original, earlier));
    doubt_after(ctx, Path::new(&original.original_path), &outcome);
    outcome
}

/// One transaction of [`restore_file`].
fn restore_once(
    ctx: &CommitContext<'_>,
    batch_id: &str,
    original: &BackupRecord,
    earlier: &Cell<Option<String>>,
) -> FileOutcome {
    if let Err(e) = ctx.at(Step::Begun) {
        return FileOutcome::Failed(e);
    }
    let photo = Path::new(&original.original_path);
    let lock = match locked_listed(ctx, photo) {
        Ok(lock) => lock,
        Err(outcome) => return outcome,
    };
    let names = lock.listed().unwrap_or_default();
    let refused = |code, message: &str| FileOutcome::Refused(Refusal::new(code, message));
    let Some(committed) = original.committed_sha256.as_deref() else {
        return refused(
            RefusalCode::BackupFailed,
            "This retained original belongs to a write that was never finished.",
        );
    };
    let now = match fsops::identity(photo) {
        Ok(Some(now)) => now,
        Ok(None) => {
            return FileOutcome::Conflict(Conflict::new(
                ConflictCode::SourceMissing,
                "This photo is not there any more. Its retained original is kept. Use the Recovery view to restore it.",
            ));
        }
        Err(e) => return FileOutcome::Failed(e),
    };
    if !now.regular || now.links > 1 {
        return refused(
            RefusalCode::NotAPlainFile,
            "This is a link or a file with more than one name; it is not replaced.",
        );
    }
    if let Some(refusal) = fsops::not_replaceable(photo, &now) {
        return FileOutcome::Refused(refusal);
    }
    // Read whole once: its hash, and the bytes that its retained copy is made of.
    let (current_bytes, current) = match read_photo(photo) {
        Ok(read) => read,
        Err(e) => return unreadable(photo, e),
    };
    if current == original.sha256 {
        // Already the original: nothing to do, and nothing to retain.
        return match ctx.store.set_backup_state(&original.id, "restored") {
            Ok(()) => FileOutcome::NoOp,
            Err(e) => FileOutcome::Failed(e),
        };
    }
    if current != committed {
        return FileOutcome::Conflict(Conflict::new(
            ConflictCode::SourceChanged,
            "This photo changed after FastTagger wrote it. It is not replaced; its retained original is kept.",
        ));
    }
    // Read whole once too: its hash, and the bytes of the prepared file.
    let kept = Path::new(&original.backup_path);
    let kept_bytes = match read_photo(kept) {
        Ok((bytes, sha256)) if sha256 == original.sha256 => bytes,
        _ => {
            return refused(
                RefusalCode::BackupFailed,
                "The retained original of this photo is missing or damaged, so it cannot be restored. The photo stays as it is.",
            );
        }
    };
    let Some(folder) = photo.parent() else {
        return FileOutcome::Failed(Error::internal("the photo has no folder"));
    };
    let _space = match enough_space_in(ctx, folder, now.size.max(original.size)) {
        Ok(held) => held,
        Err(outcome) => return outcome,
    };
    let protection = match admit_held(ctx, folder, photo, Some(lock.folder())) {
        Ok(protection) => protection,
        Err(refusal) => return FileOutcome::Refused(refusal),
    };
    let _name = match hold_name_listed(photo, names) {
        Ok(held) => held,
        Err(refusal) => return FileOutcome::Refused(refusal),
    };

    let reserved = match reserve(photo, &original.original_path, batch_id, now.size, &current) {
        Ok(reserved) => reserved,
        Err(outcome) => return outcome,
    };
    let Reserved {
        transaction_id,
        staging_dir,
        backup,
        moved_aside,
    } = reserved;
    let mut tx = Transaction {
        ctx,
        protection,
        record: TransactionRecord {
            id: transaction_id,
            batch_id: batch_id.to_string(),
            kind: "restore".to_string(),
            path: original.original_path.clone(),
            state: TxState::Preparing,
            source: VerifiedRevision {
                identity: now,
                sha256: current,
            },
            staging_dir: text(&staging_dir),
            prepared_path: None,
            prepared_sha256: None,
            written_ns: None,
            backup_id: Some(backup.id.clone()),
            backup_path: Some(backup.backup_path.clone()),
            backup_sha256: None,
            api_backup_path: moved_aside,
            api_backup_removed_ms: None,
            operation_ids: Vec::new(),
            backend: "exact copy".to_string(),
            footprint_version: FOOTPRINT_VERSION,
            plan: None,
            restores_backup: Some(original.id.clone()),
            detail: String::new(),
            created_ms: now_ms(),
        },
    };
    if let Err(e) = tx.save(TxState::Preparing, "the restore is recorded") {
        return FileOutcome::Failed(e);
    }
    if let Err(e) = ctx.at(Step::Recorded) {
        return tx.interrupted(e);
    }
    // Prepare: the retained original's bytes and attributes, copied. The metadata backend is not
    // involved. The new file is written, given the attributes, flushed after all of it, and read
    // back whole through the handle that flushed it.
    // In the transaction's own staging folder, which is new (one folder, as for a write).
    let prepared = staging_dir.join(format!("prepared.{}", extension_of(photo)));
    let copied = create_work_dir(&staging_dir, protection)
        .and_then(|()| write_new(&prepared, &kept_bytes))
        .and_then(|()| {
            let of_kept = fsops::attributes(kept)?;
            fsops::give_attributes(kept, &of_kept, &prepared, Modified::Kept)?;
            let flushed = fsops::open_flushed(&prepared)?;
            let (sha256, _) = fsops::sha256_open(&flushed, &prepared)?;
            Ok((sha256, of_kept))
        });
    tx.record.prepared_path = Some(text(&prepared));
    if let Err(e) = ctx.at(Step::Prepared) {
        return tx.interrupted(e);
    }
    // Verify: the staged restore is the retained original, byte for byte.
    let (prepared_sha256, kept_attributes) = match copied {
        Ok((sha256, of_kept)) if sha256 == original.sha256 => (sha256, of_kept),
        Ok(_) => {
            return tx.end(
                TxState::Failed,
                "the copy of the retained original is not exact",
                refused(
                    RefusalCode::VerificationFailed,
                    "The copy of the retained original is not exact, so the photo stays as it is.",
                ),
            );
        }
        Err(e) => {
            return tx.end(
                TxState::PreparationFailed,
                "the retained original could not be copied",
                FileOutcome::Failed(e),
            );
        }
    };
    tx.record.prepared_sha256 = Some(prepared_sha256.clone());
    if let Err(e) = ctx.at(Step::PreparedFlushed) {
        return tx.interrupted(e);
    }
    if let Err(e) = tx.save(
        TxState::Prepared,
        "the copy of the retained original is flushed and verified",
    ) {
        return tx.interrupted(e);
    }
    if let Err(e) = ctx.at(Step::PreparedRecorded).and_then(|()| ctx.at(Step::Verified)) {
        return tx.interrupted(e);
    }
    commit_prepared(
        &mut tx,
        Commit {
            photo,
            lock: &lock,
            prepared,
            prepared_sha256,
            source_bytes: &current_bytes,
            photo_attributes: None,
            backup,
            earlier,
            reference: Some((kept, &kept_attributes)),
            operations: &[],
            restored: Some(original),
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Recovery (SPEC.md §8.6 "Recovery decision table")

/// What is at a transaction's destination now, compared with the two revisions the journal knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seen {
    /// The prepared revision: the replace happened.
    Prepared,
    /// The revision the transaction set out to replace: the replace did not happen.
    Original,
    /// Something else: another program changed the photo.
    Other,
    Missing,
}

/// What recovery found on disk for one transaction. Every field comes from reading files, not
/// from the journal's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Observation {
    pub destination: Seen,
    /// The retained copy exists and has the bytes of the replaced revision.
    pub backup_valid: bool,
    /// The staged output exists and has the bytes that were recorded for it.
    pub staged_valid: bool,
    /// Where the replace keeps the replaced photo next to its place (Windows): that file exists
    /// and has the bytes of the replaced revision.
    #[serde(default)]
    pub moved_aside_valid: bool,
}

/// What recovery does with a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// The replace happened and the retained copy is good: `COMMITTED`. The replace is not repeated.
    Finalise,
    /// The destination is still the replaced revision: the transaction ends, the intent stays
    /// pending, and nothing is replayed automatically.
    BackToPending,
    /// The destination is neither revision: `CONFLICT`, all evidence kept.
    Conflict,
    /// The destination is gone and the retained copy is good: `NEEDS_RECOVERY`, a reviewed
    /// restore is offered.
    OfferRestore,
    /// The replace happened but the retained copy is missing or damaged: `NEEDS_RECOVERY`,
    /// no restore is possible.
    RestoreUnavailable,
    /// Anything else: `NEEDS_RECOVERY`, all evidence kept, the user reviews.
    Review,
}

/// The recovery decision table of SPEC.md §8.6, as one function of what is on disk.
///
/// | Destination | Retained copy | Decision |
/// |---|---|---|
/// | prepared revision | valid | finalise; no second replace |
/// | prepared revision | missing or damaged | needs recovery; restore unavailable |
/// | replaced revision | any | back to pending; no replay (whether the staged output is there or not, and after a failed preparation) |
/// | neither | any | conflict; keep everything |
/// | missing | valid | needs recovery; offer a safe restore |
/// | missing | missing or damaged, but the replaced photo itself is intact under the name that the replace gave it (Windows) | needs recovery; offer a safe restore |
/// | missing | missing or damaged | needs recovery; review |
pub fn decide(seen: &Observation) -> Decision {
    match (seen.destination, seen.backup_valid) {
        (Seen::Prepared, true) => Decision::Finalise,
        (Seen::Prepared, false) => Decision::RestoreUnavailable,
        (Seen::Original, _) => Decision::BackToPending,
        (Seen::Other, _) => Decision::Conflict,
        (Seen::Missing, true) => Decision::OfferRestore,
        (Seen::Missing, false) if seen.moved_aside_valid => Decision::OfferRestore,
        (Seen::Missing, false) => Decision::Review,
    }
}

fn has_bytes(path: Option<&str>, sha256: Option<&str>) -> bool {
    match (path, sha256) {
        (Some(path), Some(sha256)) => sha256_file(Path::new(path)).is_ok_and(|(found, _)| found == sha256),
        _ => false,
    }
}

/// Looks at the files of a transaction.
pub fn observe(record: &TransactionRecord) -> Result<Observation> {
    Ok(Observation {
        destination: destination_of(record)?,
        backup_valid: has_bytes(record.backup_path.as_deref(), Some(&record.source.sha256)),
        staged_valid: has_bytes(record.prepared_path.as_deref(), record.prepared_sha256.as_deref()),
        moved_aside_valid: has_bytes(record.api_backup_path.as_deref(), Some(&record.source.sha256)),
    })
}

/// What is at a transaction's destination, read whole.
fn destination_of(record: &TransactionRecord) -> Result<Seen> {
    let photo = Path::new(&record.path);
    Ok(match fsops::identity(photo)? {
        None => Seen::Missing,
        Some(_) => seen_by_content(record, &sha256_file(photo)?.0),
    })
}

/// Which revision of a transaction's destination has the content hash `now`. The replaced revision is
/// looked for first: if a prepared file ever had the very same bytes, nothing was changed by a
/// replace, and the intent stays pending.
fn seen_by_content(record: &TransactionRecord, now: &str) -> Seen {
    if now == record.source.sha256 {
        Seen::Original
    } else if record.prepared_sha256.as_deref() == Some(now) {
        Seen::Prepared
    } else {
        Seen::Other
    }
}

/// [`observe`] right after a replace that reported success, for the confirmation. The destination is
/// read whole, and so is the photo that a Windows replace kept. The retained copy was read back whole
/// a moment before the replace; it is valid when it is still the file that the transaction left
/// (`retained`, its identity then: the same file, size and modification time), and it is not read
/// again. The staged file is not looked for: the replace took it. On a share this is two reads of
/// the photo and their round trips fewer.
///
/// The destination's attributes (as [`fsops::attributes_like`] `like` reads them; `None` where
/// nothing is there) are read through the handle that its content is read through: of the file that
/// is there, and not of the one that the replace took the place of, which a client of a share can
/// still give for the name a moment after the rename.
fn observe_replaced(
    record: &TransactionRecord,
    retained: &FileIdentity,
    like: &fsops::Attributes,
) -> Result<(Observation, Option<fsops::Attributes>)> {
    let backup = record.backup_path.as_deref().map(Path::new);
    let backup_valid =
        backup.is_some_and(|backup| matches!(fsops::identity(backup), Ok(Some(now)) if now == *retained));
    let photo = Path::new(&record.path);
    let (destination, attributes) = match std::fs::File::open(photo) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Seen::Missing, None),
        Err(e) => return Err(Error::io("opening the photo to read it back", photo, &e)),
        Ok(file) => {
            let (now, _) = fsops::sha256_open(&file, photo)?;
            let attributes = fsops::attributes_of_open(&file, photo, like)?;
            (seen_by_content(record, &now), Some(attributes))
        }
    };
    let seen = Observation {
        destination,
        backup_valid,
        staged_valid: false,
        moved_aside_valid: has_bytes(record.api_backup_path.as_deref(), Some(&record.source.sha256)),
    };
    Ok((seen, attributes))
}

/// What recovery found and did for one transaction, for the Recovery view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recovered {
    pub transaction_id: String,
    pub path: String,
    /// `write` or `restore`.
    pub kind: String,
    pub observation: Option<Observation>,
    pub decision: Option<Decision>,
    pub state: TxState,
    pub detail: String,
}

fn backup_of(record: &TransactionRecord, state: &str, committed: Option<String>) -> Option<BackupRecord> {
    Some(BackupRecord {
        id: record.backup_id.clone()?,
        transaction_id: record.id.clone(),
        batch_id: record.batch_id.clone(),
        original_path: record.path.clone(),
        backup_path: record.backup_path.clone()?,
        sha256: record.source.sha256.clone(),
        size: record.source.identity.size,
        committed_sha256: committed,
        state: state.to_string(),
        created_ms: record.created_ms,
        removed_ms: None,
    })
}

/// The record of the copy that a transaction which ends now without a replace retained (`valid`:
/// it is there, with the bytes of the replaced revision), where the copy has none: the transaction
/// stopped after the copy was made and before the journal's `COMMITTING` recorded it. The copy stays,
/// as every retained original does, and the user finds it with its batch and can have it removed
/// (SPEC.md §8.8). Its record says `reserved`, so it is offered for no restore. A record that there is
/// already stays as it is.
fn unrecorded_copy(store: &Store, record: &TransactionRecord, valid: bool) -> Result<Option<BackupRecord>> {
    match backup_of(record, "reserved", None) {
        Some(copy) if valid => Ok(store.backup(&copy.id)?.is_none().then_some(copy)),
        _ => Ok(None),
    }
}

/// Applies a decision to the journal. Files are only ever removed from a staging folder whose
/// transaction ended without touching the destination.
fn settle(
    ctx: &CommitContext<'_>,
    record: &mut TransactionRecord,
    seen: Observation,
    decision: Decision,
) -> Result<()> {
    let (state, detail) = match decision {
        Decision::Finalise => (
            TxState::Committed,
            "recovered: the replace had happened; finalised without repeating it",
        ),
        Decision::BackToPending if seen.staged_valid => (
            TxState::Failed,
            "recovered: interrupted before the replace; the photo is as it was and the edits are still pending",
        ),
        Decision::BackToPending => (
            TxState::Failed,
            "recovered: interrupted while preparing; the photo is as it was and the edits are still pending",
        ),
        Decision::Conflict => (
            TxState::Conflict,
            "the photo is neither the original nor the prepared file; everything is kept for a review",
        ),
        Decision::OfferRestore if seen.backup_valid => (
            TxState::NeedsRecovery,
            "the photo is missing; its retained original is intact and can be restored",
        ),
        Decision::OfferRestore => (
            TxState::NeedsRecovery,
            "the photo is missing; the replace left it intact under another name, and it can be restored",
        ),
        Decision::RestoreUnavailable => (
            TxState::NeedsRecovery,
            "the photo holds the new version, but its retained original is missing or damaged; no restore is possible",
        ),
        Decision::Review => (
            TxState::NeedsRecovery,
            "the photo is missing and no intact copy was found in the expected place",
        ),
    };
    // A transaction that still waits for the same review gets no new journal event at every start.
    let already_recorded = record.state == state && record.detail == detail;
    record.state = state;
    record.detail = detail.to_string();
    // "Verify and finalise": the content is the prepared file's; the attributes must be the
    // expected ones too, as in the transaction's own confirmation.
    if decision == Decision::Finalise
        && let Some(problem) = attribute_problem(ctx, record)
    {
        let detail = format!("the photo holds the new version, but {problem}");
        let already_recorded = record.detail == detail;
        record.state = TxState::NeedsRecovery;
        record.detail = detail;
        return if already_recorded {
            Ok(())
        } else {
            ctx.store.save_transaction(record, None, None)
        };
    }
    match decision {
        Decision::Finalise => {
            let backup = backup_of(record, "retained", record.prepared_sha256.clone());
            ctx.store
                .save_transaction(record, backup.as_ref(), Some(&record.operation_ids))?;
            if let Some(restored) = &record.restores_backup {
                ctx.store.set_backup_state(restored, "restored")?;
            }
            remove_settled_staging(record, true);
        }
        Decision::BackToPending => {
            let copy = unrecorded_copy(ctx.store, record, seen.backup_valid)?;
            ctx.store.save_transaction(record, copy.as_ref(), None)?;
            remove_settled_staging(record, false);
        }
        _ if already_recorded => {}
        _ => ctx.store.save_transaction(record, None, None)?,
    }
    Ok(())
}

/// Removes the staging folder of a transaction that recovery settled, after its replace
/// (`replaced`) or before it. It stays where the system says that the drive needs a check
/// ([`fsops::leftovers_stay`]), and after a replace where the prepared file is still in it: the
/// replace moved that file, so such an entry is one that a power cut left on a file system without
/// a journal, on the clusters that the photo has now (seen on exFAT). To remove it would free them.
/// What stays is a leftover for the explicit clean-up ([`clean_staging`]).
fn remove_settled_staging(record: &TransactionRecord, replaced: bool) {
    let still_there = |path: &String| std::fs::symlink_metadata(path).is_ok();
    if replaced && record.prepared_path.as_ref().is_some_and(still_there) {
        return;
    }
    let may_go = Path::new(&record.path)
        .parent()
        .is_some_and(|folder| matches!(fsops::leftovers_stay(folder), Ok(None)));
    if may_go {
        let _ = fsops::remove_own_tree(Path::new(&record.staging_dir));
    }
}

/// Why the destination's attributes are not the ones the transaction had to leave there, if so.
/// The reference is the retained copy of what was replaced (a write) or the retained original
/// that was put back (a restore).
fn attribute_problem(ctx: &CommitContext<'_>, record: &TransactionRecord) -> Option<String> {
    let reference = match &record.restores_backup {
        Some(id) => ctx.store.backup(id).ok().flatten().map(|backup| backup.backup_path),
        None => record.backup_path.clone(),
    };
    let Some(reference) = reference else {
        return Some("there is no file to compare its attributes with".to_string());
    };
    // As in the transaction's own confirmation: first what the replace itself changed.
    let (reference, photo) = (Path::new(&reference), Path::new(&record.path));
    let modified = expected_time(record);
    match fsops::after_replace(reference, photo).and_then(|()| fsops::attribute_differences(reference, photo, modified))
    {
        Ok(differences) if differences.is_empty() => None,
        Ok(differences) => Some(format!(
            "its attributes are not the expected ones: {}",
            differences.join(", ")
        )),
        Err(e) => Some(format!("its attributes cannot be compared: {}", e.message)),
    }
}

/// Reconciles every transaction that may have been interrupted with what is on disk (SPEC.md
/// §8.9). It never replays a replace and never discards a file that could be the
/// only copy of a version. A transaction whose photo another process is working on is left alone.
pub fn recover(ctx: &CommitContext<'_>) -> Result<Vec<Recovered>> {
    let mut report = Vec::new();
    for mut record in ctx.store.open_transactions()? {
        let mut item = Recovered {
            transaction_id: record.id.clone(),
            path: record.path.clone(),
            kind: record.kind.clone(),
            observation: None,
            decision: None,
            state: record.state,
            detail: String::new(),
        };
        // One transaction that cannot be looked at now (its volume is away, another process
        // holds it) stays open for the next start and does not keep the others from being
        // reconciled.
        match fsops::lock_writer(ctx.lock_dir, Path::new(&record.path)) {
            Ok(Some(_lock)) => {
                let settled = observe(&record).and_then(|seen| {
                    let decision = decide(&seen);
                    settle(ctx, &mut record, seen, decision).map(|()| (seen, decision))
                });
                match settled {
                    Ok((seen, decision)) => {
                        item.observation = Some(seen);
                        item.decision = Some(decision);
                        item.state = record.state;
                        item.detail = record.detail.clone();
                        // What the transaction itself would have done last. What an earlier one
                        // left behind is never removed at a start.
                        if record.state == TxState::Committed {
                            let _ = remove_moved_aside(ctx, &mut record, false);
                        }
                    }
                    Err(e) => item.detail = format!("it could not be checked: {}", e.message),
                }
            }
            Ok(None) => item.detail = "another FastTagger is working on this photo".to_string(),
            Err(e) => item.detail = format!("the writer lock could not be taken: {}", e.message),
        }
        report.push(item);
    }
    Ok(report)
}

/// What the user chose for a transaction that needs a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// Put the retained copy back where the photo is missing. Never over a file that is there.
    PutBack,
    /// Leave the files as they are and close the transaction.
    AcceptCurrent,
}

/// Carries out a reviewed resolution of a transaction in `NEEDS_RECOVERY` or `CONFLICT`.
pub fn resolve(ctx: &CommitContext<'_>, transaction_id: &str, resolution: Resolution) -> Result<Recovered> {
    let mut record = ctx
        .store
        .transaction(transaction_id)?
        .ok_or_else(|| Error::invalid("there is no such transaction"))?;
    if !matches!(record.state, TxState::NeedsRecovery | TxState::Conflict) {
        return Err(Error::invalid("this transaction does not wait for a decision"));
    }
    let photo = PathBuf::from(&record.path);
    let _lock = fsops::lock_writer(ctx.lock_dir, &photo)?
        .ok_or_else(|| Error::new(ErrorKind::Busy, "another FastTagger is working on this photo"))?;
    let seen = observe(&record)?;
    // A reviewed transaction is closed: `COMMITTED` when the photo holds the new version, and
    // `FAILED` (nothing was committed) otherwise. Neither is looked at by recovery again.
    let (state, detail) = match (resolution, seen.destination) {
        (Resolution::PutBack, Seen::Missing) if seen.backup_valid || seen.moved_aside_valid => {
            // The copy that FastTagger retained, or else the replaced photo itself where the
            // replace left it. Whichever it is stays where it is: a copy of it is published.
            let (surviving, detail) = if seen.backup_valid {
                (
                    &record.backup_path,
                    "resolved: the retained original was restored where the photo was missing",
                )
            } else {
                (
                    &record.api_backup_path,
                    "resolved: the copy that the interrupted replace left was restored where the photo was missing",
                )
            };
            let surviving = surviving.clone().unwrap_or_default();
            publish_missing(ctx, &photo, Path::new(&surviving), &record.source.sha256)
                .inspect_err(|_| doubt_folder_of(ctx, &photo))?;
            (TxState::Failed, detail)
        }
        (Resolution::PutBack, Seen::Missing) => {
            return Err(Error::new(
                ErrorKind::Io,
                "the retained original of this photo is missing or damaged",
            ));
        }
        (Resolution::PutBack, _) => {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a file is at the photo's place, and it is never overwritten here",
            ));
        }
        (Resolution::AcceptCurrent, Seen::Prepared) => (TxState::Committed, "resolved: the new version is accepted"),
        (Resolution::AcceptCurrent, Seen::Original) => (TxState::Failed, "resolved: the photo is as it was"),
        (Resolution::AcceptCurrent, Seen::Other) => {
            (TxState::Failed, "resolved: the photo's present content is accepted")
        }
        (Resolution::AcceptCurrent, Seen::Missing) => (
            TxState::Failed,
            "resolved: the photo is gone and that is accepted; a retained original, if there is one, is kept",
        ),
    };
    record.state = state;
    record.detail = detail.to_string();
    if state == TxState::Committed {
        // Without an intact retained original there is no record of one: no restore is offered.
        let backup = backup_of(&record, "retained", record.prepared_sha256.clone()).filter(|_| seen.backup_valid);
        ctx.store
            .save_transaction(&record, backup.as_ref(), Some(&record.operation_ids))?;
        if let Some(restored) = &record.restores_backup {
            ctx.store.set_backup_state(restored, "restored")?;
        }
    } else {
        // The copy is still there where it was put back: a copy of it was published.
        let copy = unrecorded_copy(ctx.store, &record, seen.backup_valid)?;
        ctx.store.save_transaction(&record, copy.as_ref(), None)?;
    }
    Ok(Recovered {
        transaction_id: record.id.clone(),
        path: record.path.clone(),
        kind: record.kind.clone(),
        observation: Some(seen),
        decision: None,
        state: record.state,
        detail: record.detail,
    })
}

/// Missing-destination recovery (SPEC.md §9.8): the surviving copy stays where it is, an
/// independent copy is made and flushed, and it is published with a rename that fails if a
/// file has appeared at the destination. The caller holds the writer lock. A folder that does not
/// pass its check gets nothing, as in a write, and neither does one without that rename (SPEC.md
/// §9.6): the surviving copy is never published any other way, and no `std::fs::rename` is used.
fn publish_missing(ctx: &CommitContext<'_>, destination: &Path, surviving: &Path, sha256: &str) -> Result<()> {
    let folder = destination
        .parent()
        .ok_or_else(|| Error::internal("the destination has no folder"))?;
    // The place is looked at twice: before the copy is made, so that a refused recovery leaves
    // nothing behind, and again just before the publish, which itself overwrites nothing.
    let free = || match fsops::identity(destination)? {
        None => Ok(()),
        Some(_) => Err(Error::new(
            ErrorKind::InvalidInput,
            "a file has appeared at the photo's place; it is not overwritten",
        )
        .at(destination)),
    };
    free()?;
    let protection =
        admit_placing(ctx, folder, surviving, no_put_back).map_err(|refusal| Error::from(refusal).at(folder))?;
    let staging = folder
        .join(WORK_FOLDER)
        .join(STAGING)
        .join(format!("recover-{}", new_id()?));
    create_work_dir(&staging, protection)?;
    let copy = staging.join(format!("recovered.{}", extension_of(destination)));
    let (copied, _) = fsops::copy_new_flushed(surviving, &copy)?;
    if copied != sha256 {
        return Err(Error::new(ErrorKind::Io, "the copy of the surviving file is not exact").at(surviving));
    }
    fsops::copy_attributes(surviving, &copy, Modified::Kept)?;
    fsops::flush_path(&copy)?;
    free()?;
    fsops::publish_new(&copy, destination)?;
    // The folder that the copy left goes first, as after a replace ([`remove_left_staging`]).
    let staging_gone = fsops::remove_own_dir_written(&staging).is_ok();
    fsops::sync_dir(folder);
    let (published, _) = sha256_file(destination)?;
    if published != sha256 {
        return Err(Error::new(ErrorKind::Io, "the published file is not the surviving copy").at(destination));
    }
    // The attributes are verified too (SPEC.md §9.8). One may have changed in the rename: Windows
    // gives a file that takes the name of one that was deleted a moment before that one's creation
    // time (observed on NTFS, exFAT and a share). It is set right, and then all of them must be.
    let differences = || fsops::attribute_differences(surviving, destination, Modified::Kept);
    if !differences()?.is_empty() {
        fsops::copy_attributes(surviving, destination, Modified::Kept)?;
        fsops::flush_path(destination)?;
    }
    let differences = differences()?;
    if !differences.is_empty() {
        let what = format!(
            "the photo is back in its place, but not with everything that it had: {}",
            differences.join(", ")
        );
        return Err(Error::new(ErrorKind::Io, what).at(destination));
    }
    // The copy has become the photo; a companion that it had and the system did not take along
    // is the only thing that may be left.
    if !staging_gone {
        let _ = fsops::remove_own_dir(&staging);
    }
    Ok(())
}

/// A Windows replace-backup found in a folder: an original that `ReplaceFileW` moved aside
/// (SPEC.md §9.4). Its name says where it belongs, so it can be found without the database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiBackup {
    pub backup_path: String,
    pub original_path: String,
    pub transaction_id: String,
    /// Whether a file is at the original's place now.
    pub destination_exists: bool,
}

/// The replace-backup name of a photo for a transaction: a sibling whose name can be turned
/// back into the photo's. `None` when the name would be too long for a file name.
pub fn api_backup_path(photo: &Path, transaction_id: &str) -> Option<PathBuf> {
    let name = photo.file_name()?.to_str()?;
    let backup = format!("{name}{API_BACKUP_MARK}{transaction_id}");
    // A name ends at 255 UTF-16 units on NTFS, and at 255 bytes on the usual Unix file systems.
    let length = if cfg!(windows) {
        backup.encode_utf16().count()
    } else {
        backup.len()
    };
    (length <= 255).then(|| photo.with_file_name(backup))
}

/// The photo and the transaction that a path with the name of a replace-backup belongs to; the
/// reverse of [`api_backup_path`]. `None` for any other name.
fn api_backup_of(backup: &Path) -> Option<(PathBuf, String)> {
    // Lossy: a photo whose name is not Unicode has no replace-backup, and what looks like one is
    // listed all the same.
    let name = backup.file_name()?.to_string_lossy().into_owned();
    let (original, id) = name.rsplit_once(API_BACKUP_MARK)?;
    let plausible = id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && !original.is_empty();
    plausible.then(|| (backup.with_file_name(original), id.to_string()))
}

/// Finds replace-backups in a folder. Every entry is looked at, whatever its extension: the
/// browser's filter must not hide a photo that only survives under this name (SPEC.md §17.3).
pub fn scan_api_backups(folder: &Path) -> Result<Vec<ApiBackup>> {
    let entries = std::fs::read_dir(folder).map_err(|e| Error::io("looking for interrupted replaces", folder, &e))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io("looking for interrupted replaces", folder, &e))?;
        // The AppleDouble companion of one is no photo.
        if fsops::is_apple_double(&entry.file_name()) {
            continue;
        }
        let Some((original_path, transaction_id)) = api_backup_of(&entry.path()) else {
            continue;
        };
        // Asked of the entry itself, without following a link (`lstat` on Unix): the type that a
        // listing gives with the name can be wrong, and a Mac's SMB client gives a link that of a
        // plain file.
        if !entry.metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        found.push(ApiBackup {
            backup_path: text(&entry.path()),
            destination_exists: fsops::identity(&original_path)?.is_some(),
            original_path: text(&original_path),
            transaction_id,
        });
    }
    found.sort_by(|a, b| a.backup_path.cmp(&b.backup_path));
    Ok(found)
}

/// Puts the replace-backup at `backup` back at its original's place, when nothing is there (a
/// reviewed recovery, also without any journal record). Where it belongs comes from its own name
/// and from nothing that a caller says: a file with any other name is refused, and so is what is
/// no plain file. An existing destination is never overwritten; the backup itself is kept.
pub fn recover_api_backup(ctx: &CommitContext<'_>, backup: &Path) -> Result<()> {
    let refused = |code, why: &str| Error::from(Refusal::new(code, why)).at(backup);
    let (destination, _) = api_backup_of(backup).ok_or_else(|| {
        refused(
            RefusalCode::NotRecorded,
            "this is not a copy that an interrupted replace left",
        )
    })?;
    if !fsops::identity(backup)?.is_some_and(|found| found.regular) {
        return Err(refused(
            RefusalCode::NotTheRecordedFile,
            "the copy that the interrupted replace left is not there, or it is no plain file",
        ));
    }
    let _lock = fsops::lock_writer(ctx.lock_dir, &destination)?
        .ok_or_else(|| Error::new(ErrorKind::Busy, "another FastTagger is working on this photo"))?;
    let (sha256, _) = sha256_file(backup)?;
    publish_missing(ctx, &destination, backup, &sha256).inspect_err(|_| doubt_folder_of(ctx, &destination))?;
    told_elsewhere(ctx.store, "put_back");
    Ok(())
}

/// Tells every other FastTagger on the store that something among the photos changed that no record
/// shows, so that its Recovery view is read again. The change itself is done: when the
/// store cannot record it, the others show the old view until their next look, and nothing more.
fn told_elsewhere(store: &Store, kind: &str) {
    // Nothing to undo, and nothing to report as a failure of what was done.
    store.note_disk_change(kind).ok();
}

/// Removes the photo that the replace of a finished transaction kept next to the new one (Windows;
/// SPEC.md §9.4, §17.3). The caller holds the photo's writer lock, and says with
/// `flushed` whether it has itself flushed the photo, its folder and the retained copy.
///
/// The file is "extra recovery evidence, not part of the user's version history". A committed write
/// leaves no file of FastTagger's beside the photos, on every file system, and so it goes once the
/// photo can be had without it, whatever happens next: the photo is in its place and forced to the
/// disk with its folder, and the retained original is there, with the same bytes and the same
/// attributes, and forced to the disk too. A folder is forced to the disk as far as its file system
/// can do it: a share may not sync folders, and there its files are what is forced. Should the
/// replace still be lost, the retained original has the photo. The file that goes is the recorded
/// one, by its identity and its content (on FAT and exFAT by all of its identity but the number that
/// a rename changes there); it is held open from the check to its removal, so that it is no other.
/// What cannot be established keeps it.
///
/// The journal says so before the file goes. An interruption leaves a complete file or none.
fn remove_moved_aside(ctx: &CommitContext<'_>, record: &mut TransactionRecord, flushed: bool) -> Result<Removal> {
    use RefusalCode::{BackupFailed, NeededForRecovery, NotRecorded, NotTheRecordedFile};
    let photo = PathBuf::from(&record.path);
    let (Some(aside), Some(folder)) = (record.api_backup_path.clone().map(PathBuf::from), photo.parent()) else {
        return refuse_removal(NotRecorded, "no replace kept a photo");
    };
    let its_name = aside.file_name().is_some_and(|name| {
        let end = format!("{API_BACKUP_MARK}{}", record.id);
        name.to_string_lossy().ends_with(&end)
    });
    if aside.parent() != Some(folder) || !its_name {
        return refuse_removal(
            NotTheRecordedFile,
            "the record does not name a place where a replace keeps a photo",
        );
    }
    if record.state.is_open() || record.state == TxState::Conflict {
        return refuse_removal(
            NeededForRecovery,
            "the write or restore that it is of is not settled; decide in the Recovery view first",
        );
    }
    if !fsops::identity(&photo)?.is_some_and(|found| found.regular) {
        return refuse_removal(
            NeededForRecovery,
            "its photo is not there any more, and this may be the only copy that is left",
        );
    }
    let backup = match &record.backup_id {
        Some(id) => ctx.store.backup(id)?,
        None => None,
    };
    let Some(backup) = backup.filter(|backup| backup.sha256 == record.source.sha256 && backup.removed_ms.is_none())
    else {
        return refuse_removal(BackupFailed, "there is no retained original with the same content");
    };
    let batch_dir = match retained_copy(&backup)? {
        Ok((batch_dir, _)) => batch_dir,
        Err(why) => {
            return refuse_removal(
                BackupFailed,
                format!("the retained original cannot be relied on: {why}"),
            );
        }
    };
    let copy = Path::new(&backup.backup_path);
    let Some(held) = fsops::hold(&aside)? else {
        return refuse_removal(NotTheRecordedFile, "it is not there any more");
    };
    let mut found = held.revision()?;
    if fsops::renames_renumber(folder)? {
        // There the replace may have given the photo a new number with its new name: it is told
        // by its name, its content, its size, its time and its flags, and the retained original
        // must have the same (below).
        found.identity.file = record.source.identity.file;
    }
    if found != record.source {
        return refuse_removal(
            NotTheRecordedFile,
            "the file in its place is not the photo that the replace kept; it is left alone",
        );
    }
    let differences = fsops::attribute_differences(&aside, copy, Modified::Kept)?;
    if !differences.is_empty() {
        return refuse_removal(
            BackupFailed,
            format!(
                "it has other attributes than the retained original: {}",
                differences.join(", ")
            ),
        );
    }
    let flushed = flushed
        || (fsops::flush_path(&photo).is_ok()
            && fsops::sync_dir_where_supported(folder)
            && fsops::flush_path(copy).is_ok()
            && fsops::sync_dir_where_supported(&batch_dir));
    if !flushed {
        return removal_failed("the photo, its retained original or their folders could not be forced to the disk");
    }

    let bytes = record.source.identity.size;
    let detail = std::mem::replace(
        &mut record.detail,
        "the photo that the replace kept is removed; its retained original was verified".to_string(),
    );
    record.api_backup_removed_ms = Some(now_ms());
    ctx.store.save_transaction(record, None, None)?;
    ctx.at(Step::ReplacedRemovalRecorded)?;
    if let Err(e) = held.remove() {
        // It is still there, as before.
        record.api_backup_removed_ms = None;
        record.detail = detail;
        ctx.store.save_transaction(record, None, None)?;
        return removal_failed(format!("it could not be removed: {}", e.message));
    }
    // Its AppleDouble companion goes with it, as with every file of FastTagger's own; the photo's
    // own companion stays.
    fsops::remove_companion(&aside);
    ctx.at(Step::ReplacedRemoved)?;
    Ok(Removal::Removed { bytes })
}

/// Removes the photo that the replace of one finished transaction kept next to the new one, because
/// the user asked for it (SPEC.md §8.8 "Cleanup is explicit"): what a write could not remove
/// itself, or what was left before FastTagger removed these files. The conditions are the same as
/// in a write, and nothing of the photo may be open or wait for a review.
pub fn remove_replaced(ctx: &CommitContext<'_>, transaction_id: &str) -> Result<Removal> {
    let Some(record) = ctx.store.transaction(transaction_id)? else {
        return refuse_removal(RefusalCode::NotRecorded, "FastTagger has no record of this file");
    };
    let Some(_lock) = fsops::lock_writer(ctx.lock_dir, Path::new(&record.path))? else {
        return Ok(removal_writer_active());
    };
    // Under the lock nothing changes the records of this photo.
    let Some(mut record) = ctx.store.transaction(transaction_id)? else {
        return refuse_removal(RefusalCode::NotRecorded, "FastTagger has no record of this file");
    };
    if Unsettled::load(ctx.store, None)?.needs_photo(&record.path) {
        return refuse_removal(
            RefusalCode::NeededForRecovery,
            "an interrupted write or restore of this photo needs it; decide in the Recovery view first",
        );
    }
    remove_moved_aside(ctx, &mut record, false)
}

/// The files that a folder check left among the photos because it was interrupted. Every name is
/// one that only the check makes: the mark, 32 hexadecimal digits, and one of its three ends. The
/// AppleDouble companion of one is the check's too ([`fsops::is_apple_double`]); it is listed
/// alone only where its file is not there ([`alone`]).
fn leftover_check_files(folder: &Path) -> Vec<PathBuf> {
    let is_one = |name: &str| {
        let name = name.strip_prefix("._").unwrap_or(name);
        name.strip_prefix(CHECK_MARK)
            .and_then(|rest| rest.split_at_checked(32))
            .is_some_and(|(id, end)| id.bytes().all(|b| b.is_ascii_hexdigit()) && matches!(end, "" | ".old" | ".new"))
    };
    std::fs::read_dir(folder)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_str().is_some_and(is_one))
                // Without following a link, and not by the listing's own type (a Mac's SMB client
                // gives a link that of a plain file).
                .filter(|entry| entry.metadata().is_ok_and(|meta| meta.is_file()))
                .map(|entry| entry.path())
                .filter(|path| alone(path))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether an entry of FastTagger's own is an item of its own for the inventory: anything but the
/// AppleDouble companion of an entry that is there, which goes with that entry.
fn alone(entry: &Path) -> bool {
    fsops::companion_owner(entry).is_none() || fsops::owner_gone(entry)
}

/// What FastTagger's own folder next to the photos of `folder` holds that no record refers to
/// (SPEC.md §8.9 "take an inventory of the own staging and backup areas for orphans"). Nothing is
/// removed: the list is for the Recovery view and for an explicit clean-up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Inventory {
    /// Staging folders of transactions that are not open any more (or were never recorded), and
    /// the files of a folder check that was interrupted.
    pub orphan_staging: Vec<String>,
    pub api_backups: Vec<ApiBackup>,
}

pub fn inventory(store: &Store, folder: &Path) -> Result<Inventory> {
    let mut inventory = Inventory {
        api_backups: scan_api_backups(folder)?,
        ..Inventory::default()
    };
    // A staging folder is known while its transaction is open or waits for a review.
    let known: Vec<String> = store
        .unsettled_transactions()?
        .into_iter()
        .map(|record| record.staging_dir)
        .collect();
    let staging_folders = std::fs::read_dir(folder.join(WORK_FOLDER).join(STAGING))
        .map(|entries| entries.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default();
    for staging in staging_folders {
        // The companion of a staging folder belongs to its folder.
        let of = fsops::companion_owner(&staging).unwrap_or_else(|| staging.clone());
        if !known.contains(&text(&of)) && alone(&staging) {
            inventory.orphan_staging.push(text(&staging));
        }
    }
    let of_checks = leftover_check_files(folder);
    inventory.orphan_staging.extend(of_checks.iter().map(|file| text(file)));
    inventory.orphan_staging.sort();
    Ok(inventory)
}

/// The explicit clean-up of leftover working files (SPEC.md §8.8 "Cleanup is explicit"): removes
/// the staging folders in `folder` that no open or unreviewed transaction refers to, and returns
/// how many. A staging folder never holds the only copy of a version of a photo: a prepared
/// file is derived from the photo and the staged edits, and it leaves the folder when it is
/// published. Retained originals are never removed here.
///
/// Where the system says that the drive needs a check, or does not say on FAT or exFAT
/// ([`fsops::leftovers_stay`]), nothing is removed: the clean-up is refused with the reason. There a
/// leftover can lead to the clusters of a photo or to the files of another folder.
pub fn clean_staging(store: &Store, folder: &Path) -> Result<usize> {
    let mut removed = 0;
    let removed_some = |removed| {
        if removed > 0 {
            told_elsewhere(store, "clean_up");
        }
    };
    let leftovers = inventory(store, folder)?.orphan_staging;
    if leftovers.is_empty() {
        return Ok(0);
    }
    if let Some(why) = fsops::leftovers_stay(folder)? {
        let refusal = Refusal::new(RefusalCode::DriveNotChecked, format!("Nothing was removed. {why}"));
        return Err(Error::from(refusal).at(folder));
    }
    for staging in leftovers {
        let staging = Path::new(&staging);
        // A leftover of a folder check is a file among the photos, and so is an AppleDouble
        // companion in FastTagger's own folder; a staging folder is a folder. Each goes
        // with its companion, which the system may have removed with it already. Links are not
        // followed.
        let gone = match std::fs::symlink_metadata(staging) {
            Ok(meta) if meta.is_dir() => fsops::remove_own_tree(staging),
            Ok(_) => fsops::remove_own_file(staging),
            Err(e) => Err(e),
        };
        match gone {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                // What went before this one is gone all the same.
                removed_some(removed);
                return Err(Error::io("removing a leftover working folder", staging, &e));
            }
        }
    }
    removed_some(removed);
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// Retained originals (SPEC.md §8.8): what there is, and its removal

/// A retained copy with a record, as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetainedCopy {
    pub backup_id: String,
    /// The photo that it is a version of.
    pub photo: String,
    pub bytes: u64,
    /// The photo has a transaction that is open or waits for a review: the copy stays.
    pub needed: bool,
    /// The photo is not there any more: this may be the only copy that is left of it.
    pub photo_missing: bool,
    /// Its record gave it up, and what was to follow was interrupted: the removal that the user
    /// asked for, or the move into the place of a later write that took it over ([`taken_over`]).
    /// It is not offered for a restore any more, and nothing but another request removes it.
    pub removal_interrupted: bool,
}

/// What one user batch (a write or a restore) retained in a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetainedBatch {
    pub batch_id: String,
    /// `write` or `restore`.
    pub kind: String,
    pub created_ms: i64,
    pub copies: Vec<RetainedCopy>,
}

/// A retained copy without a record: nothing says which photo it is a version of, or who needs
/// it. The record may be in another FastTagger's store (another account, another computer), or
/// may have been lost in a power cut (SPEC.md §4.1, §8.1). FastTagger never removes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnrecordedCopy {
    pub path: String,
    pub bytes: u64,
}

/// A photo that a Windows replace kept next to the new one and that is still there, as it is on
/// disk (SPEC.md §9.4). A write removes it itself when it can.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplacedPhoto {
    pub transaction_id: String,
    /// The photo that it is a version of.
    pub photo: String,
    pub bytes: u64,
    /// This FastTagger has a record of it. Without one it is never removed, like a retained copy
    /// without a record.
    pub recorded: bool,
    /// The photo has a transaction that is open or waits for a review, or is missing: it stays.
    pub needed: bool,
}

/// What is retained next to the photos of one folder, as it is on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Retained {
    pub folder: String,
    /// The latest batch first.
    pub batches: Vec<RetainedBatch>,
    pub unrecorded: Vec<UnrecordedCopy>,
    pub replaced: Vec<ReplacedPhoto>,
}

/// What still needs retained originals: "Cleanup is explicit and can't remove evidence that an
/// unresolved transaction needs" (SPEC.md §8.8).
pub(crate) struct Unsettled {
    /// The transactions that are open or wait for a review.
    records: Vec<TransactionRecord>,
    /// Their photos, by writer-lock key: one photo has one key, however it is spelled.
    photos: HashSet<String>,
}

impl Unsettled {
    /// `missing_in` names the folder whose missing photos are asked about: one that a replace
    /// left there under its other name waits in the Recovery view too, also without a record.
    pub(crate) fn load(store: &Store, missing_in: Option<&Path>) -> Result<Unsettled> {
        let records = store.unsettled_transactions()?;
        let mut paths: Vec<PathBuf> = records.iter().map(|record| PathBuf::from(&record.path)).collect();
        if let Some(folder) = missing_in {
            paths.extend(
                scan_api_backups(folder)?
                    .into_iter()
                    .filter(|backup| !backup.destination_exists)
                    .map(|backup| PathBuf::from(backup.original_path)),
            );
        }
        // A photo whose folder is away has no key now. It is still known by its path.
        let photos = paths.iter().filter_map(|path| fsops::lock_key(path).ok()).collect();
        Ok(Unsettled { records, photos })
    }

    /// Every retained original of a photo stays until nothing of that photo is unsettled. The
    /// copy that the transaction itself made is one of them; an older one is the best that is
    /// left where that copy turns out to be damaged.
    fn needs(&self, backup: &BackupRecord) -> bool {
        let named = self.records.iter().any(|record| {
            record.backup_id.as_ref() == Some(&backup.id) || record.restores_backup.as_ref() == Some(&backup.id)
        });
        named || self.needs_photo(&backup.original_path)
    }

    /// Something of this photo is open or waits for a review.
    pub(crate) fn needs_photo(&self, photo: &str) -> bool {
        self.records.iter().any(|record| record.path == photo)
            || (!self.photos.is_empty()
                && fsops::lock_key(Path::new(photo)).is_ok_and(|key| self.photos.contains(&key)))
    }
}

/// The retained copies next to the photos of `folder`, by batch, the ones without a record, and the
/// photos that a Windows replace left there. Read-only: it lists names and sizes, and reads no copy.
pub fn retained(store: &Store, folder: &Path) -> Result<Retained> {
    let work = folder.join(WORK_FOLDER);
    let originals = work.join(ORIGINALS);
    let mut found: Vec<(PathBuf, u64)> = Vec::new();
    if fsops::own_folder(&work)? && fsops::own_folder(&originals)? {
        let failed = |path: &Path, e: &std::io::Error| Error::io("examining the retained originals", path, e);
        // Links are not followed: neither a folder nor a copy is ever one. What an entry is, is
        // asked of the entry itself (`lstat` on Unix), never taken from the type that the listing
        // gives with its name: a Mac's SMB client gives a link that of a plain file.
        let mut folders = vec![originals.clone()];
        while let Some(next) = folders.pop() {
            for entry in std::fs::read_dir(&next).map_err(|e| failed(&next, &e))? {
                let entry = entry.map_err(|e| failed(&next, &e))?;
                // An AppleDouble companion is no copy of a photo.
                if fsops::is_apple_double(&entry.file_name()) {
                    continue;
                }
                let meta = entry.metadata().map_err(|e| failed(&entry.path(), &e))?;
                if meta.is_dir() && next == originals {
                    folders.push(entry.path());
                } else if meta.is_file() {
                    found.push((entry.path(), meta.len()));
                }
            }
        }
    }
    found.sort();

    // A copy is named after its record. A copy that a transaction has just made can be without
    // one; the transaction then says the same.
    let id_of = |copy: &Path| copy.file_stem().map(|stem| stem.to_string_lossy().into_owned());
    let ids: Vec<String> = found.iter().filter_map(|(copy, _)| id_of(copy)).collect();
    let unsettled = Unsettled::load(store, Some(folder))?;
    let mut records: HashMap<String, BackupRecord> = unsettled
        .records
        .iter()
        .filter_map(|record| backup_of(record, "reserved", None))
        .map(|backup| (backup.id.clone(), backup))
        .collect();
    records.extend(
        store
            .backups_of_ids(&ids)?
            .into_iter()
            .map(|backup| (backup.id.clone(), backup)),
    );
    // The record is of this very file, however the folder is spelled; it is not where a folder
    // was copied or moved together with what FastTagger keeps in it.
    let same_file = |copy: &Path, recorded: &Path| {
        copy == recorded
            || matches!((fsops::identity(copy), fsops::identity(recorded)), (Ok(Some(a)), Ok(Some(b)))
                if (a.volume, a.file) == (b.volume, b.file))
    };

    let mut result = Retained {
        folder: text(folder),
        ..Retained::default()
    };
    let replaced = scan_api_backups(folder)?;
    let ids: Vec<String> = replaced.iter().map(|found| found.transaction_id.clone()).collect();
    let recorded = store.api_backups_of_ids(&ids)?;
    for found in replaced {
        let path = Path::new(&found.backup_path);
        let Some(identity) = fsops::identity(path)? else {
            continue;
        };
        let is_recorded = recorded
            .get(&found.transaction_id)
            .is_some_and(|known| same_file(path, Path::new(known)));
        result.replaced.push(ReplacedPhoto {
            bytes: identity.size,
            recorded: is_recorded,
            needed: !found.destination_exists || unsettled.needs_photo(&found.original_path),
            photo: found.original_path,
            transaction_id: found.transaction_id,
        });
    }
    let mut batches: HashMap<String, RetainedBatch> = HashMap::new();
    for (copy, bytes) in found {
        let record = id_of(&copy)
            .and_then(|id| records.get(&id))
            .filter(|record| same_file(&copy, Path::new(&record.backup_path)));
        let Some(record) = record else {
            result.unrecorded.push(UnrecordedCopy {
                path: text(&copy),
                bytes,
            });
            continue;
        };
        if !batches.contains_key(&record.batch_id) {
            let batch = store.batch(&record.batch_id)?;
            batches.insert(
                record.batch_id.clone(),
                RetainedBatch {
                    batch_id: record.batch_id.clone(),
                    created_ms: batch.as_ref().map_or(record.created_ms, |batch| batch.created_ms),
                    kind: batch.map_or_else(|| "write".to_string(), |batch| batch.kind),
                    copies: Vec::new(),
                },
            );
        }
        if let Some(batch) = batches.get_mut(&record.batch_id) {
            batch.copies.push(RetainedCopy {
                backup_id: record.id.clone(),
                bytes,
                needed: unsettled.needs(record),
                photo_missing: fsops::identity(Path::new(&record.original_path)).is_ok_and(|found| found.is_none()),
                removal_interrupted: record.removed_ms.is_some(),
                photo: record.original_path.clone(),
            });
        }
    }
    result.batches = batches.into_values().collect();
    result
        .batches
        .sort_by(|a, b| (b.created_ms, &b.batch_id).cmp(&(a.created_ms, &a.batch_id)));
    for batch in &mut result.batches {
        batch.copies.sort_by(|a, b| a.photo.cmp(&b.photo));
    }
    Ok(result)
}

/// What became of a retained original, or of a photo that a Windows replace kept, that was to be
/// removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "removal", rename_all = "snake_case")]
pub enum Removal {
    /// The copy is gone. So many bytes are free again.
    Removed { bytes: u64 },
    /// The copy stays, and why.
    Kept { why: Reason },
}

fn refuse_removal(code: RefusalCode, why: impl Into<String>) -> Result<Removal> {
    Ok(Removal::Kept {
        why: Refusal::new(code, why).into(),
    })
}

/// Nothing forbids the removal, and it did not happen.
fn removal_failed(why: impl Into<String>) -> Result<Removal> {
    Ok(Removal::Kept {
        why: Error::new(ErrorKind::Io, why).into(),
    })
}

fn removal_writer_active() -> Removal {
    Removal::Kept {
        why: Conflict::new(
            ConflictCode::WriterActive,
            "another FastTagger is working on this photo",
        )
        .into(),
    }
}

/// Removes one retained original because the user asked for it (SPEC.md §8.8 "Cleanup is
/// explicit"). Besides this, only a committed write whose settings keep no copy removes its own
/// ([`not_kept`]).
///
/// It is done under the photo's writer lock, so that no transaction of the photo is under way,
/// and only when no transaction of the photo is open or waits for a review, and only when the
/// file is the recorded one by its content. What cannot be established keeps the copy.
///
/// The record says that the removal was asked for before the file goes ([`remove_recorded`]).
pub fn remove_retained(ctx: &CommitContext<'_>, backup_id: &str) -> Result<Removal> {
    let recorded = || ctx.store.backup(backup_id);
    let Some(backup) = recorded()? else {
        return refuse_removal(RefusalCode::NotRecorded, "FastTagger has no record of this copy");
    };
    let photo = PathBuf::from(&backup.original_path);
    let Some(_lock) = fsops::lock_writer(ctx.lock_dir, &photo)? else {
        return Ok(removal_writer_active());
    };
    // Under the lock nothing changes the records of this photo.
    let Some(backup) = recorded()? else {
        return refuse_removal(RefusalCode::NotRecorded, "FastTagger has no record of this copy");
    };
    let folder = photo
        .parent()
        .ok_or_else(|| Error::internal("the photo has no folder"))?;
    let missing = fsops::identity(&photo)?.is_none();
    if Unsettled::load(ctx.store, missing.then_some(folder))?.needs(&backup) {
        return refuse_removal(
            RefusalCode::NeededForRecovery,
            "an interrupted write or restore of this photo needs it; decide in the Recovery view first",
        );
    }
    let (batch_dir, before) = match retained_copy(&backup)? {
        Ok(found) => found,
        Err(why) => return refuse_removal(RefusalCode::NotTheRecordedFile, why),
    };
    remove_recorded(ctx, &backup, &batch_dir, before.size)
}

/// Removes the retained copy of a committed write where the settings keep no copy after a write
/// (SPEC.md §8.8). The transaction calls it after its commit is recorded and the new photo is
/// forced to the disk with its folder: the photo is then had without the copy, whatever happens
/// next, and recovery needs none. The caller holds the photo's writer lock.
///
/// The copy goes only when nothing of the photo is open or waits for a review, and only when it
/// is still the file that the transaction retained (`retained`: its identity as the transaction
/// left it and its confirmation found it). What cannot be established keeps the copy, as every
/// retained original is kept. A write that recovery finishes keeps its copy too.
fn not_kept(ctx: &CommitContext<'_>, backup: &BackupRecord, retained: &FileIdentity) -> Result<Removal> {
    if Unsettled::load(ctx.store, None)?.needs(backup) {
        return refuse_removal(
            RefusalCode::NeededForRecovery,
            "an interrupted write or restore of this photo needs it",
        );
    }
    let Some(batch_dir) = retained_in(backup) else {
        return refuse_removal(
            RefusalCode::NotTheRecordedFile,
            "the record does not name a place where FastTagger keeps originals",
        );
    };
    if fsops::identity(Path::new(&backup.backup_path))?.as_ref() != Some(retained) {
        return refuse_removal(
            RefusalCode::NotTheRecordedFile,
            "the file in its place is not the copy that was retained; it is left alone",
        );
    }
    remove_recorded(ctx, backup, batch_dir, retained.size)
}

/// Removes a retained copy of `bytes` in `batch_dir` that is known to be the recorded one.
///
/// The record says so before the file goes, and that record is forced to the disk
/// ([`Store::set_backup_removed`]). An interruption can thus leave a copy that is not offered for a
/// restore any more, which a request in Retained Originals removes, and never a record that
/// offers a copy which is gone. A power cut can still lose this record where the disk does not
/// keep what it was told to keep; the restore then finds the copy missing and refuses (SPEC.md
/// §4.1, §8.6).
fn remove_recorded(ctx: &CommitContext<'_>, backup: &BackupRecord, batch_dir: &Path, bytes: u64) -> Result<Removal> {
    let copy = Path::new(&backup.backup_path);
    ctx.store.set_backup_removed(&backup.id, Some(now_ms()))?;
    ctx.at(Step::RemovalRecorded)?;
    // Its AppleDouble companion goes with it.
    if let Err(e) = fsops::remove_own_file(copy) {
        // It is still there, so it is retained as before.
        ctx.store.set_backup_removed(&backup.id, backup.removed_ms)?;
        return removal_failed(format!("it could not be removed: {e}"));
    }
    ctx.at(Step::RetainedRemoved)?;
    fsops::sync_dir(batch_dir);
    // The batch's own folder goes with its last copy, and FastTagger's folders above it when
    // nothing else is in them: only empty folders can be removed like this. While a batch still
    // runs, it may be about to put a copy there ([`remove_empty_work_folders`] at its end).
    if ctx.store.batch(&backup.batch_id)?.is_some_and(|batch| batch.finished) {
        match batch_dir.ancestors().nth(3) {
            Some(folder) => remove_empty_work_folders(folder, &backup.batch_id),
            None => {
                let _ = fsops::remove_own_dir(batch_dir);
            }
        }
    }
    Ok(Removal::Removed { bytes })
}

/// Removes what a batch that has ended left empty of FastTagger's own folders next to the photos of
/// `folder`: the batch's folder of retained originals, the folder of all of them, the staging
/// folder, and FastTagger's own folder itself (SPEC.md §8.8: a committed write leaves no file of
/// FastTagger's beside the photos, and with the setting off no copy either). Only an empty folder
/// goes, with the AppleDouble companions of what was in it; one that holds anything stays as it is,
/// with everything in it. Best effort.
///
/// A transaction of another FastTagger that makes its staging folder in the same moment may find
/// the folder above it gone, and fails then before its photo is touched.
pub(crate) fn remove_empty_work_folders(folder: &Path, batch_id: &str) {
    let originals = originals_in(folder);
    for dir in [
        originals.join(batch_id),
        originals,
        staging_in(folder),
        folder.join(WORK_FOLDER),
    ] {
        let _ = fsops::remove_own_dir(&dir);
    }
}

/// The retained copy of a record, as it is on disk: its folder and its identity, when what is in
/// its place is the copy that was retained, by its content; otherwise why it is not.
fn retained_copy(backup: &BackupRecord) -> Result<std::result::Result<(PathBuf, FileIdentity), &'static str>> {
    let copy = Path::new(&backup.backup_path);
    let Some(batch_dir) = retained_in(backup) else {
        return Ok(Err("the record does not name a place where FastTagger keeps originals"));
    };
    for own in batch_dir.ancestors().take(3) {
        if !fsops::own_folder(own)? {
            return Ok(Err("the copy is not there"));
        }
    }
    let Some(before) = fsops::identity(copy)? else {
        return Ok(Err("the copy is not there"));
    };
    if !before.regular {
        return Ok(Err("what is in its place is not a plain file"));
    }
    let (sha256, _) = sha256_file(copy)?;
    if sha256 != backup.sha256 || fsops::identity(copy)?.as_ref() != Some(&before) {
        return Ok(Err(
            "the file in its place is not the copy that was retained; it is left alone",
        ));
    }
    Ok(Ok((batch_dir.to_path_buf(), before)))
}

/// The folder of a retained copy, if the record names a place of the kind that [`reserve`] makes:
/// `.fasttagger/originals/<batch>/<id>.<extension>`.
pub(crate) fn retained_in(backup: &BackupRecord) -> Option<&Path> {
    let copy = Path::new(&backup.backup_path);
    let batch_dir = copy.parent()?;
    let originals = batch_dir.parent()?;
    let named = |path: &Path, name: &str| path.file_name().is_some_and(|found| found == name);
    let placed = copy.file_stem().is_some_and(|stem| stem == backup.id.as_str())
        && named(batch_dir, &backup.batch_id)
        && named(originals, ORIGINALS)
        && named(originals.parent()?, WORK_FOLDER);
    placed.then_some(batch_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decision_table_covers_every_observation() {
        let seen = |destination, backup_valid, staged_valid| Observation {
            destination,
            backup_valid,
            staged_valid,
            moved_aside_valid: false,
        };
        // Row by row, as in SPEC.md §8.6.
        assert_eq!(decide(&seen(Seen::Prepared, true, false)), Decision::Finalise);
        assert_eq!(decide(&seen(Seen::Original, true, true)), Decision::BackToPending);
        assert_eq!(decide(&seen(Seen::Other, true, true)), Decision::Conflict);
        assert_eq!(decide(&seen(Seen::Other, false, false)), Decision::Conflict);
        assert_eq!(decide(&seen(Seen::Missing, true, false)), Decision::OfferRestore);
        assert_eq!(
            decide(&seen(Seen::Prepared, false, false)),
            Decision::RestoreUnavailable
        );
        assert_eq!(decide(&seen(Seen::Original, false, false)), Decision::BackToPending);
        assert_eq!(decide(&seen(Seen::Original, true, false)), Decision::BackToPending);
        assert_eq!(decide(&seen(Seen::Missing, false, true)), Decision::Review);
        // No observation replays a replace, and only one finalises. The photo that a Windows
        // replace moved aside changes one decision: a missing photo can be put back from it.
        for destination in [Seen::Prepared, Seen::Original, Seen::Other, Seen::Missing] {
            for backup_valid in [false, true] {
                for staged_valid in [false, true] {
                    let without = seen(destination, backup_valid, staged_valid);
                    let decision = decide(&without);
                    assert_eq!(
                        decision == Decision::Finalise,
                        destination == Seen::Prepared && backup_valid
                    );
                    let with = decide(&Observation {
                        moved_aside_valid: true,
                        ..without
                    });
                    if destination == Seen::Missing {
                        assert_eq!(with, Decision::OfferRestore);
                    } else {
                        assert_eq!(with, decision);
                    }
                }
            }
        }
    }

    /// SPEC.md §14.1: FastTagger's own folder is closed to other users, or, where the file system has
    /// no permissions, a new file's readers are held against each photo's. A file system without
    /// permissions is not at hand here, so the test says what one would answer; `tests/recovery.rs`
    /// runs on exFAT.
    #[test]
    fn a_folder_is_closed_to_others_or_the_file_system_has_no_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let asked = std::cell::RefCell::new(0);
        let ask = |answers: [Option<&str>; 2]| {
            let trial = Trial::begin(dir.path()).unwrap();
            *asked.borrow_mut() = 0;
            trial.protection(&|_| {
                let answer = answers[*asked.borrow()];
                *asked.borrow_mut() += 1;
                Ok(answer.map(str::to_string))
            })
        };
        // Closed, and nothing more is asked.
        assert_eq!(ask([None, Some("open")]).unwrap(), Protection::Closed);
        assert_eq!(*asked.borrow(), 1);
        // Open, and then closed when it is asked for: the file system has permissions, and such a
        // folder is refused as it always was.
        let refused = ask([Some("it was open"), None]).unwrap_err();
        assert_eq!(refused.message, "it was open");
        // Open whatever is asked for: what counts is who may read a new file.
        let Protection::NoPermissions(new_file) = ask([Some("open"), Some("open")]).unwrap() else {
            unreachable!("the file system has no permissions")
        };
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is left");

        let photo = dir.path().join("photo.jpg");
        std::fs::write(&photo, b"photo").unwrap();
        assert!(Protection::NoPermissions(new_file).covers(&photo).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path, mode| {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            };
            // A photo that fewer may read than a new file: nothing is written for it, and the
            // answer for its folder still stands for the next photo.
            mode(&photo, 0o644);
            let without = Protection::NoPermissions(fsops::readers(&photo).unwrap());
            let data = tempfile::tempdir().unwrap();
            let store = Store::open(data.path()).unwrap();
            let folders = FolderAnswers::default();
            let answer = FolderAnswer {
                admitted: Ok(Admitted {
                    protection: without,
                    publishing: Publishing::Works,
                }),
                made: folders.now(),
                this_action_only: false,
            };
            folders
                .answers()
                .insert(FolderAnswers::key(dir.path()).unwrap(), answer);
            let ctx = CommitContext {
                store: &store,
                backend: &crate::native::NativeBackend,
                lock_dir: data.path(),
                folders: &folders,
                preparing: &Mutex::new(()),
                keep_originals: true,
                fault: None,
            };
            assert_eq!(admit(&ctx, dir.path(), &photo).unwrap(), without);
            mode(&photo, 0o600);
            let refusal = admit(&ctx, dir.path(), &photo).unwrap_err();
            assert_eq!(refusal.code, RefusalCode::NotWritable);
            assert!(
                refusal.message.contains("more users than the photo"),
                "{}",
                refusal.message
            );
            assert!(folders.last_refusal(dir.path()).is_none());
            assert!(Protection::Closed.covers(&photo).is_ok());

            // FastTagger's own folder, made by it. On a file system that has permissions an open
            // one is refused, also when it was there before, and it stays as it is.
            let work = dir.path().join("work");
            create_work_dir(&work, Protection::Closed).unwrap();
            std::fs::write(work.join("a copy"), b"photo").unwrap();
            mode(&work, 0o755);
            let refused = create_work_dir(&work, Protection::Closed).unwrap_err();
            assert!(refused.message.contains("cannot be protected"), "{refused}");
            assert_eq!(std::fs::read(work.join("a copy")).unwrap(), b"photo");
            create_work_dir(&work, without).unwrap();
            // A link is nobody's own folder, whatever the file system has.
            std::os::unix::fs::symlink(&work, dir.path().join("link")).unwrap();
            for protection in [Protection::Closed, without] {
                assert!(create_work_dir(&dir.path().join("link"), protection).is_err());
            }
        }
    }

    #[test]
    fn replace_backup_names_can_be_read_back() {
        let id = "0123456789abcdef0123456789abcdef";
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("IMG_1234.jpg");
        let backup = api_backup_path(&photo, id).unwrap();
        assert_eq!(
            backup.file_name().unwrap(),
            "IMG_1234.jpg.fasttagger-api-0123456789abcdef0123456789abcdef"
        );
        // A name that would be too long is refused, not shortened.
        assert!(api_backup_path(&dir.path().join(format!("{}.jpg", "n".repeat(215))), id).is_none());
        assert!(api_backup_path(&dir.path().join(format!("{}.jpg", "n".repeat(200))), id).is_some());

        std::fs::write(&backup, b"the original").unwrap();
        std::fs::write(dir.path().join("notes.fasttagger-api-short"), b"not one of ours").unwrap();
        std::fs::write(
            dir.path().join(format!("odd name.ünï.JPEG{API_BACKUP_MARK}{id}")),
            b"another",
        )
        .unwrap();
        std::fs::write(dir.path().join("odd name.ünï.JPEG"), b"present").unwrap();
        let found = scan_api_backups(dir.path()).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].original_path, photo.to_string_lossy());
        assert_eq!(
            (found[0].transaction_id.as_str(), found[0].destination_exists),
            (id, false)
        );
        assert!(found[1].original_path.ends_with("odd name.ünï.JPEG") && found[1].destination_exists);
    }

    #[test]
    fn a_folder_whose_file_system_does_not_sync_folders_is_not_asked_again_in_the_action() {
        // What macOS answers on a share over SMB for every folder, and a failure that may pass.
        #[cfg(unix)]
        let (unsupported, failed) = (
            || std::io::Error::from(rustix::io::Errno::NOTSUP),
            || std::io::Error::from(rustix::io::Errno::IO),
        );
        #[cfg(windows)]
        let (unsupported, failed) = (
            || std::io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_NOT_SUPPORTED as i32),
            || std::io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_IO_DEVICE as i32),
        );
        let folders = FolderAnswers::default();
        let asked = Cell::new(0);
        // The sync of a folder, which answers `said`.
        let sync = |said: std::io::Result<()>| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                said
            }
        };
        let (photos, own) = (Path::new("photos"), Path::new("photos/.fasttagger/originals"));

        use FolderSync::{Done, Failed, Unsupported};
        // Another failure is asked again for the next photo.
        assert_eq!(synced_in(&folders, photos, sync(Err(failed()))), Failed);
        assert_eq!(synced_in(&folders, photos, sync(Err(failed()))), Failed);
        assert_eq!(asked.get(), 2);
        // A file system that does not sync folders is asked once in the action, for that folder only.
        assert_eq!(synced_in(&folders, photos, sync(Err(unsupported()))), Unsupported);
        assert_eq!(synced_in(&folders, photos, sync(Ok(()))), Unsupported);
        assert_eq!(asked.get(), 3);
        assert_eq!(synced_in(&folders, own, sync(Ok(()))), Done);
        assert_eq!(asked.get(), 4);
        // The next action, and a folder that is opened anew, ask again.
        folders.begin_action();
        assert_eq!(synced_in(&folders, photos, sync(Ok(()))), Done);
        assert_eq!(synced_in(&folders, own, sync(Err(unsupported()))), Unsupported);
        folders.forget(own);
        assert_eq!(synced_in(&folders, own, sync(Ok(()))), Done);
        assert_eq!(asked.get(), 7);
        // Only a failure keeps the folder from being on the disk as far as it can be.
        assert!(Done.as_far_as_supported() && Unsupported.as_far_as_supported() && !Failed.as_far_as_supported());

        for (answer, said) in [
            (unsupported(), true),
            (failed(), false),
            (std::io::Error::from(std::io::ErrorKind::PermissionDenied), false),
        ] {
            assert_eq!(fsops::folder_sync_unsupported(&answer), said, "{answer}");
        }
        // What Windows says of the flush of a folder on a share.
        #[cfg(windows)]
        assert!(fsops::folder_sync_unsupported(&std::io::Error::from_raw_os_error(
            windows_sys::Win32::Foundation::ERROR_INVALID_FUNCTION as i32
        )));
    }
}
