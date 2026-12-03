//! File operations on photos (FPT's Rename, Copy to, Move to and Delete, SPEC.md §3.2): rename, copy,
//! move, trash.
//!
//! None of them changes a photo's content, and none of them overwrites a file: a photo gets a new
//! place only by a rename that fails where something is ([`fsops::rename_new`]). A move to another
//! file system is a verified copy that keeps every attribute, after which the photo in the old
//! place is removed; where that cannot be had, the move is refused. A deleted photo goes to the
//! trash of the system, and where there is none it stays.
//!
//! What FastTagger keeps of a photo goes with it: its staged edits, its transactions and its
//! retained originals. Their records name the photo by its path, so the store journals a rename or
//! move before the file is touched, and [`recover`] finishes at the next start what was
//! interrupted, from what is on disk. Whatever cannot follow is a reason to refuse: an open
//! transaction, an XMP sidecar, pending changes of a photo that is to be deleted.
//!
//! Each photo is handled under its writer lock, like a write (SPEC.md §8.7).

use crate::commit::{
    self, ApiBackup, CommitContext, Protection, Step, Unsettled, WORK_FOLDER, api_backup_path, create_work_dir,
    enough_space, extension_of, retained_in, staging_in, text,
};
use crate::fsops::{self, Modified, sha256_file};
use crate::model::{
    Conflict, ConflictCode, Error, ErrorKind, FileIdentity, Reason, Refusal, RefusalCode, Result, VerifiedRevision,
    new_id, now_ms,
};
use crate::store::{BackupRecord, MoveRecord, MoveState};
use crate::thumbs::sidecar_names;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum FileOperation {
    /// The photo gets another name in its folder. `stem` is the name without the extension, which
    /// stays as it is.
    Rename { photo: PathBuf, stem: String },
    /// Copies of the photos, as they are on disk, in another folder.
    Copy { photos: Vec<PathBuf>, folder: PathBuf },
    /// The photos go into another folder.
    Move { photos: Vec<PathBuf>, folder: PathBuf },
    /// The photos go into the trash of the system.
    Trash { photos: Vec<PathBuf> },
}

impl FileOperation {
    /// The photos that it is about.
    pub fn photos(&self) -> &[PathBuf] {
        match self {
            FileOperation::Rename { photo, .. } => std::slice::from_ref(photo),
            FileOperation::Copy { photos, .. }
            | FileOperation::Move { photos, .. }
            | FileOperation::Trash { photos } => photos,
        }
    }
}

/// What became of one photo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FileDone {
    /// The photo, or its copy, is at this path. The note says what did not come along.
    At { path: String, note: String },
    /// The photo is in the trash.
    InTrash,
    /// The photo is as it was and where it was.
    NotDone { why: Reason },
    /// Where the photo is, is settled when FastTagger starts the next time.
    Interrupted { message: String },
}

/// The answer to a file operation, photo by photo. Nothing is promised for all of them together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilesReport {
    /// The photos (the paths that were asked for) with what became of each.
    pub files: Vec<(String, FileDone)>,
    /// Photos that were not started because the operation was cancelled.
    pub not_started: Vec<String>,
}

/// What a recovery found of a rename or move that was interrupted, and did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveredMove {
    pub from: String,
    pub to: String,
    pub state: MoveState,
    pub detail: String,
}

/// Why a photo was not handled.
enum Stop {
    Not(Reason),
    Interrupted(String),
}

impl<T: Into<Reason>> From<T> for Stop {
    fn from(why: T) -> Stop {
        Stop::Not(why.into())
    }
}

type Done<T> = std::result::Result<T, Stop>;

fn refused<T>(code: RefusalCode, message: impl Into<String>) -> Done<T> {
    Err(Refusal::new(code, message).into())
}

/// Carries out an operation, photo by photo. `cancel` is looked at between photos. `home_trash`:
/// see [`fsops::trash`].
pub fn run(
    ctx: &CommitContext<'_>,
    operation: &FileOperation,
    home_trash: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize),
) -> Result<FilesReport> {
    let mut report = FilesReport {
        files: Vec::new(),
        not_started: Vec::new(),
    };
    if let FileOperation::Copy { folder, .. } | FileOperation::Move { folder, .. } = operation {
        check_target(folder)?;
    }
    let mut batch = Batch::new(ctx)?;
    for (done, photo) in operation.photos().iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            report.not_started.push(text(photo));
            continue;
        }
        let outcome = match operation {
            FileOperation::Rename { stem, .. } => batch.rename(photo, stem),
            FileOperation::Copy { folder, .. } => in_folder(photo, folder)
                .and_then(|to| batch.copy_photo(photo, &to))
                .map(placed_at),
            FileOperation::Move { folder, .. } => in_folder(photo, folder)
                .and_then(|to| batch.move_photo(photo, &to))
                .map(placed_at),
            FileOperation::Trash { .. } => batch.trash_photo(photo, home_trash).map(|()| FileDone::InTrash),
        };
        if let Err(stop) = &outcome {
            let target = match operation {
                FileOperation::Copy { folder, .. } | FileOperation::Move { folder, .. } => Some(folder.as_path()),
                FileOperation::Rename { .. } | FileOperation::Trash { .. } => None,
            };
            doubt_after(ctx, stop, photo.parent().into_iter().chain(target));
        }
        report.files.push((text(photo), done_of(outcome)));
        progress(done + 1);
    }
    batch.finish();
    Ok(report)
}

