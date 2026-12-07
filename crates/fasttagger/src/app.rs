//! The window's state and its glue (SPEC.md §13): what the user does becomes commands for the worker,
//! and the worker's events change what is shown. The window holds view state only; everything the
//! core needs is in the core (SPEC.md §1.5). How it is drawn is in [`crate::view`],
//! [`crate::panel`] and [`crate::pages`].
//!
//! Staging and writing are two different user actions with two different commands
//! (SPEC.md §3.7): "Change" and Ctrl-S send [`Cmd::StageChoice`], which persists intent and never
//! touches a photo; only "Write Changed Metadata" sends [`Cmd::Write`].

use crate::about_page::AboutPage;
use crate::arrange::Arranging;
use crate::choice::{self, Choice, Touched};
use crate::command_page::{CommandPage, dialog_title};
use crate::desktop::Desktop;
use crate::fast_tagger::{FastTagger, PREVIEW_EDGE};
use crate::fields::Fields;
use crate::filing::Filing;
use crate::grid::{Grid, Move, PhotoCell, Places, Selection, Shown};
use crate::importing::Importing;
use crate::keys::KeysList;
use crate::look::{Brightness, Look};
use crate::metadata_page::MetadataPage;
use crate::multi_panel::MultiTagger;
use crate::pages::PendingPage;
use crate::photo::{PHOTO_MEMORY, Viewing};
use crate::retained_page::RetainedPage;
use crate::search_page::Searching;
use crate::settings_page::{Saver, SettingsPage};
use crate::slideshow::{Exported, Exporting};
use crate::suggest_list::Suggest;
use crate::table_page::{TABLE_EDGE, TablePage};
use crate::tables::Table;
use crate::text::{
    ResultEntry, engine_status, file_name, impact_summary, originals, photos, recovered_note, replaced_photos,
    restore_summary, result_entries, space_note, write_summary,
};
use crate::theme;
use crate::view::Geometry;
use crate::worker::{Cmd, Evt, Review, SettingsFile, Stager, Status, Worker, WorkerConfig};
use eframe::egui::{self, ColorImage, Context, TextureOptions};
use fasttagger_core::commit::{ApiBackup, FileOutcome, Resolution};
use fasttagger_core::engine::{
    Configured, KeywordFileSetting, LibraryState, RestorableBatch, RestoreReport, SelectionField, SelectionView,
    StageReport, StagedTurn,
};
use fasttagger_core::keywords::{Chooser, Library, Options, Row};
use fasttagger_core::plan::TagKind;
use fasttagger_core::thumbs::{
    Around, DirectoryIndexer, DiskBudget, FileEntry, FolderEvent, FolderListing, LightweightRevision, NOT_SHOWN,
    Picture, Thumb, ThumbKey, ThumbStats, ThumbnailService, cell_line, in_group_order,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// What a folder dialog is opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRequest {
    /// Several folders may be chosen at once.
    pub several: bool,
    /// The folder that the dialog begins in.
    pub start: Option<PathBuf>,
    /// The title of the dialog, where it is not the usual one for photo folders.
    pub title: Option<&'static str>,
}

/// Asks the user for folders and calls back with the choice, which is empty when the user
/// cancelled. The app uses the native dialog; the tests answer directly.
pub type FolderPicker = Box<dyn Fn(FolderRequest, Box<dyn FnOnce(Vec<PathBuf>) + Send>)>;

/// What a file dialog is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRequest {
    /// A keyword list file to add to the settings.
    KeywordList,
    /// FastPhotoTagger's settings export, to import.
    SettingsExport,
    /// Where the import report is saved.
    SaveReport,
    /// Where Export Settings writes the settings.
    SaveSettings,
    /// A search that FastPhotoTagger saved, to open.
    SearchFile,
    /// The file of the MultiTagger's lists.
    MultiLists,
    /// The photo whose keywords the Command Builder copies.
    ReferencePhoto,
    /// Where the Command Builder's export goes.
    ExportCsv,
    /// The CSV file that the Command Builder imports keywords from.
    ImportCsv,
    /// Where the Metadata Explorer's export of the index is saved.
    ExportIndex,
}

/// Asks the user for a file and calls back with the choice, or with `None` when the user
/// cancelled. The app uses the native dialogs; the tests answer directly.
pub type FilePicker = Box<dyn Fn(FileRequest, Box<dyn FnOnce(Option<PathBuf>) + Send>)>;

pub struct AppConfig {
    pub worker: WorkerConfig,
    pub pick_folder: FolderPicker,
    pub pick_file: FilePicker,
    /// A folder to open at once (the command line's folder argument).
    pub initial_folder: Option<PathBuf>,
    /// The folder that every folder must be in (a `ui-test` build, [`crate::ui_test`]); the product has
    /// none.
    #[cfg(feature = "ui-test")]
    pub photo_root: Option<PathBuf>,
    /// Sees what the worker and the indexer report, on their threads, before the window does, and each
    /// picture that a decoder of the grid starts on. The tests hold one of them at an event with it; the
    /// product has none.
    pub watch: Option<Watch>,
}

