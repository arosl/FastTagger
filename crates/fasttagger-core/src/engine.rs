//! The functions the GUI calls (SPEC.md §1.5): the composition of store, backend and planner,
//! with no window in sight. The commands and the MCP server call the same functions, and a second
//! FastTagger process may run them on the same store and photos at the same time.
//!
//! Staging and writing are two different calls. [`Engine::stage`] persists intent and never
//! opens a photo for writing; only [`Engine::write`] changes photos, one transaction per file.

use crate::commit::{
    self, BackendDiagnostics, CommitContext, FileOutcome, FolderAnswers, Inventory, MetadataBackend, Recovered,
    Removal, Resolution, Retained, Step,
};
use crate::facts;
use crate::files::{self, FileOperation, FilesReport, RecoveredMove};
use crate::fsops;
use crate::keywords::{self, Library};
use crate::model::{
    Conflict, ConflictCode, EditAction, Error, ErrorKind, FieldValue, FileIdentity, MetadataValue, NOTES, Reason,
    Refusal, RefusalCode, Result, new_id, now_ms,
};
use crate::multitag;
use crate::native::NativeBackend;
use crate::plan::{self, BatchImpact, FieldDefinition, Plan, PlanState, TagKind};
use crate::search::{self, CsvReport, Explored, Index, IndexStatus, Search, SearchResult, UpdateRequest};
use crate::sort::{self, Arrangement, Moment};
use crate::store::{BackupRecord, StagedBy, StagedOperation, Store, TxState};
use crate::suggest::{self, Suggestions};
use crate::synth;
use crate::table::{CellEdit, CellEntry, CellOutcome, ComparedTag, Comparison, FieldTable, TableCell, TableField};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A failure-injection callback (see [`commit::Step`]). Only tests set one.
pub type Fault = Box<dyn Fn(Step) -> Result<()> + Send + Sync>;

pub struct Engine {
    store: Store,
    backend: Box<dyn MetadataBackend>,
    data_dir: PathBuf,
    fields: Vec<FieldDefinition>,
    settings: Settings,
    /// What the store held of them when they were read or saved here last.
    revision: ConfigurationRevision,
    fault: Option<Fault>,
    /// What was read of photos, kept while each photo is the file it was (browsing only).
    views: RefCell<HashMap<String, Arc<DiskView>>>,
    /// The same for what the grid shows and sorts by: the value of each field.
    heads: RefCell<HashMap<String, Head>>,
    library: RefCell<LibraryCache>,
    /// Keyword files whose activity the user switched for this run only (FPT: "for the
    /// duration of this tagging session"): path → active.
    session_files: RefCell<HashMap<String, bool>>,
    /// What the folder check said about the folders that were written to or reviewed.
    folders: FolderAnswers,
    /// Held through the backend's preparation of a file ([`CommitContext::preparing`]).
    preparing: Mutex<()>,
    /// The search index, opened when it is first needed (it is a database of its own).
    index: RefCell<Option<Index>>,
    home_trash: Option<PathBuf>,
    /// Who stages with this engine.
    staged_by: StagedBy,
    /// The settings file next to the program, for portable use ([`crate::portable`]): every save of the
    /// fields and settings goes into it too.
    settings_file: Option<PathBuf>,
}

/// A search that the user saved under a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub search: Search,
}

/// The searches that are kept between sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptSearches {
    /// What was searched for, the latest first.
    pub recent: Vec<Search>,
    /// In the order of their names.
    pub saved: Vec<SavedSearch>,
}

/// How many searches "recent" keeps (FPT: up to 100).
const RECENT_SEARCHES: usize = 100;
/// The setting of the store that the kept searches are in. It is not part of the settings that
/// the Settings page edits: a search is saved and forgotten by itself.
const KEPT_SEARCHES: &str = "searches";

/// What the store held of the fields and the settings at the time that they were read: the
/// stored values themselves, `None` where nothing was saved yet. Another FastTagger that saves
/// either one makes the revision differ. A caller that lets the user edit a copy keeps the
/// revision of that copy, to tell that the copy is out of date (SPEC.md §1.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigurationRevision {
    fields: Option<serde_json::Value>,
    settings: Option<serde_json::Value>,
}

impl ConfigurationRevision {
    fn expected(&self) -> [(&'static str, Option<serde_json::Value>); 2] {
        [("fields", self.fields.clone()), ("settings", self.settings.clone())]
    }
}

/// The fields and settings in use, with the revision that they were read at. A caller edits a
/// copy and gives it back to [`Engine::save_configured`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configured {
    pub fields: Vec<FieldDefinition>,
    pub settings: Settings,
    pub revision: ConfigurationRevision,
}

/// The fields and settings as saved in the store (the defaults of a new installation where
/// none were saved), with the revision they were read at. Saved settings win over the defaults
/// (SPEC.md §3.10: "Imported field definitions replace the new-install defaults").
fn read_configuration(store: &Store) -> Result<(Vec<FieldDefinition>, Settings, ConfigurationRevision)> {
    let saved = |key: &str| store.setting(key).map(|found| found.map(|(value, _)| value));
    let unreadable = |key: &str, e: serde_json::Error| {
        Error::new(ErrorKind::Store, format!("the saved setting {key} is not usable: {e}"))
    };
    let (saved_fields, saved_settings) = (saved("fields")?, saved("settings")?);
    let revision = ConfigurationRevision {
        fields: saved_fields.clone(),
        settings: saved_settings.clone(),
    };
    let fields = match saved_fields {
        Some(value) => serde_json::from_value(value).map_err(|e| unreadable("fields", e))?,
        None => plan::default_fields(),
    };
    let settings = match saved_settings {
        Some(value) => {
            let chosen = value.get(KEEP_ORIGINALS_CHOSEN).is_some();
            let mut settings: Settings = serde_json::from_value(value).map_err(|e| unreadable("settings", e))?;
            // Saved with the old default (SPEC.md §8.8): off, until the settings are saved again.
            settings.keep_originals &= chosen;
            settings
        }
        None => Settings::default(),
    };
    Ok((fields, settings, revision))
}

/// One keyword list file of the settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordFileSetting {
    pub path: String,
    /// An inactive file stays in the list and is not read.
    pub active: bool,
}

/// What the user configures besides the fields (SPEC.md §8.4 "settings (FastTagger's own versioned
/// schema)"). Changing any of it never changes an edit that is already staged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub keyword_files: Vec<KeywordFileSetting>,
    /// Short word → what it expands to.
    pub abbreviations: Vec<(String, String)>,
    pub use_abbreviations: bool,
    /// Keywords that were used before are suggested while one is typed.
    #[serde(default = "yes")]
    pub use_suggestions: bool,
    /// The three boxes of the keyword chooser.
    pub chooser: keywords::Options,
    /// The folders whose photos the search index holds, with their subfolders (FPT's
    /// "Repositories").
    #[serde(default)]
    pub repositories: Vec<String>,
    /// How the slideshow shows the selected photos and their captions (FPT's "Program Settings /
    /// Slideshow").
    #[serde(default)]
    pub slideshow: SlideshowSettings,
    /// A write keeps its copy of each original that it replaced (SPEC.md §8.8), off by default. Off:
    /// the copy of a committed write is removed once the new photo is on the disk. Every write makes
    /// and verifies its copy all the same. Saved settings without [`KEEP_ORIGINALS_CHOSEN`] are of a
    /// version with the old default, and read as off.
    #[serde(default)]
    pub keep_originals: bool,
}

/// Where the caption of a slide is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionPlace {
    Above,
    #[default]
    Below,
    Left,
    Right,
}

/// The slideshow (FPT's "Program Settings / Slideshow", SPEC.md §3.2). The defaults are the
/// values of a new installation of FPT 4.3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlideshowSettings {
    /// The fields whose values are the caption, one line each, in the order of the fields. A field
    /// that is not there any more is left out.
    pub caption_fields: Vec<String>,
    /// How much of the screen the caption has, in per cent of its height (above or below) or of its
    /// width (left or right).
    pub caption_share: u8,
    pub caption_place: CaptionPlace,
    /// The caption is drawn over the photo, not beside it.
    pub overlay: bool,
    /// The size of the caption's letters, in points.
    pub font_size: u8,
    /// How long a slide is shown while the slideshow plays, in seconds.
    pub seconds: u16,
    /// The slideshow plays from its start; otherwise it waits on the first slide.
    pub auto_start: bool,
    /// A bar of buttons at the bottom of the slideshow.
    pub controls: bool,
}

/// The least and the largest values of the numbers of [`SlideshowSettings`]. The caption's share goes
/// to 90 %, the largest that FPT 4.3's list offers.
pub const CAPTION_SHARE: (u8, u8) = (5, 90);
pub const CAPTION_FONT: (u8, u8) = (8, 96);
pub const SLIDE_SECONDS: (u16, u16) = (1, 3600);

impl Default for SlideshowSettings {
    /// The values of a new installation of FPT 4.3, but for the caption: FPT's
    /// `Caption` is no tag and shows nothing, FastTagger's is its Caption field.
    fn default() -> SlideshowSettings {
        SlideshowSettings {
            caption_fields: vec!["caption".to_string()],
            caption_share: 30,
            caption_place: CaptionPlace::Below,
            overlay: false,
            font_size: 14,
            seconds: 4,
            auto_start: false,
            controls: true,
        }
    }
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            keyword_files: Vec::new(),
            abbreviations: Vec::new(),
            use_abbreviations: false,
            // As in a new FPT, where "Use Suggestions" is on.
            use_suggestions: true,
            chooser: keywords::Options::default(),
            repositories: Vec::new(),
            slideshow: SlideshowSettings::default(),
            keep_originals: false,
        }
    }
}

/// The key that the saved settings hold next to their own values since "Keep a copy of each original
/// after a write" is off by default (SPEC.md §8.8). Saved settings without it are of an earlier version,
/// which saved the setting with its old default, on, whether the user chose it or not: they read as
/// off. Every save writes the key, so a user who turns the setting on again keeps it on.
pub const KEEP_ORIGINALS_CHOSEN: &str = "keep_originals_chosen";

/// The settings as the store keeps them: their values, and [`KEEP_ORIGINALS_CHOSEN`].
fn saved_settings(settings: &Settings) -> Result<serde_json::Value> {
    let mut value =
        serde_json::to_value(settings).map_err(|e| Error::internal(format!("the settings cannot be saved: {e}")))?;
    match value.as_object_mut() {
        Some(object) => {
            object.insert(KEEP_ORIGINALS_CHOSEN.to_string(), serde_json::Value::Bool(true));
            Ok(value)
        }
        None => Err(Error::internal("the settings cannot be saved: they are no object")),
    }
}

/// Why the latest write of a photo cannot be restored when its copy of the original is gone
/// ([`Engine::no_copy_of_last_write`]).
pub const NO_COPY_OF_LAST_WRITE: &str =
    "No copy of this photo as it was before its last write is kept, so that write cannot be restored.";

/// The setting that names the file of the MultiTagger's lists.
const MULTI_LISTS: &str = "multitagger_lists";

/// The largest keyword list file that is read.
pub(crate) const LARGEST_LIST: u64 = 32 * 1024 * 1024;

/// Reads one keyword list file, in the settings or not: its lines, and what is wrong with them.
pub fn read_keyword_file(path: &Path) -> Result<keywords::KeywordFile> {
    let failed = |e: std::io::Error| Error::io("This file cannot be read", path, &e);
    let found = std::fs::metadata(path).map_err(failed)?;
    if !found.is_file() || found.len() > LARGEST_LIST {
        return Err(Error::invalid("This is not a keyword list file of a usable size").at(path));
    }
    let bytes = std::fs::read(path).map_err(failed)?;
    Ok(keywords::parse(&path.to_string_lossy(), &bytes))
}

/// Why fields and settings cannot be saved as they are, or `Ok`. A field whose tags FastTagger
/// cannot write is no reason: it is saved and stays read-only (SPEC.md §3.10, §5.3).
pub fn check_configuration(fields: &[FieldDefinition], settings: &Settings) -> Result<()> {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    for (row, field) in fields.iter().enumerate() {
        let label = field.label.trim();
        if label.is_empty() || field.id.trim().is_empty() {
            return Err(Error::invalid(format!("Field {} has no label.", row + 1)));
        }
        if fields[..row].iter().any(|other| same(&other.label, label)) {
            return Err(Error::invalid(format!("Two fields have the label {label}.")));
        }
        if fields[..row].iter().any(|other| other.id == field.id) {
            return Err(Error::invalid(format!("Two fields have the ID {}.", field.id)));
        }
        let Some(flat) = &field.flat_field else { continue };
        if *flat == field.id {
            return Err(Error::invalid(format!(
                "The field {label} names itself as its flat list field."
            )));
        }
        let Some(target) = fields.iter().find(|other| other.id == *flat) else {
            return Err(Error::invalid(format!(
                "The field {label} names \"{flat}\" as its flat list field, and there is no such field."
            )));
        };
        // Only where the tags are known can their kind be judged; an unknown tag keeps its field
        // read-only anyway.
        let not_a_list = |field: &FieldDefinition| field.writable().is_ok() && field.kind() != TagKind::List;
        if let Some(text_field) = [field, target].into_iter().find(|field| not_a_list(field)) {
            return Err(Error::invalid(format!(
                "The field {label} cannot give keywords to {}: the field {} does not hold a list.",
                target.label.trim(),
                text_field.label.trim()
            )));
        }
    }
    for (row, (short, long)) in settings.abbreviations.iter().enumerate() {
        if short.is_empty() || short.chars().any(char::is_whitespace) {
            return Err(Error::invalid(format!(
                "Abbreviation {} must be one word without spaces.",
                row + 1
            )));
        }
        if long.is_empty() {
            return Err(Error::invalid(format!("The abbreviation {short} expands to nothing.")));
        }
        if settings.abbreviations[..row].iter().any(|(other, _)| other == short) {
            return Err(Error::invalid(format!("The abbreviation {short} is there twice.")));
        }
    }
    for (row, file) in settings.keyword_files.iter().enumerate() {
        if file.path.trim().is_empty() {
            return Err(Error::invalid(format!("Keyword list {} names no file.", row + 1)));
        }
        if settings.keyword_files[..row]
            .iter()
            .any(|other| other.path == file.path)
        {
            return Err(Error::invalid(format!(
                "The keyword list file {} is there twice.",
                file.path
            )));
        }
    }
    for (row, folder) in settings.repositories.iter().enumerate() {
        if !Path::new(folder).is_absolute() {
            return Err(Error::invalid(format!(
                "Search folder {} names no folder of this computer.",
                row + 1
            )));
        }
        if settings.repositories[..row].iter().any(|other| other == folder) {
            return Err(Error::invalid(format!("The search folder {folder} is there twice.")));
        }
    }
    let show = &settings.slideshow;
    let within = |value: u16, (least, most): (u16, u16), what: &str| {
        if (least..=most).contains(&value) {
            Ok(())
        } else {
            Err(Error::invalid(format!(
                "The slideshow's {what} must be from {least} to {most}."
            )))
        }
    };
    let wide = |(least, most): (u8, u8)| (u16::from(least), u16::from(most));
    within(
        u16::from(show.caption_share),
        wide(CAPTION_SHARE),
        "caption size in per cent",
    )?;
    within(u16::from(show.font_size), wide(CAPTION_FONT), "caption font size")?;
    within(show.seconds, SLIDE_SECONDS, "time per slide in seconds")?;
    Ok(())
}