/// Gives photos new names in their folders, one after the other: `(photo, name without the
/// extension)` each, as [`FileOperation::Rename`] gives one (the named operation "rename by date
/// taken", [`crate::named`]). `cancel` is looked at between photos.
pub fn rename_each(
    ctx: &CommitContext<'_>,
    renames: &[(PathBuf, String)],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize),
) -> Result<FilesReport> {
    let mut report = FilesReport {
        files: Vec::new(),
        not_started: Vec::new(),
    };
    let mut batch = Batch::new(ctx)?;
    for (done, (photo, stem)) in renames.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            report.not_started.push(text(photo));
            continue;
        }
        let outcome = batch.rename(photo, stem);
        if let Err(stop) = &outcome {
            doubt_after(ctx, stop, photo.parent());
        }
        report.files.push((text(photo), done_of(outcome)));
        progress(done + 1);
    }
    batch.finish();
    Ok(report)
}

/// A photo that failed or was interrupted drops the passed folder checks of its folders at once, and
/// one that was refused keeps them for this action only (SPEC.md §9.6, [`commit::FolderAnswers::doubt`]).
/// A conflict is about the photo, not the folder, and keeps them.
fn doubt_after<'a>(ctx: &CommitContext<'_>, stop: &Stop, folders: impl IntoIterator<Item = &'a Path>) {
    for folder in folders {
        match stop {
            Stop::Not(Reason::Refused(_)) => ctx.folders.refused_in(folder),
            Stop::Not(Reason::Failed(_)) | Stop::Interrupted(_) => ctx.folders.doubt(folder),
            Stop::Not(Reason::Conflict(_)) => {}
        }
    }
}

fn placed_at(placed: Placed) -> FileDone {
    FileDone::At {
        path: text(&placed.path),
        note: placed.note,
    }
}

fn done_of(outcome: Done<FileDone>) -> FileDone {
    match outcome {
        Ok(done) => done,
        Err(Stop::Not(why)) => FileDone::NotDone { why },
        Err(Stop::Interrupted(message)) => FileDone::Interrupted { message },
    }
}

/// The folder that photos are copied or moved to is one, and not FastTagger's own.
fn check_target(folder: &Path) -> Result<()> {
    let found = std::fs::metadata(folder).map_err(|e| Error::io("opening the folder", folder, &e))?;
    if !found.is_dir() || !folder.is_absolute() {
        return Err(Error::invalid("This is not a folder.").at(folder));
    }
    let real = std::fs::canonicalize(folder).map_err(|e| Error::io("opening the folder", folder, &e))?;
    if real.components().any(|part| part.as_os_str() == WORK_FOLDER) {
        return Err(Error::invalid("This folder is FastTagger's own. Choose another one.").at(folder));
    }
    Ok(())
}

/// The photo's place in another folder.
fn in_folder(photo: &Path, folder: &Path) -> Done<PathBuf> {
    match photo.file_name() {
        Some(name) => Ok(folder.join(name)),
        None => Err(Error::internal("the photo has no name").into()),
    }
}