/// What a [`Watch`] sees: an event of the worker, one of the indexer, or a picture that a decoder of the
/// grid's pictures starts on (before it reads the file).
pub enum Seen<'a> {
    Worker(&'a Evt),
    Folder(&'a FolderEvent),
    Picture(&'a ThumbKey),
}

/// Sees an event of the worker, of the indexer or of the decoders.
pub type Watch = Arc<dyn Fn(Seen) + Send + Sync>;

/// Runs a dialog that was opened on the window's thread to its end, on a thread of its own: the
/// window never waits.
fn when_answered<T: 'static>(answer: impl Future<Output = T> + Send + 'static, then: impl FnOnce(T) + Send + 'static) {
    struct Wake(std::thread::Thread);
    impl std::task::Wake for Wake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    // If the thread cannot be started, nothing was chosen and nothing happens.
    let _ = std::thread::Builder::new()
        .name("ft-dialog".to_string())
        .spawn(move || {
            let waker = Arc::new(Wake(std::thread::current())).into();
            let mut context = std::task::Context::from_waker(&waker);
            let mut answer = std::pin::pin!(answer);
            loop {
                match answer.as_mut().poll(&mut context) {
                    std::task::Poll::Ready(choice) => return then(choice),
                    std::task::Poll::Pending => std::thread::park(),
                }
            }
        });
}

/// The native dialogs for opening and saving a file.
pub fn native_file_picker() -> FilePicker {
    Box::new(|request, done| {
        let dialog = rfd::AsyncFileDialog::new();
        let then = |choice: Option<rfd::FileHandle>| done(choice.map(|file| file.path().to_path_buf()));
        match request {
            FileRequest::KeywordList => {
                let dialog = dialog
                    .set_title("Add a keyword list file")
                    .add_filter("Text files", &["txt"])
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
            FileRequest::SettingsExport => {
                let dialog = dialog
                    .set_title("Choose the settings file of FastPhotoTagger or FastTagger")
                    .add_filter("Settings files", &["xml", "XML"])
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
            FileRequest::SaveSettings => {
                let dialog = dialog
                    .set_title("Export Settings")
                    .set_file_name("fasttagger-settings.xml")
                    .add_filter("Settings files", &["xml"]);
                when_answered(dialog.save_file(), then);
            }
            FileRequest::SaveReport => {
                let dialog = dialog
                    .set_title("Save the import report")
                    .set_file_name("fasttagger-import-report.txt");
                when_answered(dialog.save_file(), then);
            }
            FileRequest::SearchFile => {
                let dialog = dialog
                    .set_title("Open a FastPhotoTagger search file")
                    .add_filter("Search files", &["xml"])
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
            FileRequest::ExportIndex => {
                // FPT names its export "export.csv"; the save dialog asks before it replaces a file.
                let dialog = dialog
                    .set_title("Export the search index")
                    .set_file_name("export.csv")
                    .add_filter("Text with tabs", &["csv", "txt", "tsv"]);
                when_answered(dialog.save_file(), then);
            }
            FileRequest::MultiLists => {
                let dialog = dialog
                    .set_title("Open the lists of the MultiTagger (multikeywords.txt)")
                    .add_filter("Text files", &["txt"])
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
            FileRequest::ReferencePhoto => {
                let dialog = dialog
                    .set_title(dialog_title(request))
                    .add_filter(
                        "Photos",
                        &["jpg", "jpeg", "png", "heic", "heif", "JPG", "JPEG", "PNG", "HEIC"],
                    )
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
            FileRequest::ExportCsv => {
                let dialog = dialog
                    .set_title(dialog_title(request))
                    .set_file_name("fasttagger-export.csv")
                    .add_filter("CSV files", &["csv", "tsv", "txt"]);
                when_answered(dialog.save_file(), then);
            }
            FileRequest::ImportCsv => {
                let dialog = dialog
                    .set_title(dialog_title(request))
                    .add_filter("CSV files", &["csv", "tsv", "txt"])
                    .add_filter("All files", &["*"]);
                when_answered(dialog.pick_file(), then);
            }
        }
    })
}

/// The native "open folder" dialog.
pub fn native_folder_picker() -> FolderPicker {
    Box::new(|request, done| {
        let mut dialog = rfd::AsyncFileDialog::new().set_title(match (request.title, request.several) {
            (Some(title), _) => title,
            (None, true) => "Add Image Folders",
            (None, false) => "Open Image Folder",
        });
        if let Some(start) = request.start {
            dialog = dialog.set_directory(start);
        }
        let paths = |choice: Vec<rfd::FileHandle>| -> Vec<PathBuf> {
            choice.iter().map(|folder| folder.path().to_path_buf()).collect()
        };
        if request.several {
            when_answered(dialog.pick_folders(), move |choice| {
                done(paths(choice.unwrap_or_default()));
            });
        } else {
            when_answered(dialog.pick_folder(), move |choice| {
                done(paths(choice.into_iter().collect()));
            });
        }
    })
}

/// The longer side of the first picture of a photo, in pixels. The thumbnails that cameras embed are
/// this size, so most photos are there at once.
const FIRST_EDGE: u32 = 160;
/// The largest picture that the disk cache keeps.
const KEPT_EDGE: u32 = 512;
/// The longer sides of the pictures that the cells show in the end.
const EDGES: [u32; 4] = [FIRST_EDGE, 256, KEPT_EDGE, 1024];
/// How much memory the thumbnail service keeps decoded pictures in.
const PICTURE_MEMORY: u64 = 128 * 1024 * 1024;
/// How many bytes of pictures the disk cache keeps.
const PICTURE_DISK: u64 = 256 * 1024 * 1024;

/// How often the keyword list files are looked at, at most.
const LOOK_EVERY: Duration = Duration::from_millis(400);

/// How long no picture is asked for, made or shown, once the revisions of the open folders are there,
/// before the keywords of these folders are read for the suggestions (as FPT adds an opened folder's
/// keywords to them): opening a folder and browsing it read what is shown, not the folder (SPEC.md
/// §11.1, §17.6 "bytes read on open").
const COLLECT_AFTER: Duration = Duration::from_secs(2);
/// How many photos the worker reads for the suggestions at a time. A picture that is asked for waits
/// for no more of them.
const COLLECT_BATCH: usize = 32;

/// What other threads report to the window.
pub(crate) enum Arrived {
    Worker(Evt),
    Folder(FolderEvent),
    Thumb(Thumb),
    /// A picture of the larger view.
    Photo(Thumb),
    Folders(Vec<PathBuf>),
    /// For the page "Several Folders".
    MoreFolders(Vec<PathBuf>),
    /// The places that the tree of folders on that page begins at.
    Places(Vec<fasttagger_core::thumbs::Place>),
    /// The folders in a folder of that tree, or why they cannot be read.
    Subfolders {
        folder: PathBuf,
        found: Result<Vec<PathBuf>, String>,
    },
    KeywordList(PathBuf),
    /// FastPhotoTagger's settings export, to import.
    SettingsExport(PathBuf),
    /// Where Export Settings writes the settings.
    SettingsFile(PathBuf),
    /// Where the import report goes, and the report.
    ReportFile {
        file: PathBuf,
        text: String,
    },
    /// For the search index, on the Settings page.
    SearchFolders(Vec<PathBuf>),
    SearchFile(PathBuf),
    MultiLists(PathBuf),
    /// A file for the Command Builder, and what it is for.
    CommandFile {
        request: FileRequest,
        file: PathBuf,
    },
    /// Where the export of the search index goes.
    CsvFile(PathBuf),
    /// The folder that photos are copied or moved to.
    FilesFolder(Vec<PathBuf>),
    /// Where a slideshow is exported to: a new folder is made in it.
    ExportFolder(PathBuf),
    /// The export's thread has done a slide.
    Exported(Exported),
    /// The system's answer to Show in folder or Open with the default program, as the status line says it.
    Handed(String),
}

/// Reports to the window, and makes it look.
#[derive(Clone)]
pub(crate) struct Post {
    sender: Sender<Arrived>,
    ctx: Context,
}

impl Post {
    pub(crate) fn send(&self, arrived: Arrived) {
        // After the window is gone nobody listens, and nothing is lost.
        let _ = self.sender.send(arrived);
        self.ctx.request_repaint();
    }
}

/// What is shown in the place of the photos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Browse,
    Pending,
    Results,
    Recovery,
    Settings,
    /// The import of FastPhotoTagger's settings.
    Import,
    Search,
    /// View All Metadata.
    Metadata,
    /// Retained Originals.
    Retained,
    /// About and Diagnostics.
    About,
    FastTagger,
    Several,
    Arrange,
    /// One field of many photos.
    Inspect,
    /// Everything of a few photos.
    Compare,
    /// The Command Builder: FPT's commands that are used, as forms.
    Commands,
}

/// Something that the user should know and that stays until it is put away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub about: About,
    pub text: String,
    /// Something went wrong, or may.
    pub problem: bool,
}

/// What a notice is about. There is one notice about each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    Engine,
    Recovery,
    Space,
    Staging,
    Lists,
    /// Export Settings.
    Export,
    /// The settings file next to the program (portable use).
    Portable,
    /// Renames and moves that were interrupted, at the start.
    Moves,
    /// The export of a slideshow.
    Slideshow,
}

/// The keyword lists as they were read last.
pub struct Lists {
    pub library: Arc<Library>,
    pub state: LibraryState,
    pub files: Vec<KeywordFileSetting>,
    /// Every keyword by its path, for "Used last".
    pub paths: HashMap<Vec<String>, usize>,
    /// The category and keywords in the order of the list.
    pub order: Vec<usize>,
}

/// The keyword panel.
#[derive(Default)]
pub struct Panel {
    pub lists: Option<Lists>,
    /// The three boxes, as the user set them last, or as they are saved.
    pub options: Option<Options>,
    /// What is ticked for the selected photos. `None` while there is nothing to tick.
    pub choice: Option<Choice>,
    pub search: String,
    /// The row of the tree that the keyboard is on.
    pub cursor: Option<usize>,
    /// The branches of the tree that are open, as the user left them.
    pub unfolded: HashSet<usize>,
    /// The rows of the tree, until something changes them.
    pub rows: Option<Vec<Row>>,
    /// The tree without photos, or until they are read.
    pub idle: Option<Chooser>,
    /// The row to bring into view.
    pub reveal: Option<usize>,
    /// The search box takes the keyboard.
    pub focus_search: bool,
    /// What happened to the last change.
    pub note: String,
    pub note_problem: bool,
    /// The changes that the worker has not answered yet, in their order.
    staging: VecDeque<Staging>,
}

/// A change that is on its way to be staged.
struct Staging {
    photos: Vec<PathBuf>,
    touched: Touched,
    /// The keywords that it ticked.
    used: Vec<Vec<String>>,
    /// [`App::staging_said`] before it was sent.
    said: u64,
}

impl Panel {
    /// Something of the tree changed.
    pub fn rows_changed(&mut self) {
        self.rows = None;
    }
}

pub struct App {
    pub(crate) ctx: Context,
    inbox: Receiver<Arrived>,
    /// The answers of the worker that are on their way to the window and not taken yet.
    unread: Arc<AtomicUsize>,
    pub(crate) post: Post,
    pub(crate) worker: Worker,
    pub(crate) indexer: DirectoryIndexer,
    /// `None` when its threads could not be started: the grid then shows names only.
    pictures: Option<ThumbnailService>,
    /// The pictures of the larger view. `None` when its thread could not be started.
    pub(crate) photo_pictures: Option<ThumbnailService>,
    pub(crate) pick_folder: FolderPicker,
    pub(crate) pick_file: FilePicker,
    pub(crate) data_dir: PathBuf,
    /// Portable use: the settings file next to the program and whether the settings are kept in it;
    /// `None` where there is no place for one.
    pub(crate) settings_file: Option<SettingsFile>,
    /// No folder outside it is opened, whoever asks.
    #[cfg(feature = "ui-test")]
    pub(crate) photo_root: Option<PathBuf>,
    pub(crate) look: Look,
    /// The folders that were asked for last, in the order of their groups.
    pub(crate) folders: Vec<PathBuf>,
    /// The photos that were asked for last, when they are what a search found and no folder's.
    pub(crate) found: Option<Vec<PathBuf>>,
    /// Several folders are shown in groups, and not merged.
    pub(crate) grouped: bool,
    /// The choice on the page "Several Folders".
    pub(crate) several: Vec<PathBuf>,
    /// The tree of folders on that page.
    pub(crate) tree: crate::several::FolderTree,
    /// The order of the photos and the labels under them.
    pub(crate) arranging: Arranging,
    /// Where one can go from the folder that was asked for; nowhere until that is known.
    pub(crate) around: Around,
    /// What was opened recently, as the worker last reported it.
    pub(crate) recent: Vec<Vec<PathBuf>>,
    /// The number of the latest folder request. An answer with an older number is dropped.
    folder_generation: u64,
    /// The same for the keyword panel: the selection may move on before a read returns.
    view_generation: u64,
    picture_generation: u64,
    pub(crate) grid: Grid,
    /// Where the grid is on screen and what of it is seen, as it was drawn last.
    pub(crate) geometry: Geometry,
    /// Where the grid is to be scrolled to, when it is drawn next.
    pub(crate) scroll_to: Option<f32>,
    /// The photo the keyboard is on is brought into view.
    pub(crate) reveal_cursor: bool,
    /// The pictures that were asked for last: of which places, and how large.
    asked: Option<(std::ops::Range<usize>, u32)>,
    /// The photos of the folder seem to have embedded thumbnails: the small picture comes first.
    embedded: bool,
    pub(crate) entries: Vec<FileEntry>,
    /// The folder as it is now, while it is not shown yet: see [`App::folder_changed`].
    held: Option<FolderListing>,
    /// What the indexer found in the folder that is being opened, while the folder before it
    /// cannot be left: see [`App::next_folder_events`].
    folder_events: VecDeque<FolderEvent>,
    /// The photos that have staged edits, as the worker last reported them.
    pending_paths: HashSet<String>,
    /// What the last write did to each photo: whether it is as the user asked.
    written: HashMap<String, bool>,
    /// The photos that staged turns show turned, as the worker last reported them.
    turns: HashMap<PathBuf, StagedTurn>,
    /// The photos whose fields the panel shows.
    pub(crate) shown: Vec<PathBuf>,
    /// The fields of the selection as the worker last reported them.
    pub(crate) view: Option<SelectionView>,
    /// Why selected photos cannot be edited, or that they are being read.
    pub(crate) photo_note: String,
    /// The fields of the photos shown have been asked for, and no answer has come yet.
    pub(crate) reading: bool,
    pub(crate) panel: Panel,
    pub(crate) folder_status: String,
    /// The app, its metadata backend and their versions, once the engine has started.
    pub(crate) engine: Option<String>,
    pub(crate) notices: Vec<Notice>,
    /// What was put away and is the same still.
    put_away: Vec<Notice>,
    /// How many notices about staging there have been: see [`App::staging_went_through`].
    pub(crate) staging_said: u64,
    /// Staged operations that wait for "Write Changed Metadata".
    pub(crate) pending_count: usize,
    /// A write is running.
    pub(crate) writing: bool,
    /// The result of the last write, or that one is running.
    pub(crate) write_status: String,
    /// What writing the pending changes may need, next to the space there is.
    pub(crate) space_note: String,
    /// The photos of the last write or restore with their outcomes, and whether it was a restore.
    pub(crate) results: Vec<ResultEntry>,
    /// What the results are of: "write", "restore", or a file command ("move").
    pub(crate) results_of: &'static str,
    /// The selected photo has a retained original of a write that is still in effect.
    pub(crate) can_restore: bool,
    /// The latest write of the selected photo kept no copy of its original: "Restore last write"
    /// says so.
    pub(crate) no_copy_kept: bool,
    /// The last write batch that still has originals to restore.
    pub(crate) restorable: Option<RestorableBatch>,
    /// The question before that batch is restored is being asked.
    pub(crate) confirm_restore: bool,
    /// What waits for the user's decision after an interruption, as the worker last reported it.
    pub(crate) review: Review,
    /// What the start-up reconciliation did, and the answer to the last Recovery action.
    pub(crate) recovery_notes: (String, String),
    pub(crate) page: Page,
    /// The larger view of a photo, while it is open in the place of everything else.
    pub(crate) viewing: Option<Viewing>,
    /// The slideshow that waits behind the Fast Tagger (Ctrl-F).
    pub(crate) suspended: Option<Viewing>,
    /// What the Fast Tagger goes through when a slideshow opens it: the photos and where it begins.
    pub(crate) fast_preset: Option<(Vec<usize>, usize)>,
    /// Counts the slideshows and the exports, whose captions are asked for.
    pub(crate) caption_generation: u64,
    /// The last export of a slideshow.
    pub(crate) exporting: Option<Exporting>,
    pub(crate) pending: PendingPage,
    pub(crate) settings: SettingsPage,
    pub(crate) searching: Searching,
    /// Inspect and Compare.
    pub(crate) tables: TablePage,
    /// The Command Builder.
    pub(crate) commands: CommandPage,
    /// Who waits for the answers to the saves that were sent, in their order.
    saves: VecDeque<Saver>,
    pub(crate) importing: Importing,
    pub(crate) metadata: MetadataPage,
    pub(crate) retained: RetainedPage,
    pub(crate) about: AboutPage,
    pub(crate) fast: FastTagger,
    /// What is typed into the entry boxes of the fields under the keyword panel.
    pub(crate) fields: Fields,
    pub(crate) multi: MultiTagger,
    /// The keywords that are suggested while one is typed, and their list under an entry box.
    pub(crate) suggest: Suggest,
    /// Rename, copy, move and delete, and photos for other programs.
    pub(crate) filing: Filing,
    /// The Preview and Information boxes of the right panel.
    pub(crate) boxes: crate::boxes::Boxes,
    /// The list of the keys (F1).
    pub(crate) keys: KeysList,
    /// The keyword list file that is being added to the settings.
    adding_list: Option<PathBuf>,
    /// The worker was asked for the keyword lists and has not answered.
    reading_lists: bool,
    /// The lists are to be looked at, and when they were last.
    look_at_lists: bool,
    looked_at_lists: Instant,
    /// The photos of the open folders whose keywords are still to be suggested, as in FPT.
    collecting: VecDeque<PathBuf>,
    /// Some of them are with the worker, until [`Evt::KeywordsCollected`].
    collect_sent: bool,
    /// The worker was told that more of them follow, and waits for the last.
    collect_more: bool,
    /// What the pictures' counters said when they were last looked at, and since when nothing has
    /// been asked of them.
    pictures_seen: [ThumbStats; 2],
    pictures_quiet: Instant,
    /// The window has the keyboard.
    focused: bool,
    /// The settings name keyword lists to choose from.
    pub(crate) has_keywords: bool,
    /// The photos take the keyboard.
    pub(crate) focus_photos: bool,
    /// The menus in the menu bar of macOS.
    pub(crate) menu: crate::menu_bar::MenuBar,
}

impl App {
    /// Starts the worker, the indexer and the decoders for a window of `ctx`.
    pub fn new(config: AppConfig, ctx: &Context) -> fasttagger_core::Result<App> {
        theme::install(ctx);
        let (sender, inbox) = channel();
        let post = Post {
            sender,
            ctx: ctx.clone(),
        };
        let data_dir = config.worker.data_dir.clone();
        // Until the worker says whether the settings are kept there, they are not.
        let settings_file = config.worker.settings_file.clone().map(|file| SettingsFile {
            file,
            kept: false,
            said: String::new(),
            problem: false,
        });
        let disk = DiskBudget {
            folder: data_dir.clone(),
            bytes: PICTURE_DISK,
        };
        let look = Look::load(&data_dir);
        let to_window = post.clone();
        let watch = config.watch;
        let watch_folders = watch.clone();
        let watch_pictures = watch.clone();
        let unread = Arc::new(AtomicUsize::new(0));
        let sent = Arc::clone(&unread);
        let worker = Worker::start(config.worker, move |evt| {
            if let Some(watch) = &watch {
                watch(Seen::Worker(&evt));
            }
            sent.fetch_add(1, Ordering::SeqCst);
            to_window.send(Arrived::Worker(evt));
        })?;
        // The indexer and the decoders share theirs between threads.
        let shared = |post: &Post| std::sync::Mutex::new(post.clone());
        let to_window = shared(&post);
        let indexer = DirectoryIndexer::start(move |event| {
            if let Some(watch) = &watch_folders {
                watch(Seen::Folder(&event));
            }
            if let Ok(post) = to_window.lock() {
                post.send(Arrived::Folder(event));
            }
        })?;
        let decoders = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 6) - 1);
        let to_window = shared(&post);
        let pictures = ThumbnailService::start(decoders, PICTURE_MEMORY, Some(disk), move |thumb| {
            if let Ok(post) = to_window.lock() {
                post.send(Arrived::Thumb(thumb));
            }
        })
        .ok();
        if let (Some(service), Some(watch)) = (&pictures, watch_pictures) {
            service.watch_starts(move |key| watch(Seen::Picture(key)));
        }
        let to_window = shared(&post);
        let photo_pictures = ThumbnailService::start(1, PHOTO_MEMORY, None, move |thumb| {
            if let Ok(post) = to_window.lock() {
                post.send(Arrived::Photo(thumb));
            }
        })
        .ok();
        let mut app = App {
            ctx: ctx.clone(),
            inbox,
            unread,
            post,
            worker,
            indexer,
            pictures,
            photo_pictures,
            pick_folder: config.pick_folder,
            pick_file: config.pick_file,
            data_dir,
            settings_file,
            #[cfg(feature = "ui-test")]
            photo_root: config.photo_root,
            look,
            folders: Vec::new(),
            found: None,
            grouped: false,
            several: Vec::new(),
            tree: crate::several::FolderTree::default(),
            arranging: Arranging::default(),
            around: Around::default(),
            recent: Vec::new(),
            folder_generation: 0,
            view_generation: 0,
            picture_generation: 0,
            grid: Grid::default(),
            geometry: Geometry::default(),
            scroll_to: None,
            reveal_cursor: false,
            asked: None,
            embedded: true,
            entries: Vec::new(),
            held: None,
            folder_events: VecDeque::new(),
            pending_paths: HashSet::new(),
            written: HashMap::new(),
            turns: HashMap::new(),
            shown: Vec::new(),
            view: None,
            photo_note: String::new(),
            reading: false,
            panel: Panel::default(),
            folder_status: String::new(),
            engine: None,
            notices: Vec::new(),
            put_away: Vec::new(),
            staging_said: 0,
            pending_count: 0,
            writing: false,
            write_status: String::new(),
            space_note: String::new(),
            results: Vec::new(),
            results_of: "write",
            can_restore: false,
            no_copy_kept: false,
            restorable: None,
            confirm_restore: false,
            review: Review::default(),
            recovery_notes: (String::new(), String::new()),
            page: Page::Browse,
            viewing: None,
            suspended: None,
            fast_preset: None,
            caption_generation: 0,
            exporting: None,
            pending: PendingPage::default(),
            settings: SettingsPage::default(),
            searching: Searching::default(),
            tables: TablePage::default(),
            commands: CommandPage::default(),
            saves: VecDeque::new(),
            importing: Importing::default(),
            metadata: MetadataPage::default(),
            retained: RetainedPage::default(),
            about: AboutPage::default(),
            fast: FastTagger::default(),
            fields: Fields::default(),
            multi: MultiTagger::default(),
            suggest: Suggest::default(),
            filing: Filing::new(Desktop::native()),
            boxes: crate::boxes::Boxes::default(),
            keys: KeysList::default(),
            adding_list: None,
            reading_lists: false,
            look_at_lists: false,
            looked_at_lists: Instant::now(),
            collecting: VecDeque::new(),
            collect_sent: false,
            collect_more: false,
            pictures_seen: [ThumbStats::default(); 2],
            pictures_quiet: Instant::now(),
            focused: false,
            has_keywords: false,
            focus_photos: false,
            menu: crate::menu_bar::MenuBar::default(),
        };
        app.apply_brightness();
        app.read_lists(None);
        if let Some(folder) = &config.initial_folder {
            app.open_folder(folder);
        }
        Ok(app)
    }

    pub(crate) fn apply_brightness(&self) {
        self.ctx.set_theme(match self.look.brightness {
            Brightness::System => egui::ThemePreference::System,
            Brightness::Light => egui::ThemePreference::Light,
            Brightness::Dark => egui::ThemePreference::Dark,
        });
    }

    // ---------------------------------------------------------------------------------------------
    // What the tests and the window's title ask

    /// The folders that are open or being opened, in the order of their groups.
    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// The JPEGs of the open folder, in the order of the grid.
    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    /// The indices of the selected photos, in the order of the grid.
    pub fn selection(&self) -> Vec<usize> {
        self.grid.selection().indices()
    }

    /// How many photos of the open folder show a picture (or that they cannot be shown).
    pub fn pictures_shown(&self) -> usize {
        (0..self.entries.len())
            .filter(|index| self.grid.has_picture(*index, 1))
            .count()
    }

    /// The photo at this place shows a picture, of whatever size, or that it has none.
    pub fn has_picture(&self, index: usize) -> bool {
        self.grid.has_picture(index, 1)
    }

    /// The photo at this place has had the answer for the picture of its cell's size: the picture, a smaller one
    /// that it keeps, or why not.
    pub fn has_cell_picture(&self, index: usize) -> bool {
        self.grid.has_picture(index, self.edge())
    }

    /// The width and height of the picture that the photo at this place shows now, as it is turned.
    pub fn picture_size(&self, index: usize) -> Option<[usize; 2]> {
        let shown = self.grid.picture(index).filter(|_| self.has_picture(index))?;
        Some(shown.texture.size())
    }

    /// What the cell of the photo at this place says of why it shows no picture.
    pub fn picture_failure(&self, index: usize) -> Option<&'static str> {
        self.grid.failure(index)
    }

    /// The counters of the pictures.
    pub fn picture_stats(&self) -> ThumbStats {
        self.pictures.as_ref().map(ThumbnailService::stats).unwrap_or_default()
    }

    /// The photos side by side, and the rows on screen.
    pub fn grid_shape(&self) -> (usize, usize) {
        let rows = (self.geometry.height / self.geometry.row_height.max(1.0)).ceil();
        (self.grid.columns(), rows.max(1.0) as usize)
    }

    /// The metadata engine has started.
    pub fn is_ready(&self) -> bool {
        self.engine.is_some()
    }

    /// Selects the first photos of the folder, as a click on the first and one with Shift do.
    pub fn select_first(&mut self, count: usize) {
        self.select(|selection, _| {
            selection.click(0, false, false);
            selection.click(count.saturating_sub(1), false, true);
        });
    }

    /// The fields of the selected photos have been read.
    pub fn is_read(&self) -> bool {
        self.view.is_some()
    }

    /// The keywords of every photo of the open folders have been read for the suggestions, or the
    /// settings say that none are suggested.
    pub fn keywords_collected(&self) -> bool {
        (!self.suggest.is_on() || (self.collecting.is_empty() && !self.collect_more)) && !self.collect_sent
    }

    pub fn pending_count(&self) -> usize {
        self.pending_count
    }

    pub fn is_writing(&self) -> bool {
        self.writing
    }

    pub fn write_status(&self) -> &str {
        &self.write_status
    }

    /// The line under Change in the panel.
    pub fn panel_note(&self) -> &str {
        &self.panel.note
    }

    pub fn folder_status(&self) -> &str {
        &self.folder_status
    }

    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// Portable use: the settings file next to the program, and whether the settings are kept in it.
    pub fn settings_file(&self) -> Option<&SettingsFile> {
        self.settings_file.as_ref()
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// What is ticked and not staged: what comes in, and what goes.
    pub fn difference(&self) -> (Vec<String>, Vec<String>) {
        let owned = |values: Vec<&str>| values.into_iter().map(str::to_string).collect();
        self.panel.choice.as_ref().map_or_else(Default::default, |choice| {
            let (added, removed) = choice.difference();
            (owned(added), owned(removed))
        })
    }

    /// Changes that were sent and not answered yet.
    pub fn is_staging(&self) -> bool {
        !self.panel.staging.is_empty() || self.fields.is_sending()
    }

    /// The keywords that the selected photos have in common.
    pub fn held(&self) -> Vec<String> {
        self.panel
            .choice
            .as_ref()
            .map(|choice| choice.held().to_vec())
            .unwrap_or_default()
    }

    /// "Restore last write" is there for the selected photo.
    pub fn can_restore_last(&self) -> bool {
        self.can_restore && !self.writing
    }

    /// The latest write of the selected photo kept no copy of its original, and "Restore last write"
    /// says so.
    pub fn no_copy_kept(&self) -> bool {
        self.no_copy_kept
    }

    /// How many photos "Restore batch" would restore.
    pub fn restorable_photos(&self) -> usize {
        self.restorable.as_ref().map_or(0, |batch| batch.files)
    }

    /// The outcomes of the last write, in its order.
    pub fn results(&self) -> &[ResultEntry] {
        &self.results
    }

    /// The staged operations that the Pending Changes page shows.
    pub fn pending_rows(&self) -> Vec<crate::pages::PendingRow> {
        self.pending.rows()
    }

    /// What the page that imports FastPhotoTagger's settings shows.
    pub fn importing(&self) -> &Importing {
        &self.importing
    }

    pub fn look_mut(&mut self) -> &mut Look {
        &mut self.look
    }

    // ---------------------------------------------------------------------------------------------
    // The worker and the notices

    /// Whether the window still waits for answers of the worker that change what it shows: a command
    /// waits or runs, or its answers have not been taken. The worker is asked first: it sends its
    /// answers before it says that it is done, so none slips between the two.
    #[cfg(feature = "ui-test")]
    pub(crate) fn waits_for_the_worker(&self) -> bool {
        self.worker.is_working() || self.unread.load(Ordering::SeqCst) > 0
    }

    /// Takes what other threads reported since the last time.
    pub fn take_arrived(&mut self) {
        while let Ok(arrived) = self.inbox.try_recv() {
            match arrived {
                Arrived::Worker(evt) => {
                    self.unread.fetch_sub(1, Ordering::SeqCst);
                    self.apply(evt);
                    // The queue may have room again for what was ticked before the folder changes.
                    if self.worker.has_room() {
                        self.next_folder_events();
                    }
                }
                Arrived::Folder(event) => {
                    if event.generation() == self.folder_generation {
                        self.folder_events.push_back(event);
                        self.next_folder_events();
                    }
                }
                Arrived::Thumb(thumb) => self.show_picture(&thumb),
                Arrived::Photo(thumb) if thumb.generation == crate::boxes::PREVIEW => self.preview_arrived(&thumb),
                Arrived::Photo(thumb) => self.show_viewed_picture(&thumb),
                Arrived::Folders(choice) => {
                    if !choice.is_empty() {
                        self.open_folders(choice);
                    }
                }
                Arrived::SearchFolders(choice) => self.search_folders_chosen(&choice),
                Arrived::SearchFile(file) => self.search_file_chosen(file),
                Arrived::FilesFolder(choice) => self.files_folder_chosen(&choice),
                Arrived::MoreFolders(choice) => self.more_folders(choice),
                Arrived::Places(places) => self.places_read(places),
                Arrived::Subfolders { folder, found } => self.folder_read(folder, found),
                Arrived::MultiLists(file) => self.multi_lists_chosen(file),
                Arrived::CsvFile(file) => self.csv_file_chosen(file),
                Arrived::KeywordList(file) if self.list_file_for_settings(&file) => {}
                Arrived::KeywordList(file) => {
                    self.adding_list = Some(file);
                    if let Err(why) = self.try_send(Cmd::Configuration) {
                        self.adding_list = None;
                        self.notice(About::Lists, format!("The list was not added: {why}"), true);
                    }
                }
                Arrived::SettingsExport(export) => self.export_chosen(export),
                Arrived::SettingsFile(file) => self.settings_file_chosen(file),
                Arrived::CommandFile { request, file } => self.command_file_chosen(request, file),
                Arrived::ExportFolder(folder) => self.export_into(folder),
                Arrived::Exported(what) => self.exported(what),
                Arrived::Handed(said) => self.handed(said),
                Arrived::ReportFile { file, text } => self.report_file_chosen(file, text),
            }
        }
    }

    fn send(&mut self, cmd: Cmd) -> bool {
        self.try_send(cmd).is_ok()
    }

    /// Hands a command to the worker. The reason of a refusal is in the status line, and is
    /// returned for the place that would otherwise wait for an answer.
    pub(crate) fn try_send(&mut self, cmd: Cmd) -> Result<(), String> {
        self.worker.send(cmd).map_err(|e| {
            self.write_status.clone_from(&e.message);
            e.message
        })
    }

    /// Shows a notice in the place of the one about the same. With no text, that one goes.
    pub(crate) fn notice(&mut self, about: About, text: impl Into<String>, problem: bool) {
        let text = text.into();
        let notice = Notice { about, text, problem };
        let put_away = self.put_away.contains(&notice);
        self.notices.retain(|shown| shown.about != about);
        self.put_away.retain(|gone| gone.about != about || *gone == notice);
        if !notice.text.is_empty() && !put_away {
            self.staging_said += u64::from(about == About::Staging);
            self.notices.push(notice);
        }
    }

    /// A staging was done as asked: the notice about an earlier one goes. One that came after this
    /// staging was sent, when [`Self::staging_said`] was `said`, stays.
    pub(crate) fn staging_went_through(&mut self, said: u64) {
        if self.staging_said == said {
            self.notice(About::Staging, "", false);
        }
    }

    /// The user has read a notice. It comes again when it says something else.
    pub(crate) fn put_away(&mut self, about: About) {
        for notice in &self.notices {
            // A refusal is said again when it happens again.
            if notice.about == about && about != About::Staging {
                self.put_away.push(notice.clone());
            }
        }
        self.notices.retain(|notice| notice.about != about);
    }

    fn apply(&mut self, evt: Evt) {
        match evt {
            Evt::Engine(Ok(backend)) => self.engine = Some(engine_status(&backend)),
            Evt::MovesRecovered(result) => self.moves_recovered(&result),
            Evt::Files(operation, result) => self.files_done(&operation, result),
            Evt::Engine(Err(e)) => {
                let text = format!("Metadata engine unavailable: {}", e.message);
                self.notice(About::Engine, text, true);
            }
            Evt::View {
                generation,
                result,
                can_restore,
                no_copy_kept,
            } => {
                if generation == self.view_generation {
                    self.can_restore = can_restore;
                    self.no_copy_kept = no_copy_kept;
                    self.show_view(result);
                }
            }
            Evt::Facts {
                generation,
                photo,
                result,
            } => self.facts_arrived(generation, &photo, result),
            Evt::ViewProgress {
                generation,
                done,
                total,
            } => {
                if generation == self.view_generation {
                    self.photo_note = format!("Reading the metadata… {done} of {total}");
                }
            }
            Evt::Progress { done } => {
                self.write_status = format!("Working… {done} done");
                self.retained.progress(&self.write_status);
            }
            Evt::RecentFolders(recent) => self.recent = recent,
            Evt::Written(result) => self.show_written(result),
            Evt::Restored(result) => self.show_restored(result),
            Evt::Recovered(result) => {
                self.recovery_notes.0 = recovered_note(&result);
                self.show_recovery();
            }
            Evt::Resolved(result) => {
                let done = result.is_ok();
                self.recovery_notes.1 = result.unwrap_or_else(|e| format!("Nothing was changed: {}", e.message));
                self.show_recovery();
                if done {
                    // A photo may be back in the folder, or another version of it.
                    self.list_again();
                    self.refresh_view();
                }
            }
            Evt::Status(status) => self.show_status(status),
            Evt::Library {
                library,
                state,
                options,
                files,
                ..
            } => self.lists_arrived(library, state, options, files),
            Evt::Chosen { result, .. } => self.choice_staged(result),
            Evt::Pending(result) => self.pending_arrived(result),
            Evt::PendingChecked(result) => self.pending_checked(result),
            Evt::PendingEdited(result) => {
                self.pending.selected = None;
                self.pending.note = match result {
                    Ok(report) => match report.not_staged.first() {
                        Some((_, why)) => format!("The change stays as it was: {why}"),
                        None if report.staged.is_empty() => {
                            "The photo already holds this, so the change is gone.".to_string()
                        }
                        None => String::new(),
                    },
                    Err(e) => format!("The change stays as it was: {}", e.message),
                };
                self.refresh_view();
            }
            Evt::Discarded(result) => {
                self.pending.note = match result {
                    Ok(report) => match report.not_discarded.as_slice() {
                        [] => String::new(),
                        [(path, why)] => format!("Not deleted for {}: {why}", file_name(path)),
                        [(_, why), ..] => {
                            format!("Not deleted for {}: {why}", photos(report.not_discarded.len()))
                        }
                    },
                    Err(e) => e.message,
                };
                self.refresh_view();
            }
            Evt::Suggestions(known, problem) => self.suggest.set(known, problem),
            Evt::KeywordsCollected => self.collect_sent = false,
            Evt::ChangedElsewhere => {
                // Another FastTagger changed the store: what is on screen is read again.
                self.refresh_view();
                self.read_lists(None);
                self.search_may_differ();
                self.list_retained_again();
                if self.page == Page::Pending {
                    self.list_pending();
                }
            }
            Evt::Configuration(result) => {
                self.settings_arrived(&result);
                self.add_list(result);
            }
            Evt::ConfigurationSaved(result) => {
                if result.is_ok() {
                    self.importing.configuration_changed();
                }
                match (self.saves.pop_front(), result) {
                    (Some(Saver::Page), result) => self.settings_saved(result),
                    (_, Ok(configured)) => self.settings_in_use(configured),
                    (_, Err(e)) => {
                        self.notice(About::Lists, format!("The list was not added: {}", e.message), true);
                    }
                }
                self.read_lists(None);
                self.refresh_view();
            }
            Evt::KeywordFilesChecked(problems) => self.list_files_checked(problems),
            Evt::ImportPreviewed(result) => self.importing.previewed(result),
            Evt::ImportReviewed(choice, result) => self.importing.reviewed(choice, result),
            Evt::Imported(result) => self.importing.applied(result),
            Evt::ReportSaved(result) => self.importing.saved(result),
            Evt::SettingsExported(result) => self.settings_exported(result),
            Evt::SettingsFile(state) => self.settings_file_said(state),
            Evt::ConfigurationChanged(configured) => {
                self.importing.configuration_changed();
                self.settings_in_use(configured);
                self.read_lists(None);
                self.search_may_differ();
                self.refresh_view();
            }
            Evt::PhotosListed {
                generation,
                listing,
                again,
            } => self.photos_listed(generation, listing, again),
            Evt::SearchPage(result) => self.search_page_arrived(result),
            Evt::Searched(result) => self.searched(result),
            Evt::SearchesKept(result) => self.searches_kept(result),
            Evt::SearchLoaded(result) => self.search_loaded(result),
            Evt::Explored { field, filters, result } => self.explored(field, filters, result),
            Evt::CsvExported(result) => self.csv_exported(result),
            Evt::ViewsReset(result) => self.views_reset(result),
            Evt::ViewsCounted(result) => self.views_not_counted(result),
            Evt::Index(event) => self.index_event(event),
            Evt::AllMetadata { generation, result } => self.metadata.arrived(generation, result),
            Evt::Captions {
                generation,
                settings,
                captions,
            } => self.captions_arrived(generation, settings, captions),
            Evt::Retained(result) => self.retained.arrived(result),
            Evt::RetainedRemoved(result) => self.retained_removed(result, originals),
            Evt::ReplacedRemoved(result) => self.retained_removed(result, replaced_photos),
            Evt::Diagnostics(facts) => self.diagnostics_arrived(facts),
            Evt::SelfTested(report) => self.about.tested(report),
            Evt::Staged {
                from: Stager::FastTagger,
                results,
            } => self.entry_staged(results),
            Evt::Staged {
                from: Stager::Fields,
                results,
            } => self.fields_staged(results),
            Evt::Arrangement { arrangement, fields } => self.arrangement_arrived(arrangement, fields),
            Evt::ArrangementNotKept(why) => self.write_status = why,
            Evt::Values {
                generation,
                values,
                left,
                unknown_lists,
            } => self.values_arrived(generation, values, left, unknown_lists),
            Evt::Inspected { generation, result } => {
                let load = result.map(|read| |table: &mut Table| table.load_inspect(read));
                self.table_arrived(generation, load);
            }
            Evt::Compared { generation, result } => {
                let load = result.map(|read| |table: &mut Table| table.load_compare(read));
                self.table_arrived(generation, load);
            }
            Evt::Named { generation, answer } => self.command_answered(generation, answer),
            Evt::TableProgress {
                generation,
                done,
                total,
            } => self.table_progress(generation, done, total),
            Evt::CellsStaged(outcomes) => self.cells_staged(&outcomes),
            Evt::Lists(result) => self.multi_lists_arrived(result),
            Evt::ListsSaved(result) => self.multi_saved(result),
            Evt::Ticked(result) => self.multi_ticked(result),
            Evt::KeywordsOf {
                photo,
                field_id,
                result,
            } => self.keywords_copied(&photo, field_id, result),
            Evt::KeywordsPasted(result) => self.keywords_pasted(result),
            Evt::Rotated(turn, result) => self.rotated(turn, result),
        }
    }

    /// Shows the indicators that the worker reported.
    fn show_status(&mut self, status: Status) {
        self.pending_count = status.pending;
        let (note, warning) = space_note(status.estimate.as_ref());
        self.notice(About::Space, if warning { note.as_str() } else { "" }, true);
        self.space_note = note;
        if self.has_keywords != status.has_keywords {
            self.has_keywords = status.has_keywords;
            self.read_lists(None);
        }
        self.pending_paths = status.pending_paths.into_iter().collect();
        self.mark_pending();
        self.turns_now(status.turns);
        self.labels_may_differ();
        let batch = |batch: &Option<RestorableBatch>| batch.as_ref().map(|batch| batch.batch_id.clone());
        let restorable = status.restorable.filter(|batch| batch.files > 0);
        if batch(&self.restorable) != batch(&restorable) {
            // Another FastTagger has written since the question was asked: the answer was not
            // meant for that write.
            self.confirm_restore = false;
        }
        self.restorable = restorable;
        if let Some(review) = status.review {
            self.review = review;
            self.show_recovery();
        }
    }

    /// The photos that are missing and have a copy left by an interrupted replace, unless their
    /// transaction is in the list already, with the same offer.
    pub(crate) fn missing_photos(&self) -> Vec<&ApiBackup> {
        let listed = |id: &str| self.review.items.iter().any(|item| item.transaction_id == id);
        self.review
            .inventory
            .api_backups
            .iter()
            .filter(|backup| !backup.destination_exists && !listed(&backup.transaction_id))
            .collect()
    }

    /// The Recovery view has something to decide.
    pub(crate) fn needs_recovery(&self) -> bool {
        !self.review.items.is_empty()
            || !self.missing_photos().is_empty()
            || !self.review.inventory.orphan_staging.is_empty()
    }

    /// Says in the window what waits for a decision, and what the reconciliation did.
    fn show_recovery(&mut self) {
        let waiting = self.review.items.len() + self.missing_photos().len();
        let mut parts = Vec::new();
        for note in [&self.recovery_notes.0, &self.recovery_notes.1] {
            if !note.is_empty() {
                parts.push(note.clone());
            }
        }
        match waiting {
            0 => {}
            1 => parts.push("1 photo waits for your decision.".to_string()),
            n => parts.push(format!("{} wait for your decision.", photos(n))),
        }
        if waiting == 0 && !self.review.inventory.orphan_staging.is_empty() {
            parts.push("There are leftover working files.".to_string());
        }
        self.notice(About::Recovery, parts.join(" "), waiting > 0);
    }

    /// A button of the Recovery view: the user's decision about a transaction.
    pub(crate) fn resolve(&mut self, transaction_id: String, resolution: Resolution) {
        self.send(Cmd::Resolve {
            transaction_id,
            resolution,
        });
    }

    pub(crate) fn recover_api_backup(&mut self, backup: ApiBackup) {
        self.send(Cmd::RecoverApiBackup { backup });
    }

    pub(crate) fn clean_up(&mut self) {
        self.send(Cmd::CleanUp);
    }

    /// Restore last write, for the one photo that is selected.
    pub(crate) fn restore_last(&mut self) {
        if let [photo] = self.shown.as_slice() {
            let cmd = Cmd::RestoreLastWrite { photo: photo.clone() };
            self.restore(cmd);
        }
    }

    /// Restore batch, after the user has confirmed it.
    pub(crate) fn restore_batch(&mut self) {
        self.confirm_restore = false;
        if let Some(batch) = &self.restorable {
            let cmd = Cmd::RestoreBatch {
                batch_id: batch.batch_id.clone(),
            };
            self.restore(cmd);
        }
    }

    fn restore(&mut self, cmd: Cmd) {
        if self.send(cmd) {
            self.writing = true;
            self.write_status = "Restoring…".to_string();
            self.results.clear();
            self.written.clear();
        }
    }

    fn show_restored(&mut self, result: fasttagger_core::Result<RestoreReport>) {
        self.writing = false;
        self.write_status = match &result {
            Ok(report) => restore_summary(report),
            Err(e) => format!("Nothing was restored: {}", e.message),
        };
        if let Ok(report) = result {
            self.results = result_entries(&report.files, &report.not_started, true);
            self.results_of = "restore";
        }
        self.list_again();
        self.refresh_view();
        self.list_retained_again();
    }

    /// The photos of this folder that have staged edits get their mark in the grid.
    pub(crate) fn mark_pending(&mut self) {
        let marked = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry
                    .path
                    .to_str()
                    .is_some_and(|path| self.pending_paths.contains(path))
            })
            .map(|(index, _)| index)
            .collect();
        self.grid.set_pending(marked);
    }

    /// What the last write did to the photo at this place: whether it is as the user asked.
    pub(crate) fn written(&self, index: usize) -> Option<bool> {
        let path = self.entries.get(index)?.path.to_str()?;
        self.written.get(path).copied()
    }

    // ---------------------------------------------------------------------------------------------
    // Folders

    /// Asks for a folder to open, or for several, which open together as from the page "Several
    /// Folders" (SPEC.md §3.2). The folders in them are not opened.
    pub(crate) fn ask_folder(&mut self) {
        let post = self.post.clone();
        let request = FolderRequest {
            several: true,
            start: self.folders.first().cloned(),
            title: Some("Open Image Folders"),
        };
        (self.pick_folder)(request, Box::new(move |choice| post.send(Arrived::Folders(choice))));
    }

    /// Asks where the slideshow is exported to.
    pub(crate) fn ask_export_folder(&mut self) {
        let post = self.post.clone();
        let request = FolderRequest {
            several: false,
            start: self.folders.first().cloned(),
            title: Some("Export the slideshow into a new folder in"),
        };
        let then = move |choice: Vec<PathBuf>| {
            if let Some(folder) = choice.into_iter().next() {
                post.send(Arrived::ExportFolder(folder));
            }
        };
        (self.pick_folder)(request, Box::new(then));
    }

    /// Asks for folders to add to those on the page "Several Folders".
    pub(crate) fn ask_more_folders(&mut self) {
        let post = self.post.clone();
        let request = FolderRequest {
            several: true,
            start: self.several.last().or(self.folders.first()).cloned(),
            title: None,
        };
        (self.pick_folder)(request, Box::new(move |choice| post.send(Arrived::MoreFolders(choice))));
    }

    /// Asks for a keyword list file to add.
    pub(crate) fn ask_keyword_list(&mut self) {
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::KeywordList,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::KeywordList(file));
                }
            }),
        );
    }

    /// Asks for folders for the search index.
    pub(crate) fn ask_search_folders(&mut self) {
        let post = self.post.clone();
        let request = FolderRequest {
            several: true,
            start: self.folders.first().cloned(),
            title: None,
        };
        (self.pick_folder)(
            request,
            Box::new(move |choice| post.send(Arrived::SearchFolders(choice))),
        );
    }

    /// Asks for a search that FastPhotoTagger saved.
    pub(crate) fn ask_search_file(&mut self) {
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::SearchFile,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::SearchFile(file));
                }
            }),
        );
    }

    /// Shows these photos in the place of what is open: what a search found (FPT's "Search_Results").
    pub(crate) fn open_photos(&mut self, photos: Vec<PathBuf>) {
        if photos.is_empty() {
            return;
        }
        #[cfg(feature = "ui-test")]
        if let Some(root) = &self.photo_root
            && !photos.iter().all(|photo| crate::agent::is_inside(root, photo))
        {
            self.folder_status = "Not opened: this test build opens only photos inside --photo-root.".to_string();
            return;
        }
        // What is ticked for the photos that are shown is staged first, never dropped.
        if !self.stage_panel() {
            return;
        }
        let generation = self.folder_generation + 1;
        let cmd = Cmd::ListPhotos {
            generation,
            photos: photos.clone(),
            again: false,
        };
        // What is open stays open when the worker does not take it.
        if let Err(why) = self.try_send(cmd) {
            return self.searching.say(why, true);
        }
        self.folder_generation = generation;
        self.folder_events.clear();
        self.page = Page::Browse;
        self.focus_photos = true;
        self.folder_status = "Reading the found photos…".to_string();
        // They are in no open folder: there is none before or after them, and none to group.
        self.around = Around::default();
        self.folders.clear();
        self.found = Some(photos);
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Title("Search results – FastTagger".to_string()));
    }

    /// The photos that are shown may have changed: they are listed again (the open folder, or what
    /// a search found).
    pub(crate) fn list_again(&mut self) {
        match self.found.clone() {
            None => self.indexer.again(),
            Some(photos) => {
                self.send(Cmd::ListPhotos {
                    generation: self.folder_generation,
                    photos,
                    again: true,
                });
            }
        }
    }

    /// The photos of a search are listed, or listed again after they may have changed.
    fn photos_listed(&mut self, generation: u64, listing: FolderListing, again: bool) {
        if generation == self.folder_generation {
            self.folder_events.push_back(if again {
                FolderEvent::Changed { generation, listing }
            } else {
                FolderEvent::Listed { generation, listing }
            });
            self.next_folder_events();
        }
    }

    /// Opens a folder, as the dialog does after a choice.
    pub fn open_folder(&mut self, folder: &Path) {
        self.open_folders(vec![folder.to_path_buf()]);
    }

    /// Opens these folders in the place of what is open.
    pub(crate) fn open_folders(&mut self, folders: Vec<PathBuf>) {
        // A folder that the command line names may be a relative one.
        let absolute = |folder: PathBuf| std::path::absolute(&folder).unwrap_or(folder);
        let folders = in_group_order(folders.into_iter().map(absolute).collect());
        #[cfg(feature = "ui-test")]
        if let Some(root) = &self.photo_root
            && !folders.iter().all(|folder| crate::agent::is_inside(root, folder))
        {
            self.folder_status = "Not opened: this test build opens only folders inside --photo-root.".to_string();
            return;
        }
        // What is ticked for the photos that are shown is staged first, never dropped.
        if !self.stage_panel() {
            return;
        }
        // Behind the Fast Tagger the folder waits: what is typed there is for the photos of this one. It
        // waits for Inspect and Compare too, as long as cells are changed and not staged.
        if !self.is_fast_tagging() && self.may_leave_table() {
            self.page = Page::Browse;
            self.focus_photos = true;
            if self.close_table() {
                self.photos_free();
            }
        }
        if self.folders == folders {
            // What is open already is listed again, as in FPT.
            self.indexer.again();
            return;
        }
        self.folder_generation += 1;
        self.folder_events.clear();
        self.found = None;
        self.folder_status = if folders.len() > 1 {
            "Reading the folders…"
        } else {
            "Reading the folder…"
        }
        .to_string();
        self.around = Around::default();
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            folders
                .first()
                .map(|folder| format!("{} – FastTagger", file_name(&folder.to_string_lossy())))
                .unwrap_or_else(|| "FastTagger".to_string()),
        ));
        self.folders.clone_from(&folders);
        self.indexer.open(self.folder_generation, folders, self.grouped);
    }

    /// Shows what the indexer found, in its order. The photos of a folder that was opened are
    /// shown when the larger view, the Fast Tagger, Inspect or Compare, which go through the photos before
    /// them, is closed, and what was ticked since the folder was asked for is staged.
    fn next_folder_events(&mut self) {
        while let Some(event) = self.folder_events.front() {
            let leaves = matches!(
                event,
                FolderEvent::Listed { .. } | FolderEvent::Failed { listed: false, .. }
            );
            if leaves && self.viewing.is_some() {
                self.folder_status = "The folder is shown when the larger view is closed.".to_string();
                return;
            }
            if leaves && self.is_fast_tagging() {
                self.folder_status = "The folder is shown when the Fast Tagger is closed.".to_string();
                return;
            }
            if leaves && self.tables.is_open() {
                self.folder_status = "The folder is shown when this page is closed.".to_string();
                return;
            }
            if leaves && !self.stage_panel() {
                self.folder_status = "The folder is shown when what was ticked has been staged.".to_string();
                return;
            }
            if let Some(event) = self.folder_events.pop_front() {
                self.show_folder_event(event);
            }
        }
    }

    fn show_folder_event(&mut self, event: FolderEvent) {
        match event {
            FolderEvent::Reading { found, .. } => {
                self.folder_status = format!("Reading the folder… {} so far", photos(found));
            }
            FolderEvent::Listed { listing, .. } => self.folder_listed(listing),
            FolderEvent::Around { around, .. } => self.around = around,
            FolderEvent::Revisions { first, revisions, .. } => self.revisions_arrived(first, &revisions),
            FolderEvent::Changed { listing, .. } => self.folder_changed(listing),
            FolderEvent::Failed { error, listed, .. } => {
                if listed {
                    // What was listed stays in view; every write checks its photo anyway.
                    self.folder_status = format!("The folder cannot be read any more: {}", error.message);
                } else {
                    self.held = None;
                    self.grid.set_photos(Vec::new(), Vec::new());
                    self.entries.clear();
                    self.say_order();
                    self.show(Vec::new());
                    // The folder before it is not shown any more, so nothing is about it.
                    self.send(Cmd::OpenFolders {
                        folders: Vec::new(),
                        before: Vec::new(),
                    });
                    self.collecting.clear();
                    self.folder_status = format!("The folder could not be read: {}", error.message);
                    self.list_retained_again();
                }
            }
        }
    }

    /// A folder was opened: its photos are shown, the first one selected. What was ticked for the
    /// photos before them is staged already.
    fn folder_listed(&mut self, listing: FolderListing) {
        self.held = None;
        self.arranging.opened(&listing);
        let groups = headings(self.arranging.grouped, &listing.entries);
        self.grid.set_photos(grid_photos(&listing.entries), groups);
        self.folder_status = count_text(&listing);
        self.scroll_to = Some(0.0);
        self.entries = listing.entries;
        self.shown.clear();
        self.embedded = true;
        self.asked = None;
        self.send(Cmd::OpenFolders {
            folders: listing.folders,
            before: Vec::new(),
        });
        // Their keywords are suggested too, as FPT adds an opened folder's keywords: read when the window has
        // nothing else to read ([`App::collect_keywords`]).
        self.collecting = self.entries.iter().map(|entry| entry.path.clone()).collect();
        self.mark_pending();
        self.selection_changed();
        if self.entries.is_empty() {
            self.show(Vec::new());
        }
        self.request_pictures();
        self.request_values();
        self.say_order();
        self.list_retained_again();
    }

    /// The revisions of photos that are listed already. Their places do not change.
    fn revisions_arrived(&mut self, first: usize, revisions: &[Option<LightweightRevision>]) {
        let near = self.near_screen();
        let mut wanted = false;
        for (index, revision) in (first..).zip(revisions) {
            if let Some(entry) = self.entries.get_mut(index) {
                wanted |= near.contains(&index) && entry.revision != *revision;
                entry.revision = *revision;
            }
            if revision.is_none() {
                self.grid.set_picture(index, Err(NOT_SHOWN));
            }
        }
        // Asked for only when a photo near the screen can be shown now: a new request starts
        // again what is being decoded.
        if wanted {
            self.request_pictures();
        }
        self.arranging.revisions_arrived(revisions.len());
        // The larger view was opened before the revision of its photo was known, or the photo after
        // its own has its revision now.
        let arrived = first..first + revisions.len();
        if let Some((at, next)) = self.viewed()
            && (arrived.contains(&at) || next.is_some_and(|next| arrived.contains(&next)))
        {
            self.request_viewed();
        }
        self.preview_revisions(arrived);
        // The same for the pictures of Inspect and Compare.
        self.request_table_pictures();
    }

    /// The folder is not what it was: photos came or went, or changed. The selection, the
    /// pictures, the scroll position and what is ticked go with the photos.
    ///
    /// The new listing is held back while the larger view, the Fast Tagger, Inspect or Compare goes through
    /// the photos, and while something is ticked for a photo that is gone. It is shown when that has ended.
    fn folder_changed(&mut self, listing: FolderListing) {
        let now: HashSet<&Path> = listing.entries.iter().map(|entry| entry.path.as_path()).collect();
        let lost = self.shown.iter().any(|photo| !now.contains(photo.as_path()));
        drop(now);
        if self.goes_through_photos() || (lost && self.is_changed()) {
            if lost {
                self.folder_status = "A selected photo is not in this folder any more.".to_string();
            }
            self.held = Some(listing);
            return;
        }
        let grouped = self.arranging.grouped;
        self.arranging.changed(&listing);
        // In groups or merged, the selected photo may be somewhere else: it comes into view.
        self.reveal_cursor |= self.arranging.grouped != grouped;
        self.folder_status = count_text(&listing);
        let came_from = self.place_entries(self.arranging.in_order(listing.entries), true);
        self.say_order();
        let view = self.view_generation;
        self.selection_changed();
        if self.view_generation != view {
            return;
        }
        // The same photos are selected. If one of them changed, the panel is read again.
        let changed = |index: &usize| matches!(came_from.get(*index), Some(Some((_, false))));
        if self.grid.selection().indices().iter().any(changed) {
            self.refresh_view();
        }
    }

    /// Other photos are listed now. Gives those that were.
    pub(crate) fn replace_entries(&mut self, entries: Vec<FileEntry>) -> Vec<FileEntry> {
        std::mem::replace(&mut self.entries, entries)
    }

    /// Shows the folder as it is, if that was held back.
    fn release_held(&mut self) {
        if let Some(listing) = self.held.take() {
            self.folder_changed(listing);
        }
    }

    /// Nothing goes through the photos any more: what was held back meanwhile is shown.
    pub(crate) fn photos_free(&mut self) {
        self.release_held();
        self.next_folder_events();
        self.request_pictures();
    }

    // ---------------------------------------------------------------------------------------------
    // The selection

    /// A key of the grid (FPT's keys: arrows, Home and End, with Shift to select, and Ctrl-A;
    /// and Page Up and Page Down, which move by the rows that fit on screen).
    pub(crate) fn grid_key(&mut self, movement: Option<Move>, shift: bool) {
        self.select(|selection, places| match movement {
            Some(movement) => selection.key(movement, shift, places),
            None => selection.select_all(),
        });
        self.reveal_cursor = movement.is_some();
    }

    /// The user selects in the grid. While what is ticked for the selected photos cannot be
    /// staged, they stay selected.
    pub(crate) fn select(&mut self, change: impl FnOnce(&mut Selection, &Places)) {
        self.arranging.untouched = false;
        let before = self.grid.selection().clone();
        self.grid.select(change);
        if !self.selection_changed() {
            self.grid.select(|selection, _| *selection = before);
        }
    }

    /// The selection of the grid changed: what is ticked is staged for the photos it was ticked
    /// for, and the panel shows the new selection. `false` when staging was refused: then nothing
    /// but a note changed, and the panel still shows the photos that were ticked for.
    pub(crate) fn selection_changed(&mut self) -> bool {
        let photos: Vec<PathBuf> = self
            .grid
            .selection()
            .indices()
            .into_iter()
            .filter_map(|index| self.entries.get(index).map(|entry| entry.path.clone()))
            .collect();
        // The same photos in another order (the folders are grouped or merged, or sorted) are the same,
        // and what is ticked for them is for them in the order of before.
        let same = self.shown == photos
            || (self.shown.len() == photos.len() && {
                let shown: HashSet<&PathBuf> = self.shown.iter().collect();
                photos.iter().all(|photo| shown.contains(photo))
            });
        if same {
            return true;
        }
        if !self.stage_panel() {
            return false;
        }
        self.show(photos);
        self.release_held();
        true
    }

    /// Makes the panel show these photos, and asks the worker for their fields.
    pub(crate) fn show(&mut self, photos: Vec<PathBuf>) {
        self.view_generation += 1;
        self.view = None;
        self.boxes.read_again();
        self.can_restore = false;
        self.no_copy_kept = false;
        self.panel.choice = None;
        // What was typed for other photos was staged before, or could not be.
        self.fields.shows(&photos);
        // What is suggested was for what was typed for the photos before.
        self.suggest.close();
        self.panel.note.clear();
        self.panel.rows_changed();
        self.multi.unread();
        self.photo_note = if photos.is_empty() {
            String::new()
        } else {
            "Reading the metadata…".to_string()
        };
        self.reading = !photos.is_empty();
        if !photos.is_empty() {
            self.send(Cmd::View {
                generation: self.view_generation,
                photos: photos.clone(),
            });
            self.look_at_lists = true;
        }
        self.shown = photos;
    }

    pub(crate) fn refresh_view(&mut self) {
        // What View All Metadata shows may be another version of the file now.
        if self.page == Page::Metadata {
            self.read_metadata();
        }
        self.read_table();
        self.boxes.read_again();
        if self.shown.is_empty() {
            return;
        }
        self.view_generation += 1;
        self.send(Cmd::View {
            generation: self.view_generation,
            photos: self.shown.clone(),
        });
    }

    // ---------------------------------------------------------------------------------------------
    // Pictures

    /// The edge of the pictures that the cells show in the end.
    fn edge(&self) -> u32 {
        let pixels = self.geometry.picture * self.ctx.pixels_per_point();
        EDGES
            .into_iter()
            // A picture that is a little smaller than its place looks as good.
            .find(|edge| pixels <= *edge as f32 * if *edge == KEPT_EDGE { 1.5 } else { 1.12 })
            .unwrap_or(EDGES[EDGES.len() - 1])
    }

    /// The places of the photos on screen, and of one more screen below them.
    pub(crate) fn near_screen(&self) -> std::ops::Range<usize> {
        let row_height = self.geometry.row_height.max(1.0);
        let first_row = (self.geometry.top / row_height).floor().max(0.0) as usize;
        let rows = (self.geometry.height / row_height).ceil().max(1.0) as usize + 1;
        self.grid.first_in_row(first_row)..self.grid.first_in_row(first_row + 2 * rows)
    }

    /// The grid was scrolled or resized.
    pub(crate) fn grid_moved(&mut self) {
        if self.asked.as_ref() != Some(&(self.near_screen(), self.edge())) {
            self.request_pictures();
            self.request_values();
        }
    }

    /// The photos lie at other places.
    pub(crate) fn pictures_moved(&mut self) {
        self.asked = None;
        self.request_pictures();
    }

    /// Asks for the pictures of the rows on screen, and then of one more screen below them. What an
    /// earlier request wanted and is not on screen any more is dropped by the service.
    fn request_pictures(&mut self) {
        if self.is_fast_tagging() || self.tables.is_open() {
            // Their pictures go before those of the grid, which is not on screen.
            return;
        }
        let near = self.near_screen();
        let edge = self.edge();
        self.asked = Some((near.clone(), edge));
        // Where the revision is not known yet, the picture is asked for when it arrives.
        self.indexer.on_screen(near.start);
        // The window keeps the pictures near what is on screen; the service keeps more.
        let screen = near.len() / 2 + 1;
        self.grid
            .keep_pictures(&(near.start.saturating_sub(2 * screen)..near.end + screen));
        let Some(service) = &self.pictures else { return };
        let key = |index: usize, edge: u32| {
            let entry = self.entries.get(index)?;
            Some((
                index,
                ThumbKey {
                    path: entry.path.clone(),
                    revision: entry.revision?,
                    edge,
                },
            ))
        };
        let on_screen = near.start..near.start + screen.min(near.len());
        let first = on_screen
            .clone()
            .filter(|index| self.embedded && edge > FIRST_EDGE && !self.grid.has_picture(*index, FIRST_EDGE))
            .filter_map(|index| key(index, FIRST_EDGE));
        let full = |range: std::ops::Range<usize>| {
            range
                .filter(|index| !self.grid.has_picture(*index, edge))
                .filter_map(|index| key(index, edge))
                .collect::<Vec<_>>()
        };
        let mut wanted: Vec<(usize, ThumbKey)> = first.collect();
        let small = wanted.len();
        wanted.extend(full(on_screen.clone()));
        wanted.extend(full(on_screen.end..near.end));
        for (index, _) in &wanted[..small] {
            self.grid.small_asked(*index);
        }
        if !wanted.is_empty() {
            self.picture_generation += 1;
            service.request(self.picture_generation, wanted);
        }
    }

    /// Asks for these pictures and no others. The revisions of the photos at `place` are read next.
    pub(crate) fn ask_pictures(&mut self, place: usize, wanted: Vec<(usize, ThumbKey)>) {
        self.indexer.on_screen(place);
        if let Some(service) = &self.pictures {
            self.picture_generation += 1;
            service.request(self.picture_generation, wanted);
        }
    }

    /// A picture is ready. It is shown if the photo is still at that place of the grid.
    fn show_picture(&mut self, thumb: &Thumb) {
        let same_photo = self
            .entries
            .get(thumb.index)
            .is_some_and(|entry| entry.path == thumb.key.path && entry.revision == Some(thumb.key.revision));
        if !same_photo {
            return;
        }
        if thumb.key.edge == PREVIEW_EDGE {
            return self.show_preview(thumb);
        }
        if thumb.key.edge == TABLE_EDGE {
            return self.show_table_picture(thumb);
        }
        // A larger edge that failed while this small picture was on its way.
        let failed_larger = if thumb.key.edge == FIRST_EDGE {
            self.grid.small_came(thumb.index)
        } else {
            None
        };
        match &thumb.picture {
            Ok(picture) => {
                // No small picture comes before the large one where each is made from the whole photo.
                if thumb.key.edge == FIRST_EDGE && self.edge() > FIRST_EDGE && !picture.embedded {
                    self.embedded = false;
                }
                let shown = Shown {
                    texture: self.texture(&thumb.key, picture),
                    // It is all that the photo shows, as when the larger one fails after it.
                    edge: failed_larger.map_or(thumb.key.edge, |edge| edge.max(thumb.key.edge)),
                };
                self.grid.set_picture(thumb.index, Ok(shown));
            }
            Err(why) => {
                // A photo whose whole picture cannot be read keeps its small one.
                let small = self
                    .grid
                    .picture(thumb.index)
                    .filter(|_| self.grid.has_picture(thumb.index, 1))
                    .map(|shown| Shown {
                        texture: shown.texture.clone(),
                        edge: thumb.key.edge,
                    });
                // Also where the small one is still on its way: the decoders work side by side.
                if small.is_none() && thumb.key.edge > FIRST_EDGE && self.grid.small_coming(thumb.index) {
                    self.grid.fail_unless_small(thumb.index, thumb.key.edge);
                    return;
                }
                self.grid.set_picture(thumb.index, small.ok_or(cell_line(why)));
            }
        }
    }

    /// The staged turns are these now. The pictures of the photos whose turn changed are made again; the old
    /// ones stay until the new ones are there. A turn that a write took away is the photo's own now: its new
    /// version comes with the listing that follows the write, and until then the turned picture stays.
    fn turns_now(&mut self, turns: Vec<StagedTurn>) {
        let turns: HashMap<PathBuf, StagedTurn> = turns
            .into_iter()
            .map(|turn| (PathBuf::from(&turn.path), turn))
            .collect();
        let mut changed: HashSet<PathBuf> = turns
            .iter()
            .filter(|(path, turn)| self.turns.get(*path) != Some(*turn))
            .map(|(path, _)| path.clone())
            .collect();
        if !self.writing {
            changed.extend(self.turns.keys().filter(|path| !turns.contains_key(*path)).cloned());
        }
        self.turns = turns;
        if changed.is_empty() {
            return;
        }
        let places: Vec<usize> = (0..self.entries.len())
            .filter(|index| changed.contains(&self.entries[*index].path))
            .collect();
        for index in places {
            self.grid.renew_picture(index);
        }
        self.renew_preview(&changed);
        self.renew_viewed(&changed);
        self.request_pictures();
    }

    /// How many quarters clockwise a picture of this photo is turned before it is shown: those of the turns
    /// that are staged for the version of the photo that it is of.
    pub(crate) fn quarters(&self, key: &ThumbKey) -> u8 {
        let turn = self.turns.get(&key.path);
        let of_this = |turn: &&StagedTurn| turn.size == key.revision.size && turn.mtime_ns == key.revision.mtime_ns;
        turn.filter(of_this).map_or(0, |turn| turn.quarters)
    }

    pub(crate) fn texture(&self, key: &ThumbKey, picture: &Picture) -> egui::TextureHandle {
        let turned;
        let picture = match self.quarters(key) {
            0 => picture,
            quarters => {
                turned = fasttagger_core::thumbs::turned(picture, quarters);
                &turned
            }
        };
        let size = [picture.width as usize, picture.height as usize];
        let options = TextureOptions {
            mipmap_mode: Some(egui::TextureFilter::Linear),
            ..TextureOptions::LINEAR
        };
        let name = key.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.ctx
            .load_texture(name, ColorImage::from_rgb(size, &picture.rgb), options)
    }

    // ---------------------------------------------------------------------------------------------
    // The keyword panel

    /// The list fields that the panel can choose for.
    pub(crate) fn list_fields(&self) -> Vec<&SelectionField> {
        self.view
            .iter()
            .flat_map(|view| &view.fields)
            .filter(|field| field.kind == TagKind::List)
            .collect()
    }

    /// The field that the panel chooses for: the one that was chosen last, else the one that takes
    /// paths, because its keywords also go to its flat field.
    pub(crate) fn panel_field(&self) -> Option<&SelectionField> {
        let fields = self.list_fields();
        let chosen = |field: &&&SelectionField| Some(&field.field_id) == self.look.field.as_ref();
        let usable = |field: &&&SelectionField| field.read_only.is_none();
        fields
            .iter()
            .find(chosen)
            .or_else(|| fields.iter().filter(usable).find(|field| field.hierarchical))
            .or_else(|| fields.iter().find(usable))
            .or_else(|| fields.first())
            .copied()
    }

    /// Another field is chosen for. What is ticked for the one before is staged first.
    pub(crate) fn choose_field(&mut self, field_id: &str) {
        if self.stage_panel() {
            self.look.field = Some(field_id.to_string());
            self.panel.choice = None;
            self.open_choice();
        }
    }

    /// Nothing of the selection can be edited: why, or that this field cannot.
    pub(crate) fn read_only(&self) -> Option<String> {
        let view = self.view.as_ref()?;
        if view.count > 0 && view.read_only.len() == view.count {
            return Some(self.photo_note.clone());
        }
        let field = self.panel_field()?;
        field.read_only.as_ref().map(|refusal| refusal.message.clone())
    }

    /// Something is ticked or typed in the panel and not staged.
    pub(crate) fn is_changed(&self) -> bool {
        self.is_ticked() || self.fields_changed()
    }

    /// Something is ticked and not staged.
    pub(crate) fn is_ticked(&self) -> bool {
        self.panel.choice.as_ref().is_some_and(Choice::changed)
    }

    /// Why nothing can be chosen from the lists now, if so.
    pub(crate) fn lists_problem(&self) -> Option<String> {
        match &self.panel.lists.as_ref()?.state {
            LibraryState::Valid => None,
            LibraryState::Stale(why) => Some(format!(
                "The keyword lists cannot be read now ({why}). These are the lists as they were last read. Nothing \
                 can be chosen from them until the file can be read again."
            )),
            LibraryState::Invalid(why) => Some(format!("The keyword lists cannot be read: {why}.")),
        }
    }

    /// Reads the keyword lists again, after switching one list file off or on for this run.
    pub(crate) fn read_lists(&mut self, file: Option<(String, bool)>) {
        let cmd = Cmd::OpenChooser {
            field_id: String::new(),
            file,
        };
        match self.try_send(cmd) {
            Ok(()) => self.reading_lists = true,
            Err(why) => {
                self.panel.note = why;
                self.panel.note_problem = true;
            }
        }
    }

    /// Looks whether the list files changed (SPEC.md §7.5), when that is asked for: after
    /// a selection, and when the user comes back to the window. Not more often than [`LOOK_EVERY`], also
    /// while a key is held down; one look is on its way at a time, and one that the full queue refuses
    /// is not worth a message: staging checks the lists anyway.
    fn look_at_lists(&mut self) {
        if !self.look_at_lists || self.reading_lists {
            return;
        }
        let wait = LOOK_EVERY.saturating_sub(self.looked_at_lists.elapsed());
        if !wait.is_zero() {
            return self.ctx.request_repaint_after(wait);
        }
        let cmd = Cmd::OpenChooser {
            field_id: String::new(),
            file: None,
        };
        self.look_at_lists = false;
        self.looked_at_lists = Instant::now();
        self.reading_lists = self.worker.send(cmd).is_ok();
    }

    /// Gives the worker the next photos whose keywords are suggested, when the pictures have had nothing
    /// to do for a while and the last ones are read (SPEC.md §3.2). The worker reads them after
    /// every command, so a selection never waits for them; the pictures are read on threads of their
    /// own, and a few photos is all that one of them can find in the way.
    fn collect_keywords(&mut self) {
        if self.collect_sent || !self.suggest.is_on() {
            return;
        }
        if self.collecting.is_empty() {
            // The folders were left before their last photos: what the worker kept is suggested now.
            if std::mem::take(&mut self.collect_more) {
                let end = Cmd::CollectKeywords {
                    photos: Vec::new(),
                    more: false,
                };
                self.collect_sent = self.worker.send(end).is_ok();
            }
            return;
        }
        let services = [&self.pictures, &self.photo_pictures];
        let seen = services.map(|service| service.as_ref().map(ThumbnailService::stats).unwrap_or_default());
        // Until the revisions have come, the folder is still being read, and where the listing does not
        // give them, no picture is asked for: the services have nothing to do, but the pictures are to come.
        let idle = self.arranging.has_revisions(self.entries.len())
            && services
                .iter()
                .all(|service| service.as_ref().is_none_or(ThumbnailService::is_idle));
        if !idle || seen != self.pictures_seen {
            self.pictures_seen = seen;
            self.pictures_quiet = Instant::now();
        }
        let wait = COLLECT_AFTER.saturating_sub(self.pictures_quiet.elapsed());
        if !wait.is_zero() {
            return self.ctx.request_repaint_after(wait);
        }
        let photos: Vec<PathBuf> = self
            .collecting
            .drain(..self.collecting.len().min(COLLECT_BATCH))
            .collect();
        let more = !self.collecting.is_empty();
        self.collect_sent = self.worker.send(Cmd::CollectKeywords { photos, more }).is_ok();
        self.collect_more = more && self.collect_sent;
    }

    fn lists_arrived(
        &mut self,
        library: Arc<Library>,
        state: LibraryState,
        options: Options,
        files: Vec<KeywordFileSetting>,
    ) {
        self.reading_lists = false;
        // The boxes stay as the user set them in this window; at first they are the saved ones.
        self.panel.options.get_or_insert(options);
        let same = self
            .panel
            .lists
            .as_ref()
            .is_some_and(|lists| lists.library.fingerprint == library.fingerprint);
        if !same && let Some(choice) = self.panel.choice.take() {
            self.panel.choice = Some(choice.on_lists(&library));
        }
        let paths = choice::paths(&library);
        self.panel.lists = Some(Lists {
            paths,
            order: library.in_order(),
            library,
            state,
            files,
        });
        if !same && let Some(lists) = &self.panel.lists {
            self.panel.cursor = None;
            self.panel.unfolded = choice::first_unfolded(&lists.library);
            let mut idle = Chooser::open(&lists.library, &[], false, Options::default());
            for node in &self.panel.unfolded {
                idle.set_expanded(*node, true);
            }
            self.panel.idle = Some(idle);
            if let Some(choice) = &mut self.panel.choice {
                choice.unfold(&self.panel.unfolded);
            }
        }
        self.panel.rows_changed();
        if self.panel.choice.is_none() {
            self.open_choice();
        }
    }

    /// Fills the panel with what the photos hold. What is ticked and not staged stays: a view may
    /// arrive at any time, also because another FastTagger changed something.
    fn show_view(&mut self, result: fasttagger_core::Result<SelectionView>) {
        self.reading = false;
        match result {
            Ok(view) => {
                self.photo_note = selection_note(&view);
                self.view = Some(view);
                self.fields.read_again();
                self.open_choice();
                self.fast_refresh();
                self.multi_refresh();
            }
            Err(e) => {
                self.view = None;
                self.panel.choice = None;
                self.panel.rows_changed();
                self.photo_note = e.message;
                self.fast_unread();
                self.multi.unread();
            }
        }
    }

    /// Ticks what the photos hold in the field of the panel.
    fn open_choice(&mut self) {
        let Some(field) = self.panel_field().cloned() else {
            return;
        };
        let Some(lists) = &self.panel.lists else { return };
        let options = self.panel.options.unwrap_or_default();
        let choice = match &self.panel.choice {
            Some(before) if before.field.field_id == field.field_id && before.photos == self.shown => {
                // Another change is on its way: what the photos hold after it comes with the next view.
                if !self.panel.staging.is_empty() {
                    return;
                }
                before.read_again(field, &lists.library)
            }
            _ => {
                let mut choice = Choice::open(field, self.shown.clone(), &lists.library, options);
                choice.unfold(&self.panel.unfolded);
                choice
            }
        };
        self.panel.choice = Some(choice);
        self.panel.rows_changed();
    }

    /// The boxes "Include …" of the panel.
    pub(crate) fn set_options(&mut self, options: Options) {
        self.panel.options = Some(options);
        if let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) {
            choice.chooser.options = options;
            choice.update(&lists.library);
        }
    }

    /// Ticks or unticks a keyword.
    pub(crate) fn toggle(&mut self, node: usize) {
        if self.read_only().is_some() || self.lists_problem().is_some() {
            return;
        }
        if let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) {
            choice.toggle(&lists.library, node);
            self.panel.note.clear();
        }
        self.panel.rows_changed();
    }

    /// Ticks or unticks the first keyword of this name, as a click on its row does.
    pub fn tick(&mut self, name: &str) {
        let lists = self.panel.lists.as_ref();
        let node = lists.and_then(|lists| {
            let named = |node: &&usize| lists.library.nodes[**node].text == name;
            lists.order.iter().find(named).copied()
        });
        if let Some(node) = node {
            self.toggle(node);
        }
    }

    /// Takes one of the values of the photos out, or out of what was ticked.
    pub(crate) fn untick(&mut self, value: &str) {
        if let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) {
            choice.untick(&lists.library, value);
            self.panel.note.clear();
        }
        self.panel.rows_changed();
    }

    /// "Cancel": the ticks are what the photos hold.
    pub(crate) fn reset_choice(&mut self) {
        if let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) {
            choice.reset(&lists.library);
        }
        self.panel.note.clear();
        self.panel.rows_changed();
        self.release_held();
    }

    /// FPT's search: the next match is opened, marked and brought into view.
    pub(crate) fn find_next(&mut self) {
        let Some(lists) = &self.panel.lists else { return };
        let wanted = self.panel.search.trim().to_lowercase();
        if wanted.is_empty() {
            return;
        }
        let order = &lists.order;
        let start = self
            .panel
            .cursor
            .and_then(|cursor| order.iter().position(|node| *node == cursor))
            .map_or(0, |at| at + 1);
        let found = (0..order.len())
            .map(|step| order[(start + step) % order.len()])
            .find(|node| choice::matches(&lists.library, *node, &wanted));
        if found.is_some() {
            self.panel.cursor = found;
            self.panel.reveal = found;
        }
    }

    /// "Change" and Ctrl-S: what is ticked is staged for the photos that it was ticked for. `false`
    /// when the worker did not take it: the ticks stay, with the reason.
    pub(crate) fn stage_choice(&mut self) -> bool {
        let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) else {
            return true;
        };
        if !choice.changed() || choice.photos.is_empty() {
            return true;
        }
        let actions = choice.actions(&lists.library);
        if actions.is_empty() {
            return true;
        }
        let used = choice
            .newly_ticked()
            .into_iter()
            .map(|node| choice::path_of(&lists.library, node))
            .collect();
        let cmd = Cmd::StageChoice {
            photos: choice.photos.clone(),
            field_id: choice.field.field_id.clone(),
            actions,
            fingerprint: choice.chooser.fingerprint.clone(),
        };
        match self.worker.send(cmd) {
            Ok(()) => {
                self.arranging.untouched = false;
                let photos = choice.photos.clone();
                let touched = choice.sent();
                let said = self.staging_said;
                self.panel.staging.push_back(Staging {
                    photos,
                    touched,
                    used,
                    said,
                });
                self.panel.note = "Staging…".to_string();
                self.panel.note_problem = false;
                true
            }
            Err(e) => {
                self.panel.note = format!("Not staged: {}", e.message);
                self.panel.note_problem = true;
                self.write_status = e.message;
                false
            }
        }
    }

    /// The choice was staged, or it was not: then its ticks come back, if its photos are still
    /// selected, with the reason. Only a persisted edit is shown as staged.
    fn choice_staged(&mut self, result: fasttagger_core::Result<StageReport>) {
        let Some(staging) = self.panel.staging.pop_front() else {
            return;
        };
        let here = staging.photos == self.shown;
        let refused = match &result {
            Err(e) => Some(e.message.clone()),
            // Nothing was staged for any photo.
            Ok(report) if report.staged.is_empty() => {
                report.not_staged.first().map(|(_, why)| why.message().to_string())
            }
            Ok(_) => None,
        };
        if let Some(why) = refused {
            let what = format!("Not staged for {}: {why}", photos(staging.photos.len()));
            if here {
                self.panel.note.clone_from(&what);
                self.panel.note_problem = true;
                self.take_back(staging.touched);
            }
            self.notice(About::Staging, what, true);
            // The lists may have changed, which is why it was refused.
            self.read_lists(None);
        } else if let Ok(report) = result {
            choice::remember(&mut self.look.used, staging.used);
            self.staging_went_through(staging.said);
            let staged: HashSet<&str> = report.staged.iter().map(|op| op.path.as_str()).collect();
            // The panel may show other photos by now; then the status line says it.
            let mut note = match staged.len() {
                0 => "The photos already hold this.".to_string(),
                n => format!("Staged for {}, not written yet.", photos(n)),
            };
            self.panel.note_problem = !report.not_staged.is_empty();
            if let Some((path, why)) = report.not_staged.first() {
                note.push_str(&format!(
                    " Not staged for {}. The first, {}: {}",
                    photos(report.not_staged.len()),
                    file_name(path),
                    why.message()
                ));
                let problem = note.clone();
                self.notice(About::Staging, problem, true);
            }
            if here {
                self.panel.note = note;
            } else {
                self.panel.note_problem = false;
                self.write_status = note;
            }
        }
        self.refresh_view();
    }

    /// Ticks that were refused: they are the user's again when the photos have been read.
    fn take_back(&mut self, touched: Touched) {
        let (Some(choice), Some(lists)) = (&self.panel.choice, &self.panel.lists) else {
            return;
        };
        // What the photos held before the change is in the view that is still shown.
        let Some(field) = self
            .panel_field()
            .filter(|field| field.field_id == choice.field.field_id)
        else {
            return;
        };
        let again = choice.taken_back(field.clone(), &lists.library, &touched);
        self.panel.choice = Some(again);
        self.panel.rows_changed();
    }

    /// Adds the chosen keyword list file to the settings as they are saved.
    fn add_list(&mut self, result: fasttagger_core::Result<Configured>) {
        let Some(file) = self.adding_list.take() else { return };
        let not_added = |why: &str| format!("The list was not added: {why}");
        let mut configured = match result {
            Ok(configured) => configured,
            Err(e) => return self.notice(About::Lists, not_added(&e.message), true),
        };
        let Some(path) = file.to_str().map(str::to_string) else {
            return self.notice(About::Lists, not_added("its name is not valid Unicode"), true);
        };
        let files = &mut configured.settings.keyword_files;
        match files.iter_mut().find(|known| known.path == path) {
            Some(known) => known.active = true,
            None => files.push(KeywordFileSetting { path, active: true }),
        }
        match self.save_configuration(configured, Saver::List) {
            Ok(()) => self.notice(About::Lists, "", false),
            Err(why) => self.notice(About::Lists, not_added(&why), true),
        }
    }

    /// Sends fields and settings to be saved, for who waits for the answer.
    pub(crate) fn save_configuration(&mut self, configured: Configured, saver: Saver) -> Result<(), String> {
        self.try_send(Cmd::SaveConfiguration(configured))?;
        self.saves.push_back(saver);
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------
    // Write

    /// Write Changed Metadata: the one action that changes photos.
    pub(crate) fn write(&mut self) {
        // Without what is ticked or typed, or changed in a table, the write would leave it out.
        if self.may_leave_table() && self.stage_edits() && self.send(Cmd::Write) {
            self.writing = true;
            self.write_status = "Writing…".to_string();
            self.results.clear();
            self.written.clear();
            if self.page == Page::Results {
                self.open_page(Page::Browse);
            }
        }
    }

    fn show_written(&mut self, result: fasttagger_core::Result<fasttagger_core::engine::WriteReport>) {
        self.writing = false;
        self.write_status = match &result {
            Ok(report) => write_summary(report),
            Err(e) => format!("Nothing was written: {}", e.message),
        };
        // The note under Change said what was staged. After a write that is no longer true.
        self.panel.note = self.write_status.clone();
        self.panel.note_problem = match &result {
            Ok(report) => {
                !report.not_started.is_empty()
                    || report.unrecorded.is_some()
                    || report.count(|o| !matches!(o, FileOutcome::Committed { .. } | FileOutcome::NoOp)) > 0
            }
            Err(_) => true,
        };
        if let Ok(report) = result {
            self.results = result_entries(&report.files, &report.not_started, false);
            self.results_of = "write";
            self.written = self
                .results
                .iter()
                .map(|entry| (entry.path.clone(), entry.ok))
                .collect();
        }
        if self.page == Page::Pending {
            self.list_pending();
        }
        // What the panel and the grid show now comes from the disk again.
        self.list_again();
        self.refresh_view();
        self.list_retained_again();
    }

    // ---------------------------------------------------------------------------------------------
    // Pages

    /// What was ticked or typed in the panel and what was typed in the Fast Tagger is staged. `false`
    /// when the worker did not take it: then it stays, with the reason.
    pub(crate) fn stage_edits(&mut self) -> bool {
        self.stage_panel() && self.stage_entry()
    }

    /// Ctrl-S: the same, as Change, which also takes out a value whose box was emptied.
    pub(crate) fn stage_asked(&mut self) -> bool {
        self.change_panel() && self.stage_entry()
    }

    /// Opens a page. What is ticked or typed is staged first: no page loses it. While it cannot be
    /// staged, or while changed cells of Inspect or Compare are not staged, the page does not change.
    pub(crate) fn open_page(&mut self, page: Page) {
        let possible = match page {
            Page::FastTagger => self.can_fast_tag(),
            Page::Inspect => self.can_inspect(),
            Page::Compare => self.can_compare(),
            Page::Commands => self.can_command(),
            _ => true,
        };
        if !possible || !self.may_leave_table() || !self.stage_edits() {
            return;
        }
        self.page = page;
        self.suggest.close();
        // A question that was not answered is not asked any more.
        self.retained.forget_question();
        self.close_fast_tagger();
        self.arranging.untouched &= matches!(page, Page::Browse | Page::Several | Page::Arrange);
        if self.close_table() {
            // What was held back meanwhile is shown.
            self.photos_free();
        }
        match page {
            Page::FastTagger => self.open_fast_tagger(),
            Page::Inspect | Page::Compare => self.open_table(page == Page::Compare),
            Page::Pending => {
                self.pending = PendingPage::default();
                self.list_pending();
            }
            Page::Results | Page::Recovery => {}
            Page::Settings => self.open_settings(),
            Page::Import => self.importing.open(),
            Page::Search => self.open_search(),
            Page::Metadata => self.open_metadata(),
            Page::Retained => self.open_retained(),
            Page::About => self.open_about(),
            Page::Several => self.open_several(),
            Page::Arrange => self.open_arrange(),
            Page::Commands => self.open_commands(),
            Page::Browse => {
                // Back at the photos: the panel shows what is staged now.
                self.refresh_view();
                self.focus_photos = true;
            }
        }
        self.slideshow_after_page(page);
    }

    /// Asks for the rows of the Pending Changes page.
    pub(crate) fn list_pending(&mut self) {
        if let Err(why) = self.try_send(Cmd::Pending) {
            self.pending.summary = why;
        }
    }

    /// Asks what a write of the pending changes would do.
    pub fn check_pending(&mut self) {
        match self.try_send(Cmd::CheckPending) {
            Ok(()) => self.pending.checking = true,
            Err(why) => {
                self.pending.plans.clear();
                self.pending.summary = format!("The changes could not be checked: {why}");
            }
        }
    }

    /// Sends a change of the pending changes. What the last check found does not hold after it.
    pub(crate) fn change_pending(&mut self, cmd: Cmd) {
        match self.try_send(cmd) {
            Ok(()) => {
                self.pending.plans.clear();
                self.pending.note.clear();
            }
            Err(why) => self.pending.note = why,
        }
    }

    /// The staged operations arrived (when the page opened, or after a change of them).
    fn pending_arrived(&mut self, result: fasttagger_core::Result<Vec<fasttagger_core::store::StagedOperation>>) {
        let photos = self.pending.arrived(result);
        // With few photos the page checks them by itself. With more, the user asks for the check: it
        // reads every one of them. Until the check answers, the rows that stayed the same show what
        // the last one found; without a check, nothing of it is shown as if it held now.
        if photos > 0 && photos <= crate::pages::CHECK_UNASKED && self.page == Page::Pending {
            self.check_pending();
        } else {
            self.pending.forget_check();
        }
    }

    fn pending_checked(&mut self, result: fasttagger_core::Result<fasttagger_core::engine::Review>) {
        self.pending.checking = false;
        match result {
            Ok(review) => {
                self.pending.summary = impact_summary(&review.impact, review.free_bytes);
                self.pending.plans = review.plans.into_iter().map(|plan| (plan.path.clone(), plan)).collect();
            }
            Err(e) => self.pending.summary = format!("The changes could not be checked: {}", e.message),
        }
    }

    /// The window is closed: what is ticked or typed, or changed in a table, is staged, never dropped.
    pub fn close(&mut self) {
        self.stage_edits();
        self.stage_table();
        // No slide is begun after this one.
        self.stop_export();
        self.look.save(&self.data_dir);
    }

    /// What every frame begins with.
    pub(crate) fn before_it_is_drawn(&mut self, ctx: &Context) {
        self.take_arrived();
        self.menu_bar_step();
        let focused = ctx.input(|input| input.focused);
        if focused && !std::mem::replace(&mut self.focused, focused) {
            // The user may have edited a list file meanwhile.
            self.look_at_lists = true;
        }
        self.focused = focused;
        self.look_at_lists();
        self.collect_keywords();
        if ctx.input(|input| input.viewport().close_requested()) {
            if self.may_leave_table() && self.may_lists_go() {
                self.close();
            } else {
                // Changed cells are staged or discarded first, as before the page is left, and changed
                // lists are asked about.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.before_it_is_drawn(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show_window(ui);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.close();
    }

    fn raw_input_hook(&mut self, _ctx: &Context, raw_input: &mut egui::RawInput) {
        self.release_after_drag(raw_input);
        self.menu_bar_input(raw_input);
    }
}

/// What is open, in a line: the folder, or as FPT shows several, the first one's name and how many
/// more, with all of them after it.
pub(crate) fn folders_label(folders: &[PathBuf]) -> String {
    let paths: Vec<String> = folders
        .iter()
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect();
    match paths.as_slice() {
        [first, _, ..] => format!("{}+{}: {}", file_name(first), paths.len() - 1, paths.join("; ")),
        _ => paths.concat(),
    }
}

/// The groups of these photos: the first photo and the name of each, if they are in groups at all. A
/// folder without photos has none.
pub(crate) fn headings(grouped: bool, entries: &[FileEntry]) -> Vec<(usize, String)> {
    if !grouped {
        return Vec::new();
    }
    let mut headings: Vec<(usize, String)> = Vec::new();
    let mut last = None;
    for (place, entry) in entries.iter().enumerate() {
        let folder = entry.path.parent();
        if last != Some(folder) {
            last = Some(folder);
            let name = folder.map(|folder| file_name(&folder.to_string_lossy()));
            headings.push((place, name.unwrap_or_default()));
        }
    }
    headings
}

/// How many photos are listed, and what is missing of them.
fn count_text(listing: &FolderListing) -> String {
    // What a search found is in no folder.
    if listing.folders.is_empty() {
        let mut text = match listing.entries.len() {
            0 => "No photos.".to_string(),
            n => photos(n),
        };
        match usize::try_from(listing.unreadable_entries).unwrap_or(usize::MAX) {
            0 => {}
            gone => text.push_str(&format!(
                " · {} of the search {} not there any more: update the index.",
                photos(gone),
                if gone == 1 { "is" } else { "are" },
            )),
        }
        return text;
    }
    let several = listing.folders.len() > 1;
    let mut text = match listing.entries.len() {
        0 if several => "No photos in these folders.".to_string(),
        0 => "No photos in this folder.".to_string(),
        n => photos(n),
    };
    if several && !listing.entries.is_empty() {
        text.push_str(&format!(" in {} folders", listing.folders.len()));
    }
    if let Some(first) = listing.unreadable.first() {
        let folder = first.path.as_deref().unwrap_or_default();
        let more = match listing.unreadable.len() {
            1 => String::new(),
            n => format!(" (and {} more)", n - 1),
        };
        text.push_str(&format!(" · cannot be read: {folder}{more}: {}", first.message));
    }
    text
}

/// What the grid shows of each photo besides its picture.
pub(crate) fn grid_photos(entries: &[FileEntry]) -> Vec<PhotoCell> {
    entries
        .iter()
        .map(|entry| PhotoCell {
            name: entry.name.clone(),
            browse_only: entry.browse_only.is_some(),
            sidecar: entry.sidecar_hint,
        })
        .collect()
}

/// What the panel says about the selection: which of its photos cannot be read or edited.
fn selection_note(view: &SelectionView) -> String {
    let mut parts = Vec::new();
    if let Some((_, refusal)) = view.read_only.first() {
        parts.push(if view.count == 1 {
            refusal.message.clone()
        } else {
            format!(
                "{} of the {} cannot be edited. The first: {}",
                view.read_only.len(),
                photos(view.count),
                refusal.message
            )
        });
    }
    if let Some((path, why)) = view.unreadable.first() {
        parts.push(format!(
            "{} could not be read. {}: {why}",
            photos(view.unreadable.len()),
            file_name(path)
        ));
    }
    parts.join(" ")
}