/// Whether the keyword lists can be chosen from (SPEC.md §7.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum LibraryState {
    Valid,
    /// A file could not be read now. The lists are the last good ones, for display only.
    Stale(String),
    /// No list could ever be read.
    Invalid(String),
}

/// The keyword lists as they are now.
#[derive(Debug, Clone, Serialize)]
pub struct LibraryView {
    #[serde(serialize_with = "shared")]
    pub library: Arc<Library>,
    pub state: LibraryState,
}

fn shared<T: Serialize, S: serde::Serializer>(value: &Arc<T>, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    value.as_ref().serialize(serializer)
}

#[derive(Default)]
struct LibraryCache {
    /// Path, size and modification time of each active file when the library was built.
    revisions: Vec<(String, u64, i128)>,
    library: Option<Arc<Library>>,
}

/// Which file was read, and the value of each field in it with the date it was taken.
type Head = (FileIdentity, Arc<(Vec<FieldValue>, Option<Moment>)>);

/// What the grid shows and sorts a photo by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortValues {
    /// The value of each field, in the order of the fields, with what is staged.
    pub fields: Vec<FieldValue>,
    /// When it was taken, as the file says ([`sort::date_taken`]); what is staged does not count.
    pub taken: Option<Moment>,
    /// When the file was changed last, in nanoseconds since 1970.
    pub changed: i64,
}

/// What a photo holds on disk, as far as the panel needs it.
struct DiskView {
    path: String,
    identity: FileIdentity,
    /// The value of each field, and why the field cannot be edited in this photo, if so; in the
    /// order of the fields.
    fields: Vec<(FieldValue, Option<Refusal>)>,
    /// When it was taken.
    taken: Option<Moment>,
    /// Why the photo cannot be edited, sidecars aside (they are looked for every time).
    read_only: Option<Refusal>,
    /// What else it says of itself, for the Information box.
    about: facts::About,
}

/// The sidecar files of the folders of many photos. Each folder is looked up once.
#[derive(Default)]
struct Sidecars(HashMap<PathBuf, Vec<String>>);

impl Sidecars {
    fn has(&mut self, photo: &Path) -> bool {
        let (Some(folder), Some(name)) = (photo.parent(), photo.file_name()) else {
            return false;
        };
        let found = self.0.entry(folder.to_path_buf()).or_insert_with(|| {
            std::fs::read_dir(folder)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                        .filter(|name| name.ends_with(".xmp"))
                        .collect()
                })
                .unwrap_or_default()
        });
        crate::thumbs::sidecar_names(&name.to_string_lossy())
            .iter()
            .any(|candidate| found.contains(candidate))
    }
}

/// Why a table does not edit a value.
fn not_shown(what: &str) -> String {
    format!("This value cannot be shown, so it is not edited here: {what}.")
}

/// The actions of one photo of those that are staged together: its place among them, and what the
/// tags of the field hold in it (its staged edits included), or why nothing is staged for it.
type ActionsOf<'a> = &'a dyn Fn(usize, &[FieldValue]) -> std::result::Result<Vec<EditAction>, Reason>;

/// One field of a selection of photos, for "Metadata for Selected" (SPEC.md §3.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectionField {
    pub field_id: String,
    pub label: String,
    /// The tags as the settings name them.
    pub tags: Vec<String>,
    pub kind: TagKind,
    pub multiline: bool,
    /// The field takes paths; its keywords also go to its flat field.
    pub hierarchical: bool,
    /// The field holds keywords and nothing else, so keywords are suggested while one is typed.
    pub keywords: bool,
    /// It holds hierarchical keywords, so paths are suggested too.
    pub paths: bool,
    /// What the files hold: their common value, or `***multiple_values***` when they differ.
    pub text: String,
    /// When edits are staged: what the files will hold, shown the same way.
    pub staged_text: Option<String>,
    /// The values differ (after staged edits). A display state, never a value.
    pub mixed: bool,
    /// The list items that every selected photo holds (after staged edits), for the chooser.
    pub common: Vec<String>,
    /// The list items that any selected photo holds (after staged edits), for the MultiTagger.
    pub held: Vec<String>,
    /// Why the field cannot be edited in any of the photos (an unverified mapping), if so.
    pub read_only: Option<Refusal>,
}

/// "Metadata for Selected" for one or more photos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectionView {
    /// The photos that were read.
    pub count: usize,
    pub fields: Vec<SelectionField>,
    /// The selected photos that cannot be edited, with the reason.
    pub read_only: Vec<(String, Refusal)>,
    /// The selected photos that could not be read, with the reason.
    pub unreadable: Vec<(String, Reason)>,
    /// The folder notes of the selected photos ([`PhotoView::folder_note`]), each once.
    pub folder_notes: Vec<String>,
}

/// One line of "View All Metadata": what is in the file, without staged edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetadataRow {
    pub group: String,
    pub tag: String,
    /// As it is stored.
    pub value: String,
    /// What the value means, where the standard gives it a meaning ([`crate::meanings`]): for the
    /// page only, never compared or written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meaning: Option<String>,
}

/// One field of one photo, for the Metadata panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldView {
    pub field_id: String,
    pub label: String,
    pub value: FieldValue,
    /// The value on disk, as the entry box shows it.
    pub text: String,
    /// When edits of this field are staged: the value the photo will have once they are written.
    /// The photo itself still holds `text`.
    pub staged_text: Option<String>,
    /// The value after the staged edits (the value on disk when nothing is staged).
    pub projected: FieldValue,
    /// Why the field cannot be edited (an unverified mapping), if so.
    pub read_only: Option<Refusal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhotoView {
    pub path: String,
    pub fields: Vec<FieldView>,
    /// Why nothing of this photo can be edited, if so.
    pub read_only: Option<Refusal>,
    /// What the last check of the photo's folder found that the user is to know although the photo
    /// is written: that a missing photo is not put back there ([`FolderAnswers::note`]).
    pub folder_note: Option<String>,
}

impl PhotoView {
    /// The field with this ID, if the panel has it.
    pub fn field(&self, id: &str) -> Option<&FieldView> {
        self.fields.iter().find(|field| field.field_id == id)
    }

    /// The value on disk of the field with this ID, as the entry box shows it; empty when the
    /// panel has no such field.
    pub fn text(&self, id: &str) -> String {
        self.field(id).map(|field| field.text.clone()).unwrap_or_default()
    }
}

/// What the user asked to stage: one field's entry, for the selected photos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRequest {
    pub files: Vec<PathBuf>,
    pub field_id: String,
    /// The entry as typed: a value, `+++value` or `---value`.
    pub text: String,
}

/// How staged turns show a photo before they are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StagedTurn {
    pub path: String,
    /// Quarter turns clockwise, 1 to 3, of the picture as the photo on disk shows it.
    pub quarters: u8,
    /// The version of the photo that the turns were staged on: its size and its modification time.
    pub size: u64,
    pub mtime_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StageReport {
    /// The operations that are now persisted. Only these may be shown as staged.
    pub staged: Vec<StagedOperation>,
    /// Photos whose value the action would not change.
    pub unchanged: Vec<String>,
    /// Photos for which nothing was staged, with the reason.
    pub not_staged: Vec<(String, Reason)>,
}

/// The answer to [`Engine::discard`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiscardReport {
    /// The number of operations that were staged and are not any more.
    pub discarded: usize,
    /// Photos whose operations stay as they are, with the reason.
    pub not_discarded: Vec<(String, Reason)>,
}

/// The review before a write (SPEC.md §5.7 "BatchImpact", §8.8 space estimate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Review {
    pub plans: Vec<Plan>,
    pub impact: BatchImpact,
    /// The free space of the file system with the least room among the folders involved.
    pub free_bytes: Option<u64>,
    /// Retained originals are full copies: FastTagger does not rely on copy-on-write cloning.
    pub clone_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteReport {
    pub batch_id: String,
    pub files: Vec<(String, FileOutcome)>,
    /// Photos (paths) that were not started because the write was cancelled. Nothing is rolled
    /// back.
    pub not_started: Vec<String>,
    /// Why the store could not take the batch's result at its end. The outcomes above stand all the
    /// same: each photo's transaction has a record of its own, and it is what recovery goes by.
    pub unrecorded: Option<Error>,
}

impl WriteReport {
    pub fn count(&self, matches: impl Fn(&FileOutcome) -> bool) -> usize {
        self.files.iter().filter(|(_, outcome)| matches(outcome)).count()
    }
}

/// The space that writing everything pending may need (SPEC.md §8.8), from file sizes alone:
/// a retained original for every photo with pending edits, one prepared file, and a margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SpaceEstimate {
    pub files: usize,
    pub needed_bytes: u64,
    /// The least free space among the folders involved; `None` when it cannot be read.
    pub free_bytes: Option<u64>,
    /// Retained originals are full copies: FastTagger does not rely on copy-on-write cloning.
    pub clone_available: bool,
}

impl SpaceEstimate {
    /// `false` when the folders involved are known to have less room than the estimate.
    pub fn enough(&self) -> bool {
        self.free_bytes.is_none_or(|free| free >= self.needed_bytes)
    }
}

/// A transaction that waits for the user's decision, for the Recovery view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryItem {
    pub transaction_id: String,
    pub path: String,
    /// `write` or `restore`.
    pub kind: String,
    pub state: TxState,
    pub detail: String,
    /// The photo is missing and its retained copy is intact: it can be put back.
    pub can_put_back: bool,
}

/// The last write batch that still has originals to restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestorableBatch {
    pub batch_id: String,
    pub created_ms: i64,
    /// The photos of the batch whose original is retained and not restored.
    pub files: usize,
    pub bytes: u64,
}

/// What is retained in one folder by the records alone, without a look at the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetainedFolder {
    pub folder: String,
    pub batches: usize,
    pub photos: usize,
    pub copies: usize,
    pub bytes: u64,
    /// The folder is there now. It may be on a disk that is not connected.
    pub there: bool,
}

/// The result of a removal of retained originals. Every copy is removed or kept on its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RemovalReport {
    pub removed: usize,
    /// The bytes that are free again.
    pub bytes: u64,
    /// The photos (paths) whose retained original was kept, with the reason.
    pub kept: Vec<(String, Reason)>,
    /// Copies that were not started because the removal was cancelled. They are retained as before.
    pub not_started: usize,
}

/// The result of a restore. Every photo has its own transaction; nothing is promised for the
/// batch as a whole (SPEC.md §9.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestoreReport {
    /// The batch of the restore transactions themselves.
    pub batch_id: String,
    pub files: Vec<(String, FileOutcome)>,
    /// Photos (paths) that were not started because the restore was cancelled.
    pub not_started: Vec<String>,
    /// The same as [`WriteReport::unrecorded`].
    pub unrecorded: Option<Error>,
}

impl RestoreReport {
    fn count(&self, matches: impl Fn(&FileOutcome) -> bool) -> usize {
        self.files.iter().filter(|(_, outcome)| matches(outcome)).count()
    }

    /// The photo holds its retained original again, byte for byte.
    pub fn restored(&self) -> usize {
        self.count(|o| matches!(o, FileOutcome::Committed { .. }))
    }

    /// The photo already was its retained original.
    pub fn skipped(&self) -> usize {
        self.count(|o| matches!(o, FileOutcome::NoOp))
    }

    /// The photo is not what the write left there (or is gone): it was not replaced.
    pub fn conflicted(&self) -> usize {
        self.count(|o| matches!(o, FileOutcome::Conflict(_)))
    }

    pub fn failed(&self) -> usize {
        self.count(|o| {
            matches!(
                o,
                FileOutcome::Refused(_) | FileOutcome::Failed(_) | FileOutcome::NeedsRecovery { .. }
            )
        })
    }
}

impl Engine {
    /// Opens the store in `data_dir`, with the product's metadata backend (SPEC.md §10.1: there
    /// is no other one to switch to).
    pub fn open(data_dir: &Path) -> Result<Engine> {
        Engine::with_backend(data_dir, Box::new(NativeBackend))
    }

    /// The same with another backend: the tests' oracle, or one that a test breaks on purpose.
    pub fn with_backend(data_dir: &Path, backend: Box<dyn MetadataBackend>) -> Result<Engine> {
        let store = Store::open(data_dir)?;
        let (fields, settings, revision) = read_configuration(&store)?;
        Ok(Engine {
            store,
            backend,
            data_dir: data_dir.to_path_buf(),
            fields,
            settings,
            revision,
            fault: None,
            views: RefCell::new(HashMap::new()),
            heads: RefCell::new(HashMap::new()),
            library: RefCell::new(LibraryCache::default()),
            session_files: RefCell::new(HashMap::new()),
            folders: FolderAnswers::default(),
            preparing: Mutex::new(()),
            index: RefCell::new(None),
            home_trash: None,
            staged_by: StagedBy::Window,
            settings_file: None,
        })
    }

    /// Keeps the fields and settings in this settings file next to the program too from now on, or in
    /// the store only (`None`). Every save writes the file first: when it cannot be written, nothing is
    /// saved ([`crate::portable`]).
    pub fn keep_settings_in(&mut self, file: Option<PathBuf>) {
        self.settings_file = file;
    }

    /// The settings file next to the program that the settings are kept in, if they are.
    pub fn settings_file(&self) -> Option<&Path> {
        self.settings_file.as_deref()
    }

    /// Writes these fields and settings into the settings file next to the program, if there is one.
    fn write_settings_file(&self, fields: &[FieldDefinition], settings: &Settings) -> Result<()> {
        match &self.settings_file {
            Some(file) => crate::portable::write(file, fields, settings),
            None => Ok(()),
        }
    }

    /// The store refused what the settings file already holds: the file gets what the store holds again,
    /// which another FastTagger may have saved since this one read it. Says what is wrong when it cannot.
    fn settings_file_back(&self, refused: Error) -> Error {
        let written = match read_configuration(&self.store) {
            Ok((fields, settings, _)) => self.write_settings_file(&fields, &settings),
            Err(_) => self.write_settings_file(&self.fields, &self.settings),
        };
        match written {
            Ok(()) => refused,
            Err(e) => Error::new(
                refused.kind,
                format!(
                    "{} {} It holds the settings that were not saved, and FastTagger reads them at its next start.",
                    refused.message, e.message
                ),
            ),
        }
    }

    /// Says who stages with this engine from now on (the window, unless another way is named).
    pub fn set_staged_by(&mut self, by: StagedBy) {
        self.staged_by = by;
    }

    /// What a person staged in the window, no other way takes back: an agent that means its own
    /// changes deletes none of a person's work.
    fn may_take_back(&self, operation: &StagedOperation) -> std::result::Result<(), Refusal> {
        if self.staged_by != StagedBy::Window && operation.staged_by == StagedBy::Window {
            return Err(Refusal::new(
                RefusalCode::StagedInWindow,
                "This pending change was staged in the window, where a person corrects or deletes it.",
            ));
        }
        Ok(())
    }