/// The characters that some system does not take in a file name.
const NOT_IN_A_NAME: &str = "<>:\"/\\|?*";
/// The names that Windows keeps for its devices, whatever their extension.
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// The new name of a photo: the part before the extension is the user's, the extension stays. A name
/// that one of the systems does not take is refused on each of them, because photos travel.
pub fn new_name(photo: &Path, stem: &str) -> std::result::Result<String, Refusal> {
    let invalid = |why: &str| Err(Refusal::new(RefusalCode::InvalidName, why));
    let stem = stem.trim();
    let Some(old) = photo.file_name().and_then(|name| name.to_str()) else {
        return invalid("The name of this photo is not valid Unicode, so FastTagger does not change it.");
    };
    let extension = old.rfind('.').filter(|at| *at > 0).map_or("", |at| &old[at..]);
    if stem.is_empty() {
        return invalid("A photo needs a name.");
    }
    if let Some(bad) = stem.chars().find(|c| c.is_control() || NOT_IN_A_NAME.contains(*c)) {
        return match bad.is_control() {
            true => invalid("A name cannot hold a control character."),
            false => invalid(&format!("A name cannot hold the character {bad}")),
        };
    }
    if stem.starts_with('.') {
        return invalid("A name that begins with a dot is hidden on some systems.");
    }
    if stem.ends_with('.') {
        return invalid("A name cannot end with a dot.");
    }
    // Up to the first dot: `nul.2` is the device too.
    let base = stem.split('.').next().unwrap_or(stem).trim_end().to_lowercase();
    let numbered = |of: &str| {
        base.strip_prefix(of)
            .is_some_and(|rest| rest.len() == 1 && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    if DEVICES.contains(&base.as_str()) || numbered("com") || numbered("lpt") {
        return invalid("Windows keeps this name for itself.");
    }
    let name = format!("{stem}{extension}");
    if name.len() > 255 || name.encode_utf16().count() > 255 {
        return invalid("This name is too long.");
    }
    Ok(name)
}

/// Where a photo, or its copy, is now.
struct Placed {
    path: PathBuf,
    /// What did not come along, as a sentence; empty when everything did.
    note: String,
}

/// What is looked up once for the photos of one operation.
struct Batch<'a> {
    ctx: &'a CommitContext<'a>,
    /// The folders that the records name, with what each of them is.
    recorded: Vec<(PathBuf, (u64, u64))>,
    names: HashMap<PathBuf, Names>,
    /// The moves that are recorded and not made durable yet, and the folders that they changed.
    unsynced: Vec<MoveRecord>,
    folders: HashSet<PathBuf>,
}

/// How many moves are made durable together.
const TOGETHER: usize = 100;

/// What the photos of a folder have next to them.
struct Names {
    /// The names of the XMP files, in lower case.
    xmp: HashSet<String>,
    /// The photos that a Windows replace kept.
    replaced: Vec<ApiBackup>,
}

impl Names {
    fn has_sidecar(&self, photo: &Path) -> bool {
        let name = photo.file_name().unwrap_or_default().to_string_lossy();
        sidecar_names(&name)
            .iter()
            .any(|candidate| self.xmp.contains(candidate))
    }

    /// What a Windows replace kept of this photo.
    fn kept_of(&self, photo: &Path) -> Vec<ApiBackup> {
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let wanted = name(photo);
        self.replaced
            .iter()
            .filter(|kept| name(Path::new(&kept.original_path)) == wanted)
            .cloned()
            .collect()
    }
}

/// What a folder is, wherever the path to it leads.
fn folder_identity(folder: &Path) -> Option<(u64, u64)> {
    let found = fsops::identity(&std::fs::canonicalize(folder).ok()?).ok()??;
    Some((found.volume, found.file))
}

impl<'a> Batch<'a> {
    fn new(ctx: &'a CommitContext<'a>) -> Result<Batch<'a>> {
        let recorded = ctx
            .store
            .recorded_folders()?
            .into_iter()
            .filter_map(|folder| folder_identity(&folder).map(|found| (folder, found)))
            .collect();
        Ok(Batch {
            ctx,
            recorded,
            names: HashMap::new(),
            unsynced: Vec::new(),
            folders: HashSet::new(),
        })
    }

    /// Every spelling under which the records may name this photo: its own, and those of other ways
    /// to its folder.
    fn spellings(&self, photo: &Path) -> Vec<String> {
        let mut spellings = vec![text(photo)];
        let (Some(folder), Some(name)) = (photo.parent(), photo.file_name()) else {
            return spellings;
        };
        if let Some(here) = folder_identity(folder) {
            let others = self
                .recorded
                .iter()
                .filter(|(way, found)| *found == here && way != folder);
            spellings.extend(others.map(|(way, _)| text(&way.join(name))));
        }
        spellings
    }

    fn names(&mut self, folder: &Path) -> Result<&Names> {
        if !self.names.contains_key(folder) {
            let entries = std::fs::read_dir(folder).map_err(|e| Error::io("looking for sidecar files", folder, &e))?;
            let xmp = entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                .filter(|name| name.ends_with(".xmp"))
                .collect();
            let names = Names {
                xmp,
                replaced: commit::scan_api_backups(folder)?,
            };
            self.names.insert(folder.to_path_buf(), names);
        }
        self.names
            .get(folder)
            .ok_or_else(|| Error::internal("the names of a folder were not kept"))
    }

    /// The writer lock of a photo, or of the name that it is to have.
    fn lock(&self, photo: &Path) -> Done<fsops::WriterLock> {
        match fsops::lock_writer(self.ctx.lock_dir, photo) {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(Conflict::new(
                ConflictCode::WriterActive,
                "FastTagger is writing this photo right now. Try again when that is done.",
            )
            .into()),
            Err(e) => Err(commit::not_the_only_writer(&e.message).into()),
        }
    }

    /// Nothing of this photo is open or waits for a review.
    fn check_settled(&self, photo: &Path) -> Done<()> {
        let path = text(photo);
        let unsettled = Unsettled::load(self.ctx.store, None)?;
        if unsettled.needs_photo(&path) || self.ctx.store.is_moving(&path)? {
            return refused(
                RefusalCode::NeededForRecovery,
                format!(
                    "An interrupted write, restore or move of {} is not settled. Decide under Recovery first, or start FastTagger again.",
                    shown(photo)
                ),
            );
        }
        Ok(())
    }

    /// The name is free, for a photo that FastTagger keeps nothing of, and a photo of that name
    /// can be written. The caller holds its lock.
    fn check_free(&mut self, to: &Path) -> Done<()> {
        let folder = folder_of(to)?.to_path_buf();
        if fsops::identity(to)?.is_some() {
            return Err(taken(to));
        }
        self.check_settled(to)?;
        let names = self.names(&folder)?;
        if names.has_sidecar(to) {
            return refused(
                RefusalCode::AssociatedSidecar,
                format!(
                    "An XMP sidecar there would belong to {}, and it is not of this photo.",
                    shown(to)
                ),
            );
        }
        if !names.kept_of(to).is_empty() {
            return refused(
                RefusalCode::NeededForRecovery,
                format!(
                    "An interrupted write left a photo of the name {}. Decide under Recovery first.",
                    shown(to)
                ),
            );
        }
        let spellings = self.spellings(to);
        if self.ctx.store.staged_count_of(&spellings)? > 0 {
            return refused(
                RefusalCode::NameTaken,
                format!(
                    "There are pending changes of another photo of the name {}. Delete them first.",
                    shown(to)
                ),
            );
        }
        if !self.ctx.store.backups_of_photo(&spellings)?.is_empty() {
            return refused(
                RefusalCode::NameTaken,
                format!(
                    "FastTagger retains originals of another photo of the name {}. Remove them under Retained Originals first.",
                    shown(to)
                ),
            );
        }
        check_length(to)
    }

    /// Gives a photo a new place: another name, another folder, or both.
    /// The photo gets the name `stem` with its own extension, in its folder.
    fn rename(&mut self, photo: &Path, stem: &str) -> Done<FileDone> {
        let name = new_name(photo, stem)?;
        self.move_photo(photo, &photo.with_file_name(name)).map(placed_at)
    }

    fn move_photo(&mut self, photo: &Path, to: &Path) -> Done<Placed> {
        let ctx = self.ctx;
        let photo = fsops::spelled(photo)?;
        if photo.to_str().is_none() || to.to_str().is_none() {
            return refused(
                RefusalCode::InvalidName,
                "The name of this photo or of its folder is not valid Unicode, so FastTagger does not change it.",
            );
        }
        let (folder, to_folder) = (folder_of(&photo)?.to_path_buf(), folder_of(to)?.to_path_buf());
        let same_folder = folder == to_folder || folder_identity(&folder) == folder_identity(&to_folder);
        if same_folder && photo.file_name() == to.file_name() {
            return refused(RefusalCode::NameTaken, "The photo is there already, under this name.");
        }
        let _lock = self.lock(&photo)?;
        let same_key = fsops::lock_key(&photo)? == fsops::lock_key(to)?;
        let _to_lock = match same_key {
            true => None,
            false => Some(self.lock(to)?),
        };
        // Everything below is as it is under the locks.
        let identity = plain(&photo, true)?;
        self.check_settled(&photo)?;
        // On Windows the same file is found under its name in other letters.
        let same_file = same_folder
            && same_key
            && fsops::identity(to)?.is_some_and(|there| (there.volume, there.file) == (identity.volume, identity.file));
        if same_file {
            check_length(to)?;
        } else {
            self.check_free(to)?;
        }
        let names = self.names(&folder)?;
        if names.has_sidecar(&photo) {
            return refused(
                RefusalCode::AssociatedSidecar,
                format!(
                    "{} has an XMP sidecar, which other programs find by the photo's name. FastTagger leaves both as they are.",
                    shown(&photo)
                ),
            );
        }
        let kept = names.kept_of(&photo);
        if kept
            .iter()
            .any(|kept| api_backup_path(to, &kept.transaction_id).is_none())
        {
            return Err(commit::name_too_long().into());
        }
        let spellings = self.spellings(&photo);
        // Where retained originals go along, the new folder must be one that photos are written in,
        // and that has the rename that overwrites nothing, by which they go.
        let originals = match same_folder {
            true => Vec::new(),
            false => ctx.store.backups_of_photo(&spellings)?,
        };
        if !originals.is_empty() {
            commit::admit_placing(ctx, &to_folder, &photo, commit::no_new_place)?;
        }

        let mut record = MoveRecord {
            id: new_id()?,
            from: text(&photo),
            to: text(to),
            spellings,
            identity,
            sha256: None,
            state: MoveState::Open,
            detail: String::new(),
            created_ms: now_ms(),
        };
        ctx.store.save_move(&record)?;
        self.at(Step::MoveRecorded)?;
        match fsops::rename_new(&photo, to) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                if let Err(stop) = self.copy_across(&mut record, &kept) {
                    return Err(match stop {
                        Stop::Not(why) => self.not_moved(record, why),
                        interrupted => interrupted,
                    });
                }
            }
            Err(e) => {
                // Whatever the call said, what is on disk decides.
                match (fsops::identity(&photo), fsops::identity(to)) {
                    (Ok(None), Ok(Some(_))) => {}
                    (Ok(Some(_)), _) => {
                        let why = match e.kind() {
                            std::io::ErrorKind::AlreadyExists => name_taken(to).into(),
                            _ => Error::io("giving the photo its new place", to, &e).into(),
                        };
                        return Err(self.not_moved(record, why));
                    }
                    _ => {
                        return Err(Stop::Interrupted(format!(
                            "FastTagger could not find where the photo is ({e}); it is settled at the next start"
                        )));
                    }
                }
            }
        }
        self.at(Step::MoveDone)?;
        // The spelling that the file system gave it.
        if let Ok(path) = fsops::spelled(to) {
            record.to = text(&path);
        }
        ctx.store.photo_moved(&mut record).map_err(|e| {
            Stop::Interrupted(format!(
                "the photo is in its new place, and that could not be recorded ({}); it is settled at the next start",
                e.message
            ))
        })?;
        self.at(Step::MoveRecordsDone)?;
        if !kept.is_empty() {
            self.names.clear();
        }
        let note = follow(ctx, &record, &kept);
        record.detail.clone_from(&note);
        let placed = Placed {
            path: PathBuf::from(&record.to),
            note,
        };
        self.unsynced.push(record);
        self.folders.extend([folder, to_folder]);
        if self.unsynced.len() >= TOGETHER {
            self.finish();
        }
        Ok(placed)
    }

    /// The renames are made durable, and only then the records say that the moves are at their end:
    /// until then the next start looks at what is on disk again (after a power cut, the photo may be
    /// in its old place). Done for many photos at once, because it waits for the disk.
    fn finish(&mut self) {
        for folder in self.folders.drain() {
            fsops::sync_dir(&folder);
        }
        for mut record in self.unsynced.drain(..) {
            record.state = MoveState::Done;
            // Without this the next start looks once more.
            let _ = self.ctx.store.save_move(&record);
        }
    }

    /// Failure injection: an error stops everything right there, as a crash would.
    fn at(&self, step: Step) -> Done<()> {
        self.ctx.at(step).map_err(|e| Stop::Interrupted(e.message))
    }

    /// The photo stays where it is, and so does what the records say.
    fn not_moved(&self, mut record: MoveRecord, why: Reason) -> Stop {
        record.state = MoveState::Failed;
        record.detail = why.message().to_string();
        match self.ctx.store.save_move(&record) {
            Ok(()) => Stop::Not(why),
            Err(e) => Stop::Interrupted(format!("{}; and the journal could not be written: {}", why, e.message)),
        }
    }

    /// A move to another file system: a verified copy with every attribute takes the new place, and
    /// only then the photo in the old one goes. What cannot be had refuses the move, and the photo
    /// stays where it is.
    fn copy_across(&self, record: &mut MoveRecord, kept: &[ApiBackup]) -> Done<()> {
        let ctx = self.ctx;
        let (from, to) = (PathBuf::from(&record.from), PathBuf::from(&record.to));
        let to_folder = folder_of(&to)?;
        if !kept.is_empty() {
            return refused(
                RefusalCode::NotWritable,
                "Windows kept the version before the last write next to this photo, and FastTagger does not move that to another disk. Copy the photo there instead.",
            );
        }
        let protection = commit::admit_placing(ctx, to_folder, &from, commit::no_new_place)?;
        roomy(to_folder, record.identity.size)?;
        let (sha256, _) = sha256_file(&from)?;
        let revision = VerifiedRevision {
            identity: record.identity.clone(),
            sha256: sha256.clone(),
        };
        let staged = Staged::begin(to_folder, "move", &to, protection)?;
        let (copied, _) = fsops::copy_new_flushed(&from, &staged.file)?;
        if copied != sha256 || fsops::identity(&from)?.as_ref() != Some(&revision.identity) {
            return Err(changed_meanwhile());
        }
        let cannot_keep = |what: &str| {
            Stop::from(Refusal::new(
                RefusalCode::NotWritable,
                format!(
                    "The other disk cannot keep everything that the system has of this photo ({what}), so it is not moved. Copy it there instead."
                ),
            ))
        };
        fsops::copy_attributes(&from, &staged.file, Modified::Kept)
            .and_then(|()| fsops::flush_path(&staged.file))
            .map_err(|e| cannot_keep(&e.message))?;
        let differences = fsops::attribute_differences(&from, &staged.file, Modified::Kept)?;
        if !differences.is_empty() {
            return Err(cannot_keep(&differences.join(", ")));
        }
        record.sha256 = Some(sha256.clone());
        ctx.store.save_move(record)?;
        fsops::rename_new(&staged.file, &to).map_err(|e| place_failed(&to, &e))?;
        staged.left();
        fsops::sync_dir(to_folder);
        self.at(Step::MoveCopied)?;
        let changed = || {
            Stop::from(Conflict::new(
                ConflictCode::SourceChanged,
                "This photo changed while it was copied to the other disk. It stays, and so does the copy there.",
            ))
        };
        if fsops::identity(&from)?.as_ref() != Some(&revision.identity) {
            return Err(changed());
        }
        // A rename may change an attribute (Windows: the creation time); it is set right once.
        let differences = || fsops::attribute_differences(&from, &to, Modified::Kept);
        if !differences()?.is_empty() {
            fsops::copy_attributes(&from, &to, Modified::Kept)?;
            fsops::flush_path(&to)?;
        }
        if sha256_file(&to)?.0 != sha256 || !differences()?.is_empty() {
            return Err(Error::new(
                ErrorKind::Io,
                format!(
                    "the copy in the new folder is not exact. The photo is still at {}. Examine both",
                    record.from
                ),
            )
            .into());
        }
        match fsops::remove_revision(&from, &revision) {
            Ok(true) => Ok(()),
            Ok(false) => Err(changed()),
            Err(e) => Err(Error::new(
                ErrorKind::Io,
                format!(
                    "The photo was copied to the other disk, and it could not be removed here ({}). It is in both places.",
                    e.message
                ),
            )
            .into()),
        }
    }

    /// A copy of the photo as it is on disk. What FastTagger keeps of the photo stays with it.
    fn copy_photo(&mut self, photo: &Path, to: &Path) -> Done<Placed> {
        let ctx = self.ctx;
        let to_folder = folder_of(to)?.to_path_buf();
        let identity = plain(photo, false)?;
        let _lock = self.lock(to)?;
        self.check_free(to)?;
        let protection = commit::admit_placing(ctx, &to_folder, photo, commit::no_new_place)?;
        roomy(&to_folder, identity.size)?;
        let staged = Staged::begin(&to_folder, "copy", to, protection)?;
        let (copied, _) = fsops::copy_new_flushed(photo, &staged.file)?;
        if sha256_file(photo)?.0 != copied || fsops::identity(photo)?.as_ref() != Some(&identity) {
            return Err(changed_meanwhile());
        }
        // A copy is a new file of its folder, except that nobody may read it who may not read the
        // photo.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::Permissions::from_mode(identity.mode & 0o777);
            let _ = std::fs::set_permissions(&staged.file, permissions);
        }
        fsops::rename_new(&staged.file, to).map_err(|e| place_failed(to, &e))?;
        staged.left();
        fsops::sync_dir(&to_folder);
        Ok(Placed {
            path: to.to_path_buf(),
            note: String::new(),
        })
    }

    /// The photo goes into the trash. Its retained originals stay where they are: they are the
    /// only versions of it that FastTagger can still show, and the user removes them on request.
    fn trash_photo(&mut self, photo: &Path, home_trash: Option<&Path>) -> Done<()> {
        let photo = fsops::spelled(photo)?;
        let _lock = self.lock(&photo)?;
        plain(&photo, false)?;
        self.check_settled(&photo)?;
        if self.ctx.store.staged_count_of(&self.spellings(&photo))? > 0 {
            return refused(
                RefusalCode::PendingChanges,
                "This photo has pending changes. Write them or delete them first.",
            );
        }
        let folder = folder_of(&photo)?.to_path_buf();
        if !self.names(&folder)?.kept_of(&photo).is_empty() {
            return refused(
                RefusalCode::NeededForRecovery,
                "Windows kept the version before the last write next to this photo. Remove it under Retained Originals first.",
            );
        }
        fsops::trash(&photo, home_trash)?;
        fsops::sync_dir(&folder);
        match fsops::identity(&photo)? {
            None => Ok(()),
            Some(_) => Err(Error::new(
                ErrorKind::Io,
                "the system says that it trashed the photo, and it is still there",
            )
            .at(&photo)
            .into()),
        }
    }
}

