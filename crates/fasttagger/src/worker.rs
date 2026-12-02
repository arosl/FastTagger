//! The execution boundary between the GUI thread and blocking work (SPEC.md §1.5, §11.4).
//!
//! One worker thread owns everything that can block: the engine with its SQLite connection, the
//! reading and writing of metadata, and the file system. The GUI sends it plain commands and gets
//! plain events back; it never waits. This is not a layer: every command is one call of a core
//! function.

use crate::command_page::{Answer, Order};
use crate::search::SearchPage;
use fasttagger_core::commit::{ApiBackup, BackendDiagnostics, FileOutcome, Inventory, Recovered, Resolution, Retained};
use fasttagger_core::engine::{
    self, Configured, DiscardReport, Engine, KeywordFileSetting, LibraryState, MetadataRow, RecoveryItem,
    RemovalReport, RestorableBatch, RestoreReport, RetainedFolder, Review as BatchReview, SelectionView, SelfTest,
    SlideshowSettings, SpaceEstimate, StageReport, StageRequest, StagedTurn, WriteReport,
};
use fasttagger_core::facts::PhotoFacts;
use fasttagger_core::files::{FileOperation, FilesReport, RecoveredMove};
use fasttagger_core::fsops;
use fasttagger_core::import::{self, ImportChoice, ImportPreview, ImportReport};
use fasttagger_core::keywords::{Library, Options};
use fasttagger_core::model::EditAction;
use fasttagger_core::multitag::{Column, Lists};
use fasttagger_core::plan::{self, FOOTPRINT_VERSION, Turn};
use fasttagger_core::portable;
use fasttagger_core::search::{self, CsvReport, Explored, Search, SearchResult, UpdateEvent, Updater};
use fasttagger_core::sort::{Arrangement, Dates, SortKey, Sorter};
use fasttagger_core::store::StagedOperation;
use fasttagger_core::suggest::Suggestions;
use fasttagger_core::table::{CellEdit, CellOutcome, Comparison, FieldTable};
use fasttagger_core::thumbs::{self, FolderListing};
use fasttagger_core::{Error, ErrorKind, Result};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Who sent a [`Cmd::Stage`], and gets its [`Evt::Staged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stager {
    FastTagger,
    /// The entry boxes of the fields under the keyword panel.
    Fields,
}

/// What the GUI asks for.
#[derive(Debug)]
pub enum Cmd {
    /// The window shows these folders now (the indexer has listed them, `thumbs::DirectoryIndexer`),
    /// or none (what was asked for could not be read). `before` are the folders that the window
    /// showed before these and left before the worker took them, the oldest first: they are still
    /// remembered as recent folders. The window sends it empty; `Worker::send` fills it when this
    /// takes the place of an `OpenFolders` that waits.
    OpenFolders {
        folders: Vec<PathBuf>,
        before: Vec<Vec<PathBuf>>,
    },
    /// List these photos as a folder is listed (the photos that a search found). `again` lists
    /// them once more because they may have changed. Unless they are listed again, each of them has
    /// one view more (FPT's `FPTVIEWS`: viewed as a result of a search).
    ListPhotos {
        generation: u64,
        photos: Vec<PathBuf>,
        again: bool,
    },
    /// Read the fields of the selected photos for the Metadata panel. A later `View` makes the
    /// worker give this one up.
    View { generation: u64, photos: Vec<PathBuf> },
    /// Read what the Information box shows of the focused photo. A later `Facts` takes the place of one
    /// that waits; it is never refused.
    Facts { generation: u64, photo: PathBuf },
    /// Read what the labels and the order of the grid need of these photos (a place in the grid
    /// and a path each), in this order, whenever no other command waits. A later `ReadValues`
    /// takes the place of this one.
    ReadValues {
        generation: u64,
        arrangement: Arrangement,
        photos: Vec<(usize, PathBuf)>,
    },
    /// Add the keywords of these photos to the suggested ones, whenever no other command waits and
    /// no value is read; [`Evt::KeywordsCollected`] says when they are. The window sends a few at a
    /// time, while it asks for no picture (SPEC.md §3.2). `more` says that others of the same
    /// folders follow: what they hold is then kept for a while before the file of suggestions is read
    /// and written again, so a folder costs that file a few readings, not one for each few photos. A
    /// later `CollectKeywords` that comes before this one is taken takes its place.
    CollectKeywords { photos: Vec<PathBuf>, more: bool },
    /// Keep how the user arranged the photos for the next start.
    SaveArrangement(Arrangement),
    /// Stage what was typed into fields, for the selected photos: `(field id, text)` each. This
    /// persists intent; it never changes a photo.
    Stage {
        /// Who waits for the answer.
        from: Stager,
        photos: Vec<PathBuf>,
        entries: Vec<(String, String)>,
    },
    /// Write Changed Metadata: every staged edit, one transaction per photo.
    Write,
    /// Restore last write: the retained original of this photo's latest write is put back.
    RestoreLastWrite { photo: PathBuf },
    /// Restore batch: every retained original of one write batch, photo by photo.
    RestoreBatch { batch_id: String },
    /// The user's decision for a transaction of the Recovery view.
    Resolve {
        transaction_id: String,
        resolution: Resolution,
    },
    /// Rename, copy, move or trash photos (SPEC.md §3.2). The answer is [`Evt::Files`].
    Files(FileOperation),
    /// Put a replace-backup back at its original's place, where nothing is.
    RecoverApiBackup { backup: ApiBackup },
    /// Remove the leftover working folders next to the photos of the open folders.
    CleanUp,
    /// What is retained, for the page "Retained Originals". Read-only.
    Retained,
    /// Remove these retained originals for good: exactly the ones that the question named.
    RemoveRetained { backup_ids: Vec<String> },
    /// Remove the photos that the replaces of these transactions kept (Windows): exactly the ones
    /// that the question named.
    RemoveReplaced { transaction_ids: Vec<String> },
    /// Read the keyword lists for the chooser of a field. With `file`, a keyword list file is
    /// first switched off or on for this run.
    OpenChooser {
        field_id: String,
        file: Option<(String, bool)>,
    },
    /// Stage what was chosen in the keyword chooser, for the selected photos. `fingerprint` is
    /// the version of the lists the choice was made from.
    StageChoice {
        photos: Vec<PathBuf>,
        field_id: String,
        actions: Vec<EditAction>,
        fingerprint: String,
    },
    /// Read the lists of the MultiTagger. With `file`, the lists of that file are used from now on.
    OpenLists { file: Option<PathBuf> },
    /// Save Lists: the lists of the MultiTagger as they are in the window, over the file that was
    /// read with the content `based_on`.
    SaveLists {
        path: PathBuf,
        based_on: Option<String>,
        columns: Vec<Column>,
    },
    /// Stage a tick of the MultiTagger for the selected photos.
    StageTick {
        photos: Vec<PathBuf>,
        field_id: String,
        action: EditAction,
    },
    /// Read the keywords of one photo in this field, with what is staged for it: "Copy keywords" of the
    /// menu of photos. Read-only.
    KeywordsOf { photo: PathBuf, field_id: String },
    /// "Paste keywords": stage the keywords for the photos, added to what each holds.
    PasteKeywords {
        photos: Vec<PathBuf>,
        field_id: String,
        keywords: Vec<String>,
    },
    /// Rotate left or right (FPT's rotate of JPEGs): stage a quarter turn of each photo's orientation.
    Rotate { photos: Vec<PathBuf>, turn: Turn },
    /// The staged operations, for the Pending Changes page.
    Pending,
    /// Plan every photo that has staged operations against what is on disk now. Read-only.
    CheckPending,
    /// Correct a pending change: a new operation with this entry takes the place of the old.
    EditPending { operation_id: String, text: String },
    /// Delete pending changes. No photo is touched.
    Discard { operation_ids: Vec<String> },
    /// Read every tag of one photo, for View All Metadata.
    AllMetadata { generation: u64, photo: PathBuf },
    /// Read the captions of slides: the values of the caption fields of the slideshow's settings of
    /// each photo (a place in the grid and a path each), with what is staged for it, one line per field
    /// that has a value. Read-only.
    Captions {
        generation: u64,
        photos: Vec<(usize, PathBuf)>,
    },
    /// Read one field of the photos, for Inspect. A later `Inspect` or `Compare`, and
    /// [`Worker::leave_table`], make the worker give this one up.
    Inspect {
        generation: u64,
        photos: Vec<PathBuf>,
        field_id: String,
    },
    /// Read everything that a few photos hold, for Compare.
    Compare { generation: u64, photos: Vec<PathBuf> },
    /// Stage changed cells of Inspect or Compare. This persists intent; it never changes a photo.
    StageCells { edits: Vec<CellEdit> },
    /// The fields and settings as they are saved, for the Settings page.
    Configuration,
    /// Save fields and settings, and use them from now on. When another FastTagger saved since the
    /// copy was read, nothing is saved.
    SaveConfiguration(Configured),
    /// Read keyword list files and say what is wrong with each, for the Settings page.
    CheckKeywordFiles { paths: Vec<String> },
    /// Read an FPT settings export and say what it holds. Nothing is used.
    PreviewImport { export: PathBuf },
    /// Say what applying the choice would change. Nothing is changed.
    ReviewImport {
        preview: Box<ImportPreview>,
        choice: ImportChoice,
    },
    /// Use what was chosen from an export that was previewed.
    ApplyImport {
        preview: Box<ImportPreview>,
        choice: ImportChoice,
    },
    /// Write the import report as a text file, where the user chose to save it.
    SaveReport { file: PathBuf, text: String },
    /// Export Settings: write the fields and settings that are saved to the file that the user chose
    /// ([`import::export`]). The answer is [`Evt::SettingsExported`].
    ExportSettings { file: PathBuf },
    /// Portable use: keep the fields and settings in a settings file next to the program from now on
    /// ([`WorkerConfig::settings_file`]). The answer is [`Evt::SettingsFile`].
    KeepSettingsBeside,
    /// The state of the search index, the kept searches and the fields that can be searched, for
    /// the Search page.
    SearchPage,
    /// Search the index. The answer is [`Evt::Searched`].
    Search { search: Search },
    /// Save the search under a name. The answer is [`Evt::SearchesKept`].
    SaveSearch { name: String, search: Search },
    /// Forget the saved search of that name. The answer is the same.
    DeleteSearch { name: String },
    /// Read FastPhotoTagger's search file.
    OpenSearchFile { file: PathBuf },
    /// The values of a field in the index with their photos (the Metadata Explorer), after these
    /// filters in turn. The answer is [`Evt::Explored`].
    Explore { field: String, filters: Vec<String> },
    /// Search the index for the photos whose field holds one of these values (the explorer's Search).
    /// The answer is [`Evt::Searched`].
    FindValues { field: String, values: Vec<String> },
    /// Write the index into this file, which the user chose in a save dialog. The answer is
    /// [`Evt::CsvExported`].
    ExportCsv { file: PathBuf },
    /// Set every view count back to zero. The answer is [`Evt::ViewsReset`].
    ResetViews,
    /// Bring the index up to date (FPT "Update Database"), on a thread of its own. It can be
    /// stopped with [`Worker::stop_index`].
    UpdateIndex,
    /// What the indexing thread reports (it sends this itself).
    IndexEvent(UpdateEvent),
    /// What this build and its state are, for the About page.
    Diagnostics,
    /// Run the self-test (SPEC.md §18.1): the store, and one write on a generated picture.
    SelfTest,
    /// An order of the Command Builder. One that edits keywords stages them; it never writes a photo.
    Named { generation: u64, order: Order },
}

/// The indicators around the Metadata panel. Sent after every command that can change one; before the
/// answer to a command that stages, and before [`Evt::Written`].
#[derive(Debug, Default)]
pub struct Status {
    /// The number of staged operations.
    pub pending: usize,
    /// The photos that have staged operations.
    pub pending_paths: Vec<String>,
    /// The photos that staged turns show turned before they are written.
    pub turns: Vec<StagedTurn>,
    /// The settings name active keyword lists, so the chooser has something to show.
    pub has_keywords: bool,
    /// What writing them may need, next to the space there is.
    pub estimate: Option<SpaceEstimate>,
    /// The last write batch that still has originals to restore.
    pub restorable: Option<RestorableBatch>,
    /// What waits for a review. `None` after a command that cannot have changed it (staging):
    /// the window keeps what it shows.
    pub review: Option<Review>,
}

/// The content of the Recovery view.
#[derive(Debug, Default)]
pub struct Review {
    /// The transactions that wait for the user's decision.
    pub items: Vec<RecoveryItem>,
    /// What FastTagger's own folders next to the photos of the open folders hold beyond its
    /// records, and the replace-backups among the photos.
    pub inventory: Inventory,
}

/// What the page "Retained Originals" shows.
#[derive(Debug, Default)]
pub struct RetainedView {
    /// The open folders, as they are on disk.
    pub here: Vec<Retained>,
    /// The other folders, as the records have them.
    pub others: Vec<RetainedFolder>,
}

/// What the grid shows under a photo and sorts it by.
#[derive(Debug, Clone)]
pub struct PhotoValues {
    pub index: usize,
    pub path: PathBuf,
    /// A line for each field of the label, empty where the photo has no value.
    pub label: String,
    pub key: SortKey,
}

/// What the worker reports.
#[derive(Debug)]
pub enum Evt {
    /// Once, after the start: the metadata backend, or why editing is unavailable.
    Engine(Result<BackendDiagnostics>),
    /// Once, after the start: what the reconciliation of interrupted transactions found and did.
    Recovered(Result<Vec<Recovered>>),
    /// Once, after the start, before [`Evt::Recovered`]: the renames and moves that were interrupted,
    /// if there were any, and what became of them.
    MovesRecovered(Result<Vec<RecoveredMove>>),
    /// The answer to [`Cmd::Files`], with what was asked for.
    Files(FileOperation, Result<FilesReport>),
    /// What was opened recently, the latest first: at the start, and when that changes.
    RecentFolders(Vec<Vec<PathBuf>>),
    /// The answer to [`Cmd::ListPhotos`].
    PhotosListed {
        generation: u64,
        listing: FolderListing,
        again: bool,
    },
    View {
        generation: u64,
        result: Result<SelectionView>,
        /// One photo is selected and a retained original of a write of it is there to restore.
        can_restore: bool,
        /// One photo is selected, and no copy of its original is kept of its latest write
        /// ([`Engine::no_copy_of_last_write`]).
        no_copy_kept: bool,
    },
    /// The answer to [`Cmd::Facts`].
    Facts {
        generation: u64,
        photo: PathBuf,
        result: Result<PhotoFacts>,
    },
    /// A view of many photos is being read: so many of them are done.
    ViewProgress {
        generation: u64,
        done: usize,
        total: usize,
    },
    /// How the photos are arranged, as it was kept, with the fields (ID and label) that they can be
    /// arranged by: at the start, and when other fields are in use.
    Arrangement {
        arrangement: Arrangement,
        fields: Vec<(String, String)>,
    },
    /// Why an arrangement is not kept for the next start ([`Cmd::SaveArrangement`]).
    ArrangementNotKept(String),
    /// A part of the answer to [`Cmd::ReadValues`]: so many photos are still to be read.
    Values {
        generation: u64,
        values: Vec<PhotoValues>,
        left: usize,
        /// The lists that a term in brackets names and that there are not.
        unknown_lists: Vec<String>,
    },
    /// The keywords that are suggested while one is typed, at the start and when they change; `None`
    /// while the settings say that none are. The text is what is wrong with their file, or empty.
    Suggestions(Option<Arc<Suggestions>>, String),
    /// The photos of the last [`Cmd::CollectKeywords`] have been read, and what they hold is
    /// suggested; or they will not be, since suggestions are off.
    KeywordsCollected,
    /// The answer to [`Cmd::Stage`]: per field, what was persisted or why nothing was.
    Staged {
        from: Stager,
        results: Vec<(String, Result<StageReport>)>,
    },
    /// One photo of a running write or restore, or one copy of a running removal, is done.
    Progress {
        done: usize,
    },
    /// The end of a write. The indicators after it are in the [`Evt::Status`] before this.
    Written(Result<WriteReport>),
    Restored(Result<RestoreReport>),
    /// The answer to an action of the Recovery view: what was done, or why nothing was.
    Resolved(Result<String>),
    /// What is retained now.
    Retained(Result<RetainedView>),
    /// The answer to [`Cmd::RemoveRetained`]; the fresh list follows as [`Evt::Retained`].
    RetainedRemoved(Result<RemovalReport>),
    /// The same for [`Cmd::RemoveReplaced`].
    ReplacedRemoved(Result<RemovalReport>),
    Status(Status),
    /// The keyword lists for the chooser of a field.
    Library {
        field_id: String,
        library: Arc<Library>,
        state: LibraryState,
        /// The three boxes as the settings have them.
        options: Options,
        files: Vec<KeywordFileSetting>,
    },
    /// The answer to [`Cmd::StageChoice`].
    Chosen {
        field_id: String,
        result: Result<StageReport>,
    },
    /// The answer to [`Cmd::OpenLists`].
    Lists(Result<Lists>),
    /// The answer to [`Cmd::SaveLists`].
    ListsSaved(Result<Lists>),
    /// The answer to [`Cmd::StageTick`].
    Ticked(Result<StageReport>),
    /// The answer to [`Cmd::KeywordsOf`].
    KeywordsOf {
        photo: PathBuf,
        field_id: String,
        result: Result<Vec<String>>,
    },
    /// The answer to [`Cmd::PasteKeywords`].
    KeywordsPasted(Result<StageReport>),
    /// The answer to [`Cmd::Rotate`], with the turn.
    Rotated(Turn, Result<StageReport>),
    /// The staged operations as they are now.
    Pending(Result<Vec<StagedOperation>>),
    /// What a write of the staged operations would do, photo by photo.
    PendingChecked(Result<BatchReview>),
    /// The answer to [`Cmd::EditPending`]; the fresh list follows as [`Evt::Pending`].
    PendingEdited(Result<StageReport>),
    /// The answer to [`Cmd::Discard`]; the fresh list follows as [`Evt::Pending`].
    Discarded(Result<DiscardReport>),
    /// Another FastTagger on the same store has staged, written or otherwise changed something.
    /// The indicators are in the [`Evt::Status`] before this; what else the window shows is to
    /// be read again.
    ChangedElsewhere,
    /// Every tag of one photo, as it is on disk.
    AllMetadata {
        generation: u64,
        result: Result<Vec<MetadataRow>>,
    },
    /// The answer to [`Cmd::Captions`]: the slideshow's settings now, and in the order that was asked
    /// place, path and caption. A photo that cannot be read has no caption.
    Captions {
        generation: u64,
        settings: SlideshowSettings,
        captions: Vec<(usize, PathBuf, String)>,
    },
    /// One field of many photos.
    Inspected {
        generation: u64,
        result: Result<FieldTable>,
    },
    /// A table of many photos is being read: so many of them are done.
    TableProgress {
        generation: u64,
        done: usize,
        total: usize,
    },
    /// What a few photos hold, side by side.
    Compared {
        generation: u64,
        result: Result<Comparison>,
    },
    /// The answer to [`Cmd::StageCells`]: each cell with what became of it.
    CellsStaged(Vec<(CellEdit, CellOutcome)>),
    /// The fields and settings in use, for the Settings page.
    Configuration(Result<Configured>),
    /// The answer to [`Cmd::SaveConfiguration`]: what is in use now, or why nothing was saved.
    ConfigurationSaved(Result<Configured>),
    /// The fields and settings in use are not the ones that the window last got: another
    /// FastTagger saved new ones, or an import was applied. The window uses them from now on.
    ConfigurationChanged(Configured),
    /// Per keyword list file: what is wrong with it, or nothing.
    KeywordFilesChecked(Vec<(String, String)>),
    /// What an FPT settings export holds. Nothing of it is in use.
    ImportPreviewed(Result<Box<ImportPreview>>),
    /// The answer to [`Cmd::ReviewImport`]: what would change, or why the choice is refused.
    ImportReviewed(ImportChoice, Result<import::Changes>),
    /// The answer to [`Cmd::ApplyImport`].
    Imported(Result<ImportReport>),
    /// The answer to [`Cmd::SaveReport`]: the file that was written.
    ReportSaved(Result<PathBuf>),
    /// The answer to [`Cmd::ExportSettings`]: the file that was written.
    SettingsExported(Result<PathBuf>),
    /// Portable use, at the start and as the answer to [`Cmd::KeepSettingsBeside`].
    SettingsFile(SettingsFile),
    /// What the Search page shows.
    SearchPage(Result<SearchPage>),
    /// What a search found, or why it was not made.
    Searched(Result<SearchResult>),
    /// The answer to [`Cmd::SaveSearch`] and [`Cmd::DeleteSearch`]: what was done, as a sentence, or
    /// why nothing was. What the page shows follows.
    SearchesKept(Result<String>),
    /// A search that a file holds, with what it names that this installation does not have.
    SearchLoaded(Result<(Search, Vec<String>)>),
    /// The answer to [`Cmd::Explore`], with the field and the filters it was asked for.
    Explored {
        field: String,
        filters: Vec<String>,
        result: Result<Explored>,
    },
    /// The answer to [`Cmd::ExportCsv`].
    CsvExported(Result<CsvReport>),
    /// The answer to [`Cmd::ResetViews`]: how many photos had views.
    ViewsReset(Result<usize>),
    /// The views of the photos that a search found could not be counted.
    ViewsCounted(Result<()>),
    /// The index is being updated: how far it is, or what it did. The page is told in
    /// [`Evt::SearchPage`] after it.
    Index(UpdateEvent),
    /// One fact per line, for the About page.
    Diagnostics(Vec<String>),
    SelfTested(SelfTest),
    /// The answer to [`Cmd::Named`], or how far it is.
    Named {
        generation: u64,
        answer: Answer,
    },
}

/// Where the worker finds its state.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// The application data folder (the store lives in it).
    pub data_dir: PathBuf,
    /// FastPhotoTagger's settings folder, where an import also looks for the files that an
    /// export names (by default `.fastphototagger` in the user's folder).
    pub fpt_folder: Option<PathBuf>,
    /// A trash folder of a test's own, which takes the deleted photos in place of the system's trash
    /// on every platform (`fsops::trash`); `None` for the system's. Only tests and a `ui-test` build
    /// name one.
    pub home_trash: Option<PathBuf>,
    /// Where the settings file of portable use is, next to the program (`portable::file_beside`), or
    /// `None` where there is no such place. When the file is there at the start, the fields and settings
    /// come from it, and every save goes into it too.
    pub settings_file: Option<PathBuf>,
}

/// Where the fields and settings are kept (portable use, SPEC.md §15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFile {
    /// The settings file next to the program.
    pub file: PathBuf,
    /// The settings are kept in it, and every save goes into it.
    pub kept: bool,
    /// Why it is not used or not written, or what happened, in a sentence; empty when nothing is to be said.
    pub said: String,
    /// What is said is a problem.
    pub problem: bool,
}

/// The running worker. Dropping it cancels a running write or restore after the photo in
/// flight, lets the thread finish its current command and stops it. Nothing is rolled back:
/// what was not started stays pending.
pub struct Worker {
    inbox: Arc<Inbox>,
    cancel: Arc<AtomicBool>,
    /// The generation of the latest `View` that was asked for.
    latest_view: Arc<AtomicU64>,
    /// The same of the latest `Inspect` or `Compare`; 0 when their page was left.
    latest_table: Arc<AtomicU64>,
    /// The running update of the search index stops when this is set.
    index_cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// How many commands wait for the worker at most. Besides these, one `View`, one `ReadValues` and
/// one `CollectKeywords` wait, what the indexing thread reports, and an `OpenFolders` before,
/// between and after them.
const QUEUE: usize = 256;

/// The commands that wait for the worker.
#[derive(Default)]
struct Inbox {
    waiting: Mutex<Waiting>,
    arrived: Condvar,
}

#[derive(Default)]
struct Waiting {
    commands: VecDeque<Cmd>,
    /// The window is gone: no command follows those that wait.
    closed: bool,
    /// The worker thread has ended: it takes no command.
    stopped: bool,
    /// The worker took a command of the window and has not come back for the next one: its answers
    /// may still be on their way.
    running: bool,
}

/// What the indexing thread reports: it is not work that the window asked for.
fn is_report(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::IndexEvent(_))
}

fn is_view(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::View { .. })
}

fn reads_facts(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Facts { .. })
}

fn reads_values(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::ReadValues { .. })
}

fn collects(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::CollectKeywords { .. })
}

/// Waits beside the bounded queue, and is not about the folders that are open when it was sent.
fn is_aside(cmd: &Cmd) -> bool {
    is_view(cmd) || reads_facts(cmd) || reads_values(cmd) || collects(cmd) || matches!(cmd, Cmd::IndexEvent(_))
}

/// How many folders, or choices of several, the store keeps as recent (`Store::touch_recent_folders`).
const RECENT: usize = 10;

/// Of choices of folders, the oldest first, those that change the recent folders when they are
/// remembered in their order: each once, at its latest place, and only the last ten. A choice of
/// no folder is not remembered.
fn latest_choices(choices: Vec<Vec<PathBuf>>) -> Vec<Vec<PathBuf>> {
    let mut latest: Vec<Vec<PathBuf>> = Vec::new();
    for choice in choices.into_iter().filter(|choice| !choice.is_empty()) {
        latest.retain(|earlier| *earlier != choice);
        latest.push(choice);
    }
    let over = latest.len().saturating_sub(RECENT);
    latest.split_off(over)
}

impl Waiting {
    fn is_full(&self) -> bool {
        let bounded = |cmd: &&Cmd| !is_aside(cmd) && !matches!(cmd, Cmd::OpenFolders { .. });
        self.commands.iter().filter(bounded).count() >= QUEUE
    }
}

impl Inbox {
    /// The lock is only held for a step on the queue, which is whole after each of them.
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next command. Those that wait when the window closes are still handed out.
    fn recv(&self, timeout: Option<Duration>) -> std::result::Result<Cmd, RecvTimeoutError> {
        let nothing = |waiting: &mut Waiting| waiting.commands.is_empty() && !waiting.closed;
        let mut waiting = self.lock();
        // The command before has been answered.
        waiting.running = false;
        let mut waiting = match timeout {
            Some(timeout) => {
                self.arrived
                    .wait_timeout_while(waiting, timeout, nothing)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => self
                .arrived
                .wait_while(waiting, nothing)
                .unwrap_or_else(PoisonError::into_inner),
        };
        match waiting.commands.pop_front() {
            Some(cmd) => {
                waiting.running = !is_report(&cmd);
                Ok(cmd)
            }
            None if waiting.closed => Err(RecvTimeoutError::Disconnected),
            None => Err(RecvTimeoutError::Timeout),
        }
    }

    /// What the indexing thread reports. It is never refused, and progress does not pile up: a
    /// newer one takes the place of the one that waits.
    fn report(&self, event: UpdateEvent) {
        let mut waiting = self.lock();
        if waiting.stopped {
            return;
        }
        if matches!(event, UpdateEvent::Progress(_)) {
            let is_progress = |cmd: &Cmd| matches!(cmd, Cmd::IndexEvent(UpdateEvent::Progress(_)));
            waiting.commands.retain(|cmd| !is_progress(cmd));
        }
        waiting.commands.push_back(Cmd::IndexEvent(event));
        self.arrived.notify_one();
    }
}

/// Says that the worker thread has ended, in whatever way it ends.
struct Stopping(Arc<Inbox>);

impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.lock().stopped = true;
    }
}

/// How often the worker looks, between commands, whether another FastTagger changed the store.
const LOOK_EVERY: Duration = Duration::from_millis(500);

impl Worker {
    /// Starts the worker thread. `notify` is called on that thread for every event; the GUI
    /// passes a function that forwards the event into its event loop.
    pub fn start(config: WorkerConfig, notify: impl Fn(Evt) + Send + 'static) -> Result<Worker> {
        let inbox = Arc::new(Inbox::default());
        let stopping = Stopping(inbox.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let latest_view = Arc::new(AtomicU64::new(0));
        let latest_table = Arc::new(AtomicU64::new(0));
        let index_cancel = Arc::new(AtomicBool::new(false));
        let (stop, index_stop) = (cancel.clone(), index_cancel.clone());
        let latest = [latest_view.clone(), latest_table.clone()];
        let thread = std::thread::Builder::new()
            .name("ft-worker".to_string())
            .spawn(move || {
                let latest = [&*latest[0], &*latest[1]];
                run(config, &stopping.0, &stop, &index_stop, latest, notify)
            })
            .map_err(|e| Error::internal(format!("could not start the worker thread: {e}")))?;
        Ok(Worker {
            inbox,
            cancel,
            latest_view,
            latest_table,
            index_cancel,
            thread: Some(thread),
        })
    }

    /// Hands a command to the worker without waiting. A full queue is reported, not waited for.
    /// A `View` is never refused: it takes the place of the one that waits, and comes after every
    /// command that was sent before it. An `OpenFolders` is never refused either: the window shows
    /// the folders already, and what it asks for next is about them.
    pub fn send(&self, mut cmd: Cmd) -> Result<()> {
        let mut waiting = self.inbox.lock();
        if waiting.stopped {
            return Err(Error::internal("the worker has stopped"));
        }
        match &mut cmd {
            Cmd::View { generation, .. } => {
                // A view that is being read for an older selection is given up.
                self.latest_view.store(*generation, Ordering::SeqCst);
                waiting.commands.retain(|cmd| !is_view(cmd));
            }
            Cmd::ReadValues { .. } => waiting.commands.retain(|cmd| !reads_values(cmd)),
            // The facts of a photo that was left are not read.
            Cmd::Facts { .. } => waiting.commands.retain(|cmd| !reads_facts(cmd)),
            Cmd::CollectKeywords { .. } => waiting.commands.retain(|cmd| !collects(cmd)),
            Cmd::OpenFolders { before, .. } => {
                // Takes the place of the one before it, unless a command between them is about
                // those folders. So no more of them wait than other commands, and one. The folders
                // of the one it replaces were open all the same (FPT's recent folders).
                let is_about_them = |cmd: &Cmd| !is_aside(cmd);
                let at = waiting.commands.iter().rposition(is_about_them);
                if let Some(at) = at
                    && matches!(waiting.commands.get(at), Some(Cmd::OpenFolders { .. }))
                    && let Some(Cmd::OpenFolders {
                        folders: left,
                        before: mut all,
                    }) = waiting.commands.remove(at)
                {
                    all.push(left);
                    all.append(before);
                    *before = latest_choices(all);
                }
            }
            _ if waiting.is_full() => {
                return Err(Error::new(ErrorKind::Busy, "FastTagger is busy; try again in a moment"));
            }
            Cmd::Inspect { generation, .. } | Cmd::Compare { generation, .. } => {
                // A table that is being read for an older request is given up.
                self.latest_table.store(*generation, Ordering::SeqCst);
            }
            _ => {}
        }
        waiting.commands.push_back(cmd);
        self.inbox.arrived.notify_one();
        Ok(())
    }

    /// The page of Inspect or Compare was left: a table that is being read for it is given up.
    pub fn leave_table(&self) {
        self.latest_table.store(0, Ordering::SeqCst);
    }

    /// Whether a command of the window waits or runs: its answers are still to come. The reports of the
    /// indexing thread do not count. The worker sends a command's answers before it says that it is
    /// done, so an answer that this does not count is already on its way to the window.
    pub fn is_working(&self) -> bool {
        let waiting = self.inbox.lock();
        !waiting.stopped && (waiting.running || waiting.commands.iter().any(|cmd| !is_report(cmd)))
    }

    /// Whether the worker takes a command now.
    pub fn has_room(&self) -> bool {
        let waiting = self.inbox.lock();
        !waiting.stopped && !waiting.is_full()
    }

    /// Cancel: the running write or restore starts no further photo (SPEC.md §8.10), and
    /// the running removal of retained originals no further copy.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// The running update of the search index stops after the photo in hand. What was read is
    /// kept, and the next update goes on from there.
    pub fn stop_index(&self) {
        self.index_cancel.store(true, Ordering::SeqCst);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // The photos in flight are finished; closing the inbox ends the loop after what waits in it.
        self.cancel();
        self.stop_index();
        self.inbox.lock().closed = true;
        self.inbox.arrived.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Saves what the page holds, unless the fields or settings were saved by another FastTagger
/// since the page read them. Then nothing is saved, and the window is told what is in use now.
fn save_configuration(engine: &mut Engine, page: Configured, notify: &impl Fn(Evt)) -> Result<Configured> {
    match engine.save_configured(page, "user") {
        Ok(()) => Ok(engine.configured()),
        Err(e) if e.kind == ErrorKind::Conflict => {
            // The engine may not have read what the other one saved yet.
            if engine.refresh_configuration().is_ok() {
                notify(Evt::ConfigurationChanged(engine.configured()));
                notify(Evt::ChangedElsewhere);
            }
            Err(Error::new(
                ErrorKind::Conflict,
                "Another FastTagger saved fields or settings after this page read them. Nothing was saved, \
                 and what it saved is in use now. Close this page and open it again to see it.",
            ))
        }
        Err(e) => Err(e),
    }
}

/// Portable use at the start: when the settings file next to the program is there, its fields and
/// settings are the ones in use, saved on this computer too, and every save goes into the file from now
/// on. A file that cannot be used is left as it is, and nothing is written into it.
pub(crate) fn settings_at_start(engine: &mut Engine, file: &Path) -> SettingsFile {
    let answer = |kept, said: String, problem| SettingsFile {
        file: file.to_path_buf(),
        kept,
        said,
        problem,
    };
    if let Err(e) = std::fs::symlink_metadata(file)
        && e.kind() == std::io::ErrorKind::NotFound
    {
        return answer(false, String::new(), false);
    }
    let taken = portable::read(engine, file).and_then(|(fields, settings)| {
        if fields != engine.fields() || settings != *engine.settings() {
            engine.save_configuration(fields, settings, portable::PROVENANCE)?;
        }
        Ok(())
    });
    match taken {
        Ok(()) => {
            engine.keep_settings_in(Some(file.to_path_buf()));
            answer(true, String::new(), false)
        }
        Err(e) => answer(
            false,
            format!(
                "{} FastTagger uses the settings of this computer, and writes nothing into that file.",
                e.message
            ),
            true,
        ),
    }
}

/// "Keep Settings Next to the Program": the fields and settings in use go into a new settings file next to
/// the program, and every save from now on too. A file that is there already is not replaced: it was not
/// usable at the start, or another FastTagger made it since.
fn keep_beside(engine: &mut Engine, file: Option<&Path>, data_dir: &Path) -> Result<SettingsFile> {
    let file = file.ok_or_else(|| Error::invalid("FastTagger does not know the folder of its program."))?;
    if std::fs::symlink_metadata(file).is_ok() {
        return Err(Error::invalid(format!(
            "There is a settings file next to the program already, {}. FastTagger reads it when it starts, and \
             does not replace it. Nothing was written.",
            file.display()
        )));
    }
    portable::write(file, engine.fields(), engine.settings())?;
    engine.keep_settings_in(Some(file.to_path_buf()));
    Ok(SettingsFile {
        file: file.to_path_buf(),
        kept: true,
        said: format!(
            "The settings are kept next to the program now, in {}. FastTagger reads them there when it starts. It \
             writes them there with every save, so they go wherever the program goes. Pending changes, the journal \
             and the retained originals stay on this computer, in {}. To keep the settings on this computer only, \
             remove that file while FastTagger is closed.",
            file.display(),
            data_dir.display()
        ),
        problem: false,
    })
}

/// What was found in all of these folders. One that cannot be looked into adds nothing.
fn inventory(engine: &Engine, folders: &[PathBuf]) -> Inventory {
    let mut all = Inventory::default();
    for found in folders.iter().filter_map(|folder| engine.inventory(folder).ok()) {
        all.orphan_staging.extend(found.orphan_staging);
        all.api_backups.extend(found.api_backups);
    }
    all
}

fn status(engine: &Engine, folders: &[PathBuf], with_review: bool) -> Status {
    Status {
        pending: engine.pending_count().unwrap_or(0),
        pending_paths: engine.store().staged_paths().unwrap_or_default(),
        turns: engine.staged_turns().unwrap_or_default(),
        has_keywords: !engine.settings().keyword_files.is_empty(),
        estimate: engine.space_estimate().ok(),
        restorable: engine.restorable_batch().ok().flatten(),
        review: with_review.then(|| Review {
            items: engine.recovery_items().unwrap_or_default(),
            inventory: inventory(engine, folders),
        }),
    }
}

/// The answers to a command that changed what is staged, after the indicators as they are now: when
/// the window says that photos are staged, their cells are marked so already (SPEC.md §11.4). Sent the
/// other way round, the window could say "staged" for a frame or more while the cell did not.
fn answer_after_status(
    engine: &Result<Engine>,
    folders: &[PathBuf],
    with_review: bool,
    notify: &impl Fn(Evt),
    answers: impl IntoIterator<Item = Evt>,
) {
    if let Ok(engine) = engine {
        notify(Evt::Status(status(engine, folders, with_review)));
    }
    for answer in answers {
        notify(answer);
    }
}

fn retained(engine: &Engine, folders: &[PathBuf]) -> Result<RetainedView> {
    Ok(RetainedView {
        here: folders
            .iter()
            .map(|folder| engine.retained(folder))
            .collect::<Result<_>>()?,
        others: engine.retained_folders(folders)?,
    })
}

/// Tells the window what was opened recently, when that is not what it was told last.
fn recent_folders(engine: &Engine, told: &mut Vec<Vec<PathBuf>>, notify: &impl Fn(Evt)) {
    if let Ok(now) = engine.store().recent_folders()
        && now != *told
    {
        told.clone_from(&now);
        notify(Evt::RecentFolders(now));
    }
}

/// The engine, or why there is none, said with what cannot be done because of it.
fn ready<'a>(engine: &'a Result<Engine>, what: &str) -> Result<&'a Engine> {
    engine
        .as_ref()
        .map_err(|e| Error::new(e.kind, format!("{what}: {}", e.message)))
}

/// The keywords that one photo holds in a field after what is staged for it ([`Cmd::KeywordsOf`]).
fn keywords_in(view: Option<SelectionView>, field_id: &str) -> Result<Vec<String>> {
    let view = view.ok_or_else(|| Error::invalid("The photo was not read."))?;
    if let Some((_, why)) = view.unreadable.first() {
        return Err(Error::invalid(format!("The photo cannot be read: {}", why.message())));
    }
    let field = view.fields.into_iter().find(|field| field.field_id == field_id);
    let field = field.ok_or_else(|| Error::invalid("The photo has no such field."))?;
    Ok(field.held)
}

/// The captions of slides ([`Cmd::Captions`]): the values that the labels of the grid would show,
/// one line per field, without the lines of fields that the photo has no value in.
fn captions(
    engine: Option<&Engine>,
    fields: &[String],
    photos: Vec<(usize, PathBuf)>,
) -> Vec<(usize, PathBuf, String)> {
    let Some(engine) = engine else {
        return photos
            .into_iter()
            .map(|(index, path)| (index, path, String::new()))
            .collect();
    };
    let places: Vec<usize> = fields
        .iter()
        .filter_map(|id| engine.fields().iter().position(|field| field.id == *id))
        .collect();
    let mut staged: HashMap<String, Vec<StagedOperation>> = HashMap::new();
    if !places.is_empty() {
        for op in engine.store().staged().unwrap_or_default() {
            staged.entry(op.path.clone()).or_default().push(op);
        }
    }
    photos
        .into_iter()
        .map(|(index, path)| {
            let ops: Vec<&StagedOperation> = path
                .to_str()
                .and_then(|key| staged.get(key))
                .into_iter()
                .flatten()
                .collect();
            let caption = match places.is_empty() {
                true => String::new(),
                false => engine.sort_values(&path, &ops).map_or_else(
                    |_| String::new(),
                    |read| {
                        let lines = places.iter().filter_map(|place| read.fields.get(*place));
                        // A list is "a; b", without the semicolon that ends it in an entry.
                        let line = |value| plan::display(value).trim_end_matches(';').trim().to_string();
                        let lines: Vec<String> = lines.map(line).filter(|line| !line.is_empty()).collect();
                        lines.join("\n")
                    },
                ),
            };
            (index, path, caption)
        })
        .collect()
}

/// The same for a command that changes the fields or the settings.
fn ready_mut<'a>(engine: &'a mut Result<Engine>, what: &str) -> Result<&'a mut Engine> {
    engine
        .as_mut()
        .map_err(|e| Error::new(e.kind, format!("{what}: {}", e.message)))
}

/// What the About page says about this build and its state (SPEC.md §14.3). No file name of a photo
/// and no metadata value is part of it.
fn diagnostics(config: &WorkerConfig, engine: &Result<Engine>) -> Vec<String> {
    let mut facts = vec![
        format!("Platform: {}", engine::platform_id().unwrap_or("not supported")),
        format!("Application data: {}", config.data_dir.display()),
        format!("Rules for what a write may change: version {FOOTPRINT_VERSION}."),
    ];
    let ends = crate::ends::lines(&config.data_dir);
    if let Some(last) = ends.last() {
        facts.push(format!(
            "Ends without closing the window, in {}: {} lines, the last: {last}",
            crate::ends::FILE,
            ends.len()
        ));
    }
    let engine = match engine {
        Ok(engine) => engine,
        Err(e) => {
            facts.push(format!("Metadata engine: unavailable ({})", e.message));
            return facts;
        }
    };
    let backend = engine.backend().diagnostics();
    facts.push(format!("Metadata backend: {} {}", backend.name, backend.version));
    let store = engine.store();
    if let (Ok(schema), Ok(mode)) = (store.schema_version(), store.journal_mode()) {
        facts.push(format!("Store: schema {schema}, journal mode {mode}."));
    }
    facts.push(format!(
        "Pending changes: {}. Transactions that wait for a review: {}.",
        engine.pending_count().unwrap_or(0),
        engine.recovery_items().map_or(0, |items| items.len())
    ));
    // Retained-backup storage use (SPEC.md §14.3), without a folder or a photo by name.
    if let Ok(folders) = engine.retained_folders(&[]) {
        let (copies, bytes) = folders
            .iter()
            .fold((0, 0), |sum, folder| (sum.0 + folder.copies, sum.1 + folder.bytes));
        facts.push(format!(
            "Retained originals, by the records: {copies}, {}. Folders with retained originals: {}.",
            crate::text::size_text(bytes),
            folders.len()
        ));
    }
    facts.push(match engine.import_report() {
        Ok(Some((_, provenance))) => format!("Settings were imported from FastPhotoTagger ({provenance})."),
        _ => "No settings were imported from FastPhotoTagger.".to_string(),
    });
    if let Some(file) = engine.settings_file() {
        facts.push(format!(
            "Settings are kept next to the program too (portable use): {}",
            file.display()
        ));
    }
    facts
}

/// The longest line of a label, in characters: more is not shown under any thumbnail.
const LABEL: usize = 200;
/// How long the worker reads values before it looks for a command again.
const VALUES_FOR: Duration = Duration::from_millis(8);
/// How often the window hears of them.
const VALUES_EVERY: Duration = Duration::from_millis(100);

/// What is being read for the labels and the order of the grid.
struct Reading {
    generation: u64,
    arrangement: Arrangement,
    sorter: Sorter,
    unknown_lists: Vec<String>,
    /// The fields or the date taken are asked for. Without them, no photo is read.
    reads: bool,
    /// The dates of the files are asked for: they are asked of the file system.
    file_dates: bool,
    photos: VecDeque<(usize, PathBuf)>,
    /// The staged operations as they were when the reading began. Staging asks for the labels anew.
    staged: HashMap<String, Vec<StagedOperation>>,
    done: Vec<PhotoValues>,
    reported: Instant,
}

impl Reading {
    /// Without an engine there is no value, only the file names.
    fn new(
        engine: Option<&Engine>,
        generation: u64,
        arrangement: Arrangement,
        photos: Vec<(usize, PathBuf)>,
    ) -> Reading {
        let names_a_list = arrangement.levels().any(|level| level.promote.contains('['));
        let library = match engine.filter(|_| names_a_list) {
            Some(engine) => engine.library().library,
            None => Arc::new(Library::build(&[])),
        };
        let sorter = Sorter::new(&arrangement, &library);
        let mut staged: HashMap<String, Vec<StagedOperation>> = HashMap::new();
        for op in engine.and_then(|e| e.store().staged().ok()).unwrap_or_default() {
            staged.entry(op.path.clone()).or_default().push(op);
        }
        Reading {
            generation,
            unknown_lists: sorter.unknown(),
            reads: arrangement.reads_photos(),
            file_dates: arrangement.reads_file_dates(),
            arrangement,
            sorter,
            photos: photos.into(),
            staged,
            done: Vec::new(),
            reported: Instant::now(),
        }
    }

    fn read(&self, engine: Option<&Engine>, index: usize, path: PathBuf) -> PhotoValues {
        let staged: Vec<&StagedOperation> = path
            .to_str()
            .and_then(|path| self.staged.get(path))
            .into_iter()
            .flatten()
            .collect();
        // A photo that cannot be read has no value to show or to sort by. The panel says why.
        let read = engine
            .filter(|_| self.reads)
            .and_then(|engine| engine.sort_values(&path, &staged).ok());
        let (values, taken, changed) = match read {
            Some(read) => (read.fields, read.taken, Some(read.changed)),
            None => (Vec::new(), None, None),
        };
        // Where no photo is read, its date is asked of the file system alone.
        let changed = match self.file_dates {
            true => changed.or_else(|| fsops::identity(&path).ok().flatten().map(|identity| identity.mtime_ns)),
            false => None,
        };
        let value = |id: &str| {
            engine
                .and_then(|engine| engine.fields().iter().position(|field| field.id == id))
                .and_then(|place| values.get(place))
                .map(plan::display)
                .unwrap_or_default()
        };
        let line = |text: String| {
            text.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(LABEL)
                .collect::<String>()
        };
        let mut lines: Vec<String> = self.arrangement.labels.iter().map(|id| line(value(id))).collect();
        if self.arrangement.date_label {
            lines.push(taken.map(|moment| moment.to_string()).unwrap_or_default());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        PhotoValues {
            index,
            label: lines.join("\n"),
            key: self.sorter.key(&name, &value, Dates { taken, changed }),
            path,
        }
    }

    /// Reads on for a moment. `false` when there is nothing left.
    fn go_on(&mut self, engine: Option<&Engine>, notify: &impl Fn(Evt)) -> bool {
        let started = Instant::now();
        while let Some((index, path)) = self.photos.pop_front() {
            let values = self.read(engine, index, path);
            self.done.push(values);
            if started.elapsed() >= VALUES_FOR {
                break;
            }
        }
        if self.photos.is_empty() || self.reported.elapsed() >= VALUES_EVERY {
            self.reported = Instant::now();
            notify(Evt::Values {
                generation: self.generation,
                values: std::mem::take(&mut self.done),
                left: self.photos.len(),
                unknown_lists: self.unknown_lists.clone(),
            });
        }
        !self.photos.is_empty()
    }
}

/// How long the worker collects keywords before it looks for a command again.
const COLLECT_FOR: Duration = Duration::from_millis(8);
/// How long the keywords that were collected may wait for the file of suggestions while more photos
/// of the same folders come.
const TELL_EVERY: Duration = Duration::from_secs(5);

/// The keywords that are suggested, and where more of them come from (SPEC.md §3.2).
#[derive(Default)]
struct Suggesting {
    /// The photos whose keywords are still to be read.
    photos: VecDeque<PathBuf>,
    /// The window waits for [`Evt::KeywordsCollected`].
    asked: bool,
    /// The window sends more photos of the same folders after these ([`Cmd::CollectKeywords`]).
    more: bool,
    /// When the file of suggestions was last read for the window.
    told_at: Option<Instant>,
    /// The keywords that were read and are not in the file yet, as far as that is known.
    found: BTreeSet<String>,
    /// What the window was told: whether keywords are suggested, and which.
    on: Option<bool>,
    told: Option<Arc<Suggestions>>,
    /// The size and time of the file of suggestions just before it was last read for the window.
    read_at: Option<FileMark>,
}

/// The size and the time of the last change of a file, or `None` when there is none.
type FileMark = Option<(u64, Option<std::time::SystemTime>)>;

fn file_mark(path: &Path) -> FileMark {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

impl Suggesting {
    /// Another FastTagger may have added to the file of suggestions (an agent's import, a second
    /// window's): the window is told again when the file is not as it was when it was last read.
    /// Only a look at the file's size and time, as the store changes at each look while another
    /// process writes many photos.
    fn changed_elsewhere(&mut self, engine: &Engine, notify: &impl Fn(Evt)) {
        if self.on == Some(true)
            && engine.settings().use_suggestions
            && self.read_at != Some(file_mark(&engine.suggestions_file()))
        {
            self.tell(engine, notify);
        }
    }

    /// Tells the window what is suggested: what the file holds now, with what was found.
    fn tell(&mut self, engine: &Engine, notify: &impl Fn(Evt)) {
        let on = engine.settings().use_suggestions;
        // Before the file is read: a change that comes meanwhile is found at the next look. One of
        // this worker's own adds below makes the next look read the file once more, to no harm.
        self.read_at = Some(file_mark(&engine.suggestions_file()));
        if !on {
            self.photos.clear();
            self.found.clear();
        }
        let found: Vec<String> = std::mem::take(&mut self.found).into_iter().collect();
        // What cannot be added to the file is said, and what it holds is suggested.
        let mut problem = String::new();
        let suggestions = match on {
            true => engine
                .add_suggestions(&found)
                .or_else(|e| {
                    problem = e.message;
                    engine.suggestions()
                })
                .unwrap_or_default(),
            false => Suggestions::default(),
        };
        self.told_at = Some(Instant::now());
        if self.on != Some(on) || self.told.as_deref() != Some(&suggestions) || !problem.is_empty() {
            let suggestions = Arc::new(suggestions);
            self.on = Some(on);
            self.told = Some(suggestions.clone());
            notify(Evt::Suggestions(on.then_some(suggestions), problem));
        }
        if self.photos.is_empty() && std::mem::take(&mut self.asked) {
            notify(Evt::KeywordsCollected);
        }
    }

    /// Reads on for a moment.
    fn go_on(&mut self, engine: &Engine, notify: &impl Fn(Evt)) {
        let started = Instant::now();
        while let Some(photo) = self.photos.pop_front() {
            // A photo that cannot be read has no keyword to suggest. The panel says why.
            self.found.extend(engine.keywords_in(&photo).unwrap_or_default());
            if started.elapsed() >= COLLECT_FOR {
                break;
            }
        }
        if !self.photos.is_empty() {
            return;
        }
        // Each telling reads the whole file, and writes it when something is new. While more photos
        // come, it waits a while; the last of them, or the next command that tells, ends that.
        let told_lately = self.told_at.is_some_and(|told| told.elapsed() < TELL_EVERY);
        if self.more && told_lately {
            if std::mem::take(&mut self.asked) {
                notify(Evt::KeywordsCollected);
            }
        } else {
            self.tell(engine, notify);
        }
    }
}

fn arrangement(engine: &Engine) -> Evt {
    let field = |field: &plan::FieldDefinition| (field.id.clone(), field.label.clone());
    Evt::Arrangement {
        arrangement: engine.arrangement(),
        fields: engine.fields().iter().map(field).collect(),
    }
}

/// What the Search page shows, for the window.
fn search_page(engine: &Result<Engine>, updating: bool) -> Evt {
    Evt::SearchPage(ready(engine, "The search index cannot be read").and_then(|e| SearchPage::of(e, updating)))
}

fn run(
    config: WorkerConfig,
    inbox: &Arc<Inbox>,
    cancel: &AtomicBool,
    index_cancel: &Arc<AtomicBool>,
    [latest_view, latest_table]: [&AtomicU64; 2],
    notify: impl Fn(Evt),
) {
    // The update of the search index, until its end was reported. It is stopped and waited for
    // when this ends, and never replaced: the one that goes sets the stop of the one that comes.
    let mut updater: Option<Updater> = None;
    // The engine lives as long as the worker. Without it folders can still be browsed.
    let mut engine = Engine::open(&config.data_dir);
    if let Ok(engine) = &mut engine {
        engine.set_home_trash(config.home_trash.clone());
        if let Some(file) = &config.settings_file {
            notify(Evt::SettingsFile(settings_at_start(engine, file)));
        }
    }
    notify(Evt::Engine(match &engine {
        Ok(engine) => Ok(engine.backend().diagnostics()),
        Err(e) => Err(e.clone()),
    }));
    let mut folders: Vec<PathBuf> = Vec::new();
    // The store's version that the window has been told about, and when to look at it again.
    let mut seen = engine.as_ref().ok().and_then(|e| e.store().data_version().ok());
    let mut look_at = Instant::now() + LOOK_EVERY;
    let mut recent: Vec<Vec<PathBuf>> = Vec::new();
    // What the labels and the order of the grid still need, and the fields that they know.
    let mut reading: Option<Reading> = None;
    let mut arranged_for = None;
    let mut suggesting = Suggesting::default();
    if let Ok(engine) = &engine {
        // Interrupted transactions are reconciled with what is on disk before anything else
        // (SPEC.md §8.9). Nothing is replayed. Where each photo is comes first: a rename
        // or move that was interrupted is settled before any move can begin.
        match engine.recover_moves() {
            Ok(found) if found.is_empty() => {}
            found => notify(Evt::MovesRecovered(found)),
        }
        notify(Evt::Recovered(engine.recover()));
        notify(Evt::Status(status(engine, &[], true)));
        recent_folders(engine, &mut recent, &notify);
    } else {
        // Without an engine the photos can still be arranged by their names.
        notify(Evt::Arrangement {
            arrangement: Arrangement::default(),
            fields: Vec::new(),
        });
    }

    loop {
        if let Ok(engine) = &mut engine
            && Instant::now() >= look_at
        {
            let started = Instant::now();
            if let Ok(version) = engine.store().data_version()
                && seen != Some(version)
            {
                seen = Some(version);
                // Fields and settings that the other one saved are in use before anything is
                // read again (SPEC.md §1.5). What cannot be used leaves the ones
                // in use as they are, and the next look finds it again only if it changes.
                if engine.refresh_configuration().unwrap_or(false) {
                    notify(Evt::ConfigurationChanged(engine.configured()));
                }
                notify(Evt::Status(status(engine, &folders, true)));
                recent_folders(engine, &mut recent, &notify);
                // An import elsewhere adds FPT's suggested keywords to their file before it saves
                // its report in the store.
                suggesting.changed_elsewhere(engine, &notify);
                notify(Evt::ChangedElsewhere);
            }
            // While another process writes many photos, each look finds a change. Most of the
            // time stays for the commands of this window.
            look_at = Instant::now() + LOOK_EVERY.max(4 * started.elapsed());
        }
        if let Ok(engine) = &engine
            && arranged_for.as_ref() != Some(engine.configuration_revision())
        {
            arranged_for = Some(engine.configuration_revision().clone());
            notify(arrangement(engine));
        }
        // At the start, and after another process switched them on or off.
        if let Ok(engine) = &engine
            && suggesting.on != Some(engine.settings().use_suggestions)
        {
            suggesting.tell(engine, &notify);
        }
        let next = match &engine {
            // Values are read while no command waits.
            _ if reading.is_some() => match inbox.recv(Some(Duration::ZERO)) {
                Err(RecvTimeoutError::Timeout) => {
                    let engine = engine.as_ref().ok();
                    if !reading.as_mut().is_some_and(|reading| reading.go_on(engine, &notify)) {
                        reading = None;
                    }
                    continue;
                }
                next => next,
            },
            // Then keywords are collected, while no command waits.
            Ok(engine) if !suggesting.photos.is_empty() => match inbox.recv(Some(Duration::ZERO)) {
                Err(RecvTimeoutError::Timeout) => {
                    suggesting.go_on(engine, &notify);
                    continue;
                }
                next => next,
            },
            Ok(_) => inbox.recv(Some(look_at.saturating_duration_since(Instant::now()))),
            // Without an engine there is no store to look at.
            Err(_) => inbox.recv(None),
        };
        let cmd = match next {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // A keyword list switched off or on changes nothing of what the Recovery view shows. (Staging
        // does not either: its answers come after the indicators, by `answer_after_status`.)
        let with_review = !matches!(cmd, Cmd::OpenChooser { .. });
        match cmd {
            Cmd::OpenFolders {
                folders: opened,
                before,
            } => {
                if let Ok(engine) = ready(&engine, "") {
                    for choice in before.iter().chain([&opened]) {
                        // Forgetting a recent folder is not worth a message.
                        let _ = engine.store().touch_recent_folders(choice);
                        for folder in choice {
                            engine.forget_folder(folder);
                        }
                    }
                    recent_folders(engine, &mut recent, &notify);
                }
                folders = opened;
            }
            Cmd::ListPhotos {
                generation,
                photos,
                again,
            } => {
                if !again {
                    let paths: Vec<String> = photos
                        .iter()
                        .filter_map(|photo| photo.to_str().map(str::to_string))
                        .collect();
                    let counted = ready(&engine, "The views were not counted").and_then(|e| e.count_views(&paths));
                    if let Err(e) = counted {
                        notify(Evt::ViewsCounted(Err(e)));
                    }
                }
                notify(Evt::PhotosListed {
                    generation,
                    listing: thumbs::list_photos(&photos),
                    again,
                });
                continue;
            }
            Cmd::View { generation, photos } => {
                let superseded = || latest_view.load(Ordering::SeqCst) != generation;
                let total = photos.len();
                let result = ready(&engine, "The metadata cannot be read").and_then(|e| {
                    e.view_selection(&photos, &superseded, &mut |done| {
                        if total > 40 && done % 20 == 0 {
                            notify(Evt::ViewProgress {
                                generation,
                                done,
                                total,
                            });
                        }
                    })
                });
                let can_restore = match photos.as_slice() {
                    [photo] => ready(&engine, "").is_ok_and(|e| e.last_write(photo).ok().flatten().is_some()),
                    _ => false,
                };
                let no_copy_kept = match photos.as_slice() {
                    [photo] if !can_restore => {
                        ready(&engine, "").is_ok_and(|e| e.no_copy_of_last_write(photo).unwrap_or(false))
                    }
                    _ => false,
                };
                // `None` means that a newer selection took over: nothing is reported for this one.
                if let Some(result) = result.transpose() {
                    notify(Evt::View {
                        generation,
                        result,
                        can_restore,
                        no_copy_kept,
                    });
                }
                // A view changes none of the indicators.
                continue;
            }
            Cmd::ReadValues {
                generation,
                arrangement,
                photos,
            } => {
                reading = Some(Reading::new(engine.as_ref().ok(), generation, arrangement, photos));
                continue;
            }
            Cmd::CollectKeywords { photos, more } => {
                match &engine {
                    Ok(engine) if engine.settings().use_suggestions => {
                        // After the photos that a write changed, if they are not read yet.
                        suggesting.photos.extend(photos);
                        suggesting.asked = true;
                        suggesting.more = more;
                        if suggesting.photos.is_empty() {
                            suggesting.tell(engine, &notify);
                        }
                    }
                    _ => notify(Evt::KeywordsCollected),
                }
                continue;
            }
            Cmd::SaveArrangement(chosen) => {
                let saved = ready(&engine, "The arrangement is not kept").and_then(|e| e.save_arrangement(&chosen));
                if let Err(e) = saved {
                    notify(Evt::ArrangementNotKept(e.message));
                }
                continue;
            }
            Cmd::Stage { from, photos, entries } => {
                let mut results = Vec::new();
                for (field_id, text) in entries {
                    let request = StageRequest {
                        files: photos.clone(),
                        field_id: field_id.clone(),
                        text,
                    };
                    results.push((
                        field_id,
                        ready(&engine, "The edit cannot be staged").and_then(|e| e.stage(&request)),
                    ));
                }
                answer_after_status(&engine, &folders, false, &notify, [Evt::Staged { from, results }]);
                continue;
            }
            Cmd::OpenChooser { field_id, file } => {
                if let Ok(engine) = ready(&engine, "") {
                    if let Some((path, active)) = file {
                        engine.set_keyword_file_active(&path, active);
                    }
                    let now = engine.library();
                    notify(Evt::Library {
                        field_id,
                        library: now.library,
                        state: now.state,
                        options: engine.settings().chooser,
                        files: engine.keyword_files(),
                    });
                }
            }
            Cmd::StageChoice {
                photos,
                field_id,
                actions,
                fingerprint,
            } => {
                let result = ready(&engine, "The choice cannot be staged")
                    .and_then(|e| e.stage_actions(&photos, &field_id, &actions, &fingerprint));
                answer_after_status(&engine, &folders, false, &notify, [Evt::Chosen { field_id, result }]);
                continue;
            }
            Cmd::OpenLists { file } => {
                let engine = ready(&engine, "The lists cannot be read");
                notify(Evt::Lists(engine.and_then(|engine| match &file {
                    Some(file) => engine.use_multi_lists(file),
                    None => engine.multi_lists(),
                })));
                continue;
            }
            Cmd::SaveLists {
                path,
                based_on,
                columns,
            } => {
                let engine = ready(&engine, "The lists were not saved");
                notify(Evt::ListsSaved(engine.and_then(|engine| {
                    engine.save_multi_lists(&path, based_on.as_deref(), &columns)
                })));
                continue;
            }
            Cmd::StageTick {
                photos,
                field_id,
                action,
            } => {
                let ticked = ready(&engine, "The tick cannot be staged")
                    .and_then(|engine| engine.stage_tick(&photos, &field_id, &action));
                answer_after_status(&engine, &folders, false, &notify, [Evt::Ticked(ticked)]);
                continue;
            }
            Cmd::KeywordsOf { photo, field_id } => {
                let result = ready(&engine, "The keywords cannot be read")
                    .and_then(|e| e.view_selection(std::slice::from_ref(&photo), &|| false, &mut |_| {}))
                    .and_then(|view| keywords_in(view, &field_id));
                notify(Evt::KeywordsOf {
                    photo,
                    field_id,
                    result,
                });
                continue;
            }
            Cmd::PasteKeywords {
                photos,
                field_id,
                keywords,
            } => {
                let action = EditAction::Append(keywords);
                let pasted = ready(&engine, "The keywords cannot be staged")
                    .and_then(|engine| engine.stage_tick(&photos, &field_id, &action));
                answer_after_status(&engine, &folders, false, &notify, [Evt::KeywordsPasted(pasted)]);
                continue;
            }
            Cmd::Rotate { photos, turn } => {
                let rotated =
                    ready(&engine, "The photos cannot be turned").and_then(|engine| engine.rotate(&photos, turn));
                answer_after_status(&engine, &folders, false, &notify, [Evt::Rotated(turn, rotated)]);
                continue;
            }
            Cmd::Pending => {
                notify(Evt::Pending(
                    ready(&engine, "The pending changes cannot be read").and_then(Engine::pending),
                ));
                continue;
            }
            Cmd::CheckPending => {
                notify(Evt::PendingChecked(
                    ready(&engine, "The pending changes cannot be checked").and_then(Engine::review),
                ));
                continue;
            }
            Cmd::EditPending { operation_id, text } => {
                let edited = ready(&engine, "The change cannot be corrected")
                    .and_then(|e| e.replace_pending(&operation_id, &text));
                let pending = ready(&engine, "The pending changes cannot be read").and_then(Engine::pending);
                let answers = [Evt::PendingEdited(edited), Evt::Pending(pending)];
                answer_after_status(&engine, &folders, false, &notify, answers);
                continue;
            }
            Cmd::Discard { operation_ids } => {
                let discarded = ready(&engine, "Nothing was deleted").and_then(|e| e.discard(&operation_ids));
                let pending = ready(&engine, "The pending changes cannot be read").and_then(Engine::pending);
                let answers = [Evt::Discarded(discarded), Evt::Pending(pending)];
                answer_after_status(&engine, &folders, false, &notify, answers);
                continue;
            }
            Cmd::Facts { generation, photo } => {
                // The prefix is said here, once: the box shows the message as it is.
                let result = ready(&engine, "The photo cannot be read").and_then(|e| {
                    e.facts(&photo)
                        .map_err(|e| Error::new(e.kind, format!("The photo cannot be read: {}", e.message)))
                });
                notify(Evt::Facts {
                    generation,
                    photo,
                    result,
                });
                continue;
            }
            Cmd::AllMetadata { generation, photo } => {
                let result = ready(&engine, "The metadata cannot be read").and_then(|e| e.all_metadata(&photo));
                notify(Evt::AllMetadata { generation, result });
                continue;
            }
            Cmd::Captions { generation, photos } => {
                let engine = engine.as_ref().ok();
                let settings = engine.map(|e| e.settings().slideshow.clone()).unwrap_or_default();
                let captions = captions(engine, &settings.caption_fields, photos);
                notify(Evt::Captions {
                    generation,
                    settings,
                    captions,
                });
                continue;
            }
            Cmd::Inspect {
                generation,
                photos,
                field_id,
            } => {
                let superseded = || latest_table.load(Ordering::SeqCst) != generation;
                let total = photos.len();
                let result = ready(&engine, "The metadata cannot be read").and_then(|e| {
                    e.inspect(&photos, &field_id, &superseded, &mut |done| {
                        if total > 40 && done % 20 == 0 {
                            notify(Evt::TableProgress {
                                generation,
                                done,
                                total,
                            });
                        }
                    })
                });
                if let Some(result) = result.transpose() {
                    notify(Evt::Inspected { generation, result });
                }
                continue;
            }
            Cmd::Compare { generation, photos } => {
                let result = ready(&engine, "The metadata cannot be read").and_then(|e| e.compare(&photos));
                notify(Evt::Compared { generation, result });
                continue;
            }
            Cmd::StageCells { edits } => {
                let outcomes = match ready(&engine, "The changes cannot be staged") {
                    Ok(engine) => engine.stage_cells(&edits),
                    Err(e) => vec![CellOutcome::NotStaged(e.into()); edits.len()],
                };
                let staged = Evt::CellsStaged(edits.into_iter().zip(outcomes).collect());
                answer_after_status(&engine, &folders, false, &notify, [staged]);
                continue;
            }
            Cmd::Write => {
                cancel.store(false, Ordering::SeqCst);
                let mut done = 0;
                let written = ready(&engine, "Nothing can be written").and_then(|e| {
                    e.write(cancel, &mut |_path: &str, _outcome: &FileOutcome| {
                        done += 1;
                        notify(Evt::Progress { done });
                    })
                });
                // When the window sees the end of the write, what is still pending is known already: no
                // written photo is marked as staged for a moment.
                if let Ok(engine) = ready(&engine, "") {
                    notify(Evt::Status(status(engine, &folders, true)));
                }
                // A keyword that was written is suggested from now on.
                if let (Ok(report), Ok(engine)) = (&written, &engine)
                    && engine.settings().use_suggestions
                {
                    let written = report.files.iter().filter_map(|(path, outcome)| match outcome {
                        FileOutcome::Committed { .. } => Some(PathBuf::from(path)),
                        _ => None,
                    });
                    suggesting.photos.extend(written);
                }
                notify(Evt::Written(written));
                continue;
            }
            Cmd::RestoreLastWrite { photo } => {
                notify(Evt::Restored(
                    ready(&engine, "Nothing can be restored").and_then(|e| e.restore_last_write(&photo)),
                ));
            }
            Cmd::RestoreBatch { batch_id } => {
                cancel.store(false, Ordering::SeqCst);
                let mut done = 0;
                notify(Evt::Restored(ready(&engine, "Nothing can be restored").and_then(|e| {
                    e.restore_batch(&batch_id, cancel, &mut |_path: &str, _outcome: &FileOutcome| {
                        done += 1;
                        notify(Evt::Progress { done });
                    })
                })));
            }
            Cmd::Resolve {
                transaction_id,
                resolution,
            } => {
                notify(Evt::Resolved(
                    ready(&engine, "Nothing was changed")
                        .and_then(|e| e.resolve(&transaction_id, resolution))
                        .map(|resolved| crate::text::sentence(&resolved.detail)),
                ));
            }
            Cmd::RecoverApiBackup { backup } => {
                notify(Evt::Resolved(
                    ready(&engine, "Nothing was changed")
                        .and_then(|e| e.recover_api_backup(std::path::Path::new(&backup.backup_path)))
                        .map(|()| {
                            "The photo was restored from the copy that the interrupted replace left.".to_string()
                        }),
                ));
            }
            Cmd::Configuration => {
                notify(Evt::Configuration(
                    ready(&engine, "The settings cannot be read").map(Engine::configured),
                ));
                continue;
            }
            Cmd::SaveConfiguration(page) => {
                notify(Evt::ConfigurationSaved(
                    ready_mut(&mut engine, "The settings cannot be saved")
                        .and_then(|engine| save_configuration(engine, page, &notify)),
                ));
            }
            Cmd::CheckKeywordFiles { paths } => {
                notify(Evt::KeywordFilesChecked(
                    paths
                        .into_iter()
                        .map(|path| {
                            let read = engine::read_keyword_file(std::path::Path::new(&path));
                            (path, crate::text::keyword_file_problem(&read))
                        })
                        .collect(),
                ));
                continue;
            }
            Cmd::PreviewImport { export } => {
                notify(Evt::ImportPreviewed(
                    import::preview(&export, config.fpt_folder.as_deref()).map(Box::new),
                ));
                continue;
            }
            Cmd::ReviewImport { preview, choice } => {
                let shown = ready_mut(&mut engine, "Nothing was imported")
                    .and_then(|engine| import::changes(engine, &preview, &choice));
                notify(Evt::ImportReviewed(choice, shown));
                continue;
            }
            Cmd::ApplyImport { preview, choice } => {
                let applied = ready_mut(&mut engine, "Nothing was imported").and_then(|engine| {
                    import::apply(engine, &preview, &choice).map(|report| (report, engine.configured()))
                });
                let applied = applied.map(|(report, configured)| {
                    // The fields and settings in use are the imported ones now.
                    notify(Evt::ConfigurationChanged(configured));
                    notify(Evt::ChangedElsewhere);
                    report
                });
                // The import may have added suggestions, or switched them on or off.
                if let Ok(engine) = &engine {
                    suggesting.tell(engine, &notify);
                }
                notify(Evt::Imported(applied));
            }
            Cmd::SaveReport { file, text } => {
                // The user named this file in a save dialog, which asks before it replaces one.
                let written = std::fs::write(&file, text).map_err(|e| Error::io("saving the report", &file, &e));
                notify(Evt::ReportSaved(written.map(|()| file)));
                continue;
            }
            Cmd::ExportSettings { file } => {
                // The user named this file in a save dialog, which asks before it replaces one.
                let written =
                    ready(&engine, "The settings were not exported").and_then(|engine| import::export(engine, &file));
                notify(Evt::SettingsExported(written.map(|()| file)));
                continue;
            }
            Cmd::KeepSettingsBeside => {
                let file = config.settings_file.clone().unwrap_or_default();
                let kept = ready_mut(&mut engine, "The settings are not kept next to the program")
                    .and_then(|engine| keep_beside(engine, config.settings_file.as_deref(), &config.data_dir));
                notify(Evt::SettingsFile(kept.unwrap_or_else(|e| SettingsFile {
                    file,
                    kept: false,
                    said: format!("{} The settings stay on this computer only.", e.message),
                    problem: true,
                })));
                continue;
            }
            Cmd::SearchPage => {
                notify(search_page(&engine, updater.is_some()));
                continue;
            }
            Cmd::Search { search } => {
                notify(Evt::Searched(
                    ready(&engine, "The search was not made").and_then(|e| e.search(&search)),
                ));
                // The recent searches follow, for the list.
                notify(search_page(&engine, updater.is_some()));
                continue;
            }
            Cmd::SaveSearch { name, search } => {
                notify(Evt::SearchesKept(
                    ready(&engine, "The search was not saved")
                        .and_then(|e| e.save_search(&name, &search))
                        .map(|_| format!("The search was saved as \"{}\".", name.trim())),
                ));
                notify(search_page(&engine, updater.is_some()));
                continue;
            }
            Cmd::DeleteSearch { name } => {
                notify(Evt::SearchesKept(
                    ready(&engine, "The search was not deleted")
                        .and_then(|e| e.delete_saved_search(&name))
                        .map(|_| format!("The saved search \"{name}\" was deleted.")),
                ));
                notify(search_page(&engine, updater.is_some()));
                continue;
            }
            Cmd::OpenSearchFile { file } => {
                notify(Evt::SearchLoaded(
                    ready(&engine, "The search file cannot be used")
                        .and_then(|e| search::read_fpt_search(&file, e.fields())),
                ));
                continue;
            }
            Cmd::Explore { field, filters } => {
                let result = ready(&engine, "The values cannot be shown").and_then(|e| e.explore(&field, &filters));
                notify(Evt::Explored { field, filters, result });
                continue;
            }
            Cmd::FindValues { field, values } => {
                notify(Evt::Searched(
                    ready(&engine, "The search was not made").and_then(|e| e.find_values(&field, &values)),
                ));
                continue;
            }
            Cmd::ExportCsv { file } => {
                notify(Evt::CsvExported(
                    ready(&engine, "Nothing was exported").and_then(|e| e.export_index(&file)),
                ));
                continue;
            }
            Cmd::ResetViews => {
                notify(Evt::ViewsReset(
                    ready(&engine, "The views were not set back").and_then(Engine::reset_views),
                ));
                continue;
            }
            Cmd::UpdateIndex => {
                let started = if updater.is_some() {
                    Err(Error::new(
                        ErrorKind::Busy,
                        "The search index is being updated already.",
                    ))
                } else {
                    ready(&engine, "The search index cannot be updated").and_then(|engine| {
                        let request = engine.index_request()?;
                        index_cancel.store(false, Ordering::SeqCst);
                        let inbox = inbox.clone();
                        let report = move |event| inbox.report(event);
                        let folder = engine.index_folder().to_path_buf();
                        Updater::start(folder, request, index_cancel.clone(), report)
                    })
                };
                notify(Evt::Index(match started {
                    Ok(started) => {
                        updater = Some(started);
                        UpdateEvent::Progress(Default::default())
                    }
                    Err(e) => UpdateEvent::Finished(Err(e)),
                }));
                continue;
            }
            Cmd::IndexEvent(event) => {
                let finished = matches!(event, UpdateEvent::Finished(_));
                notify(Evt::Index(event));
                if finished {
                    // The thread is done: what it found is there to see.
                    updater = None;
                    notify(search_page(&engine, false));
                }
                continue;
            }
            Cmd::Diagnostics => {
                notify(Evt::Diagnostics(diagnostics(&config, &engine)));
                continue;
            }
            Cmd::SelfTest => {
                notify(Evt::SelfTested(engine::selftest(&config.data_dir)));
                continue;
            }
            Cmd::Retained => {
                notify(Evt::Retained(
                    ready(&engine, "The retained originals cannot be listed")
                        .and_then(|engine| retained(engine, &folders)),
                ));
                continue;
            }
            Cmd::Files(operation) => {
                cancel.store(false, Ordering::SeqCst);
                let done = ready(&engine, "Nothing was done")
                    .and_then(|e| e.file_operation(&operation, cancel, &mut |done| notify(Evt::Progress { done })));
                notify(Evt::Files(operation, done));
            }
            Cmd::RemoveRetained { backup_ids } => {
                cancel.store(false, Ordering::SeqCst);
                notify(Evt::RetainedRemoved(ready(&engine, "Nothing was removed").and_then(
                    |e| e.remove_retained(&backup_ids, cancel, &mut |done| notify(Evt::Progress { done })),
                )));
                notify(Evt::Retained(
                    ready(&engine, "The retained originals cannot be listed")
                        .and_then(|engine| retained(engine, &folders)),
                ));
            }
            Cmd::RemoveReplaced { transaction_ids } => {
                cancel.store(false, Ordering::SeqCst);
                notify(Evt::ReplacedRemoved(ready(&engine, "Nothing was removed").and_then(
                    |e| e.remove_replaced(&transaction_ids, cancel, &mut |done| notify(Evt::Progress { done })),
                )));
                notify(Evt::Retained(
                    ready(&engine, "The retained originals cannot be listed")
                        .and_then(|engine| retained(engine, &folders)),
                ));
            }
            Cmd::Named { generation, order } => {
                cancel.store(false, Ordering::SeqCst);
                let changes = order.changes();
                let tell = |answer| notify(Evt::Named { generation, answer });
                let answer = match &engine {
                    Ok(engine) => crate::command_page::carry_out(engine, order, cancel, &tell),
                    Err(e) => crate::command_page::without_engine(&order, e),
                };
                if changes {
                    answer_after_status(&engine, &folders, true, &notify, [Evt::Named { generation, answer }]);
                } else {
                    tell(answer);
                }
                continue;
            }
            Cmd::CleanUp => {
                let removed = ready(&engine, "Nothing was removed")
                    .and_then(|engine| folders.iter().map(|folder| engine.clean_staging(folder)).sum());
                notify(Evt::Resolved(removed.map(|n| match n {
                    1 => "1 leftover working folder was removed.".to_string(),
                    n => format!("{n} leftover working folders were removed."),
                })));
            }
        }
        if let Ok(engine) = ready(&engine, "") {
            notify(Evt::Status(status(engine, &folders, with_review)));
        }
    }
}