    /// The keyword list files as they are used now: the saved list, with the activity that
    /// the user switched for this run.
    pub fn keyword_files(&self) -> Vec<KeywordFileSetting> {
        let session = self.session_files.borrow();
        self.settings
            .keyword_files
            .iter()
            .map(|file| KeywordFileSetting {
                path: file.path.clone(),
                active: session.get(&file.path).copied().unwrap_or(file.active),
            })
            .collect()
    }

    /// Switches a keyword list file off or on for this run. The saved settings stay.
    pub fn set_keyword_file_active(&self, path: &str, active: bool) {
        self.session_files.borrow_mut().insert(path.to_string(), active);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn backend(&self) -> &dyn MetadataBackend {
        self.backend.as_ref()
    }

    pub fn fields(&self) -> &[FieldDefinition] {
        &self.fields
    }

    /// Uses these fields for this run, without saving them (see [`Engine::save_configuration`]).
    pub fn set_fields(&mut self, fields: Vec<FieldDefinition>) {
        self.fields = fields;
        self.forget_values();
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The revision of the fields and settings in use (see [`ConfigurationRevision`]).
    pub fn configuration_revision(&self) -> &ConfigurationRevision {
        &self.revision
    }

    /// The fields and settings in use, to be looked at or edited.
    pub fn configured(&self) -> Configured {
        Configured {
            fields: self.fields.clone(),
            settings: self.settings.clone(),
            revision: self.revision.clone(),
        }
    }

    /// Saves an edited copy of what [`Engine::configured`] gave, as [`Engine::save_configuration`]
    /// does. The engine may have read newer fields and settings since it gave the copy
    /// ([`Engine::refresh_configuration`]): the copy's own revision says whether it is out of date,
    /// and then nothing is saved and the answer is [`ErrorKind::Conflict`].
    pub fn save_configured(&mut self, edited: Configured, provenance: &str) -> Result<()> {
        let out_of_date = || {
            Error::new(
                ErrorKind::Conflict,
                "Another FastTagger saved fields or settings after these were read. Nothing was saved.",
            )
        };
        if edited.revision != self.revision {
            return Err(out_of_date());
        }
        match self.save_configuration(edited.fields, edited.settings, provenance) {
            Err(e) if e.kind == ErrorKind::Conflict => Err(out_of_date()),
            result => result,
        }
    }

    /// Reads the fields and settings again when another FastTagger saved them since they were
    /// read here, and uses the new ones from now on. Says whether it did. What is unusable in
    /// the store is an error and leaves the ones in use as they are. What was staged stays: an
    /// edit of a field whose tags changed is reviewed before it is written (SPEC.md §5.6). The
    /// keyword list files that the user switched for this run keep their switch.
    pub fn refresh_configuration(&mut self) -> Result<bool> {
        let (fields, settings, revision) = read_configuration(&self.store)?;
        if revision == self.revision {
            return Ok(false);
        }
        self.fields = fields;
        self.settings = settings;
        self.revision = revision;
        self.forget_values();
        *self.library.borrow_mut() = LibraryCache::default();
        Ok(true)
    }

    /// Saves the fields and the settings, all or nothing, and uses them from now on. When
    /// another FastTagger saved either since they were read here, nothing is saved and the
    /// answer is [`ErrorKind::Conflict`]. Edits that
    /// are already staged are not changed: an edit of a field whose tags changed needs a review
    /// before it is written (SPEC.md §5.6).
    pub fn save_configuration(
        &mut self,
        fields: Vec<FieldDefinition>,
        settings: Settings,
        provenance: &str,
    ) -> Result<()> {
        check_configuration(&fields, &settings)?;
        let as_json = |what: &str, value: serde_json::Result<serde_json::Value>| {
            value.map_err(|e| Error::internal(format!("the {what} cannot be saved: {e}")))
        };
        let revision = ConfigurationRevision {
            fields: Some(as_json("fields", serde_json::to_value(&fields))?),
            settings: Some(saved_settings(&settings)?),
        };
        // The file next to the program first: what it cannot hold is not saved anywhere.
        self.write_settings_file(&fields, &settings)?;
        self.store
            .set_settings(
                &self.revision.expected(),
                &[
                    ("fields", revision.fields.clone().unwrap_or_default()),
                    ("settings", revision.settings.clone().unwrap_or_default()),
                ],
                provenance,
            )
            .map_err(|e| self.settings_file_back(e))?;
        self.fields = fields;
        self.settings = settings;
        self.revision = revision;
        self.forget_values();
        self.session_files.borrow_mut().clear();
        *self.library.borrow_mut() = LibraryCache::default();
        Ok(())
    }

    /// Saves what an import produced, together with its report, all or nothing (SPEC.md §3.10
    /// "Applying is transactional"). The origin is recorded only for what the import changed:
    /// fields or settings that it left as they were keep theirs.
    pub fn save_import(
        &mut self,
        fields: Vec<FieldDefinition>,
        settings: Settings,
        report: serde_json::Value,
        provenance: &str,
    ) -> Result<()> {
        check_configuration(&fields, &settings)?;
        let as_json = |what: &str, value: serde_json::Result<serde_json::Value>| {
            value.map_err(|e| Error::internal(format!("the {what} cannot be saved: {e}")))
        };
        let mut values = vec![("import_report", report)];
        let mut revision = self.revision.clone();
        if fields != self.fields {
            let value = as_json("fields", serde_json::to_value(&fields))?;
            revision.fields = Some(value.clone());
            values.push(("fields", value));
        }
        if settings != self.settings {
            let value = saved_settings(&settings)?;
            revision.settings = Some(value.clone());
            values.push(("settings", value));
        }
        // The import was planned from the fields and settings in use here: when another
        // FastTagger saved either since, it is not applied.
        self.write_settings_file(&fields, &settings)?;
        self.store
            .set_settings(&self.revision.expected(), &values, provenance)
            .map_err(|e| self.settings_file_back(e))?;
        self.fields = fields;
        self.settings = settings;
        self.revision = revision;
        self.forget_values();
        self.session_files.borrow_mut().clear();
        *self.library.borrow_mut() = LibraryCache::default();
        Ok(())
    }

    /// The report of the last import, if there was one, with where it came from.
    pub fn import_report(&self) -> Result<Option<(serde_json::Value, String)>> {
        self.store.setting("import_report")
    }

    /// The keyword lists of the active files, read in place and read again when a file changed
    /// (SPEC.md §7.5). A file that cannot be read now leaves the last good lists
    /// in use, for display only: the state says that nothing new can be chosen from them.
    pub fn library(&self) -> LibraryView {
        const LARGEST: u64 = LARGEST_LIST;
        let configured = self.keyword_files();
        let active: Vec<&str> = configured
            .iter()
            .filter(|file| file.active)
            .map(|file| file.path.as_str())
            .collect();
        let mut cache = self.library.borrow_mut();
        let mut revisions = Vec::new();
        let mut problem = None;
        for path in &active {
            match std::fs::metadata(path) {
                Ok(found) if found.is_file() && found.len() <= LARGEST => {
                    let modified = found
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |since| i128::try_from(since.as_nanos()).unwrap_or(0));
                    revisions.push((path.to_string(), found.len(), modified));
                }
                Ok(_) => problem = Some(format!("{path} is not a keyword list file of a usable size")),
                Err(e) => problem = Some(format!("{path} cannot be read: {e}")),
            }
        }
        if problem.is_none()
            && cache.revisions == revisions
            && let Some(library) = &cache.library
        {
            return LibraryView {
                library: library.clone(),
                state: LibraryState::Valid,
            };
        }
        let mut files = Vec::new();
        if problem.is_none() {
            for path in &active {
                match std::fs::read(path) {
                    Ok(bytes) => files.push(keywords::parse(path, &bytes)),
                    Err(e) => problem = Some(format!("{path} cannot be read: {e}")),
                }
            }
        }
        match (problem, &cache.library) {
            (None, _) => {
                let library = Arc::new(Library::build(&files));
                cache.revisions = revisions;
                cache.library = Some(library.clone());
                LibraryView {
                    library,
                    state: LibraryState::Valid,
                }
            }
            (Some(reason), Some(last_good)) => LibraryView {
                library: last_good.clone(),
                state: LibraryState::Stale(reason),
            },
            (Some(reason), None) => LibraryView {
                library: Arc::new(Library::build(&[])),
                state: LibraryState::Invalid(reason),
            },
        }
    }

    // -----------------------------------------------------------------------------------------
    // Search (SPEC.md §3.2, §15)

    /// Uses the search index, opening it when it was not yet.
    fn with_index<T>(&self, work: impl FnOnce(&mut Index) -> Result<T>) -> Result<T> {
        let mut slot = self.index.borrow_mut();
        if slot.is_none() {
            *slot = Some(Index::open(&self.data_dir)?);
        }
        match slot.as_mut() {
            Some(index) => work(index),
            None => Err(Error::internal("the search index is not open")),
        }
    }

    /// The folders of the settings and the fields in use: what [`crate::search::Updater`] indexes.
    /// Without search folders there is nothing to update.
    pub fn index_request(&self) -> Result<UpdateRequest> {
        if self.settings.repositories.is_empty() {
            return Err(Error::invalid(
                "There are no search folders. Add them in Settings, under \"Search folders\".",
            ));
        }
        Ok(UpdateRequest {
            folders: self.settings.repositories.iter().map(PathBuf::from).collect(),
            fields: self.fields.clone(),
        })
    }

    /// Brings the search index up to date on this thread, as Update Index does on a thread of its own
    /// ([`Index::update`] with [`Engine::index_request`]). `cancel` and `progress` as there. Every other
    /// FastTagger that has the store open learns of it ([`Store::note_disk_change`]), so that an open
    /// window shows the index as it is now.
    pub fn update_index(
        &self,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&search::UpdateProgress),
    ) -> Result<search::UpdateReport> {
        let request = self.index_request()?;
        let report = self.with_index(|index| index.update(&request, cancel, progress))?;
        // The index is up to date whether or not the others learn of it at once.
        self.store.note_disk_change("search_index").ok();
        Ok(report)
    }

    /// Where the index is, for the thread that updates it.
    pub fn index_folder(&self) -> &Path {
        &self.data_dir
    }

    /// What the search index holds now, for the fields in use.
    pub fn index_status(&self) -> Result<IndexStatus> {
        self.with_index(|index| index.status(&self.fields))
    }

    /// Searches the index for photos, and remembers the search. The photos of the pending changes
    /// are found by what they held when the index was made, not by what they will hold.
    pub fn search(&self, search: &Search) -> Result<SearchResult> {
        let result = self.find(search)?;
        // A search that was made is worth less than the result it gave.
        let _ = self.remember_search(search);
        Ok(result)
    }

    /// The same without remembering it: the recent searches are the user's own.
    pub fn find(&self, search: &Search) -> Result<SearchResult> {
        let library = self.library();
        let lists = match &library.state {
            LibraryState::Valid => Ok(library.library.as_ref()),
            LibraryState::Stale(why) | LibraryState::Invalid(why) => Err(why.as_str()),
        };
        self.with_index(|index| index.search(search, &self.fields, lists))
    }

    /// FPT's Metadata Explorer (SPEC.md §3.2): the values of a field (its ID, or
    /// [`crate::search::VIEWS`]) in the index with the number of photos of each, after each filter in
    /// turn (FPT: "filtering is applied to the previous filter").
    pub fn explore(&self, field: &str, filters: &[String]) -> Result<Explored> {
        let views = self.store.views()?;
        let mut explored = self.with_index(|index| index.explore(field, &self.fields, &views))?;
        let library = self.library();
        let lists = match &library.state {
            LibraryState::Valid => Ok(library.library.as_ref()),
            LibraryState::Stale(why) | LibraryState::Invalid(why) => Err(why.as_str()),
        };
        for filter in filters {
            explored.values = search::filter_values(std::mem::take(&mut explored.values), filter, lists)?;
        }
        Ok(explored)
    }

    /// The photos whose field holds one of these values, as the explorer shows them (its Search).
    pub fn find_values(&self, field: &str, values: &[String]) -> Result<SearchResult> {
        let views = self.store.views()?;
        self.with_index(|index| index.find_values(field, values, &self.fields, &views))
    }

    /// Writes the index, with the view counts, into a file that the user named (FPT's export to
    /// CSV from the Metadata Explorer, SPEC.md §3.2).
    pub fn export_index(&self, file: &Path) -> Result<CsvReport> {
        let views = self.store.views()?;
        self.with_index(|index| index.export_csv(file, &self.fields, &views))
    }

    /// These photos were shown as a result of a search: each has one view more (FPT's view counts,
    /// `FPTVIEWS`, SPEC.md §3.2). The count is kept in the store, never in a photo.
    pub fn count_views(&self, photos: &[String]) -> Result<()> {
        self.store.count_views(photos)
    }

    /// Sets every view count back to zero (FPT's "FPTVIEWS=0"). How many photos had some.
    pub fn reset_views(&self) -> Result<usize> {
        self.store.reset_views()
    }

    /// The searches that are kept between sessions.
    pub fn kept_searches(&self) -> Result<KeptSearches> {
        match self.store.setting(KEPT_SEARCHES)? {
            Some((value, _)) => serde_json::from_value(value)
                .map_err(|e| Error::new(ErrorKind::Store, format!("the kept searches are not usable: {e}"))),
            None => Ok(KeptSearches::default()),
        }
    }

    /// Changes the kept searches. Another FastTagger may change them at the same time: the change
    /// is then made again on what is kept now.
    fn change_kept_searches(&self, change: impl Fn(&mut KeptSearches)) -> Result<KeptSearches> {
        for _ in 0..8 {
            let before = self.store.setting(KEPT_SEARCHES)?.map(|(value, _)| value);
            let mut kept: KeptSearches = match &before {
                Some(value) => serde_json::from_value(value.clone())
                    .map_err(|e| Error::new(ErrorKind::Store, format!("the kept searches are not usable: {e}")))?,
                None => KeptSearches::default(),
            };
            change(&mut kept);
            let value = serde_json::to_value(&kept)
                .map_err(|e| Error::internal(format!("the kept searches cannot be saved: {e}")))?;
            match self
                .store
                .set_settings(&[(KEPT_SEARCHES, before)], &[(KEPT_SEARCHES, value)], "user")
            {
                Ok(()) => return Ok(kept),
                Err(e) if e.kind == ErrorKind::Conflict => {}
                Err(e) => return Err(e),
            }
        }
        Err(Error::new(
            ErrorKind::Busy,
            "Another FastTagger keeps changing the searches; try again.",
        ))
    }

    /// Puts a search in front of the recent ones.
    fn remember_search(&self, search: &Search) -> Result<()> {
        self.change_kept_searches(|kept| {
            kept.recent.retain(|known| known != search);
            kept.recent.insert(0, search.clone());
            kept.recent.truncate(RECENT_SEARCHES);
        })
        .map(|_| ())
    }