/// The name of a file, for a message.
fn shown(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn folder_of(path: &Path) -> Result<&Path> {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .ok_or_else(|| Error::internal("the photo has no folder").at(path))
}

fn name_taken(to: &Path) -> Refusal {
    Refusal::new(
        RefusalCode::NameTaken,
        format!(
            "A file of the name {} is there already. Nothing is overwritten.",
            shown(to)
        ),
    )
}

fn taken(to: &Path) -> Stop {
    name_taken(to).into()
}

/// Why a prepared file did not get its place.
fn place_failed(to: &Path, e: &std::io::Error) -> Stop {
    match e.kind() {
        std::io::ErrorKind::AlreadyExists => taken(to),
        _ => Error::io("putting the file into its folder", to, e).into(),
    }
}

fn changed_meanwhile() -> Stop {
    Conflict::new(
        ConflictCode::SourceChanged,
        "This photo changed while FastTagger was copying it. Nothing was done.",
    )
    .into()
}

/// Where a replace keeps the replaced photo next to the new one, a name must leave room for that.
fn check_length(to: &Path) -> Done<()> {
    if fsops::REPLACE_KEEPS_REPLACED && api_backup_path(to, &"0".repeat(32)).is_none() {
        return Err(commit::name_too_long().into());
    }
    Ok(())
}

fn roomy(folder: &Path, size: u64) -> Done<()> {
    enough_space(folder, size).map_err(|outcome| match outcome {
        commit::FileOutcome::Failed(e) => e.into(),
        _ => Refusal::new(
            RefusalCode::InsufficientSpace,
            "There is not enough free space in the other folder.",
        )
        .into(),
    })
}

/// The photo is a file, and no link. With `alone`, it has this one name only.
fn plain(photo: &Path, alone: bool) -> Done<FileIdentity> {
    match fsops::identity(photo)? {
        None => Err(Conflict::new(ConflictCode::SourceMissing, "This photo is not there any more.").into()),
        Some(found) if !found.regular || (alone && found.links > 1) => refused(
            RefusalCode::NotAPlainFile,
            "This is a link or a file with more than one name; FastTagger leaves it where it is.",
        ),
        Some(found) => Ok(found),
    }
}

/// A file that is prepared in FastTagger's own folder next to its future place. What is still there
/// when this is dropped is removed, with the folders that are empty.
struct Staged {
    file: PathBuf,
}

impl Staged {
    fn begin(folder: &Path, what: &str, to: &Path, protection: Protection) -> Result<Staged> {
        let dir = staging_in(folder).join(format!("{what}-{}", new_id()?));
        create_work_dir(&dir, protection)?;
        Ok(Staged {
            file: dir.join(format!("copy.{}", extension_of(to))),
        })
    }

    /// The copy has left for its place: its folder, empty now, goes at once, and is off the disk
    /// before the folder of the copy's place is flushed. As after a replace (`commit.rs`
    /// `remove_left_staging`): on FAT and exFAT a power cut could otherwise leave the copy's old
    /// entry on the clusters that the photo has in its new place.
    fn left(&self) {
        if let Some(dir) = self.file.parent() {
            let _ = fsops::remove_own_dir_written(dir);
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        // With their AppleDouble companions.
        let _ = fsops::remove_own_file(&self.file);
        // Only empty folders go: this one, the one of all staging folders, and FastTagger's own.
        for dir in self.file.ancestors().skip(1).take(3) {
            let _ = fsops::remove_own_dir(dir);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// What follows the photo

/// The photo is in its new place and the records say so. What FastTagger keeps in files next to
/// it goes along now; what cannot stays where it is, with its record, and is said.
fn follow(ctx: &CommitContext<'_>, record: &MoveRecord, kept: &[ApiBackup]) -> String {
    let to = PathBuf::from(&record.to);
    let mut left = 0;
    for kept in kept {
        left += usize::from(carry_replaced(ctx, kept, &to).is_err());
    }
    match ctx.store.backups_of_photo(std::slice::from_ref(&record.to)) {
        Ok(originals) => {
            for original in &originals {
                left += usize::from(carry_original(ctx, original, &to).is_err());
            }
        }
        Err(_) => left += 1,
    }
    match left {
        0 => String::new(),
        1 => "One retained original stayed in the old folder; it can be restored from there.".to_string(),
        n => format!("{n} retained originals stayed in the old folder; they can be restored from there."),
    }
}

/// The photo that a Windows replace kept gets the name that belongs to the photo's new one.
fn carry_replaced(ctx: &CommitContext<'_>, kept: &ApiBackup, to: &Path) -> Result<()> {
    let place = api_backup_path(to, &kept.transaction_id).ok_or_else(|| Error::from(commit::name_too_long()))?;
    fsops::publish_new(Path::new(&kept.backup_path), &place)?;
    ctx.store
        .set_api_backup_path(&kept.transaction_id, &kept.backup_path, &text(&place))
}

/// A retained original goes into FastTagger's own folder next to its photo. It is in one of the two
/// places at any moment, whole; its record names the one that it is in, or it is found there by
/// the next start.
fn carry_original(ctx: &CommitContext<'_>, original: &BackupRecord, photo: &Path) -> Result<()> {
    let copy = PathBuf::from(&original.backup_path);
    let folder = folder_of(photo)?;
    let batch_dir = retained_in(original).ok_or_else(|| Error::internal("a retained original has no place"))?;
    let old_folder = batch_dir.ancestors().nth(3).unwrap_or(batch_dir);
    if old_folder == folder || folder_identity(old_folder) == folder_identity(folder) {
        return Ok(());
    }
    let new_dir = commit::originals_in(folder).join(&original.batch_id);
    let place = new_dir.join(copy.file_name().unwrap_or_default());
    if fsops::identity(&place)?.is_none() {
        let protection = commit::admit_placing(ctx, folder, photo, commit::no_new_place)?;
        create_work_dir(&new_dir, protection)?;
        match fsops::rename_new(&copy, &place) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                let copied = fsops::copy_new_flushed(&copy, &place)
                    .and_then(|found| fsops::copy_attributes(&copy, &place, Modified::Kept).map(|()| found))
                    .and_then(|found| fsops::flush_path(&place).map(|()| found));
                if !matches!(&copied, Ok((sha256, _)) if *sha256 == original.sha256) {
                    // Made by this call, and not what it was to be.
                    let _ = fsops::remove_own_file(&place);
                    copied?;
                    return Err(Error::new(ErrorKind::Io, "the copy of a retained original is not exact").at(&copy));
                }
            }
            Err(e) => return Err(Error::io("moving a retained original", &copy, &e)),
        }
        fsops::sync_dir(&new_dir);
    } else if sha256_file(&place)?.0 != original.sha256 {
        return Err(Error::new(ErrorKind::Io, "another file is in the place of a retained original").at(&place));
    }
    ctx.store.set_backup_path(original, &text(&place))?;
    // A copy on another disk leaves the first one, which is verified and not needed any more.
    if let Some(identity) = fsops::identity(&copy)? {
        let revision = VerifiedRevision {
            identity,
            sha256: original.sha256.clone(),
        };
        fsops::remove_revision(&copy, &revision)?;
    }
    // The last one takes FastTagger's own folder along: only empty folders go, with the AppleDouble
    // companions of what was in them.
    let emptied = copy.ancestors().skip(1).take(2).map(Path::to_path_buf);
    for dir in emptied.chain([staging_in(old_folder), old_folder.join(WORK_FOLDER)]) {
        let _ = fsops::remove_own_dir(&dir);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Recovery

/// Settles the renames and moves that were interrupted, from what is on disk. No photo is touched:
/// either it is in its new place, and what FastTagger keeps of it follows, or it is in its old one
/// and everything stays. A move whose photo cannot be looked at now waits for the next start.
pub fn recover(ctx: &CommitContext<'_>) -> Result<Vec<RecoveredMove>> {
    let mut report = Vec::new();
    for mut record in ctx.store.open_moves()? {
        let detail = match settle_interrupted(ctx, &mut record) {
            Ok(detail) => detail,
            Err(e) => format!("it could not be checked: {}", e.message),
        };
        report.push(RecoveredMove {
            from: record.from,
            to: record.to,
            state: record.state,
            detail,
        });
    }
    Ok(report)
}

fn settle_interrupted(ctx: &CommitContext<'_>, record: &mut MoveRecord) -> Result<String> {
    let (from, to) = (PathBuf::from(&record.from), PathBuf::from(&record.to));
    let busy = || Error::new(ErrorKind::Busy, "another FastTagger is working on this photo");
    // The old folder may be gone; then nobody works there.
    let _from_lock = match fsops::lock_writer(ctx.lock_dir, &from) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => return Err(busy()),
        Err(_) if fsops::identity(folder_of(&from)?)?.is_none() => None,
        Err(e) => return Err(e),
    };
    let same_key = matches!((fsops::lock_key(&from), fsops::lock_key(&to)), (Ok(a), Ok(b)) if a == b);
    let _to_lock = match same_key {
        true => None,
        false => Some(fsops::lock_writer(ctx.lock_dir, &to)?.ok_or_else(busy)?),
    };
    // A photo is known by its file, or by what does not change with its place.
    let is_the_photo = |found: &FileIdentity| {
        (found.volume, found.file) == (record.identity.volume, record.identity.file)
            || (found.size, found.mtime_ns) == (record.identity.size, record.identity.mtime_ns)
    };
    let old = fsops::identity(&from)?;
    let new = fsops::identity(&to)?;
    if record.state == MoveState::Recorded
        && new.is_none()
        && let Some(old) = &old
        && is_the_photo(old)
    {
        // A power cut took the rename back, and not the records: they follow the photo again.
        let mut back = MoveRecord {
            from: record.to.clone(),
            to: record.from.clone(),
            spellings: vec![record.to.clone()],
            ..record.clone()
        };
        ctx.store.photo_moved(&mut back)?;
        let note = follow(ctx, &back, &[]);
        record.state = MoveState::Failed;
        record.detail = match note.is_empty() {
            true => "the photo is in its old place again, and so is everything that FastTagger keeps of it".to_string(),
            false => format!("the photo is in its old place again. {note}"),
        };
        ctx.store.save_move(record)?;
        return Ok(record.detail.clone());
    }
    if record.state == MoveState::Open {
        // The two names of one file differ only in their letters.
        let one_file = matches!((&old, &new), (Some(a), Some(b)) if (a.volume, a.file) == (b.volume, b.file));
        let moved = match (&old, &new) {
            (None, Some(new)) => is_the_photo(new),
            _ => one_file && fsops::spelled(&from)? == to,
        };
        if !moved {
            let detail = match (old, new) {
                (Some(_), Some(_)) if record.sha256.is_some() => {
                    "interrupted while it was copied to another disk: the photo is in its old place, and a copy of it is in the new one"
                }
                (Some(_), _) => "interrupted before it was done: the photo is in its old place",
                (None, _) => "the photo is in neither place any more",
            };
            record.state = MoveState::Failed;
            record.detail = detail.to_string();
            ctx.store.save_move(record)?;
            return Ok(detail.to_string());
        }
        if let Ok(path) = fsops::spelled(&to) {
            record.to = text(&path);
        }
        ctx.store.photo_moved(record)?;
    }
    // What a Windows replace kept still has the old name.
    let kept: Vec<ApiBackup> = match commit::scan_api_backups(folder_of(&from)?) {
        Ok(found) => found
            .into_iter()
            .filter(|kept| Path::new(&kept.original_path) == from && !kept.destination_exists)
            .collect(),
        Err(_) => Vec::new(),
    };
    let note = follow(ctx, record, &kept);
    record.state = MoveState::Done;
    record.detail = match note.is_empty() {
        true => "the photo is in its new place, and everything that FastTagger keeps of it follows it".to_string(),
        false => format!("the photo is in its new place. {note}"),
    };
    ctx.store.save_move(record)?;
    Ok(record.detail.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_name_keeps_the_extension_and_is_one_that_every_system_takes() {
        let photo = Path::new("/photos/IMG 1.x.JPG");
        let named = |stem: &str| new_name(photo, stem);
        assert_eq!(named("beach").unwrap(), "beach.JPG");
        assert_eq!(named("  beach 2.v1 ").unwrap(), "beach 2.v1.JPG");
        assert_eq!(named("Übersee|").unwrap_err().code, RefusalCode::InvalidName);
        assert_eq!(named("plage été").unwrap(), "plage été.JPG");
        for bad in [
            "", "   ", "a/b", "a\\b", "a:b", "a*", "a?", "a\"", "a<", "a>", "a|b", "a\u{7}", "a\nb", ".hidden", "..",
            "end.", "CON", "nul", "nul.2", "Aux ", "com1", "LPT9",
        ] {
            assert_eq!(named(bad).unwrap_err().code, RefusalCode::InvalidName, "{bad:?}");
        }
        for good in ["console", "com", "com10", "lpt", "a.b", "-", "_", "a'b", "a&b"] {
            assert_eq!(named(good).unwrap(), format!("{good}.JPG"));
        }
        assert_eq!(named(&"x".repeat(251)).unwrap().len(), 255);
        assert!(named(&"x".repeat(252)).is_err());
        assert!(
            named(&"é".repeat(126)).is_err(),
            "255 bytes on the usual Unix file systems"
        );
        assert_eq!(new_name(Path::new("/photos/.jpg"), "a").unwrap(), "a");
    }
}