    /// Saves a search under a name. A search that has the name already is replaced.
    pub fn save_search(&self, name: &str, search: &Search) -> Result<KeptSearches> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid("The search has no name."));
        }
        if search.is_empty() {
            return Err(Error::invalid(
                "There is nothing to save: no row of the search has a text.",
            ));
        }
        self.change_kept_searches(|kept| {
            kept.saved
                .retain(|saved| saved.name.to_lowercase() != name.to_lowercase());
            kept.saved.push(SavedSearch {
                name: name.to_string(),
                search: search.clone(),
            });
            kept.saved.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.name.cmp(&b.name))
            });
        })
    }

    /// Forgets the saved search of this name.
    pub fn delete_saved_search(&self, name: &str) -> Result<KeptSearches> {
        self.change_kept_searches(|kept| {
            kept.saved
                .retain(|saved| saved.name.to_lowercase() != name.trim().to_lowercase());
        })
    }

    /// Failure injection for the tests.
    pub fn set_fault(&mut self, fault: Option<Fault>) {
        self.fault = fault;
    }

    fn lock_dir(&self) -> PathBuf {
        self.data_dir.join(crate::store::LOCK_FOLDER)
    }

    /// The fields of one photo as they are on disk now, each with the value it will have once
    /// its staged edits are written.
    pub fn view(&self, photo: &Path) -> Result<PhotoView> {
        let disk = self.disk_view(photo)?;
        let staged = self.store.staged()?;
        let of_photo: Vec<&StagedOperation> = staged.iter().filter(|op| op.path == disk.path).collect();
        let has_sidecar = !commit::sidecars_of(photo)?.is_empty();
        Ok(self.photo_view(&disk, &of_photo, has_sidecar))
    }

    /// What the Information box shows of one photo: its file, what it says of itself, and its fields with
    /// what is staged for them, read as [`Engine::view`] reads them (and from the same memory). Read-only.
    pub fn facts(&self, photo: &Path) -> Result<facts::PhotoFacts> {
        let disk = self.disk_view(photo)?;
        let staged = self.store.staged()?;
        let of_photo: Vec<&StagedOperation> = staged.iter().filter(|op| op.path == disk.path).collect();
        let view = self.photo_view(&disk, &of_photo, false);
        Ok(facts::PhotoFacts::new(
            view,
            &disk.identity,
            disk.about.clone(),
            &of_photo,
        ))
    }

    /// The fields are other ones now: what was read of photos holds the values of the old ones.
    fn forget_values(&self) {
        self.views.borrow_mut().clear();
        self.heads.borrow_mut().clear();
    }

    /// What `photo` holds on disk, from memory while the photo is still the file that was read
    /// (by its identity, size and time; the content is not hashed again for a view).
    fn disk_view(&self, photo: &Path) -> Result<Arc<DiskView>> {
        let key = photo.to_string_lossy().into_owned();
        if let Some(known) = self.views.borrow().get(&key)
            && fsops::identity(photo)?.as_ref() == Some(&known.identity)
        {
            return Ok(known.clone());
        }
        let (mut facts, bytes) = commit::examine_bytes(self.backend.as_ref(), photo)?;
        // Sidecars are looked for at every view; they are not part of what is remembered.
        facts.profile.sidecars.clear();
        let about = facts::about(&facts.structure, &bytes, &facts.snapshot);
        drop(bytes);
        let disk = Arc::new(DiskView {
            path: facts.path.clone(),
            identity: facts.revision.identity.clone(),
            fields: self
                .fields
                .iter()
                .map(|field| {
                    let value = plan::read_field(field, &facts.snapshot, &facts.profile);
                    (value, field.refusal_in(&facts.snapshot, &facts.profile))
                })
                .collect(),
            taken: about.taken.as_ref().map(|taken| taken.moment),
            read_only: plan::read_only_reason(&facts),
            about,
        });
        let mut views = self.views.borrow_mut();
        if views.len() >= 50_000 {
            views.clear();
        }
        views.insert(key, disk.clone());
        Ok(disk)
    }

    /// The keywords that a photo holds on disk, of all the fields for keywords, to be suggested. The
    /// photo is read up to its image data only, as for the labels of the grid.
    pub fn keywords_in(&self, photo: &Path) -> Result<Vec<String>> {
        let values = self.field_values(photo, &[])?;
        let mut keywords = Vec::new();
        for (field, value) in self.fields.iter().zip(&values) {
            if let (true, FieldValue::List(items)) = (field.holds_keywords(), value) {
                keywords.extend(items.iter().cloned());
            }
        }
        Ok(keywords)
    }

    /// The file of the keywords that are suggested: the user's to edit, and read in place.
    pub fn suggestions_file(&self) -> PathBuf {
        self.data_dir.join(suggest::FILE)
    }

    /// The keywords that are suggested while one is typed, as the file holds them now.
    pub fn suggestions(&self) -> Result<Suggestions> {
        Suggestions::read(&self.suggestions_file())
    }

    /// Adds keywords to the suggested ones, and returns what the file holds then.
    pub fn add_suggestions(&self, keywords: &[String]) -> Result<Suggestions> {
        Suggestions::add(&self.suggestions_file(), keywords)
    }

    /// What each field of a photo holds, in the order of the fields, for the labels and the sorting
    /// of the grid: with what `staged` makes of it. As [`Engine::sort_values`].
    pub fn field_values(&self, photo: &Path, staged: &[&StagedOperation]) -> Result<Vec<FieldValue>> {
        Ok(self.sort_values(photo, staged)?.fields)
    }

    /// What the labels and the order of the grid need of a photo: its fields with what `staged`
    /// makes of them, the date it was taken and the date of its file. From memory while the photo is
    /// still the file that was read; otherwise the photo is read up to its image data only.
    pub fn sort_values(&self, photo: &Path, staged: &[&StagedOperation]) -> Result<SortValues> {
        let key = photo.to_string_lossy().into_owned();
        let identity = fsops::identity(photo)?.ok_or_else(|| Error::invalid("the photo is not there").at(photo))?;
        let changed = identity.mtime_ns;
        let known = self.heads.borrow().get(&key).cloned();
        let on_disk = match known.filter(|(known, _)| *known == identity) {
            Some((_, values)) => values,
            None => {
                let seen = self.views.borrow().get(&key).cloned();
                let values = match seen.filter(|seen| seen.identity == identity) {
                    Some(seen) => (seen.fields.iter().map(|(value, _)| value.clone()).collect(), seen.taken),
                    None => {
                        let reading = commit::Reading::of_head(photo)?;
                        let snapshot = self.backend.read(&reading)?;
                        let profile = plan::reading_profile(&reading.bytes, &snapshot);
                        let read = |field| plan::read_field(field, &snapshot, &profile);
                        (self.fields.iter().map(read).collect(), sort::date_taken(&snapshot))
                    }
                };
                let values = Arc::new(values);
                let mut heads = self.heads.borrow_mut();
                if heads.len() >= 50_000 {
                    heads.clear();
                }
                // What was read while the photo changed is not kept.
                if fsops::identity(photo)?.as_ref() == Some(&identity) {
                    heads.insert(key, (identity, values.clone()));
                }
                values
            }
        };
        let fields = self
            .fields
            .iter()
            .zip(on_disk.0.iter())
            .map(|(field, value)| {
                let edits = staged.iter().filter(|op| op.field_id == field.id);
                let projected = edits
                    .into_iter()
                    .try_fold(value.clone(), |value, op| plan::apply(&op.action, &value, field));
                projected.unwrap_or_else(|_| value.clone())
            })
            .collect();
        Ok(SortValues {
            fields,
            taken: on_disk.1,
            changed,
        })
    }

    /// How the user arranged the photos, as far as the fields allow it. What cannot be read is the
    /// arrangement of a new installation.
    pub fn arrangement(&self) -> Arrangement {
        let saved = self.store.setting("arrangement").ok().flatten();
        let arrangement: Arrangement = saved
            .and_then(|(value, _)| serde_json::from_value(value).ok())
            .unwrap_or_default();
        let ids: Vec<&str> = self.fields.iter().map(|field| field.id.as_str()).collect();
        arrangement.with_fields(&ids)
    }

    /// Keeps an arrangement for the next start. It is this user's view of the photos and no part
    /// of the fields and settings: of two FastTaggers, the one that saves last is followed.
    pub fn save_arrangement(&self, arrangement: &Arrangement) -> Result<()> {
        let value = serde_json::to_value(arrangement)
            .map_err(|e| Error::internal(format!("the arrangement cannot be saved: {e}")))?;
        self.store.set_setting("arrangement", &value, "user")
    }

    fn photo_view(&self, disk: &DiskView, staged: &[&StagedOperation], has_sidecar: bool) -> PhotoView {
        let fields = self
            .fields
            .iter()
            .zip(&disk.fields)
            .map(|(field, (value, refusal))| {
                let mut edits = staged.iter().filter(|op| op.field_id == field.id).peekable();
                let is_staged = edits.peek().is_some();
                let projected = edits.try_fold(value.clone(), |v, op| plan::apply(&op.action, &v, field));
                FieldView {
                    field_id: field.id.clone(),
                    label: field.label.clone(),
                    text: plan::display(value),
                    staged_text: is_staged.then(|| match &projected {
                        Ok(projected) => plan::display(projected),
                        Err(refusal) => format!("({})", refusal.message),
                    }),
                    projected: projected.unwrap_or_else(|_| value.clone()),
                    value: value.clone(),
                    read_only: refusal.clone(),
                }
            })
            .collect();
        // A view checks no folder: it creates nothing. What the last check said is shown.
        let folder = Path::new(&disk.path).parent();
        PhotoView {
            path: disk.path.clone(),
            fields,
            read_only: if has_sidecar {
                Some(plan::sidecar_refusal())
            } else {
                disk.read_only.clone().or_else(|| self.folders.last_refusal(folder?))
            },
            folder_note: folder.and_then(|folder| self.folders.note(folder)),
        }
    }

    /// "Metadata for Selected" for several photos: each field shows the value that all of them
    /// hold, or `***multiple_values***` (SPEC.md §3.6). `stop` is asked before each photo; when it
    /// says yes (the selection has moved on) the result is `None`. `progress` gets the number
    /// of photos read so far.
    pub fn view_selection(
        &self,
        photos: &[PathBuf],
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<SelectionView>> {
        let staged = self.store.staged()?;
        let mut by_photo: HashMap<&str, Vec<&StagedOperation>> = HashMap::new();
        for op in &staged {
            by_photo.entry(op.path.as_str()).or_default().push(op);
        }
        let mut sidecars = Sidecars::default();
        let mut selection = SelectionView {
            count: 0,
            fields: Vec::new(),
            read_only: Vec::new(),
            unreadable: Vec::new(),
            folder_notes: Vec::new(),
        };
        let mut views = Vec::new();
        for (done, photo) in photos.iter().enumerate() {
            if stop() {
                return Ok(None);
            }
            match self.disk_view(photo) {
                Ok(disk) => {
                    let of_photo = by_photo.get(disk.path.as_str()).map_or(&[][..], Vec::as_slice);
                    let view = self.photo_view(&disk, of_photo, sidecars.has(photo));
                    if let Some(refusal) = &view.read_only {
                        selection.read_only.push((view.path.clone(), refusal.clone()));
                    }
                    if let Some(note) = &view.folder_note
                        && !selection.folder_notes.contains(note)
                    {
                        selection.folder_notes.push(note.clone());
                    }
                    views.push(view);
                }
                Err(e) => selection
                    .unreadable
                    .push((photo.to_string_lossy().into_owned(), e.into())),
            }
            progress(done + 1);
        }
        selection.count = views.len();
        for (index, field) in self.fields.iter().enumerate() {
            let of_field: Vec<&FieldView> = views.iter().filter_map(|view| view.fields.get(index)).collect();
            let shown = |value: fn(&FieldView) -> &FieldValue| match of_field.split_first() {
                None => String::new(),
                Some((first, rest)) if rest.iter().all(|other| value(other) == value(first)) => {
                    plan::display(value(first))
                }
                Some(_) => plan::MULTIPLE_VALUES.to_string(),
            };
            let projected = shown(|view| &view.projected);
            let mut common: Vec<String> = match of_field.first().map(|view| &view.projected) {
                Some(FieldValue::List(items)) => items.clone(),
                _ => Vec::new(),
            };
            for view in &of_field {
                match &view.projected {
                    FieldValue::List(items) => common.retain(|item| items.contains(item)),
                    _ => common.clear(),
                }
            }
            let mut seen = HashSet::new();
            let items = of_field.iter().flat_map(|view| match &view.projected {
                FieldValue::List(items) => items.as_slice(),
                _ => &[],
            });
            let held = items.filter(|item| seen.insert(item.as_str())).cloned().collect();
            selection.fields.push(SelectionField {
                field_id: field.id.clone(),
                label: field.label.clone(),
                tags: field.tags.clone(),
                kind: field.kind(),
                multiline: field.multiline,
                hierarchical: field.flat_field.is_some(),
                keywords: field.holds_keywords(),
                paths: field.holds_paths(),
                text: shown(|view| &view.value),
                mixed: projected == plan::MULTIPLE_VALUES,
                staged_text: of_field
                    .iter()
                    .any(|view| view.staged_text.is_some())
                    .then_some(projected),
                common,
                held,
                // Where only some of the photos refuse the field, staging names those.
                read_only: field.writable().err().or_else(|| {
                    let refused = of_field.iter().all(|view| view.read_only.is_some());
                    of_field.first().filter(|_| refused)?.read_only.clone()
                }),
            });
        }
        Ok(Some(selection))
    }

    /// "View All Metadata" (SPEC.md §3.3): every EXIF, IPTC and XMP tag that the file holds, as it is
    /// stored, and an entry with kind and size for each other structure, which is present and not
    /// decoded. Staged edits are not part of it.
    pub fn all_metadata(&self, photo: &Path) -> Result<Vec<MetadataRow>> {
        let facts = commit::examine(self.backend.as_ref(), photo)?;
        let rows = facts.snapshot.occurrences.iter().map(|occurrence| MetadataRow {
            group: if occurrence.family0 == NOTES {
                // What the reader says itself, and no tag of the file.
                "FastTagger".to_string()
            } else if occurrence.family0 == occurrence.tag.group {
                occurrence.family0.clone()
            } else {
                format!("{}:{}", occurrence.family0, occurrence.tag.group)
            },
            tag: occurrence.tag.name.clone(),
            meaning: crate::meanings::meaning(
                &occurrence.family0,
                &occurrence.tag.group,
                &occurrence.tag.name,
                &occurrence.value,
            ),
            value: match &occurrence.value {
                MetadataValue::Scalar(text) | MetadataValue::Structured(text) => text.clone(),
                MetadataValue::OrderedList(items) => items.join("; "),
                MetadataValue::Unsupported(what) => format!("({what})"),
            },
        });
        Ok(rows.collect())
    }

    fn table_field(&self, field: &FieldDefinition) -> TableField {
        TableField {
            field_id: field.id.clone(),
            label: field.label.clone(),
            read_only: if field.holds_keywords() {
                field.writable().err().map(|refusal| refusal.message)
            } else {
                Some(format!(
                    "{} is shown here and not edited: only keywords are.",
                    field.label
                ))
            },
        }
    }

    /// Refuses a field that does not hold keywords, or whose tags cannot be written: keywords are
    /// edited, and every other field is to be read (the FPT features in use, SPEC.md §3.2).
    pub fn only_keywords(&self, field_id: &str) -> Result<()> {
        match self.table_field(self.field(field_id)?).read_only {
            Some(why) => Err(Refusal::new(RefusalCode::UnverifiedMapping, why).into()),
            None => Ok(()),
        }
    }

    /// One field of many photos, for Inspect: the one with this ID, or the first keyword field
    /// where there is no such field. `stop` and `progress` as in [`Engine::view_selection`].
    pub fn inspect(
        &self,
        photos: &[PathBuf],
        field_id: &str,
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<FieldTable>> {
        let keywords = || self.fields.iter().position(FieldDefinition::holds_keywords);
        let named = self.fields.iter().position(|field| field.id == field_id);
        let any = || (!self.fields.is_empty()).then_some(0);
        let shown = named.or_else(keywords).or_else(any);
        let chosen: Vec<usize> = shown.into_iter().collect();
        let Some(rows) = self.table_cells(photos, &chosen, stop, progress)? else {
            return Ok(None);
        };
        Ok(Some(FieldTable {
            fields: self.fields.iter().map(|field| self.table_field(field)).collect(),
            shown,
            cells: rows.into_iter().flatten().collect(),
        }))
    }

    /// Everything that a few photos hold, for Compare: the fields with their staged edits, which
    /// can be edited, and the tags as they are on disk, which cannot.
    pub fn compare(&self, photos: &[PathBuf]) -> Result<Comparison> {
        let all: Vec<usize> = (0..self.fields.len()).collect();
        let rows = self
            .table_cells(photos, &all, &|| false, &mut |_| {})?
            .unwrap_or_default();
        let mut fields: Vec<(TableField, Vec<TableCell>)> = self
            .fields
            .iter()
            .map(|field| (self.table_field(field), Vec::new()))
            .collect();
        for row in rows {
            for ((_, cells), cell) in fields.iter_mut().zip(row) {
                cells.push(cell);
            }
        }
        // A tag that a photo holds several times is several rows.
        let mut places: HashMap<(String, String, usize), usize> = HashMap::new();
        let mut tags: Vec<ComparedTag> = Vec::new();
        for (column, photo) in photos.iter().enumerate() {
            // Why a photo cannot be read is in the cells of the fields.
            let held = self.all_metadata(photo).unwrap_or_default();
            let mut seen: HashMap<(String, String), usize> = HashMap::new();
            for MetadataRow {
                group,
                tag,
                value,
                meaning,
            } in held
            {
                let copy = seen.entry((group.clone(), tag.clone())).or_default();
                let place = *places.entry((group.clone(), tag.clone(), *copy)).or_insert_with(|| {
                    tags.push(ComparedTag {
                        group,
                        tag,
                        values: vec![None; photos.len()],
                        meanings: vec![None; photos.len()],
                    });
                    tags.len() - 1
                });
                *copy += 1;
                tags[place].values[column] = Some(value);
                tags[place].meanings[column] = meaning;
            }
        }
        tags.sort_by_cached_key(|row| (row.group.to_lowercase(), row.tag.to_lowercase()));
        Ok(Comparison { fields, tags })
    }

    /// The cells of these fields (by their places), photo by photo; `None` when it was stopped.
    fn table_cells(
        &self,
        photos: &[PathBuf],
        fields: &[usize],
        stop: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Option<Vec<Vec<TableCell>>>> {
        let staged = self.store.staged()?;
        let mut by_photo: HashMap<&str, Vec<&StagedOperation>> = HashMap::new();
        for op in &staged {
            by_photo.entry(op.path.as_str()).or_default().push(op);
        }
        let of_settings: Vec<TableField> = self.fields.iter().map(|field| self.table_field(field)).collect();
        let mut sidecars = Sidecars::default();
        let mut rows = Vec::with_capacity(photos.len());
        for (done, photo) in photos.iter().enumerate() {
            if stop() {
                return Ok(None);
            }
            let view = self.disk_view(photo).map(|disk| {
                let of_photo = by_photo.get(disk.path.as_str()).map_or(&[][..], Vec::as_slice);
                self.photo_view(&disk, of_photo, sidecars.has(photo))
            });
            let row = fields.iter().map(|at| match &view {
                Ok(view) => {
                    let (of_field, of_settings) = (&view.fields[*at], &of_settings[*at]);
                    let in_photo = of_field.read_only.as_ref().or(view.read_only.as_ref());
                    let in_photo = in_photo.map(|refusal| refusal.message.clone());
                    let of_value = || match &of_field.projected {
                        FieldValue::Unsupported(what) => Some(not_shown(what)),
                        _ => None,
                    };
                    TableCell {
                        value: of_field.projected.clone(),
                        staged: of_field.staged_text.is_some(),
                        read_only: of_settings.read_only.clone().or(in_photo).or_else(of_value),
                        unreadable: false,
                    }
                }
                Err(e) => TableCell {
                    value: FieldValue::Unsupported(e.message.clone()),
                    staged: false,
                    read_only: Some(e.message.clone()),
                    unreadable: true,
                },
            });
            rows.push(row.collect());
            progress(done + 1);
        }
        Ok(Some(rows))
    }

    fn field(&self, field_id: &str) -> Result<&FieldDefinition> {
        plan::field_by_id(&self.fields, field_id).ok_or_else(|| Error::invalid("there is no such field"))
    }

    /// Stages a quarter turn of each photo in its metadata (FPT's Rotate left and right, SPEC.md
    /// §3.2): its EXIF orientation becomes the next one of the turn, from what the photo shows with
    /// the turns staged before. The picture data stays as it is. As one user action, like an edit of a field.
    pub fn rotate(&self, files: &[PathBuf], turn: plan::Turn) -> Result<StageReport> {
        let actions = |_: usize, held: &[FieldValue]| -> std::result::Result<Vec<EditAction>, Reason> {
            let now = held.first().cloned().unwrap_or(FieldValue::Missing);
            Ok(vec![EditAction::Set(plan::turned(&now, turn)?)])
        };
        self.stage_with(files, plan::ORIENTATION_FIELD, &actions, None, &[])
    }

    fn typed_action(&self, field: &FieldDefinition, text: &str) -> Result<EditAction> {
        field.writable()?;
        let text = if self.settings.use_abbreviations {
            plan::expand_abbreviations(text, &self.settings.abbreviations)
        } else {
            text.to_string()
        };
        Ok(plan::parse_entry(&text, field.kind())?)
    }

    /// Stages one field entry for the given photos: the intent is written to SQLite, and no
    /// photo is changed (SPEC.md §3.7 "STAGED"). An `Err` means that nothing was persisted; the
    /// caller keeps the entry visible and retryable.
    pub fn stage(&self, request: &StageRequest) -> Result<StageReport> {
        let action = self.typed_action(self.field(&request.field_id)?, &request.text)?;
        let actions = |_: usize, _: &[FieldValue]| Ok(vec![action.clone()]);
        self.stage_with(&request.files, &request.field_id, &actions, None, &[])
    }

    /// Stages what the keyword chooser produced: resolved actions for one field, applied in
    /// order, as one user action. `library_fingerprint` is the version of the keyword lists the
    /// choice was made from; if the lists have changed since, nothing is staged (SPEC.md §7.5
    /// "The library revision is checked again before a chooser selection is staged").
    ///
    /// The values get the checks that an entry gets: this is no way around [`Engine::stage`]
    /// (SPEC.md §1.5 rule 3).
    pub fn stage_actions(
        &self,
        files: &[PathBuf],
        field_id: &str,
        actions: &[EditAction],
        library_fingerprint: &str,
    ) -> Result<StageReport> {
        let now = self.library();
        if now.state != LibraryState::Valid || now.library.fingerprint != library_fingerprint {
            return Err(Error::new(
                ErrorKind::Conflict,
                "The keyword lists changed while the chooser was open. Open the chooser again.",
            ));
        }
        let field = self.field(field_id)?;
        field.writable()?;
        if field.kind() != TagKind::List {
            return Err(Error::invalid(
                "Keywords are chosen for a field that holds a list, and this field does not.",
            ));
        }
        for action in actions {
            plan::check_values(action)?;
        }
        let actions = |_: usize, _: &[FieldValue]| Ok(actions.to_vec());
        self.stage_with(files, field_id, &actions, Some(library_fingerprint), &[])
    }

    /// Stages changed cells of Inspect and Compare, for keyword fields only. Each cell is one
    /// photo's own change, with an outcome of its own, in the order of `edits`. The cells of one
    /// field are one user action and one database transaction; a hierarchical field comes after
    /// the fields that its keywords go to, whose cells showed what they held before.
    pub fn stage_cells(&self, edits: &[CellEdit]) -> Vec<CellOutcome> {
        let mut outcomes = vec![CellOutcome::Unchanged; edits.len()];
        let mut of_field: Vec<(&str, Vec<usize>)> = Vec::new();
        for (at, edit) in edits.iter().enumerate() {
            match of_field.iter_mut().find(|(id, _)| *id == edit.field_id) {
                Some((_, places)) => places.push(at),
                None => of_field.push((&edit.field_id, vec![at])),
            }
        }
        of_field.sort_by_key(|(id, _)| self.field(id).is_ok_and(|field| field.flat_field.is_some()));
        for (field_id, mut places) in of_field {
            let mut photos: HashSet<&Path> = HashSet::new();
            places.retain(|at| {
                let first = photos.insert(&edits[*at].photo);
                if !first {
                    let twice = Error::invalid("this cell is changed twice at once").at(&edits[*at].photo);
                    outcomes[*at] = CellOutcome::NotStaged(twice.into());
                }
                first
            });
            match self.stage_field_cells(field_id, edits, &places) {
                Ok(of_places) => {
                    for (at, outcome) in places.into_iter().zip(of_places) {
                        outcomes[at] = outcome;
                    }
                }
                Err(e) => {
                    for at in places {
                        outcomes[at] = CellOutcome::NotStaged(e.clone().into());
                    }
                }
            }
        }
        outcomes
    }

    /// Stages the cells at these places, which are all of one field and of different photos.
    fn stage_field_cells(&self, field_id: &str, edits: &[CellEdit], places: &[usize]) -> Result<Vec<CellOutcome>> {
        let field = self.field(field_id)?;
        self.only_keywords(field_id)?;
        let files: Vec<PathBuf> = places.iter().map(|at| edits[*at].photo.clone()).collect();
        let actions = |place: usize, held: &[FieldValue]| -> std::result::Result<Vec<EditAction>, Reason> {
            let edit = &edits[places[place]];
            if let FieldValue::Unsupported(what) = &edit.shown {
                return Err(Refusal::new(RefusalCode::InvalidValue, not_shown(what)).into());
            }
            if held.first() != Some(&edit.shown) {
                return Err(Conflict::new(
                    ConflictCode::SourceChanged,
                    "The photo holds another value by now than the table showed.",
                )
                .into());
            }
            let whole = |items: &[String]| match items {
                [] => EditAction::Clear,
                items => EditAction::Set(FieldValue::List(items.to_vec())),
            };
            let actions = match &edit.entry {
                CellEntry::Typed(text) => vec![self.typed_action(field, text)?],
                CellEntry::Copied(items) => vec![whole(&plan::dedupe(items.clone()))],
                CellEntry::Replaced(items) if held.iter().all(|other| *other == edit.shown) => vec![whole(items)],
                CellEntry::Replaced(items) => {
                    let before = match &edit.shown {
                        FieldValue::List(before) => before.as_slice(),
                        _ => &[],
                    };
                    let without = |all: &[String], taken: &[String]| -> Vec<String> {
                        all.iter().filter(|item| !taken.contains(item)).cloned().collect()
                    };
                    let (gone, new) = (without(before, items), without(items, before));
                    let mut actions = Vec::new();
                    if !gone.is_empty() {
                        actions.push(EditAction::Remove(gone));
                    }
                    if !new.is_empty() {
                        actions.push(EditAction::Append(new));
                    }
                    actions
                }
            };
            actions.iter().try_for_each(plan::check_values)?;
            Ok(actions)
        };
        let report = self.stage_with(&files, field_id, &actions, None, &[])?;
        let unchanged: HashSet<&str> = report.unchanged.iter().map(String::as_str).collect();
        let mut not_staged: HashMap<String, Reason> = report.not_staged.into_iter().collect();
        let outcomes = files.iter().map(|photo| {
            let shown = photo.to_string_lossy();
            match not_staged.remove(shown.as_ref()) {
                Some(why) => CellOutcome::NotStaged(why),
                None if unchanged.contains(shown.as_ref()) => CellOutcome::Unchanged,
                None => CellOutcome::Staged,
            }
        });
        Ok(outcomes.collect())
    }

    /// Stages what a tick of the MultiTagger says: one resolved action for one field. The value gets
    /// the checks that an entry gets, as in [`Engine::stage_actions`]; no abbreviation is expanded in
    /// it.
    pub fn stage_tick(&self, files: &[PathBuf], field_id: &str, action: &EditAction) -> Result<StageReport> {
        self.field(field_id)?.writable()?;
        plan::check_values(action)?;
        let actions = |_: usize, _: &[FieldValue]| Ok(vec![action.clone()]);
        self.stage_with(files, field_id, &actions, None, &[])
    }

    /// Stages one keyword field of many photos, each photo with an action of its own, as one user
    /// action: what a named operation resolved ([`crate::named`]: a CSV file, a reference photo). Only
    /// keyword fields are edited, and each value gets the checks that an entry gets; no abbreviation is
    /// expanded in it. A photo whose value is refused is reported, and the others are staged.
    pub fn stage_each(&self, field_id: &str, each: &[(PathBuf, EditAction)]) -> Result<StageReport> {
        self.only_keywords(field_id)?;
        if self.field(field_id)?.kind() != TagKind::List {
            return Err(Error::invalid(
                "Keywords are staged for a field that holds a list, and this field does not.",
            ));
        }
        let files: Vec<PathBuf> = each.iter().map(|(photo, _)| photo.clone()).collect();
        let actions = |place: usize, _: &[FieldValue]| -> std::result::Result<Vec<EditAction>, Reason> {
            let action = &each[place].1;
            plan::check_values(action)?;
            Ok(vec![action.clone()])
        };
        self.stage_with(&files, field_id, &actions, None, &[])
    }

    /// Gives photos new names in their folders, one after the other (`(photo, name without the
    /// extension)` each), as [`Engine::file_operation`] renames one.
    pub fn rename_each(
        &self,
        renames: &[(PathBuf, String)],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<FilesReport> {
        self.folders.begin_action();
        self.with_context(|ctx| files::rename_each(ctx, renames, cancel, progress))
    }

    /// The lists of the MultiTagger, read from the file that the user chose for them
    /// ([`Engine::use_multi_lists`]), or from FastTagger's own (none there: no lists).
    pub fn multi_lists(&self) -> Result<multitag::Lists> {
        let chosen = self.store.setting(MULTI_LISTS)?.map(|(value, _)| value);
        match chosen.as_ref().and_then(serde_json::Value::as_str) {
            None => multitag::read(&self.data_dir.join(multitag::FILE)),
            Some(path) => {
                let lists = multitag::read(Path::new(path))?;
                if lists.sha256.is_none() {
                    return Err(Error::invalid(format!("The list file {path} is not there")).at(Path::new(path)));
                }
                Ok(lists)
            }
        }
    }

    /// Uses the lists of this file (FPT's `multikeywords.txt`, or another like it) from now on. A
    /// file that holds no such list is refused, and nothing changes.
    pub fn use_multi_lists(&self, path: &Path) -> Result<multitag::Lists> {
        let lists = multitag::read(path)?;
        if lists.columns.is_empty() {
            let why = lists.problems.first().map_or_else(
                || "it is empty".to_string(),
                |problem| format!("line {}: {}", problem.line, problem.cause),
            );
            return Err(Error::invalid(format!(
                "This file holds no list for the MultiTagger ({why}). It is a file with a [tag], the [lists] below it \
                 and their values below them, as FastPhotoTagger's {} is",
                multitag::FILE
            ))
            .at(path));
        }
        let value = serde_json::Value::from(path.to_string_lossy().into_owned());
        self.store.set_settings(&[], &[(MULTI_LISTS, value)], "user")?;
        Ok(lists)
    }

    /// Save Lists ([`multitag::save`]).
    pub fn save_multi_lists(
        &self,
        path: &Path,
        based_on: Option<&str>,
        columns: &[multitag::Column],
    ) -> Result<multitag::Lists> {
        multitag::save(&self.lock_dir(), path, based_on, columns)
    }

    /// Edits a pending change (SPEC.md §11.4 "edits by operation ID"): a new operation with the
    /// new entry takes the place of the old one, in one database transaction. When the new
    /// entry is refused, or the photo is being written, the old operation stays.
    pub fn replace_pending(&self, operation_id: &str, text: &str) -> Result<StageReport> {
        let gone = || Error::new(ErrorKind::Conflict, "this pending change is not there any more");
        let staged = self.store.staged()?;
        let old = staged.iter().find(|op| op.id == operation_id).ok_or_else(gone)?.clone();
        self.may_take_back(&old)?;
        let field = self.field(&old.field_id)?;
        let action = self.typed_action(field, text)?;
        let photo = PathBuf::from(&old.path);
        let edited = [operation_id.to_string()];
        // What the old entry staged for the flat field goes with it: the new one stages its own. (A
        // row of the flat field that was edited itself is an action of its own, and stays.)
        let of_entry = |op: &&StagedOperation| op.action_id == old.action_id && op.path == old.path;
        let behind = staged.iter().filter(of_entry).skip_while(|op| op.id != old.id).skip(1);
        let paired = behind.take_while(|op| op.field_id != old.field_id);
        let paired = paired.filter(|op| field.flat_field.as_ref() == Some(&op.field_id));
        let replaced: Vec<String> = edited.iter().cloned().chain(paired.map(|op| op.id.clone())).collect();
        let _lock = match self.hold(&photo) {
            Ok(lock) => lock,
            Err(why) => {
                return Ok(StageReport {
                    staged: Vec::new(),
                    unchanged: Vec::new(),
                    not_staged: vec![(old.path, why)],
                });
            }
        };
        // Under the lock: the change may have been written or deleted just before.
        if self.store.still_staged(&edited)?.is_empty() {
            return Err(gone());
        }
        let actions = |_: usize, _: &[FieldValue]| Ok(vec![action.clone()]);
        self.stage_with(&[photo], &old.field_id, &actions, None, &replaced)
    }

    /// Takes the writer lock of a photo for a change of its pending operations: a write reads
    /// them under that lock, so it uses them as they were before the change or as they are after
    /// it.
    fn hold(&self, photo: &Path) -> std::result::Result<Option<fsops::WriterLock>, Reason> {
        match fsops::lock_writer(&self.lock_dir(), photo) {
            Ok(Some(lock)) => Ok(Some(lock)),
            Ok(None) => Err(Conflict::new(
                ConflictCode::WriterActive,
                "This photo is being written right now. Try again when that is done.",
            )
            .into()),
            // Where the folder is gone there is no lock to take: no FastTagger writes there. Its
            // pending operations can still be deleted.
            Err(_)
                if photo
                    .parent()
                    .is_some_and(|folder| fsops::identity(folder).is_ok_and(|found| found.is_none())) =>
            {
                Ok(None)
            }
            Err(e) => Err(Refusal::new(
                RefusalCode::LockUnavailable,
                format!(
                    "FastTagger cannot be certain that this photo is not being written: {}",
                    e.message
                ),
            )
            .into()),
        }
    }

    fn stage_with(
        &self,
        files: &[PathBuf],
        field_id: &str,
        actions_of: ActionsOf,
        library_fingerprint: Option<&str>,
        replaced: &[String],
    ) -> Result<StageReport> {
        let field = self.field(field_id)?;
        // The flat keyword field of a hierarchical field follows its paths.
        let flat_field = field
            .flat_field
            .as_deref()
            .and_then(|id| self.fields.iter().find(|other| other.id == id))
            .filter(|flat| flat.writable().is_ok() && flat.kind() == TagKind::List);
        // Other fields with paths in the same flat field.
        let others: Vec<&FieldDefinition> = flat_field.map_or_else(Vec::new, |flat| {
            let of_flat = |other: &&FieldDefinition| other.flat_field.as_ref() == Some(&flat.id);
            let others = self.fields.iter().filter(of_flat);
            others.filter(|other| other.id != field.id).collect()
        });
        let already = self.store.staged()?;
        let action_id = new_id()?;
        let mut report = StageReport {
            staged: Vec::new(),
            unchanged: Vec::new(),
            not_staged: Vec::new(),
        };
        for (place, photo) in files.iter().enumerate() {
            let shown = photo.to_string_lossy().into_owned();
            let facts = match commit::examine(self.backend.as_ref(), photo) {
                Ok(facts) => facts,
                Err(e) => {
                    report.not_staged.push((shown, e.into()));
                    continue;
                }
            };
            let earlier: Vec<&StagedOperation> = already
                .iter()
                .filter(|op| op.path == facts.path && !replaced.contains(&op.id))
                .collect();
            if earlier.iter().any(|op| !op.source.same_content(&facts.revision)) {
                report.not_staged.push((
                    shown,
                    Conflict::new(
                        ConflictCode::SourceChanged,
                        "This photo changed after earlier edits were staged. Review those edits first.",
                    )
                    .into(),
                ));
                continue;
            }
            // Each action applies to this photo's own projected value: what is on disk plus
            // the operations staged before it for the same field, the new ones included.
            let mut chain: Vec<(String, EditAction)> = earlier
                .iter()
                .map(|op| (op.field_id.clone(), op.action.clone()))
                .collect();
            let mut made: Vec<StagedOperation> = Vec::new();
            let mut refusal = None;
            let on_disk = |field: &FieldDefinition| plan::read_tags(field, &facts.snapshot, &facts.profile);
            let project = |chain: &[(String, EditAction)], field: &FieldDefinition| {
                let mut edits = chain.iter().filter(|(id, _)| *id == field.id);
                edits.try_fold(on_disk(field), |values, (_, earlier)| {
                    plan::apply_to_tags(earlier, &values, field)
                })
            };
            // A chain that cannot be applied is reported with the first action, below.
            let held = project(&chain, field).unwrap_or_else(|_| on_disk(field));
            let actions = match actions_of(place, &held) {
                Ok(actions) => actions,
                Err(why) => {
                    report.not_staged.push((shown, why));
                    continue;
                }
            };
            'actions: for action in &actions {
                // What this photo's flat field gets and loses (what an error here means is reported
                // by the action's own field).
                let paired = flat_field.map_or_else(Vec::new, |flat| {
                    let held = project(&chain, field);
                    let after = held.clone().and_then(|held| plan::apply_to_tags(action, &held, field));
                    let (Ok(held), Ok(after), Ok(flat_now)) = (held, after, project(&chain, flat)) else {
                        return Vec::new();
                    };
                    let of_others = |of: &dyn Fn(&FieldDefinition) -> Vec<FieldValue>| -> Vec<FieldValue> {
                        others.iter().flat_map(|other| of(other)).collect()
                    };
                    let mut paths_on_disk = on_disk(field);
                    paths_on_disk.extend(of_others(&on_disk));
                    let actions = plan::flat_actions(&plan::PathChange {
                        held: &held,
                        after: &after,
                        others: &of_others(&|other| project(&chain, other).unwrap_or_else(|_| on_disk(other))),
                        flat: &flat_now,
                        flat_on_disk: &on_disk(flat),
                        paths_on_disk: &paths_on_disk,
                    });
                    actions.into_iter().map(|action| (flat, action)).collect()
                });
                for (target, action) in std::iter::once((field, action.clone())).chain(paired) {
                    refusal = target
                        .refusal_in(&facts.snapshot, &facts.profile)
                        .or_else(|| target.refuses_action(&action))
                        .or_else(|| target.refusal_in_structure(&facts.structure));
                    if refusal.is_some() {
                        break 'actions;
                    }
                    let shown = |values: &[FieldValue]| values.first().cloned().unwrap_or(FieldValue::Missing);
                    let projected = project(&chain, target);
                    let expected = projected
                        .clone()
                        .and_then(|values| plan::apply_to_tags(&action, &values, target));
                    match (projected, expected) {
                        (Ok(projected), Ok(expected)) if projected == expected => {}
                        (Ok(_), Ok(expected)) => {
                            refusal = plan::unstorable(target, &expected, &facts.profile);
                            if refusal.is_some() {
                                break 'actions;
                            }
                            chain.push((target.id.clone(), action.clone()));
                            made.push(StagedOperation {
                                id: new_id()?,
                                action_id: action_id.clone(),
                                path: facts.path.clone(),
                                field_id: target.id.clone(),
                                field_label: target.label.clone(),
                                field_fingerprint: target.fingerprint(),
                                library_fingerprint: library_fingerprint.map(str::to_string),
                                action,
                                before: shown(&on_disk(target)),
                                expected: shown(&expected),
                                source: facts.revision.clone(),
                                staged_by: self.staged_by.clone(),
                                created_ms: now_ms(),
                                seq: 0,
                            });
                        }
                        (Err(found), _) | (_, Err(found)) => {
                            refusal = Some(found);
                            break 'actions;
                        }
                    }
                }
            }
            // All of a photo's new operations, or none of them.
            match refusal {
                Some(refusal) => report.not_staged.push((shown, refusal.into())),
                None if made.is_empty() => report.unchanged.push(shown),
                None => report.staged.extend(made),
            }
        }
        // One database transaction for the whole action. If it fails, nothing is staged. An
        // operation that is being edited goes only when its replacement was not refused.
        let replaced = if report.not_staged.is_empty() { replaced } else { &[] };
        self.store.stage_replacing(&report.staged, replaced)?;
        Ok(report)
    }

    /// The staged operations that are not yet written or discarded, in staging order.
    pub fn pending(&self) -> Result<Vec<StagedOperation>> {
        self.store.staged()
    }

    /// The photos that staged turns show turned: by how many quarters clockwise, against
    /// the version of the photo that they were staged on. A photo turned back as it was is not listed.
    pub fn staged_turns(&self) -> Result<Vec<StagedTurn>> {
        let mut turns: Vec<StagedTurn> = Vec::new();
        let mut of_photo: Vec<(&str, &StagedOperation, &StagedOperation)> = Vec::new();
        let staged = self.store.staged()?;
        for op in staged.iter().filter(|op| op.field_id == plan::ORIENTATION_FIELD) {
            match of_photo.iter_mut().find(|(path, ..)| *path == op.path) {
                Some((_, _, last)) => *last = op,
                None => of_photo.push((&op.path, op, op)),
            }
        }
        for (path, first, last) in of_photo {
            let Some(quarters) = plan::quarter_turns(&first.before, &last.expected).filter(|q| *q > 0) else {
                continue;
            };
            turns.push(StagedTurn {
                path: path.to_string(),
                quarters,
                size: first.source.identity.size,
                mtime_ns: first.source.identity.mtime_ns,
            });
        }
        Ok(turns)
    }

    /// How many there are, without reading them.
    pub fn pending_count(&self) -> Result<usize> {
        self.store.staged_count()
    }

    /// Discards staged operations, photo by photo under its writer lock. The operations of a
    /// photo that is being written stay. The photos are not touched.
    pub fn discard(&self, operation_ids: &[String]) -> Result<DiscardReport> {
        let chosen: HashSet<&str> = operation_ids.iter().map(String::as_str).collect();
        let mut report = DiscardReport::default();
        for (path, mut operations) in self.pending_by_photo()? {
            operations.retain(|op| chosen.contains(op.id.as_str()));
            if let Some(why) = operations.iter().find_map(|op| self.may_take_back(op).err()) {
                report.not_discarded.push((path.clone(), why.into()));
                operations.retain(|op| self.may_take_back(op).is_ok());
            }
            let ids: Vec<String> = operations.into_iter().map(|op| op.id).collect();
            if ids.is_empty() {
                continue;
            }
            match self.hold(Path::new(&path)) {
                // What was written just before is not staged any more, and is not counted.
                Ok(_lock) => report.discarded += self.store.set_operation_state(&ids, "discarded", None)?,
                Err(why) => report.not_discarded.push((path, why)),
            }
        }
        Ok(report)
    }

    fn pending_by_photo(&self) -> Result<Vec<(String, Vec<StagedOperation>)>> {
        let mut order: Vec<String> = Vec::new();
        let mut groups: BTreeMap<String, Vec<StagedOperation>> = BTreeMap::new();
        for op in self.store.staged()? {
            if !groups.contains_key(&op.path) {
                order.push(op.path.clone());
            }
            groups.entry(op.path.clone()).or_default().push(op);
        }
        Ok(order
            .into_iter()
            .filter_map(|path| groups.remove(&path).map(|ops| (path, ops)))
            .collect())
    }

    /// The folder is opened anew: what its last check said is not shown any more.
    pub fn forget_folder(&self, folder: &Path) {
        self.folders.forget(folder);
    }

    /// Moves the clock of the folder checks on by `by`, as if that time had passed: a passed check
    /// holds for [`commit::FOLDER_CHECK_HOLDS`]. For tests.
    pub fn pass_time(&self, by: std::time::Duration) {
        self.folders.pass_time(by);
    }

    /// Plans every photo with staged operations against what is on disk now, and summarises the
    /// batch. No photo and no staged edit is touched. The folders of the photos that will change
    /// are checked as the write checks them, with files that are gone again afterwards.
    pub fn review(&self) -> Result<Review> {
        self.review_of(&|_| true)
    }

    /// The same for the photos (paths) that `which` says yes to, and no look at the others.
    pub fn review_of(&self, which: &dyn Fn(&str) -> bool) -> Result<Review> {
        self.folders.begin_action();
        let mut plans = Vec::new();
        let mut free_bytes: Option<u64> = None;
        for (path, operations) in self.pending_by_photo()? {
            if !which(&path) {
                continue;
            }
            let photo = Path::new(&path);
            let mut plan = match commit::plan_photo(self.backend.as_ref(), photo, &self.fields, &operations) {
                Ok((_, plan)) => plan,
                Err(_) if fsops::identity(photo).ok().flatten().is_none() => conflict_plan(
                    &path,
                    &operations,
                    crate::model::ConflictCode::SourceMissing,
                    "This photo is not there any more.",
                ),
                Err(e) => {
                    let mut plan = conflict_plan(&path, &operations, crate::model::ConflictCode::SourceChanged, "");
                    plan.state = PlanState::Refused(Refusal::new(
                        crate::model::RefusalCode::BackendUnavailable,
                        format!("This photo could not be read: {}", e.message),
                    ));
                    plan
                }
            };
            if plan.state == PlanState::Change
                && let Some(folder) = photo.parent()
                && let Err(refusal) = self
                    .with_context(|ctx| commit::admit(ctx, folder, photo))
                    .and_then(|_| commit::hold_name(photo))
            {
                plan.state = PlanState::Refused(refusal);
            }
            if plan.state == PlanState::Change
                && let Some(free) = photo.parent().and_then(|folder| fsops::free_bytes(folder).ok())
            {
                free_bytes = Some(free_bytes.map_or(free, |least| least.min(free)));
            }
            plans.push(plan);
        }
        let impact = plan::impact(&plans);
        Ok(Review {
            plans,
            impact,
            free_bytes,
            clone_available: false,
        })
    }

    /// Writes every photo that has staged operations: one transaction per photo (SPEC.md §9), a
    /// few photos in flight at once ([`PHOTOS_IN_FLIGHT`]). `cancel` is looked at before each photo
    /// starts; a cancelled write finishes the photos in flight and rolls nothing back. `progress` is
    /// called after each photo, in the order of the photos, on the calling thread.
    pub fn write(&self, cancel: &AtomicBool, progress: &mut dyn FnMut(&str, &FileOutcome)) -> Result<WriteReport> {
        self.write_of(&|_| true, cancel, progress)
    }

    /// The same for the photos (paths) that `which` says yes to. What is pending for the others
    /// stays pending, and they are not looked at.
    pub fn write_of(
        &self,
        which: &dyn Fn(&str) -> bool,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, &FileOutcome),
    ) -> Result<WriteReport> {
        self.folders.begin_action();
        let mut groups = self.pending_by_photo()?;
        groups.retain(|(path, _)| which(path));
        let batch_id = self.store.begin_batch("write")?;
        let mut report = WriteReport {
            batch_id: batch_id.clone(),
            files: Vec::new(),
            not_started: Vec::new(),
            unrecorded: None,
        };
        let fields = &self.fields;
        let started = self.with_context(|ctx| {
            in_flight(
                &groups,
                |(_, operations)| operations.iter().map(|op| op.source.identity.size).max().unwrap_or(0),
                cancel,
                |(path, operations)| commit::write_file(ctx, &batch_id, Path::new(path), fields, operations),
                |(path, _), outcome| {
                    progress(path, &outcome);
                    report.files.push((path.clone(), outcome));
                },
            )
        });
        report.not_started = groups[started..].iter().map(|(path, _)| path.clone()).collect();
        let summary = serde_json::json!({
            "committed": report.count(|o| matches!(o, FileOutcome::Committed { .. })),
            "no_op": report.count(|o| matches!(o, FileOutcome::NoOp)),
            "refused": report.count(|o| matches!(o, FileOutcome::Refused(_))),
            "conflict": report.count(|o| matches!(o, FileOutcome::Conflict(_))),
            "failed": report.count(|o| matches!(o, FileOutcome::Failed(_))),
            "needs_recovery": report.count(|o| matches!(o, FileOutcome::NeedsRecovery { .. })),
            "not_started": report.not_started.len(),
        });
        // Photos may have been written by now: a store that fails here loses none of what is said of
        // them (SPEC.md §8.1 "Storage errors are shown").
        report.unrecorded = self.store.finish_batch(&batch_id, &summary).err();
        // FastTagger's own folders next to the photos go where the batch left them empty: where no
        // copy is kept after a write, its copies were removed one by one as their writes were
        // committed, and a committed write leaves no staging folder (SPEC.md §8.8). What a write
        // that did not commit left there stays, with its folders.
        let mut folders: Vec<&Path> = report
            .files
            .iter()
            .filter_map(|(path, _)| Path::new(path).parent())
            .collect();
        folders.sort();
        folders.dedup();
        for folder in folders {
            commit::remove_empty_work_folders(folder, &batch_id);
        }
        Ok(report)
    }

    fn with_context<T>(&self, work: impl FnOnce(&CommitContext<'_>) -> T) -> T {
        let lock_dir = self.lock_dir();
        let fault = self.fault.as_deref();
        let ctx = CommitContext {
            store: &self.store,
            backend: self.backend.as_ref(),
            lock_dir: &lock_dir,
            folders: &self.folders,
            preparing: &self.preparing,
            keep_originals: self.settings.keep_originals,
            fault: fault.map(|f| f as &(dyn Fn(Step) -> Result<()> + Sync)),
        };
        work(&ctx)
    }

    /// The space that writing everything pending may need, next to the space there is. It reads
    /// file sizes only, so it is cheap enough to show after every staging.
    pub fn space_estimate(&self) -> Result<SpaceEstimate> {
        self.space_estimate_of(&|_| true)
    }

    /// The same for the photos (paths) that `which` says yes to.
    pub fn space_estimate_of(&self, which: &dyn Fn(&str) -> bool) -> Result<SpaceEstimate> {
        let mut impact = BatchImpact::default();
        let mut folders: Vec<PathBuf> = Vec::new();
        for path in self.store.staged_paths()? {
            if !which(&path) {
                continue;
            }
            let photo = Path::new(&path);
            let Ok(Some(identity)) = fsops::identity(photo) else {
                continue;
            };
            impact.will_change += 1;
            impact.bytes_to_retain += identity.size;
            impact.largest_file = impact.largest_file.max(identity.size);
            if let Some(folder) = photo.parent()
                && !folders.iter().any(|known| known == folder)
            {
                folders.push(folder.to_path_buf());
            }
        }
        let free_bytes = folders.iter().filter_map(|folder| fsops::free_bytes(folder).ok()).min();
        Ok(SpaceEstimate {
            files: impact.will_change,
            needed_bytes: if impact.will_change == 0 {
                0
            } else {
                impact.peak_bytes()
            },
            free_bytes,
            clone_available: false,
        })
    }

    /// Reconciles interrupted transactions with what is on disk (SPEC.md §8.9).
    /// The application calls it when it starts. It never replays a replace.
    pub fn recover(&self) -> Result<Vec<Recovered>> {
        self.with_context(commit::recover)
    }

    /// Settles the renames and moves of photos that were interrupted. The application calls it when
    /// it starts, before [`Engine::recover`]. It touches no photo.
    pub fn recover_moves(&self) -> Result<Vec<RecoveredMove>> {
        self.folders.begin_action();
        self.with_context(files::recover)
    }

    /// Renames, copies, moves or trashes photos, one by one (FPT's Rename, Copy to, Move to and
    /// Delete, SPEC.md §3.2). What FastTagger keeps of a photo follows it. `cancel` is looked at
    /// between photos; `progress` is called after each.
    pub fn file_operation(
        &self,
        operation: &FileOperation,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<FilesReport> {
        self.folders.begin_action();
        self.with_context(|ctx| files::run(ctx, operation, self.home_trash.as_deref(), cancel, progress))
    }

    /// Puts trashed photos into this folder of a test's own instead of the system's trash, on every
    /// platform (see [`fsops::trash`]). Only tests and a `ui-test` build name one.
    pub fn set_home_trash(&mut self, folder: Option<PathBuf>) {
        self.home_trash = folder;
    }

    /// The transactions that wait for the user's decision, for the Recovery view.
    pub fn recovery_items(&self) -> Result<Vec<RecoveryItem>> {
        let mut items = Vec::new();
        for record in self.store.transactions_for_review()? {
            // The list is shown often, so it looks at names and sizes only. Whether the copy is
            // exact is checked, by its content, when the user asks for it to be put back.
            let missing = fsops::identity(Path::new(&record.path)).is_ok_and(|found| found.is_none());
            // The copy that FastTagger retained, or the photo itself where a Windows replace
            // moved it aside.
            let copy_is_there = [&record.backup_path, &record.api_backup_path]
                .into_iter()
                .flatten()
                .any(|copy| {
                    fsops::identity(Path::new(copy))
                        .ok()
                        .flatten()
                        .is_some_and(|found| found.regular && found.size == record.source.identity.size)
                });
            items.push(RecoveryItem {
                can_put_back: missing && copy_is_there,
                transaction_id: record.id,
                path: record.path,
                kind: record.kind,
                state: record.state,
                detail: record.detail,
            });
        }
        Ok(items)
    }

    /// Carries out the user's decision for a transaction of the Recovery view.
    pub fn resolve(&self, transaction_id: &str, resolution: Resolution) -> Result<Recovered> {
        self.folders.begin_action();
        self.with_context(|ctx| commit::resolve(ctx, transaction_id, resolution))
    }

    /// What FastTagger's own folder next to the photos of `folder` holds that no record refers
    /// to, and the replace-backups found among the photos. Read-only.
    pub fn inventory(&self, folder: &Path) -> Result<Inventory> {
        commit::inventory(&self.store, folder)
    }

    /// Removes the leftover working folders next to the photos of `folder` that no open or
    /// unreviewed transaction refers to. An explicit user action; retained originals stay.
    pub fn clean_staging(&self, folder: &Path) -> Result<usize> {
        commit::clean_staging(&self.store, folder)
    }

    /// What is retained next to the photos of `folder`, as it is on disk: by batch, and the
    /// copies without a record. Read-only.
    pub fn retained(&self, folder: &Path) -> Result<Retained> {
        commit::retained(&self.store, folder)
    }

    /// Every folder that has retained originals by the records, the one with the most bytes
    /// first. The folders themselves are not looked into. `except` (the open folders, which
    /// [`Engine::retained`] looks into) are left out.
    pub fn retained_folders(&self, except: &[PathBuf]) -> Result<Vec<RetainedFolder>> {
        let mut folders: HashMap<PathBuf, (HashSet<String>, HashSet<String>, usize, u64)> = HashMap::new();
        for (photo, batch, bytes) in self.store.backup_sizes()? {
            let Some(folder) = Path::new(&photo).parent().map(Path::to_path_buf) else {
                continue;
            };
            let (batches, photos, copies, sum) = folders.entry(folder).or_default();
            batches.insert(batch);
            photos.insert(photo);
            *copies += 1;
            *sum += bytes;
        }
        // One folder can be spelled in several ways; it is compared by what it is.
        let identity = |folder: &Path| {
            let found = std::fs::canonicalize(folder).ok()?;
            let found = fsops::identity(&found).ok()??;
            Some((found.volume, found.file))
        };
        let excepted: Vec<_> = except.iter().filter_map(|folder| identity(folder)).collect();
        let mut list: Vec<RetainedFolder> = folders
            .into_iter()
            .filter_map(|(folder, (batches, photos, copies, bytes))| {
                let here = identity(&folder);
                let is_excepted = except.contains(&folder) || here.is_some_and(|here| excepted.contains(&here));
                (!is_excepted).then(|| RetainedFolder {
                    folder: folder.to_string_lossy().into_owned(),
                    batches: batches.len(),
                    photos: photos.len(),
                    copies,
                    bytes,
                    there: here.is_some(),
                })
            })
            .collect();
        list.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.folder.cmp(&b.folder)));
        Ok(list)
    }

    /// Removes these retained originals for good, one by one, because the user asked for exactly
    /// these (SPEC.md §8.8 "Cleanup is explicit"). One that an open transaction or an unreviewed
    /// recovery item needs is kept, and so is one that cannot be established to be the recorded
    /// copy. `cancel` is looked at between copies; `progress` is called after each.
    pub fn remove_retained(
        &self,
        backup_ids: &[String],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<RemovalReport> {
        let photos: HashMap<String, String> = self
            .store
            .backups_of_ids(backup_ids)?
            .into_iter()
            .map(|backup| (backup.id, backup.original_path))
            .collect();
        let mut report = RemovalReport::default();
        self.with_context(|ctx| {
            for (done, id) in backup_ids.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    report.not_started = backup_ids.len() - done;
                    break;
                }
                let photo = photos.get(id).unwrap_or(id).clone();
                match commit::remove_retained(ctx, id) {
                    Ok(Removal::Removed { bytes }) => {
                        report.removed += 1;
                        report.bytes += bytes;
                    }
                    Ok(Removal::Kept { why }) => report.kept.push((photo, why)),
                    Err(e) => report.kept.push((photo, e.into())),
                }
                progress(done + 1);
            }
        });
        Ok(report)
    }

    /// Removes the photos that the replaces of these transactions kept next to the new ones
    /// (Windows), one by one, because the user asked for exactly these. The conditions are those
    /// of a write ([`commit::remove_replaced`]); what does not meet them is kept.
    pub fn remove_replaced(
        &self,
        transaction_ids: &[String],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<RemovalReport> {
        let mut report = RemovalReport::default();
        self.with_context(|ctx| {
            for (done, id) in transaction_ids.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    report.not_started = transaction_ids.len() - done;
                    break;
                }
                match commit::remove_replaced(ctx, id) {
                    Ok(Removal::Removed { bytes }) => {
                        report.removed += 1;
                        report.bytes += bytes;
                    }
                    Ok(Removal::Kept { why }) => report.kept.push((self.photo_of(id), why)),
                    Err(e) => report.kept.push((self.photo_of(id), e.into())),
                }
                progress(done + 1);
            }
        });
        Ok(report)
    }

    /// The photo of a transaction, or its ID when there is no record of it.
    fn photo_of(&self, transaction_id: &str) -> String {
        match self.store.transaction(transaction_id) {
            Ok(Some(record)) => record.path,
            _ => transaction_id.to_string(),
        }
    }

    /// Puts a replace-backup (by its path, [`commit::ApiBackup`]) back at its original's place when
    /// nothing is there.
    pub fn recover_api_backup(&self, backup: &Path) -> Result<()> {
        self.folders.begin_action();
        self.with_context(|ctx| commit::recover_api_backup(ctx, backup))
    }

    /// The retained original of the latest write of this photo that is still in effect.
    pub fn last_write(&self, photo: &Path) -> Result<Option<BackupRecord>> {
        match photo.to_str() {
            Some(path) => self.store.last_write_backup(path),
            None => Ok(None),
        }
    }

    /// The latest write of this photo that is still in effect has no copy of its original any
    /// more: the settings kept none after the write (SPEC.md §8.8), or the user had it removed. It
    /// cannot be restored, and the window says why.
    pub fn no_copy_of_last_write(&self, photo: &Path) -> Result<bool> {
        match photo.to_str() {
            Some(path) => Ok(self
                .store
                .latest_write_backup(path)?
                .is_some_and(|backup| backup.removed_ms.is_some())),
            None => Ok(false),
        }
    }

    /// Restore last write: puts back the retained original of this photo's latest write.
    pub fn restore_last_write(&self, photo: &Path) -> Result<RestoreReport> {
        let Some(original) = self.last_write(photo)? else {
            if self.no_copy_of_last_write(photo)? {
                return Err(Error::invalid(NO_COPY_OF_LAST_WRITE));
            }
            return Err(Error::invalid(
                "FastTagger has no retained original of a write of this photo that is still in effect",
            ));
        };
        self.restore(&[original], &AtomicBool::new(false), &mut |_, _| {})
    }

    /// The last write batch that still has originals to restore, for "Restore batch". `None` when
    /// the user had the originals of the last one removed: an older one is not the last write.
    pub fn restorable_batch(&self) -> Result<Option<RestorableBatch>> {
        self.restorable_batch_of(&|_| true)
    }

    /// The same, of the photos (paths) that `which` says yes to: `None` also when the last write
    /// has originals of other photos only.
    pub fn restorable_batch_of(&self, which: &dyn Fn(&str) -> bool) -> Result<Option<RestorableBatch>> {
        let Some(batch_id) = self.store.last_batch_with_backups("write")? else {
            return Ok(None);
        };
        let retained: Vec<BackupRecord> = self
            .store
            .backups_of_batch(&batch_id)?
            .into_iter()
            .filter(|backup| backup.state == "retained" && backup.removed_ms.is_none() && which(&backup.original_path))
            .collect();
        if retained.is_empty() {
            return Ok(None);
        }
        Ok(Some(RestorableBatch {
            created_ms: self.store.batch(&batch_id)?.map_or(0, |batch| batch.created_ms),
            files: retained.len(),
            bytes: retained.iter().map(|backup| backup.size).sum(),
            batch_id,
        }))
    }

    /// Restore batch: every photo that a write batch committed gets its retained original back,
    /// each in a transaction of its own. A photo that already is its original is skipped; one
    /// that is not what the write left there is a conflict and stays as it is.
    pub fn restore_batch(
        &self,
        batch_id: &str,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, &FileOutcome),
    ) -> Result<RestoreReport> {
        self.restore_batch_of(batch_id, &|_| true, cancel, progress)
    }

    /// The same for the photos (paths) of the batch that `which` says yes to. The others stay as
    /// they are and are not looked at.
    pub fn restore_batch_of(
        &self,
        batch_id: &str,
        which: &dyn Fn(&str) -> bool,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, &FileOutcome),
    ) -> Result<RestoreReport> {
        if self.store.batch(batch_id)?.is_none() {
            return Err(Error::invalid("there is no such batch"));
        }
        let mut originals: Vec<BackupRecord> = self
            .store
            .backups_of_batch(batch_id)?
            .into_iter()
            .filter(|backup| {
                backup.committed_sha256.is_some() && backup.removed_ms.is_none() && which(&backup.original_path)
            })
            .collect();
        // In the order of the photos' paths: the write had several photos in flight, and retained
        // their originals in the order in which they came to it.
        originals.sort_by(|one, other| one.original_path.cmp(&other.original_path));
        self.restore(&originals, cancel, progress)
    }

    fn restore(
        &self,
        originals: &[BackupRecord],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, &FileOutcome),
    ) -> Result<RestoreReport> {
        self.folders.begin_action();
        let batch_id = self.store.begin_batch("restore")?;
        let mut report = RestoreReport {
            batch_id: batch_id.clone(),
            files: Vec::new(),
            not_started: Vec::new(),
            unrecorded: None,
        };
        let started = self.with_context(|ctx| {
            in_flight(
                originals,
                |original| original.size,
                cancel,
                |original| commit::restore_file(ctx, &batch_id, original),
                |original, outcome| {
                    progress(&original.original_path, &outcome);
                    report.files.push((original.original_path.clone(), outcome));
                },
            )
        });
        report.not_started = originals[started..]
            .iter()
            .map(|original| original.original_path.clone())
            .collect();
        let summary = serde_json::json!({
            "restored": report.restored(),
            "skipped": report.skipped(),
            "conflict": report.conflicted(),
            "failed": report.failed(),
            "not_started": report.not_started.len(),
        });
        // As in `write`: what was restored is said all the same.
        report.unrecorded = self.store.finish_batch(&batch_id, &summary).err();
        Ok(report)
    }
}

/// How many photos of a write or a restore are in flight at most: each in a transaction of its own
/// (SPEC.md §9), on a thread of its own, so that the waits of one on a share overlap those of the
/// others. On a share every call of the file system is a round trip to the server, and a transaction
/// is mostly such waits: about 95 of them for a write that SPEC.md §9 requires of each photo, 10 s
/// at the 90 ms of a NAS over the internet. Measured on a stand-in of such a NAS, a batch of 10 took
/// per photo 10.7 s one at a time, 4.3 s with 4 in flight, 3.6 s with 6 and 3.7 s with 8; on a local
/// disk 4 and 6 were alike, two to three times as fast as one at a time.
pub const PHOTOS_IN_FLIGHT: usize = 6;

/// How many bytes of photos are in flight at most: a transaction holds a photo's bytes about twice.
/// A photo that would bring them past it waits until the photos before it are done, unless it is the
/// only one.
const BYTES_IN_FLIGHT: u64 = 256 * 1024 * 1024;

/// Runs `each` of the photos `items`, up to [`PHOTOS_IN_FLIGHT`] of them at once (and
/// [`BYTES_IN_FLIGHT`] of their `size`), each on a thread of its own, which is named after the photo's
/// place among them (`photo 0` for the first: a panic names it, and a test's failure injection can
/// tell the photos apart by it), and gives each outcome to `done` on the calling thread, in the order
/// of the photos. A photo starts only when the photos before it that are not done, and therefore not
/// given to `done`, leave room: while `done` waits, no photo starts. `cancel` is looked at before each
/// photo starts (SPEC.md §8.10: no new file is scheduled, and those in flight are finished).
/// Returns how many photos started: the first ones; the others did not. When it returns (or
/// unwinds), the thread of each photo has ended: each is joined.
fn in_flight<T: Sync>(
    items: &[T],
    size: impl Fn(&T) -> u64,
    cancel: &AtomicBool,
    each: impl Fn(&T) -> FileOutcome + Sync,
    mut done: impl FnMut(&T, FileOutcome),
) -> usize {
    type Ended = std::thread::Result<FileOutcome>;
    let (finished, ended) = std::sync::mpsc::channel::<(usize, Ended)>();
    let each = &each;
    std::thread::scope(|threads| {
        let (mut started, mut given, mut bytes) = (0, 0, 0);
        let mut waiting: BTreeMap<usize, Ended> = BTreeMap::new();
        // `thread::scope` alone waits only for the end of each photo's closure, not for the end of
        // its thread: a thread whose handle is not joined is detached, and it can still run (its
        // thread-local destructors, its exit) after the scope has returned. So each
        // thread is joined: as soon as its photo has answered, and the rest when this ends.
        let mut running = Running(BTreeMap::new());
        loop {
            while let Some(item) = items.get(started) {
                let room =
                    started == given || (started - given < PHOTOS_IN_FLIGHT && bytes + size(item) <= BYTES_IN_FLIGHT);
                if !room || cancel.load(Ordering::SeqCst) {
                    break;
                }
                bytes += size(item);
                let (at, finished) = (started, finished.clone());
                // A photo whose code panics (a test build: the product aborts) ends the write here,
                // once the photos in flight beside it are done: `thread::scope` waits for them.
                let spawned =
                    std::thread::Builder::new()
                        .name(format!("photo {at}"))
                        .spawn_scoped(threads, move || {
                            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| each(item)));
                            let _ = finished.send((at, outcome));
                        });
                match spawned {
                    Ok(thread) => {
                        running.0.insert(at, thread);
                    }
                    // Without a thread the photo is not begun, and stays as it is.
                    Err(e) => {
                        let failed = Error::internal(format!("no thread could be started for the photo: {e}"));
                        waiting.insert(at, Ok(FileOutcome::Failed(failed)));
                    }
                }
                started += 1;
            }
            if given == started {
                return started;
            }
            if !waiting.contains_key(&given) {
                // `finished` itself is kept here, so this only ends with an answer of a photo in flight.
                let Ok((at, outcome)) = ended.recv() else {
                    return started;
                };
                // The answer is the last thing that the photo's thread does.
                running.join(at);
                waiting.insert(at, outcome);
            }
            while let Some(outcome) = waiting.remove(&given) {
                let item = &items[given];
                bytes -= size(item);
                given += 1;
                match outcome {
                    Ok(outcome) => done(item, outcome),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        }
    })
}

/// The threads of the photos in flight that are not joined yet, by the photo's place. Joins each
/// that is left when it is dropped: when [`in_flight`] returns or unwinds.
struct Running<'scope>(BTreeMap<usize, std::thread::ScopedJoinHandle<'scope, ()>>);

impl Running<'_> {
    /// Waits for the end of the thread of the photo `at`. The photo's own panic is caught in the
    /// thread and given as its outcome, so the thread itself ends without one.
    fn join(&mut self, at: usize) {
        if let Some(thread) = self.0.remove(&at) {
            let _ = thread.join();
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        while let Some((_, thread)) = self.0.pop_first() {
            let _ = thread.join();
        }
    }
}

fn conflict_plan(path: &str, operations: &[StagedOperation], code: crate::model::ConflictCode, message: &str) -> Plan {
    let source = operations
        .first()
        .map(|op| op.source.clone())
        .unwrap_or(crate::model::VerifiedRevision {
            identity: crate::model::FileIdentity {
                volume: 0,
                file: 0,
                links: 0,
                size: 0,
                mtime_ns: 0,
                mode: 0,
                regular: false,
            },
            sha256: String::new(),
        });
    Plan {
        path: path.to_string(),
        source,
        operation_ids: operations.iter().map(|op| op.id.clone()).collect(),
        changes: Vec::new(),
        footprint: plan::Footprint::nothing(),
        state: PlanState::Conflict(crate::model::Conflict::new(code, message)),
    }
}

// ---------------------------------------------------------------------------------------------
// The self-test

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckResult {
    Pass,
    Fail,
    /// The check could not run here. Not a pass.
    NotRun,
}

/// One line of the self-test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub result: CheckResult,
    /// What was found. It never holds a user's file name or metadata value.
    pub detail: String,
}

/// The result of `--selftest` and of the Diagnostics screen (SPEC.md §14.3, §18.1): the app, its
/// metadata backend and the local state, checked without touching any photo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelfTest {
    pub app_version: String,
    pub backend: BackendDiagnostics,
    pub platform: String,
    pub checks: Vec<Check>,
}

/// The name of this build's platform, as the gate record has it; `None` for one that
/// FastTagger is not made for (SPEC.md §1.1 "Targets").
pub fn platform_id() -> Option<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64")
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("macos-arm64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x64")
    } else {
        None
    }
}

impl SelfTest {
    /// Every check ran and passed. A check that could not run is not a pass.
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.result == CheckResult::Pass)
    }

    fn record(&mut self, name: &str, result: Result<String>) {
        let (result, detail) = match result {
            Ok(detail) => (CheckResult::Pass, detail),
            Err(e) => (CheckResult::Fail, e.message),
        };
        self.checks.push(Check {
            name: name.to_string(),
            result,
            detail,
        });
    }
}

/// Checks the store in `data_dir`, and makes one complete write. It writes only inside a folder of
/// its own in the application data folder, on a picture that it generates itself: never a photo.
pub fn selftest(data_dir: &Path) -> SelfTest {
    let mut report = SelfTest {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        backend: NativeBackend.diagnostics(),
        platform: platform_id().unwrap_or("unsupported").to_string(),
        checks: Vec::new(),
    };
    report.record(
        "store",
        Store::open(data_dir).and_then(|store| {
            let check = store.quick_check()?;
            if check != "ok" {
                return Err(Error::new(ErrorKind::Store, check));
            }
            Ok(format!(
                "schema {} in journal mode {}, consistency check ok",
                store.schema_version()?,
                store.journal_mode()?
            ))
        }),
    );
    match write_round_trip(data_dir) {
        Ok(Ok(detail)) => report.record("write transaction", Ok(detail)),
        Err(e) => report.record("write transaction", Err(e)),
        Ok(Err(refusal)) => report.checks.push(Check {
            name: "write transaction".to_string(),
            result: CheckResult::NotRun,
            detail: format!(
                "no test write was made, because the application data folder is one that photos would not be changed in: {}",
                refusal.message
            ),
        }),
    }
    report
}

/// The whole pipeline on a generated picture in a folder of its own: stage (the picture's bytes
/// stay the same), write (prepare, verify, commit), read back. The refusal when the folder is one
/// that FastTagger does not write in. The folder is removed again.
fn write_round_trip(data_dir: &Path) -> Result<std::result::Result<String, Refusal>> {
    // Nothing is made in a place where the store is refused.
    if let Some(why) = crate::store::prepare(data_dir)? {
        return Ok(Err(commit::not_the_only_writer(&why)));
    }
    let work = data_dir.join(format!("selftest-{}", new_id()?));
    crate::store::create_private_dir(&work)?;
    let outcome = (|| {
        if let Err(refusal) = commit::admit_folder(&work, &|_| Ok(())) {
            return Ok(Err(refusal));
        }
        let photo = work.join("selftest.jpg");
        let spec = synth::JpegSpec {
            segments: vec![synth::xmp_segment(&synth::xmp_packet(&["selftest before"]))?],
            ..Default::default()
        };
        let original = synth::jpeg(&spec)?;
        std::fs::write(&photo, &original).map_err(|e| Error::io("writing the self-test picture", &photo, &e))?;
        let engine = Engine::open(&work.join("state"))?;
        let staged = engine.stage(&StageRequest {
            files: vec![photo.clone()],
            field_id: "keywords".to_string(),
            text: "+++selftest after".to_string(),
        })?;
        let unchanged =
            std::fs::read(&photo).map_err(|e| Error::io("reading the self-test picture", &photo, &e))? == original;
        if staged.staged.len() != 1 || !unchanged {
            return Err(Error::internal(
                "staging did not record exactly one edit, or it changed the picture",
            ));
        }
        let written = engine.write(&AtomicBool::new(false), &mut |_, _| {})?;
        let committed = written.count(|o| matches!(o, FileOutcome::Committed { .. })) == 1;
        let read_back = engine.view(&photo)?.text("keywords");
        if !committed || read_back != "selftest before; selftest after;" {
            return Err(Error::internal(
                "the test write did not succeed, or the picture did not read back as written",
            ));
        }
        Ok(Ok(
            "staged without changing the picture, then prepared, verified, written and read back".to_string(),
        ))
    })();
    // The folder holds only what this function put into it (by every name that its listing gives).
    let _ = fsops::remove_own_tree(&work);
    outcome
}
