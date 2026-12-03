//! Tests of the window without a display (SPEC.md §12.4): the real window, the real worker,
//! the product's metadata backend, synthetic photos. Input goes in as key and pointer events at the
//! places where the elements are, and elements are found by their accessible names, so what a test
//! finds is what a screen reader finds. Nothing is drawn into a picture; how the window looks is seen
//! in the screenshots (docs/SCREENSHOTS.md).

use eframe::egui::accesskit::Action;
use eframe::egui::{Event, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fasttagger::app::{About, App, AppConfig, FilePicker, FileRequest, FolderPicker, Page, Seen};
use fasttagger::worker::{Evt, WorkerConfig};
use fasttagger_core::commit::{FileOutcome, Step};
use fasttagger_core::engine::{Engine, KeywordFileSetting, PHOTOS_IN_FLIGHT, PhotoView, Settings, StageRequest};
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::keywords::Options;
use fasttagger_core::thumbs::FolderEvent;
use fasttagger_core::{Error, synth};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// About and the self-test.
#[path = "window/about.rs"]
mod about;
/// What an agent staged.
#[path = "window/agent.rs"]
mod agent;
#[path = "window/arrange.rs"]
mod arrange;
/// The Preview and Information boxes.
#[path = "window/boxes.rs"]
mod boxes;
/// The Command Builder.
#[path = "window/commands.rs"]
mod commands;
#[path = "window/fast_tagger.rs"]
mod fast_tagger;
#[path = "window/fields.rs"]
mod fields;
/// Rename, copy, move, delete, and photos for other programs.
#[path = "window/files.rs"]
mod files;
/// The page that imports FastPhotoTagger's settings.
#[path = "window/import.rs"]
mod import;
#[path = "window/larger.rs"]
mod larger;
/// The menu of photos and the keys (F1).
#[path = "window/menu.rs"]
mod menu;
/// View All Metadata.
#[path = "window/metadata.rs"]
mod metadata;
#[path = "window/multitag.rs"]
mod multitag;
/// Portable use: the settings in a file next to the program.
#[path = "window/portable.rs"]
mod portable;
/// The user's real trash, which no window test puts a photo into.
#[path = "../../fasttagger-core/tests/common/real_trash.rs"]
mod real_trash;
/// Retained Originals.
#[path = "window/retained.rs"]
mod retained;
#[path = "window/search.rs"]
mod search;
#[path = "window/settings.rs"]
mod settings;
#[path = "window/slideshow.rs"]
mod slideshow;
/// The store fails while the window runs.
#[path = "window/store.rs"]
mod store;
/// The list of suggestions under an entry box.
#[path = "window/suggest.rs"]
mod suggest;
#[path = "window/tables.rs"]
mod tables;
#[path = "window/typing.rs"]
mod typing;

/// Only a test that fails waits this long.
const WAIT: Duration = Duration::from_secs(90);

type Role = eframe::egui::Role;

// -------------------------------------------------------------------------------------------------
// The window

/// Holds the worker or the indexer at an event.
#[derive(Clone, Default)]
struct Hold {
    state: Arc<(Mutex<HoldState>, Condvar)>,
}

/// Says whether to stop at this event. It sees every event of both threads until it says yes.
type At = Box<dyn FnMut(&Seen) -> bool + Send>;

#[derive(Default)]
struct HoldState {
    /// The thread that reports the event that `at` names stops there.
    armed: bool,
    at: Option<At>,
    /// It has stopped.
    reached: bool,
}

impl Hold {
    /// Called on the worker's thread and on the indexer's.
    fn pass(&self, seen: &Seen) {
        let (state, changed) = &*self.state;
        let mut held = state.lock().unwrap();
        let stop = held.armed && !held.reached && held.at.as_mut().is_some_and(|at| at(seen));
        if stop {
            held.reached = true;
            changed.notify_all();
            // Until it is released, or moved on to another event.
            while held.armed && held.reached {
                held = changed.wait(held).unwrap();
            }
            held.reached = false;
        }
    }

    /// Lets the thread that is held go on, and stops at the event that `at` names instead.
    fn move_to(&self, at: impl FnMut(&Seen) -> bool + Send + 'static) {
        let mut held = self.state.0.lock().unwrap();
        held.at = Some(Box::new(at));
        held.reached = false;
        self.state.1.notify_all();
    }

    /// Whether a thread is held now.
    fn is_reached(&self) -> bool {
        self.state.0.lock().unwrap().reached
    }

    /// The worker stops at its next event.
    fn arm(&self) {
        self.arm_at(|seen| matches!(seen, Seen::Worker(_)));
    }

    fn arm_at(&self, at: impl FnMut(&Seen) -> bool + Send + 'static) {
        let mut held = self.state.0.lock().unwrap();
        held.armed = true;
        held.at = Some(Box::new(at));
    }

    fn reached(&self) -> bool {
        let (state, changed) = &*self.state;
        let held = state.lock().unwrap();
        let (held, _) = changed.wait_timeout_while(held, WAIT, |held| !held.reached).unwrap();
        held.reached
    }

    fn release(&self) {
        let mut held = self.state.0.lock().unwrap();
        held.armed = false;
        held.at = None;
        self.state.1.notify_all();
    }
}

/// Holds every decoder that starts on a picture that it names, until it is opened: the hold stops one
/// thread at one event, and a picture that is asked for again while one decoder waits goes to another.
#[derive(Clone, Default)]
struct Gate {
    state: Arc<(Mutex<GateState>, Condvar)>,
}

#[derive(Default)]
struct GateState {
    shut: Option<At>,
    /// The decoders that wait at it.
    waiting: usize,
}

impl Gate {
    /// Called on every thread that the window watches.
    fn pass(&self, seen: &Seen) {
        let (state, changed) = &*self.state;
        let mut gate = state.lock().unwrap();
        if !gate.shut.as_mut().is_some_and(|shut| shut(seen)) {
            return;
        }
        gate.waiting += 1;
        changed.notify_all();
        while gate.shut.is_some() {
            gate = changed.wait(gate).unwrap();
        }
        gate.waiting -= 1;
    }

    /// The decoders stop at the pictures that `at` names.
    fn shut_at(&self, at: impl FnMut(&Seen) -> bool + Send + 'static) {
        self.state.0.lock().unwrap().shut = Some(Box::new(at));
    }

    fn waiting(&self) -> usize {
        self.state.0.lock().unwrap().waiting
    }

    fn open(&self) {
        self.state.0.lock().unwrap().shut = None;
        self.state.1.notify_all();
    }
}

struct Window {
    harness: Harness<'static, App>,
    hold: Hold,
    pictures: Gate,
}

impl Drop for Window {
    fn drop(&mut self) {
        // A test that failed while it held the worker or a decoder can end.
        self.hold.release();
        self.pictures.open();
    }
}

/// Draws nothing. The toolkit's own keeps every picture that the window ever showed, for a renderer that
/// never comes.
struct NoRenderer;

impl egui_kittest::TestRenderer for NoRenderer {
    fn handle_delta(&mut self, delta: &mut eframe::egui::TexturesDelta) {
        delta.clear();
    }
}

fn no_folder() -> FolderPicker {
    Box::new(|_, done| done(Vec::new()))
}

fn no_file() -> FilePicker {
    Box::new(|_, done| done(None))
}

/// The folder that the dialog answers with.
fn picks(folder: &Path) -> FolderPicker {
    let folder = folder.to_path_buf();
    Box::new(move |_, done| done(vec![folder.clone()]))
}

fn start(data: &Path) -> Window {
    start_with(data, no_folder(), no_file(), None)
}

fn start_with(
    data: &Path,
    pick_folder: FolderPicker,
    pick_file: FilePicker,
    initial_folder: Option<PathBuf>,
) -> Window {
    start_config(config(data, pick_folder, pick_file, initial_folder))
}

/// The window of a data folder whose writes keep their copies of the originals, which most of these tests
/// examine: "Keep a copy of each original after a write" is saved as on where it is off (SPEC.md §8.8).
/// [`installed_config`] leaves the data folder as it is, a new one as a new installation has it.
fn config(data: &Path, pick_folder: FolderPicker, pick_file: FilePicker, initial_folder: Option<PathBuf>) -> AppConfig {
    // A data folder that a test made unusable stays as it is.
    if let Ok(mut engine) = Engine::open(data) {
        keep_copies(&mut engine);
    }
    installed_config(data, pick_folder, pick_file, initial_folder)
}

/// Saves "Keep a copy of each original after a write" as on, where it is off (SPEC.md §8.8).
fn keep_copies(engine: &mut Engine) {
    if !engine.settings().keep_originals {
        let settings = Settings {
            keep_originals: true,
            ..engine.settings().clone()
        };
        let fields = engine.fields().to_vec();
        engine.save_configuration(fields, settings, "user").unwrap();
    }
}

/// The settings that [`config`] gives a new data folder.
fn kept_defaults() -> Settings {
    Settings {
        keep_originals: true,
        ..Settings::default()
    }
}

fn installed_config(
    data: &Path,
    pick_folder: FolderPicker,
    pick_file: FilePicker,
    initial_folder: Option<PathBuf>,
) -> AppConfig {
    AppConfig {
        worker: WorkerConfig {
            data_dir: data.to_path_buf(),
            fpt_folder: None,
            // A photo that a test deletes goes into a trash of its own, never the user's.
            home_trash: Some(data.join("Trash")),
            settings_file: None,
        },
        pick_folder,
        pick_file,
        initial_folder,
        #[cfg(feature = "ui-test")]
        photo_root: None,
        watch: None,
    }
}

/// A `ui-test` build kept inside `photo_root` (SPEC.md §12.4).
#[cfg(feature = "ui-test")]
fn start_inside(
    data: &Path,
    pick_folder: FolderPicker,
    pick_file: FilePicker,
    initial_folder: Option<PathBuf>,
    photo_root: Option<PathBuf>,
) -> Window {
    let mut config = config(data, pick_folder, pick_file, initial_folder);
    config.photo_root = photo_root;
    start_config(config)
}

fn start_config(mut config: AppConfig) -> Window {
    let hold = Hold::default();
    let pictures = Gate::default();
    let (watched, gated) = (hold.clone(), pictures.clone());
    config.watch = Some(Arc::new(move |seen| {
        watched.pass(&seen);
        gated.pass(&seen);
    }));
    let harness = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_max_steps(64)
        // What Roboto has no sign for (an arrow) comes from the system's fonts, which no test uses.
        .allow_missing_glyphs()
        .renderer(NoRenderer)
        .build_eframe(|created| App::new(config, &created.egui_ctx).expect("the window is made"));
    Window {
        harness,
        hold,
        pictures,
    }
}

impl Window {
    fn app(&self) -> &App {
        self.harness.state()
    }

    /// Turns the window until `done`, or fails with what it shows.
    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let since = Instant::now();
        loop {
            self.harness.step();
            if done(self.harness.state()) {
                self.harness.step();
                return;
            }
            assert!(
                since.elapsed() < WAIT,
                "{what}: folder {:?}, order {:?}, write {:?}, notices {:?}",
                self.app().folder_status(),
                self.app().sort_status(),
                self.app().write_status(),
                self.app().notices()
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Turns the window until what it shows is `done`, or fails.
    fn until_view(&mut self, what: &str, done: impl Fn(&Window) -> bool) {
        let since = Instant::now();
        while !done(self) {
            assert!(since.elapsed() < WAIT, "{what}: notices {:?}", self.app().notices());
            self.harness.step();
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Turns the window until the hold has stopped the thread that it waits for.
    fn until_held(&mut self, what: &str) {
        let hold = self.hold.clone();
        self.until(what, move |_| hold.is_reached());
    }

    /// Turns the window for a while.
    fn turn_for(&mut self, time: Duration) {
        let since = Instant::now();
        while since.elapsed() < time {
            self.harness.step();
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Opens a folder, and waits until the fields of its first photo are read.
    fn open(&mut self, folder: &Path) {
        self.harness.state_mut().open_folder(folder);
        let wanted = folder.to_path_buf();
        self.until("the folder is open", move |app| {
            app.entries().iter().all(|entry| entry.path.starts_with(&wanted)) && app.is_read()
        });
    }

    fn has(&self, role: Role, label: &str) -> bool {
        self.harness.query_all_by_role_and_label(role, label).next().is_some()
    }

    /// Some text is on screen, whole or as a part.
    fn says(&self, text: &str) -> bool {
        self.harness.query_all_by_label_contains(text).next().is_some()
    }

    /// The lowest of the elements of this name: the row of the tree is below the keywords that were
    /// used last.
    fn click_role(&mut self, role: Role, label: &str, modifiers: Modifiers) {
        {
            let mut found: Vec<_> = self.harness.query_all_by_role_and_label(role, label).collect();
            found.sort_by(|a, b| a.rect().top().total_cmp(&b.rect().top()));
            let node = found.last();
            assert!(node.is_some(), "there is no {role:?} {label:?}");
            node.unwrap().click_modifiers(modifiers);
        }
        // What the click opens is laid out in the frames after it.
        for _ in 0..4 {
            self.harness.step();
        }
    }

    fn click(&mut self, label: &str) {
        self.click_role(Role::Button, label, Modifiers::NONE);
    }

    fn enabled(&self, label: &str) -> bool {
        let node = self.harness.get_by_role_and_label(Role::Button, label);
        !node.accesskit_node().is_disabled()
    }

    fn until_enabled(&mut self, label: &str) {
        let since = Instant::now();
        while !self.enabled(label) {
            assert!(since.elapsed() < WAIT, "{label} is not enabled");
            std::thread::sleep(Duration::from_millis(2));
            self.harness.step();
        }
    }

    fn tick(&mut self, label: &str) {
        self.click_role(Role::CheckBox, label, Modifiers::NONE);
    }

    /// Whether the box is ticked in the tree.
    fn ticked(&self, label: &str) -> bool {
        let mut found: Vec<_> = self
            .harness
            .query_all_by_role_and_label(Role::CheckBox, label)
            .collect();
        found.sort_by(|a, b| a.rect().top().total_cmp(&b.rect().top()));
        let node = found.last().expect("the box is there");
        node.accesskit_node().toggled() == Some(eframe::egui::accesskit::Toggled::True)
            || node.accesskit_node().is_selected() == Some(true)
    }

    /// The photos on screen: what a screen reader says of each, and whether it is selected.
    fn cells(&self) -> Vec<(String, bool)> {
        self.harness
            .query_all_by_role(Role::ListBoxOption)
            .map(|node| {
                let node = node.accesskit_node();
                (node.label().unwrap_or_default(), node.is_selected() == Some(true))
            })
            .collect()
    }

    fn cell_says(&self, name: &str) -> String {
        let cells = self.cells();
        let found = cells.iter().find(|(label, _)| label.split(", ").next() == Some(name));
        found.map(|(label, _)| label.clone()).unwrap_or_default()
    }

    /// Clicks a photo, by its file name.
    fn click_photo(&mut self, name: &str, modifiers: Modifiers) {
        let label = self.cell_says(name);
        assert!(!label.is_empty(), "the photo {name} is not on screen");
        self.click_role(Role::ListBoxOption, &label, modifiers);
    }

    /// Selects one photo, and waits until its fields are read.
    fn select(&mut self, name: &str) {
        self.click_photo(name, Modifiers::NONE);
        self.until("the photo is read", App::is_read);
    }

    fn key(&mut self, key: Key) {
        self.key_with(Modifiers::NONE, key);
    }

    fn key_with(&mut self, modifiers: Modifiers, key: Key) {
        self.harness.key_press_modifiers(modifiers, key);
        self.harness.step();
        self.harness.step();
    }

    fn text(&mut self, text: &str) {
        self.harness.event(Event::Text(text.to_string()));
        self.harness.step();
        self.harness.step();
    }

    /// Clicks into an entry box and goes to its end.
    fn go_into(&mut self, label: &str) {
        self.click_role(Role::TextInput, label, Modifiers::NONE);
        self.key(Key::End);
    }

    fn box_holds(&self, label: &str) -> String {
        let node = self.harness.get_by_role_and_label(Role::TextInput, label);
        node.accesskit_node().value().unwrap_or_default()
    }

    /// Types keywords that are in no list, after those that are there.
    fn type_keywords(&mut self, text: &str) {
        self.go_into("Keywords that are in no list");
        self.text(text);
    }

    /// Change by Ctrl-S, and waits until so many changes are pending.
    fn stage(&mut self, pending: usize) {
        self.key_with(Modifiers::COMMAND, Key::S);
        self.until("it is staged", move |app| {
            app.pending_count() == pending && !app.is_staging() && app.is_read()
        });
    }

    /// Clicks "Write Changed Metadata" and waits for the status line of the finished write.
    fn write(&mut self) -> String {
        // The worker waits with the end of the write until the click is seen to have started it: a write of
        // one small photo can end within the frames of the click.
        self.hold.arm_at(|seen| matches!(seen, Seen::Worker(Evt::Written(_))));
        self.click("Write Changed Metadata");
        assert!(self.app().is_writing(), "{}", self.app().write_status());
        self.hold.release();
        self.until("the write ended", |app| !app.is_writing() && app.is_read());
        // What is pending after it comes from the worker in an event of its own, behind the result.
        let since = Instant::now();
        while self.app().results().iter().any(|result| {
            let name = Path::new(&result.path).file_name().unwrap_or_default();
            result.ok && self.cell_says(&name.to_string_lossy()).contains("staged")
        }) {
            assert!(since.elapsed() < WAIT, "what was written is not pending any more");
            self.turn_for(Duration::from_millis(5));
        }
        self.app().write_status().to_string()
    }

    /// The rows of Pending Changes: file, field and change.
    fn pending(&self) -> Vec<[String; 3]> {
        self.app()
            .pending_rows()
            .into_iter()
            .map(|row| [row.file, row.field, row.change])
            .collect()
    }

    fn open_pending(&mut self, rows: usize) {
        let label = match self.app().pending_count() {
            0 => "No pending changes".to_string(),
            1 => "1 pending change".to_string(),
            n => format!("{n} pending changes"),
        };
        self.click(&label);
        self.until("the rows are there", move |app| {
            app.page() == Page::Pending && app.pending_rows().len() == rows
        });
    }

    /// Chooses for this field in the keyword panel.
    fn choose_for(&mut self, field: &str) {
        self.harness.state_mut().look_mut().field = Some(field.to_string());
    }

    fn name(&self) -> String {
        let selected = self.app().selection();
        match selected.as_slice() {
            [one] => self.app().entries()[*one].name.clone(),
            many => format!("{} photos", many.len()),
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Photos and lists

fn put_photo(folder: &Path, name: &str, seed: u32, keywords: &[&str]) {
    let spec = synth::JpegSpec {
        width: 160,
        height: 120,
        seed,
        segments: if keywords.is_empty() {
            Vec::new()
        } else {
            vec![
                synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap(),
                synth::iptc_segment(keywords).unwrap(),
            ]
        },
        ..synth::JpegSpec::default()
    };
    let scratch = folder.join(format!("{name}.tmp"));
    std::fs::write(&scratch, synth::jpeg(&spec).unwrap()).unwrap();
    std::fs::rename(&scratch, folder.join(name)).unwrap();
}

/// Three photos; the first holds the keyword "river".
fn tagged_folder() -> (tempfile::TempDir, PathBuf) {
    let photos = tempfile::tempdir().unwrap();
    put_photo(photos.path(), "IMG_00001.jpg", 7, &["river"]);
    put_photo(photos.path(), "IMG_00002.jpg", 2, &[]);
    put_photo(photos.path(), "IMG_00003.jpg", 3, &[]);
    let first = photos.path().join("IMG_00001.jpg");
    (photos, first)
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Saves a keyword list as the only one of the settings.
fn use_list(data: &Path, text: &str, options: Options) -> PathBuf {
    let list = data.join("list.txt");
    std::fs::write(&list, text).unwrap();
    let mut engine = Engine::open(data).unwrap();
    let settings = Settings {
        keyword_files: vec![KeywordFileSetting {
            path: list.to_string_lossy().into_owned(),
            active: true,
        }],
        chooser: options,
        ..Settings::default()
    };
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
    list
}

/// What the photos hold, as another engine reads it: paths and flat keywords.
fn on_disk(photos: &Path) -> Vec<(String, String)> {
    let data = tempfile::tempdir().unwrap();
    let reader = Engine::open(data.path()).unwrap();
    let pair = |view: &PhotoView| (view.text("hierarchical-keywords"), view.text("keywords"));
    names_in(photos)
        .iter()
        .filter(|name| name.ends_with(".jpg"))
        .map(|name| pair(&reader.view(&photos.join(name)).unwrap()))
        .collect()
}

fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(paths, flat)| ((*paths).to_string(), (*flat).to_string()))
        .collect()
}

fn stage_elsewhere(engine: &Engine, photo: &Path, text: &str) {
    let staged = engine
        .stage(&StageRequest {
            files: vec![photo.to_path_buf()],
            field_id: "keywords".to_string(),
            text: text.to_string(),
        })
        .unwrap();
    assert_eq!(staged.staged.len(), 1);
}

// -------------------------------------------------------------------------------------------------
// Folders and the selection

#[test]
fn the_window_turns_while_the_worker_starts() {
    let data = tempfile::tempdir().unwrap();
    let mut window = start(data.path());
    window.until("the engine answers", |app| app.notices().is_empty());
    assert!(window.says("Choose the folder with your photos"));
    assert!(window.has(Role::Button, "Open Image Folder…"));
    assert!(!window.enabled("Write Changed Metadata"), "nothing is pending");
    // The versions of the app and of its metadata backend (SPEC.md §14.3).
    window.until("the engine is ready", App::is_ready);
    window.click("Menu");
    let version = env!("CARGO_PKG_VERSION");
    assert!(window.says(&format!("FastTagger {version} with FastTagger native {version}: ready")));
}

#[test]
fn a_folder_is_listed_and_the_keyboard_moves_the_selection() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), 30, 0).unwrap();
    std::fs::write(photos.path().join("notes.txt"), "no photo").unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    assert_eq!(window.app().folder_status(), "30 photos");
    assert_eq!(window.app().selection(), [0]);
    window.until("pictures are shown", |app| app.pictures_shown() > 0);
    let columns = {
        // The cells of the first row lie at one height.
        let cells: Vec<_> = window.harness.query_all_by_role(Role::ListBoxOption).collect();
        let top = cells[0].rect().top();
        cells.iter().filter(|cell| cell.rect().top() == top).count()
    };
    assert!((2..=6).contains(&columns), "{columns} columns");
    // The photos have the keyboard.
    window.key(Key::ArrowRight);
    window.key(Key::ArrowDown);
    assert_eq!(window.app().selection(), [1 + columns]);
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    assert_eq!(window.app().selection(), [1 + columns, 2 + columns]);
    window.key(Key::End);
    assert_eq!(window.app().selection(), [29]);
    assert!(
        !window.cell_says("IMG_00030.jpg").is_empty(),
        "the last photo is in view"
    );
    window.key_with(Modifiers::SHIFT, Key::Home);
    assert_eq!(window.app().selection().len(), 30);
    window.key(Key::Home);
    assert_eq!(window.app().selection(), [0]);
    window.key_with(Modifiers::COMMAND, Key::A);
    assert_eq!(window.app().selection().len(), 30);
    assert!(window.says("30 selected"));
    // The mouse: alone, with Shift, with Ctrl.
    window.key(Key::Home);
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.click_photo("IMG_00004.jpg", Modifiers::SHIFT);
    assert_eq!(window.app().selection(), [1, 2, 3]);
    window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
    assert_eq!(window.app().selection(), [1, 3]);
    let selected: Vec<String> = window
        .cells()
        .into_iter()
        .filter(|(_, selected)| *selected)
        .map(|(name, _)| name)
        .collect();
    assert_eq!(selected, ["IMG_00002.jpg", "IMG_00004.jpg"]);
}

#[test]
fn the_keyboard_goes_from_the_photos_to_the_panel_and_back() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "jungle\ncenote\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    // A click on a photo gives the photos the keyboard, also when something else was clicked before.
    window.click("Hide the other fields");
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.key(Key::ArrowRight);
    assert_eq!(window.app().selection(), [2]);
    window.key(Key::Home);
    window.until("the first photo is read", |app| app.selection() == [0] && app.is_read());
    // Ctrl-F is the search, Enter goes to the next match, Down goes into the tree, Space ticks.
    window.key_with(Modifiers::COMMAND, Key::F);
    window.text("c");
    window.key(Key::Enter);
    window.key(Key::ArrowDown);
    window.key(Key::Space);
    assert_eq!(window.app().difference(), (vec!["cenote".to_string()], vec![]));
    // Esc goes back to the photos, whose arrows select, and what was ticked is staged.
    window.key(Key::Escape);
    window.key(Key::ArrowRight);
    assert_eq!(window.app().selection(), [1]);
    window.until("it is staged", |app| app.pending_count() == 2 && !app.is_staging());
    // Tab leaves the photos.
    window.key(Key::Tab);
    window.key(Key::ArrowRight);
    assert_eq!(window.app().selection(), [1], "the photos have the keyboard no more");
}

#[test]
fn a_newer_folder_request_wins_over_an_older_answer() {
    let data = tempfile::tempdir().unwrap();
    let (first, _) = tagged_folder();
    let second = tempfile::tempdir().unwrap();
    synth::write_folder(second.path(), 2, 0).unwrap();
    let mut window = start(data.path());
    window.harness.state_mut().open_folder(first.path());
    window.harness.state_mut().open_folder(second.path());
    window.until("the second folder is open", |app| {
        app.entries().len() == 2 && app.is_read()
    });
    window.turn_for(Duration::from_millis(200));
    assert!(
        window
            .app()
            .entries()
            .iter()
            .all(|entry| entry.path.starts_with(second.path()))
    );
}

/// What keeps a `ui-test` build on disposable photos (SPEC.md §12.4), while it runs.
#[cfg(feature = "ui-test")]
#[test]
fn only_the_photo_root_is_opened() {
    let place = tempfile::tempdir().unwrap();
    let root = place.path().join("root");
    let (inside, outside) = (root.join("photos"), place.path().join("outside"));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir(&outside).unwrap();
    synth::write_folder(&inside, 2, 0).unwrap();
    synth::write_folder(&outside, 5, 0).unwrap();
    let canonical = root.canonicalize().unwrap();
    let (state, first) = (root.join("state"), Some(inside.clone()));
    let mut window = start_inside(&state, picks(&outside), no_file(), first, Some(canonical));
    window.until("the folder inside is open", |app| app.entries().len() == 2);
    window.click("Folder: photos");
    window.click("Open Image Folder…");
    window.until("it is refused", |app| app.folder_status().starts_with("Not opened"));
    assert!(window.says("Not opened: this test build opens only folders inside --photo-root."));
    assert_eq!(window.app().folders(), std::slice::from_ref(&inside));
    assert_eq!(window.app().entries().len(), 2);
    // The way up out of the root is refused too. The button is on when the indexer has said what is
    // around the folder (up_one_folder_is_on_when_what_is_around_the_folder_is_known).
    window.until_enabled("Up one folder");
    window.click("Up one folder");
    window.until("the root is open", |app| app.folders() == [root.clone()]);
    window.until_enabled("Up one folder");
    window.click("Up one folder");
    window.until("it is refused too", |app| app.folder_status().starts_with("Not opened"));
    assert_eq!(window.app().folders(), [root]);
}

/// What is around a folder comes from the indexer after its photos: until then the way up is off, and a
/// click on it does nothing.
#[test]
fn up_one_folder_is_on_when_what_is_around_the_folder_is_known() {
    let data = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let inside = root.path().join("inside");
    std::fs::create_dir(&inside).unwrap();
    put_photo(&inside, "one.jpg", 1, &[]);
    let mut window = start(data.path());
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Folder(FolderEvent::Around { .. })));
    window.open(&inside);
    window.until_held("the indexer has found what is around the folder");
    assert!(!window.enabled("Up one folder"));
    window.click("Up one folder");
    assert_eq!(window.app().folders(), std::slice::from_ref(&inside));
    window.hold.release();
    window.until_enabled("Up one folder");
    window.click("Up one folder");
    assert_eq!(window.app().folders(), [root.path().to_path_buf()]);
}

#[test]
fn a_click_on_the_open_button_asks_for_a_folder_and_opens_it() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start_with(data.path(), picks(photos.path()), no_file(), None);
    window.click("Open Image Folder…");
    window.until("the folder is open", |app| app.entries().len() == 3 && app.is_read());
    // It is asked for in the folder's menu too. Opening what is open lists it again.
    put_photo(photos.path(), "IMG_00004.jpg", 4, &[]);
    let name = photos.path().file_name().unwrap().to_string_lossy().into_owned();
    window.click(&format!("Folder: {name}"));
    window.click("Open Image Folder…");
    window.until("it is listed again", |app| app.entries().len() == 4);
}

#[test]
fn the_folder_buttons_and_the_recent_folders_open_what_is_around_and_what_was_open() {
    let data = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c", "b/inside"] {
        let folder = root.path().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        put_photo(&folder, "one.jpg", 1, &[]);
    }
    let mut window = start(data.path());
    window.open(&root.path().join("b"));
    let is_open = |window: &mut Window, name: &str| {
        let wanted = root.path().join(name);
        window.until(name, move |app| {
            app.folders() == [wanted.clone()]
                && app.is_read()
                && app
                    .entries()
                    .iter()
                    .all(|entry| entry.path.parent() == Some(wanted.as_path()))
        });
    };
    let usable = |window: &mut Window, label: &str, wanted: bool| {
        let since = Instant::now();
        while window.enabled(label) != wanted {
            assert!(since.elapsed() < WAIT, "{label}");
            window.turn_for(Duration::from_millis(10));
        }
    };
    usable(&mut window, "Next folder", true);
    window.click("Next folder");
    is_open(&mut window, "c");
    usable(&mut window, "Previous folder", true);
    usable(&mut window, "Next folder", false);
    window.click("Previous folder");
    is_open(&mut window, "b");
    usable(&mut window, "Up one folder", true);
    // The menu has the folders in this one, and what was opened before.
    window.click("Folder: b");
    window.turn_for(Duration::from_millis(50));
    window.click("inside");
    is_open(&mut window, "b/inside");
    window.click("Folder: inside");
    window.turn_for(Duration::from_millis(50));
    window.click("c");
    is_open(&mut window, "c");
    // At the next start the recent folders are there without a folder open.
    drop(window);
    let mut window = start(data.path());
    let recent = root.path().join("b").to_string_lossy().into_owned();
    let since = Instant::now();
    while !window.has(Role::Button, &recent) {
        assert!(since.elapsed() < WAIT, "the recent folders are shown");
        window.turn_for(Duration::from_millis(10));
    }
    window.click(&recent);
    is_open(&mut window, "b");
}

#[test]
fn an_engine_that_cannot_start_and_an_unreadable_folder_are_reported_in_the_window() {
    let data = tempfile::tempdir().unwrap();
    // A store that is none: its file holds something else.
    let store = data.path().join("fasttagger.sqlite3");
    let no_store = "this is no database".repeat(100);
    std::fs::write(&store, &no_store).unwrap();
    let nowhere = data.path().join("no such folder");
    let mut window = start_with(data.path(), no_folder(), no_file(), Some(nowhere));
    window.until("the engine says why", |app| {
        app.notices()
            .iter()
            .any(|notice| notice.about == About::Engine && notice.text.contains("not a database"))
    });
    window.until("the folder says why", |app| {
        app.folder_status().starts_with("The folder could not be read")
    });
    assert!(window.app().entries().is_empty());
    // Without the engine a folder can still be browsed, and the panel says why it is empty.
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), 2, 0).unwrap();
    window.harness.state_mut().open_folder(photos.path());
    window.until("it is browsed", |app| {
        app.entries().len() == 2 && app.pictures_shown() == 2
    });
    let since = Instant::now();
    while !window.says("The metadata cannot be read") {
        assert!(since.elapsed() < WAIT, "the panel says why");
        window.turn_for(Duration::from_millis(10));
    }
    assert!(!window.enabled("Change"));
    assert_eq!(
        std::fs::read_to_string(&store).unwrap(),
        no_store,
        "it is left as it is"
    );
}

/// The data folder on a file system that the store and the locks refuse: browsing is what is left.
/// The volumes of the Windows test machine are named in `FASTTAGGER_TEST_OTHER_VOLUMES`.
#[test]
fn with_its_own_data_on_a_network_share_folders_are_browsed_and_nothing_is_staged_or_written() {
    let told = std::env::var_os("FASTTAGGER_TEST_OTHER_VOLUMES").unwrap_or_default();
    let refused = |place: &PathBuf| {
        fasttagger_core::fsops::filesystem(place).is_ok_and(|system| system.shared.is_some() || !system.permissions)
    };
    let mut places: Vec<PathBuf> = std::env::split_paths(&told).filter(refused).collect();
    if cfg!(target_os = "linux") {
        places.push(PathBuf::from("/proc"));
    }
    #[allow(unused_mut)]
    let mut folders: Vec<PathBuf> = places
        .iter()
        .map(|place| place.join(format!("fasttagger-window-{}", std::process::id())))
        .collect();
    // Nothing can be made in /proc. Here it could be: the folder can be written, and only the
    // lock folder in it is a link to /proc.
    let writable = tempfile::tempdir().unwrap();
    #[cfg(target_os = "linux")]
    {
        std::os::unix::fs::symlink("/proc", writable.path().join(fasttagger_core::store::LOCK_FOLDER)).unwrap();
        folders.push(writable.path().to_path_buf());
    }
    if folders.is_empty() {
        eprintln!("WINDOW NOT_RUN: the data folder on a network share (no FASTTAGGER_TEST_OTHER_VOLUMES)");
    }
    for folder in folders {
        let photos = tempfile::tempdir().unwrap();
        synth::write_folder(photos.path(), 2, 0).unwrap();
        let mut window = start(&folder);
        window.until("the engine says why", |app| {
            let refused = |text: &str| text.contains("nothing can be staged or written");
            app.notices().iter().any(|notice| refused(&notice.text))
        });
        window.harness.state_mut().open_folder(photos.path());
        window.until("the folder is browsed", |app| app.entries().len() == 2);
        window.until("without the disk cache", |app| app.pictures_shown() == 2);
        assert!(!window.enabled("Change") && !window.enabled("Write Changed Metadata"));
        assert_eq!(window.app().pending_count(), 0);
        drop(window);
        if folder == writable.path() {
            // The window kept how it looks, and nothing else.
            let names: Vec<String> = names_in(&folder);
            assert!(
                names
                    .iter()
                    .all(|name| name == fasttagger_core::store::LOCK_FOLDER || name == "window.json")
            );
        } else {
            assert!(!folder.exists(), "nothing was made there");
        }
    }
}

#[test]
fn a_large_folder_shows_pictures_only_for_what_is_on_screen() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), 600, 0).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    assert_eq!(window.app().entries().len(), 600);
    window.until("pictures come", |app| app.pictures_shown() > 5);
    window.turn_for(Duration::from_millis(600));
    let shown = window.app().pictures_shown();
    assert!((1..=150).contains(&shown), "{shown} pictures for the first screens");
    assert!(window.cells().len() <= 80, "only the rows on screen exist");
    // End: the grid scrolls to the last photo and its picture is decoded.
    window.key(Key::End);
    assert_eq!(window.app().selection(), [599]);
    window.turn_for(Duration::from_millis(400));
    assert!(!window.cell_says("IMG_00600.jpg").is_empty());
    assert!(
        window.app().pictures_shown() <= 300,
        "{} are kept",
        window.app().pictures_shown()
    );
    // In the middle of the folder, a row of photos comes before the ones on screen: the same photos
    // stay on screen, at the same height.
    window.key(Key::Home);
    for _ in 0..20 {
        window.key(Key::ArrowDown);
    }
    let (name, at) = (window.name(), window.app().selection()[0]);
    let top = |window: &Window| {
        let label = window.cell_says(&name);
        window
            .harness
            .get_by_role_and_label(Role::ListBoxOption, &label)
            .rect()
            .top()
    };
    let before = top(&window);
    let columns = at / 20;
    for i in 0..columns {
        put_photo(photos.path(), &format!("A{i:02}.jpg"), 900 + i as u32, &[]);
    }
    window.until("they are listed", |app| app.entries().len() == 600 + columns);
    window.turn_for(Duration::from_millis(100));
    assert_eq!(window.app().selection(), [at + columns]);
    assert!(
        (top(&window) - before).abs() < 1.0,
        "{before} and then {}",
        top(&window)
    );
}

#[test]
fn photos_that_another_program_adds_changes_or_removes_appear_and_what_the_user_does_goes_on() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let photos = tempfile::tempdir().unwrap();
    for (i, name) in ["b.jpg", "d.jpg", "f.jpg"].iter().enumerate() {
        put_photo(photos.path(), name, 10 + i as u32, &["river"]);
    }
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.select("d.jpg");
    window.until("the pictures are there", |app| app.pictures_shown() == 3);
    // Something is ticked, and not staged.
    window.tick("delta");
    let ticked = (vec!["delta".to_string()], vec![]);
    assert_eq!(window.app().difference(), ticked);

    // A photo comes before the selected one: it is listed, gets its picture, and the selection and
    // the tick are where they were.
    put_photo(photos.path(), "a.jpg", 20, &["new"]);
    window.until("it is listed", |app| {
        app.entries().len() == 4 && app.pictures_shown() == 4
    });
    assert_eq!(window.app().folder_status(), "4 photos");
    assert_eq!(window.app().entries()[0].name, "a.jpg");
    assert_eq!(
        (window.app().selection(), window.name()),
        (vec![2], "d.jpg".to_string())
    );
    assert_eq!(window.app().difference(), ticked);

    // The selected photo is changed by another program: its fields are read again, and the tick stays.
    put_photo(photos.path(), "d.jpg", 21, &["lake"]);
    window.until("it is read again", |app| app.held() == ["lake"]);
    assert_eq!(window.app().difference(), ticked);
    window.stage(1);

    // The photo has no file for a moment, as between the two renames of a replace on Windows. A
    // listing that was made meanwhile (it has g.jpg) leaves the photo selected.
    let away = photos.path().join("away.bin");
    std::fs::rename(photos.path().join("d.jpg"), &away).unwrap();
    put_photo(photos.path(), "g.jpg", 22, &["new"]);
    window.until("g.jpg is listed", |app| {
        app.entries().iter().any(|entry| entry.name == "g.jpg")
    });
    assert_eq!((window.app().entries().len(), window.name()), (5, "d.jpg".to_string()));
    std::fs::rename(&away, photos.path().join("d.jpg")).unwrap();

    // The photo goes: the next one is selected. It comes back with its staged edit.
    std::fs::rename(photos.path().join("d.jpg"), &away).unwrap();
    window.until("it is gone", |app| app.entries().len() == 4 && app.is_read());
    assert_eq!(window.name(), "f.jpg");
    assert_eq!(window.app().pending_count(), 1, "the staged edit stays");
    std::fs::rename(&away, photos.path().join("d.jpg")).unwrap();
    window.until("it is back", |app| app.entries().len() == 5);
    assert_eq!(window.name(), "f.jpg");
    window.turn_for(Duration::from_millis(100));
    assert_eq!(window.cell_says("d.jpg"), "d.jpg, staged, not written");
    window.select("d.jpg");
    window.until("with its edit", |app| app.held() == ["delta", "lake"]);
}

#[test]
fn a_changed_folder_waits_while_something_is_ticked_for_a_photo_that_is_gone() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, first) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("delta");
    let away = photos.path().join("away.bin");
    std::fs::rename(&first, &away).unwrap();
    window.until("it is said", |app| {
        app.folder_status() == "A selected photo is not in this folder any more."
    });
    assert_eq!(
        (window.app().entries().len(), window.name()),
        (3, "IMG_00001.jpg".to_string())
    );
    assert_eq!(window.app().difference().0, ["delta"]);
    // With Cancel the folder is shown as it is.
    window.click("Cancel");
    window.until("the folder is shown", |app| app.entries().len() == 2 && app.is_read());
    assert_eq!(window.name(), "IMG_00002.jpg");
}

// -------------------------------------------------------------------------------------------------
// Tick, Change, Write

#[test]
fn stage_leaves_the_jpeg_bytes_unchanged_and_a_later_explicit_write_commits_them() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);
    let original = std::fs::read(&photo).unwrap();
    let original_sha = sha256_file(&photo).unwrap().0;
    let modified = std::fs::metadata(&photo).unwrap().modified().unwrap();
    assert!(!window.enabled("Write Changed Metadata"), "nothing is pending yet");
    assert!(!window.enabled("Change"), "nothing to change before an edit");

    // --- Stage: type into the + field and press Ctrl-S.
    window.type_keywords(" glacier; fjord");
    assert_eq!(
        window.box_holds("Keywords that are in no list"),
        "river; glacier; fjord"
    );
    assert!(window.enabled("Change"), "there is something to change");
    window.stage(1);
    assert_eq!(window.app().held(), ["river", "glacier", "fjord"]);
    assert!(window.says("staged, not written"));
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
    // The photo is byte for byte what it was, with its time, and nothing appeared next to it.
    assert_eq!(sha256_file(&photo).unwrap().0, original_sha);
    assert_eq!(std::fs::metadata(&photo).unwrap().modified().unwrap(), modified);
    assert_eq!(
        names_in(photos.path()),
        ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"]
    );
    assert_eq!(window.app().write_status(), "", "staging wrote nothing");

    // --- Write: a click on the separate button.
    assert!(window.enabled("Write Changed Metadata"));
    assert_eq!(window.write(), "1 photo written.");
    window.until("nothing is pending", |app| app.pending_count() == 0);
    assert_eq!(
        window.app().held(),
        ["river", "glacier", "fjord"],
        "read back from the photo"
    );
    assert_ne!(
        sha256_file(&photo).unwrap().0,
        original_sha,
        "now the photo has changed"
    );
    assert!(std::fs::metadata(&photo).unwrap().modified().unwrap() > modified);
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, written");
    assert_eq!(on_disk(photos.path())[0].1, "river; glacier; fjord;");
    // The original is retained, byte for byte.
    let originals = photos.path().join(".fasttagger").join("originals");
    let batch = std::fs::read_dir(&originals).unwrap().next().unwrap().unwrap().path();
    let retained = std::fs::read_dir(&batch).unwrap().next().unwrap().unwrap().path();
    assert_eq!(std::fs::read(retained).unwrap(), original);
}

/// Gate C (SPEC.md §19 C): a change is in the store before the window shows it as staged. The worker is
/// held at the first of its events that can show it: the indicators that count it, which come before
/// the answer to the keyword panel's Ctrl-S, or that answer. The store already has the
/// change, as it was asked for, and the window does not say yet that it is staged. (The Fast Tagger's
/// entry waits for the worker's answer too: window/fast_tagger.rs.)
#[test]
fn a_change_is_in_the_store_before_the_window_shows_it_as_staged() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);
    window.type_keywords(" glacier");
    window.hold.arm_at(|seen| match seen {
        Seen::Worker(Evt::Status(status)) => status.pending > 0,
        Seen::Worker(Evt::Chosen { .. }) => true,
        _ => false,
    });
    window.key_with(Modifiers::COMMAND, Key::S);
    window.until_held("the answer is held");
    window.turn_for(Duration::from_millis(100));
    // The window waits for the answer, and shows nothing as staged.
    assert!(window.app().is_staging());
    assert_eq!(window.app().pending_count(), 0);
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg");
    assert!(!window.says("staged, not written"));
    // The store has it, as it was asked for, and the photo is as it was.
    let other = Engine::open(data.path()).unwrap();
    let pending = other.pending().unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(Path::new(&pending[0].path), photo);
    assert_eq!(pending[0].field_id, "keywords");
    assert_eq!(fasttagger_core::plan::entry_text(&pending[0].action), "river; glacier;");
    assert!(std::fs::read(&photo).unwrap() == original, "the photo was changed");
    // Then the answer comes, and the window shows what the store has.
    window.hold.release();
    window.until("it is shown as staged", |app| {
        app.pending_count() == 1 && !app.is_staging()
    });
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
    assert_eq!(other.pending().unwrap(), pending, "the change is the one the store had");
    assert!(std::fs::read(&photo).unwrap() == original, "the photo was changed");
}

#[test]
fn the_keyword_panel_ticks_searches_follows_its_list_files_and_stages_the_choice() {
    let data = tempfile::tempdir().unwrap();
    let text = "nature\n\tgeyser\n\tlake\n[Places]\n\tNorway\n\t\t{Norge}\n\t\tTelemark\nbad|name\n";
    let list = use_list(data.path(), text, Options::default());
    let (photos, photo) = tagged_folder();
    let before = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("the lists are there", |app| app.is_read());
    // The boxes above the keyword box are closed and the other fields folded away: every row of the tree
    // is on screen.
    window.click("Preview box");
    window.click("Information box");
    window.click("Hide the other fields");
    // A short list is open. A keyword that cannot be written cannot be ticked.
    for label in ["nature", "geyser", "Norway {Norge}", "Telemark"] {
        assert!(window.has(Role::CheckBox, label), "{label}");
    }
    window.tick("bad|name");
    assert_eq!(window.app().difference(), (vec![], vec![]));
    // Folding hides what is below, and the search finds it with what is above it.
    window.click("Fold nature");
    assert!(!window.has(Role::CheckBox, "geyser"));
    window.go_into("Search the keyword lists");
    window.text("gey");
    assert!(window.has(Role::CheckBox, "geyser") && window.has(Role::CheckBox, "nature"));
    assert!(!window.has(Role::CheckBox, "Telemark"));
    window.key(Key::Enter);
    window.tick("geyser");
    // Below a keyword that is not ticked, it is written alone (SPEC.md §7.3).
    assert_eq!(window.app().difference().0, ["geyser"]);
    // Without the search the branch is folded as it was, and its box says that something is ticked.
    window.go_into("Search the keyword lists");
    window.key_with(Modifiers::COMMAND, Key::A);
    window.key(Key::Backspace);
    assert!(!window.has(Role::CheckBox, "geyser"));
    window.click("Unfold nature");
    assert!(window.ticked("geyser"));

    // The options: with "Include Parent Keywords" a tick brings its parents.
    window.click("Options of the keyword lists");
    window.tick("Include Parent Keywords");
    window.key(Key::Escape);
    window.tick("Telemark");
    assert!(window.ticked("Norway {Norge}"));
    assert_eq!(window.app().difference().0, ["geyser", "Norway", "Norway|Telemark"]);
    // Cancel takes it back, and nothing was staged.
    window.click("Cancel");
    assert_eq!(window.app().difference(), (vec![], vec![]));
    assert_eq!(window.app().pending_count(), 0);

    // The list file changes while something is ticked: the choice is refused, says why, and is there
    // on the lists as they are now.
    window.tick("Telemark");
    // A look at the lists that the window asked for before (after the selection, at most every 400 ms)
    // may read the new file before "Change" is sent: the window would then send the choice with the new
    // lists, and it would be staged. The worker is held where it first tells the new lists, so the window
    // has the old ones when it sends the choice, whichever comes first at the worker.
    window.hold.arm_at(|seen| match seen {
        Seen::Worker(Evt::Library { library, .. }) => library.nodes.iter().any(|node| node.text == "Oslo"),
        _ => false,
    });
    std::fs::write(&list, "nature\n\tlake\nNorway\n\tTelemark\n\tOslo\n").unwrap();
    window.click("Change");
    window.until_held("the new lists are read");
    window.hold.release();
    window.until("it is refused", |app| {
        let refused = |text: &str| text.contains("The keyword lists changed");
        !app.is_staging() && app.notices().iter().any(|notice| refused(&notice.text))
    });
    let since = Instant::now();
    while !window.has(Role::CheckBox, "Oslo") {
        assert!(since.elapsed() < WAIT, "the new lists are shown");
        window.turn_for(Duration::from_millis(10));
    }
    assert_eq!(window.app().pending_count(), 0);
    assert!(window.ticked("Telemark"), "the tick is there on the new lists");
    window.click("Change");
    window.until("it is staged", |app| {
        app.pending_count() == 2 && !app.is_staging() && app.held() == ["Norway", "Norway|Telemark"]
    });
    assert!(
        window
            .app()
            .notices()
            .iter()
            .all(|notice| notice.about != About::Staging)
    );
    assert_eq!(std::fs::read(&photo).unwrap(), before, "nothing is written");
    // What was used is offered for the next photo.
    window.select("IMG_00002.jpg");
    assert!(!window.ticked("Telemark"));
    let used: Vec<f32> = window
        .harness
        .query_all_by_role_and_label(Role::CheckBox, "Telemark")
        .map(|node| node.rect().top())
        .collect();
    assert_eq!(used.len(), 2, "in the tree, and under Used last");

    // A list file that cannot be read now: with the next photo the window says so. What is shown is
    // the last good one, and nothing can be chosen from it, until the file is there again.
    std::fs::rename(&list, list.with_extension("away")).unwrap();
    window.select("IMG_00003.jpg");
    let says = |window: &mut Window, text: &str, wanted: bool| {
        let since = Instant::now();
        while window.says(text) != wanted {
            assert!(since.elapsed() < WAIT, "{text}");
            window.turn_for(Duration::from_millis(10));
        }
    };
    says(&mut window, "The keyword lists cannot be read now", true);
    assert!(window.has(Role::CheckBox, "Oslo"));
    window.tick("Oslo");
    assert_eq!(window.app().difference(), (vec![], vec![]));
    std::fs::rename(list.with_extension("away"), &list).unwrap();
    window.select("IMG_00002.jpg");
    says(&mut window, "The keyword lists cannot be read now", false);
    window.tick("Oslo");
    assert_eq!(window.app().difference().0, ["Norway", "Norway|Oslo"]);
    // A file that the user edits while another window has the keyboard is there when it comes back.
    window.click("Cancel");
    std::fs::write(&list, "Norway\n\tBergen\n").unwrap();
    for has_keyboard in [false, true] {
        window.harness.input_mut().focused = has_keyboard;
        window.turn_for(Duration::from_millis(30));
    }
    let since = Instant::now();
    while !window.has(Role::CheckBox, "Bergen") {
        assert!(since.elapsed() < WAIT, "the edited list is shown");
        window.turn_for(Duration::from_millis(10));
    }
}

/// The new lists arrive after "Change" was sent with the old ones, and the change is refused: what was
/// ticked comes back on the new lists by what it is, not by its place in the old ones.
#[test]
fn refused_ticks_come_back_on_lists_that_arrived_while_the_change_was_on_its_way() {
    let data = tempfile::tempdir().unwrap();
    let list = use_list(data.path(), "[Places]\n\tNorway\n\t\tTelemark\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    let since = Instant::now();
    while !window.has(Role::CheckBox, "Telemark") {
        assert!(since.elapsed() < WAIT, "the lists are shown");
        window.turn_for(Duration::from_millis(10));
    }
    window.tick("Telemark");
    assert_eq!(window.app().difference().0, ["Telemark"]);
    // In the new lists, Oslo has the place that Telemark had.
    std::fs::write(&list, "Norway\n\tTelemark\n\tOslo\n").unwrap();
    window.hold.arm_at(|seen| match seen {
        Seen::Worker(Evt::Library { library, .. }) => library.nodes.iter().any(|node| node.text == "Oslo"),
        _ => false,
    });
    // The user comes back to the window: the lists are looked at, and the worker has read the new ones.
    for has_keyboard in [false, true] {
        window.harness.input_mut().focused = has_keyboard;
        window.harness.step();
    }
    window.until_held("the new lists are read");
    window.click("Change");
    window.hold.release();
    window.until("it is refused", |app| {
        let refused = |text: &str| text.contains("The keyword lists changed");
        !app.is_staging() && app.notices().iter().any(|notice| refused(&notice.text))
    });
    let since = Instant::now();
    while !window.has(Role::CheckBox, "Oslo") {
        assert!(since.elapsed() < WAIT, "the new lists are shown");
        window.turn_for(Duration::from_millis(10));
    }
    assert_eq!(window.app().difference().0, ["Telemark"]);
    assert!(window.ticked("Telemark"), "the tick is there on the new lists");
    assert!(!window.ticked("Oslo"));
}

/// Until the newly selected photos are read, there is nothing that a tick could go to, so
/// the boxes say that they are off, and a click on one ticks nothing then or later.
#[test]
fn the_boxes_are_off_while_the_selected_photos_are_read() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    let since = Instant::now();
    while !window.has(Role::CheckBox, "delta") {
        assert!(since.elapsed() < WAIT, "the lists are shown");
        window.turn_for(Duration::from_millis(10));
    }
    let box_is_on = |window: &Window| {
        let mut found: Vec<_> = window
            .harness
            .query_all_by_role_and_label(Role::CheckBox, "delta")
            .collect();
        found.sort_by(|a, b| a.rect().top().total_cmp(&b.rect().top()));
        !found.last().expect("the box is there").accesskit_node().is_disabled()
    };
    assert!(box_is_on(&window), "the box is on for the photo that is read");
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::View { .. })));
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_held("the other photo is being read");
    window.harness.step();
    assert!(!window.app().is_read());
    assert!(!box_is_on(&window), "the box is off while the photo is read");
    window.tick("delta");
    assert!(!window.ticked("delta"));
    window.hold.release();
    window.until("the other photo is read", App::is_read);
    assert!(box_is_on(&window), "the box is on again");
    assert!(!window.ticked("delta"), "the click while reading ticked nothing");
    assert!(
        window.app().difference().0.is_empty(),
        "{:?}",
        window.app().difference()
    );
    // Now a click ticks it.
    window.tick("delta");
    assert!(window.ticked("delta"));
    assert_eq!(window.app().difference().0, ["delta"]);
}

/// The note "Reading the metadata…" comes and goes with every selection, and the search box and
/// the lists below it stay where they are, so a click aimed while the photo was read goes where it was
/// aimed when its fields arrive in the click's frame.
#[test]
fn the_search_box_and_the_lists_stay_where_they_are_while_the_selected_photos_are_read() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    let since = Instant::now();
    while !window.has(Role::CheckBox, "delta") {
        assert!(since.elapsed() < WAIT, "the lists are shown");
        window.turn_for(Duration::from_millis(10));
    }
    let places = |window: &Window| {
        let search = window
            .harness
            .get_by_role_and_label(Role::TextInput, "Search the keyword lists");
        let tick = window.harness.get_by_role_and_label(Role::CheckBox, "delta");
        (search.rect(), tick.rect())
    };
    let read = places(&window);
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::View { .. })));
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_held("the other photo is being read");
    window.harness.step();
    assert!(!window.app().is_read());
    assert!(window.says("Reading the metadata…"), "the panel says that it reads");
    let reading = places(&window);
    assert_eq!(reading, read, "nothing moved when the photo began to be read");
    window.hold.release();
    window.until("the other photo is read", App::is_read);
    assert!(!window.says("Reading the metadata…"));
    assert_eq!(places(&window), reading, "nothing moved when its fields arrived");

    // A click at where the box was while the photo was read gives the box the keys.
    let at = reading.0.center();
    window.harness.event(Event::PointerMoved(at));
    for pressed in [true, false] {
        window.harness.event(Event::PointerButton {
            pos: at,
            button: eframe::egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    window.harness.step();
    window.harness.step();
    window.text("del");
    assert_eq!(window.box_holds("Search the keyword lists"), "del");
}

#[test]
fn a_keyword_list_is_added_and_switched_off_for_this_run() {
    let data = tempfile::tempdir().unwrap();
    let lists = tempfile::tempdir().unwrap();
    // A list that a spreadsheet saved with tabs, as FPT takes them (SPEC.md §3.2).
    let list = lists.path().join("places.csv");
    std::fs::write(&list, "Places\t\r\n\tLa Jolla\t\r\n\tOslo\t\r\n").unwrap();
    let (photos, _) = tagged_folder();
    let chosen = list.clone();
    let pick: FilePicker = Box::new(move |request, done| {
        assert_eq!(request, FileRequest::KeywordList);
        done(Some(chosen.clone()));
    });
    let mut window = start_with(data.path(), no_folder(), pick, None);
    window.open(photos.path());
    assert!(window.says("There is no keyword list yet"));
    window.click("Add a Keyword List…");
    let since = Instant::now();
    while !window.has(Role::CheckBox, "La Jolla") {
        assert!(
            since.elapsed() < WAIT,
            "the list is in use: {:?}",
            window.app().notices()
        );
        window.turn_for(Duration::from_millis(10));
    }
    window.tick("La Jolla");
    // Below a keyword that is not ticked, it is written alone (SPEC.md §7.3).
    assert_eq!(window.app().difference().0, ["La Jolla"]);
    window.click("Cancel");
    // It is in the settings.
    let engine = Engine::open(data.path()).unwrap();
    let saved: Vec<(String, bool)> = engine
        .settings()
        .keyword_files
        .iter()
        .map(|file| (file.path.clone(), file.active))
        .collect();
    assert_eq!(saved, [(list.to_string_lossy().into_owned(), true)]);
    // Switched off it is not read, for this run only.
    window.click("Options of the keyword lists");
    window.tick("places.csv");
    let since = Instant::now();
    while window.has(Role::CheckBox, "La Jolla") {
        assert!(since.elapsed() < WAIT, "the list is not in use");
        window.turn_for(Duration::from_millis(10));
    }
    assert!(Engine::open(data.path()).unwrap().settings().keyword_files[0].active);
}

#[test]
fn groups_of_photos_are_tagged_from_the_keyword_list_one_after_the_other_and_one_write_ends_it() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "jungle\ncenote\n", Options::default());
    let (photos, photo) = tagged_folder();
    let before = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    let tick_for_group = |window: &mut Window, from: &str, to: &str, keyword: &str, pending: usize| {
        window.select(from);
        window.click_photo(to, Modifiers::SHIFT);
        window.until("both are read", App::is_read);
        assert_eq!(window.name(), "2 photos");
        window.tick(keyword);
        window.click("Change");
        window.until(keyword, move |app| {
            app.pending_count() == pending && !app.is_staging() && app.is_read()
        });
    };
    // Each photo gets a row for the paths and one for the flat field.
    tick_for_group(&mut window, "IMG_00001.jpg", "IMG_00002.jpg", "jungle", 4);
    tick_for_group(&mut window, "IMG_00002.jpg", "IMG_00003.jpg", "cenote", 8);
    assert_eq!(
        std::fs::read(&photo).unwrap(),
        before,
        "nothing is written before Write"
    );
    assert_eq!(window.write(), "3 photos written.");
    assert_eq!(
        on_disk(photos.path()),
        pairs([
            ("jungle;", "river; jungle;"),
            ("jungle; cenote;", "jungle; cenote;"),
            ("cenote;", "cenote;")
        ])
    );

    // The first group was wrong: its keyword is taken out of every photo that has it. Two of the
    // three hold it; its box goes from some, to all, to none.
    window.harness.state_mut().look_mut().other_fields = true;
    window.key(Key::Escape);
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    assert!(window.says("The photos differ"));
    window.tick("jungle");
    assert_eq!(window.app().difference(), (vec!["jungle".to_string()], vec![]));
    window.tick("jungle");
    assert_eq!(window.app().difference(), (vec![], vec!["jungle".to_string()]));
    window.stage(4);
    window.open_pending(4);
    let row = |file: &str, field: &str| [file.to_string(), field.to_string(), "---jungle".to_string()];
    assert_eq!(
        window.pending(),
        [
            row("IMG_00001.jpg", "Hierarchical Keywords"),
            row("IMG_00001.jpg", "Keywords"),
            row("IMG_00002.jpg", "Hierarchical Keywords"),
            row("IMG_00002.jpg", "Keywords"),
        ]
    );
    window.click("Back to the photos");
    assert_eq!(window.write(), "2 photos written.");
    assert_eq!(
        on_disk(photos.path()),
        pairs([("", "river;"), ("cenote;", "cenote;"), ("cenote;", "cenote;")])
    );
}

/// With every box off, a ticked keyword is written alone, in the paths and in the flat field: the
/// category and the keywords above it that are not ticked stay out, as in FPT. A keyword above it is
/// written where its box is ticked, by the user or by "Include Parent Keywords" (SPEC.md §7.3).
#[test]
fn with_every_box_off_a_ticked_keyword_is_written_without_what_is_above_it() {
    let data = tempfile::tempdir().unwrap();
    // Plain keywords at the top that only group the list, indented by one space, a keyword under two
    // of them, and a category.
    let list = "[Region]\n Andes\nPLACE\n Peru\n Chile\nTHING\n Car\nTOOL\n Car\n";
    use_list(data.path(), list, Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.select("IMG_00002.jpg");
    window.until("it is read", App::is_read);
    // The boxes above the keyword box are closed and the other fields folded away: every row of the
    // tree is on screen, also below the keywords used last.
    window.click("Preview box");
    window.click("Information box");
    window.click("Hide the other fields");
    // The panel starts with the saved boxes: none is ticked.
    let boxes = [
        "Include Parent [Categories]",
        "Include Parent Keywords",
        "Include {Synonyms}",
    ];
    let options = |window: &mut Window, tick: Option<&str>| {
        window.click("Options of the keyword lists");
        if let Some(label) = tick {
            window.tick(label);
        }
        let ticked: Vec<&str> = boxes.into_iter().filter(|label| window.ticked(label)).collect();
        window.key(Key::Escape);
        ticked
    };
    assert!(options(&mut window, None).is_empty());
    window.tick("Andes");
    window.tick("Peru");
    assert_eq!(window.app().difference().0, ["Andes", "Peru"]);
    // The category is written only while its box is ticked: also for a keyword that is ticked already.
    assert_eq!(
        options(&mut window, Some("Include Parent [Categories]")),
        ["Include Parent [Categories]"]
    );
    assert_eq!(window.app().difference().0, ["Region", "Region|Andes", "Peru"]);
    assert!(options(&mut window, Some("Include Parent [Categories]")).is_empty());
    assert_eq!(window.app().difference().0, ["Andes", "Peru"]);
    // A row for the paths and one for the flat field.
    window.stage(2);

    // A keyword above that the user ticks is written, and is a part of the path. (The chips of the
    // keywords used last came above the tree: the frames after the selection lay it out again.)
    window.select("IMG_00003.jpg");
    window.until("it is read", App::is_read);
    window.turn_for(Duration::from_millis(30));
    window.tick("PLACE");
    assert!(window.ticked("PLACE"));
    window.tick("Peru");
    assert_eq!(window.app().difference().0, ["PLACE", "PLACE|Peru"]);
    // "Include Parent Keywords" ticks it with the keyword: the same.
    window.click("Cancel");
    assert_eq!(
        options(&mut window, Some("Include Parent Keywords")),
        ["Include Parent Keywords"]
    );
    window.tick("Peru");
    assert!(window.ticked("PLACE"));
    assert_eq!(window.app().difference().0, ["PLACE", "PLACE|Peru"]);
    window.stage(4);
    assert!(options(&mut window, Some("Include Parent Keywords")).is_empty());

    // A keyword under two parents, written alone, is one value.
    window.select("IMG_00001.jpg");
    window.until("it is read", App::is_read);
    window.turn_for(Duration::from_millis(30));
    window.tick("Car");
    assert_eq!(window.app().difference().0, ["Car"]);
    window.stage(6);
    assert_eq!(window.write(), "3 photos written.");
    assert_eq!(
        on_disk(photos.path()),
        pairs([
            ("Car;", "river; Car;"),
            ("Andes; Peru;", "Andes; Peru;"),
            ("PLACE; PLACE|Peru;", "PLACE; Peru;")
        ])
    );
    // What was written is ticked again, and is not in the box of keywords that are in no list.
    window.until("it is read", |app| app.is_read() && app.held() == ["Car"]);
    // Both boxes of the tree, and the chip under "Used last".
    let cars: Vec<_> = window
        .harness
        .query_all_by_role_and_label(Role::CheckBox, "Car")
        .map(|node| node.accesskit_node().toggled() == Some(eframe::egui::accesskit::Toggled::True))
        .collect();
    assert_eq!(cars, [true, true, true]);
    window.select("IMG_00002.jpg");
    window.until("it is read", |app| app.is_read() && app.held() == ["Andes", "Peru"]);
    assert!(window.ticked("Andes") && window.ticked("Peru"));
    assert_eq!(window.box_holds("Keywords that are in no list"), "");
}

#[test]
fn the_line_under_change_does_not_say_staged_after_the_write() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "together\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    window.tick("together");
    window.click("Change");
    window.until("it is staged", |app| app.pending_count() == 3 && !app.is_staging());
    assert!(
        window.app().panel_note().contains("not written yet"),
        "{}",
        window.app().panel_note()
    );
    assert_eq!(window.write(), "3 photos written.");
    assert_eq!(window.app().panel_note(), "3 photos written.");
}

#[test]
fn several_selected_photos_are_edited_together_each_keeping_its_own_values() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "together\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    assert!(window.says("The photos differ"));
    assert!(window.has(Role::Button, "Remove river from some of the photos"));
    window.tick("together");
    window.click("Change");
    window.until("it is staged", |app| app.pending_count() == 3 && !app.is_staging());
    assert_eq!(window.write(), "3 photos written.");
    let flat: Vec<String> = on_disk(photos.path()).into_iter().map(|(_, flat)| flat).collect();
    assert_eq!(flat, ["river; together;", "together;", "together;"]);
}

#[test]
fn moving_the_selection_stages_what_was_ticked_for_the_photos_it_was_ticked_for() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\nfjord\n", Options::default());
    let (photos, first) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("delta");
    window.key(Key::Escape);
    window.key(Key::ArrowRight);
    assert_eq!(window.name(), "IMG_00002.jpg");
    window.until("it is staged", |app| {
        app.pending_count() == 2 && !app.is_staging() && app.is_read()
    });
    assert!(
        window.app().write_status().contains("Staged for 1 photo"),
        "{}",
        window.app().write_status()
    );
    assert!(!window.ticked("delta"), "the next photo does not hold it");
    let pending = Engine::open(data.path()).unwrap().pending().unwrap();
    assert!(pending.iter().all(|op| Path::new(&op.path) == first), "{pending:?}");
    // The same when a page opens.
    window.tick("fjord");
    window.open_pending(4);
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);
    // And when the window is closed.
    window.until("it is read", |app| app.is_read());
    window.select("IMG_00003.jpg");
    window.tick("delta");
    window.harness.state_mut().close();
    drop(window);
    assert_eq!(Engine::open(data.path()).unwrap().pending_count().unwrap(), 6);
}

#[test]
fn what_is_ticked_while_a_folder_opens_is_staged_for_the_photos_it_was_ticked_for() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, first) = tagged_folder();
    let (others, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    // The tick comes before the window turns again, so before the listing can be shown.
    window.harness.state_mut().open_folder(others.path());
    window.harness.state_mut().tick("delta");
    let wanted = others.path().to_path_buf();
    window.until("the other folder is open", move |app| {
        app.entries().iter().all(|entry| entry.path.starts_with(&wanted)) && app.is_read()
    });
    window.until("it is staged", |app| app.pending_count() == 2);
    let pending = Engine::open(data.path()).unwrap().pending().unwrap();
    assert!(pending.iter().all(|op| Path::new(&op.path) == first), "{pending:?}");
}

#[test]
fn a_read_only_photo_says_why_and_cannot_be_edited() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let photos = tempfile::tempdir().unwrap();
    // Two XMP packets: FastTagger cannot tell which of them another program reads.
    let packet = |word: &str| synth::xmp_segment(&synth::xmp_packet(&[word])).unwrap();
    let spec = synth::JpegSpec {
        segments: vec![packet("river"), packet("lake")],
        ..synth::JpegSpec::default()
    };
    std::fs::write(photos.path().join("two-packets.jpg"), synth::jpeg(&spec).unwrap()).unwrap();
    put_photo(photos.path(), "usual.jpg", 4, &[]);
    let mut window = start(data.path());
    window.open(photos.path());
    assert!(window.says("more than one XMP segment"));
    window.tick("delta");
    assert_eq!(window.app().difference(), (vec![], vec![]));
    assert!(!window.enabled("Change"));
    let extra = window
        .harness
        .get_by_role_and_label(Role::TextInput, "Keywords that are in no list");
    assert!(extra.accesskit_node().is_disabled());
    // With a photo that can be edited, the other one is named, and nothing is hidden.
    window.key(Key::Escape);
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    assert!(window.says("1 of the 2 photos cannot be edited"));
    window.tick("delta");
    window.click("Change");
    window.until("it is staged", |app| app.pending_count() == 4 && !app.is_staging());
    // The check says what a write refuses, and the write refuses it, with the reason.
    window.open_pending(4);
    window.until("they are checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let problems: Vec<String> = window
        .app()
        .pending_rows()
        .into_iter()
        .filter(|row| row.problem)
        .map(|row| row.file)
        .collect();
    assert_eq!(problems, ["two-packets.jpg", "two-packets.jpg"]);
    window.click("Back to the photos");
    let refused = std::fs::read(photos.path().join("two-packets.jpg")).unwrap();
    let status = window.write();
    assert!(status.starts_with("1 photo written, 1 refused."), "{status}");
    assert_eq!(std::fs::read(photos.path().join("two-packets.jpg")).unwrap(), refused);
    assert_eq!(window.cell_says("two-packets.jpg"), "two-packets.jpg, not written");
    assert_eq!(window.cell_says("usual.jpg"), "usual.jpg, written");
}

#[test]
fn pending_changes_says_before_the_write_what_it_may_make_wrong() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    let credentials = synth::segment(0xeb, b"JP\0\x01\0\0\0\x01\0\0\0\x08jumb").unwrap();
    let spec = synth::JpegSpec {
        segments: vec![
            synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap(),
            credentials.clone(),
        ],
        ..synth::JpegSpec::default()
    };
    let photo = photos.path().join("signed.jpg");
    std::fs::write(&photo, synth::jpeg(&spec).unwrap()).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.type_keywords(" glacier");
    window.stage(1);
    window.open_pending(1);
    window.until("it is checked", |app| !app.pending_rows()[0].status.is_empty());
    assert!(window.says("is free."), "the space that a write needs is shown");
    let status = window.app().pending_rows()[0].status.clone();
    assert!(status.contains("may make something wrong"), "{status}");
    assert!(window.says("1 photo holds something that the write may make wrong"));
    window.click_role(
        Role::ListBoxOption,
        "signed.jpg: Keywords: river; glacier;",
        Modifiers::NONE,
    );
    assert!(window.says("content credentials"));
    // It is written all the same, with every byte of the credentials.
    window.click("Back to the photos");
    assert_eq!(window.write(), "1 photo written.");
    let written = std::fs::read(&photo).unwrap();
    assert!(written.windows(credentials.len()).any(|part| part == credentials));
}

#[test]
fn pending_changes_shows_what_a_write_would_do_and_a_change_is_corrected_or_deleted_by_its_row() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let before = std::fs::read(&photo).unwrap();
    {
        let engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
        stage_elsewhere(&engine, &photos.path().join("IMG_00002.jpg"), "zebra");
        stage_elsewhere(&engine, &photos.path().join("IMG_00003.jpg"), "apple; pear");
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("they are pending", |app| app.pending_count() == 3);
    window.open_pending(3);
    window.until("they are checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let changes =
        |window: &Window| -> Vec<String> { window.pending().into_iter().map(|[_, _, change]| change).collect() };
    assert_eq!(changes(&window), ["+++glacier", "zebra;", "apple; pear;"]);
    // Sorted by a column, and the other way round: the rows are the same operations.
    window.click("Sort by Change");
    assert_eq!(changes(&window), ["+++glacier", "apple; pear;", "zebra;"]);
    window.click("Sort by Change");
    assert_eq!(changes(&window), ["zebra;", "apple; pear;", "+++glacier"]);
    window.click("Sort by File");
    assert_eq!(changes(&window), ["+++glacier", "zebra;", "apple; pear;"]);

    // A row is corrected: it is another operation in its place, and nothing else changes.
    window.click_role(Role::ListBoxOption, "IMG_00002.jpg: Keywords: zebra;", Modifiers::NONE);
    window.go_into("The change of the selected row");
    assert_eq!(window.box_holds("The change of the selected row"), "zebra;");
    window.text(" yak");
    assert_eq!(window.box_holds("The change of the selected row"), "zebra; yak");
    window.key(Key::Enter);
    window.until("it is corrected", |app| {
        app.pending_rows().iter().any(|row| row.change == "zebra; yak;")
    });
    assert_eq!(window.app().pending_count(), 3);
    // A row is deleted, after a sort by its own name.
    window.click_role(
        Role::ListBoxOption,
        "IMG_00003.jpg: Keywords: apple; pear;",
        Modifiers::NONE,
    );
    window.click("Delete this change");
    window.until("it is gone", |app| {
        app.pending_count() == 2 && app.pending_rows().len() == 2
    });
    assert_eq!(changes(&window), ["+++glacier", "zebra; yak;"]);
    // Esc is the way back. No photo was touched.
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    assert_eq!(window.write(), "2 photos written.");
    let flat: Vec<String> = on_disk(photos.path()).into_iter().map(|(_, flat)| flat).collect();
    assert_eq!(flat, ["river; glacier;", "zebra; yak;", ""]);
    // All of them at once.
    let engine = Engine::open(data.path()).unwrap();
    stage_elsewhere(&engine, &photo, "+++late");
    window.until("it is shown", |app| app.pending_count() == 1);
    window.open_pending(1);
    window.click("Delete all changes");
    window.until("nothing is pending", |app| {
        app.pending_count() == 0 && app.pending_rows().is_empty()
    });
    assert!(window.says("Nothing is staged."));
}

/// Gate C (SPEC.md §19 C, §17.4 "batch impact against actual results"): for a mixed batch, a photo that is
/// written, one whose changes cancel out and one that another program saved after the staging, the
/// batch impact on Pending Changes and the status of each row say what the write then does.
#[test]
fn the_batch_impact_of_a_mixed_batch_is_what_the_write_does() {
    let data = tempfile::tempdir().unwrap();
    let (photos, first) = tagged_folder();
    let (second, third) = (photos.path().join("IMG_00002.jpg"), photos.path().join("IMG_00003.jpg"));
    let original_second = std::fs::read(&second).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);
    // Staged in this window: a keyword for the first photo.
    window.type_keywords(" glacier");
    window.stage(1);
    // Staged by another FastTagger: two changes that cancel out, and one for a photo that another
    // program then saves.
    {
        let other = Engine::open(data.path()).unwrap();
        stage_elsewhere(&other, &second, "+++fjord");
        stage_elsewhere(&other, &second, "---fjord");
        stage_elsewhere(&other, &third, "+++lake");
    }
    put_photo(photos.path(), "IMG_00003.jpg", 99, &["other"]);
    let saved_elsewhere = std::fs::read(&third).unwrap();
    window.until("they are pending", |app| app.pending_count() == 4);

    window.open_pending(4);
    window.until("they are checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let status_of = |window: &Window, name: &str| -> Vec<String> {
        let rows = window.app().pending_rows();
        rows.iter()
            .filter(|row| row.file == name)
            .map(|row| row.status.clone())
            .collect()
    };
    assert_eq!(status_of(&window, "IMG_00001.jpg"), ["will be written"]);
    assert_eq!(
        status_of(&window, "IMG_00002.jpg"),
        ["the photo already holds this", "the photo already holds this"]
    );
    let third_rows = status_of(&window, "IMG_00003.jpg");
    assert!(
        third_rows.len() == 1 && third_rows[0].starts_with("conflict"),
        "{third_rows:?}"
    );
    let summary = "1 photo will be written, 1 already holds what is asked, 1 conflict. \
                   Tags written: IPTC:Keywords in 1 photo, XMP-dc:Subject in 1 photo. The write keeps up to ";
    assert!(window.says(summary), "the batch impact is not {summary:?}");
    window.click("Back to the photos");

    // The write does what the impact said, photo by photo.
    let status = window.write();
    assert!(
        status.starts_with("1 photo written, 1 already as wanted, 1 conflict."),
        "{status}"
    );
    let outcome_of = |window: &Window, photo: &Path| -> &'static str {
        let results = window.app().results();
        let found = results.iter().find(|entry| Path::new(&entry.path) == photo);
        found.map_or("not in the results", |entry| entry.outcome)
    };
    assert_eq!(outcome_of(&window, &first), "Written");
    assert_eq!(outcome_of(&window, &second), "Already as wanted");
    assert_eq!(outcome_of(&window, &third), "Conflict");
    assert_eq!(window.app().results().len(), 3);
    assert_eq!(
        on_disk(photos.path())[0].1,
        "river; glacier;",
        "the first photo is written"
    );
    assert!(
        std::fs::read(&second).unwrap() == original_second,
        "the second photo was changed"
    );
    assert!(
        std::fs::read(&third).unwrap() == saved_elsewhere,
        "the third photo was changed"
    );
    // Only the conflict stays pending.
    window.until("the conflict is pending", |app| app.pending_count() == 1);
    let pending = Engine::open(data.path()).unwrap().pending().unwrap();
    assert!(
        pending.len() == 1 && Path::new(&pending[0].path) == third,
        "{pending:?}"
    );
}

/// What another FastTagger stages lists Pending Changes again. Until the check that follows answers,
/// the rows of photos whose changes stayed the same keep what the last check found: their status is
/// not empty for a moment. A change elsewhere can be seen after the page was checked, also when the
/// window already counted it.
#[test]
fn a_change_elsewhere_keeps_the_check_of_the_rows_it_did_not_change() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let second = photos.path().join("IMG_00002.jpg");
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);
    window.type_keywords(" glacier");
    window.stage(1);
    window.open_pending(1);
    window.until("it is checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let status_of = |window: &Window| -> Vec<(String, String)> {
        let rows = window.app().pending_rows();
        rows.into_iter().map(|row| (row.file, row.status)).collect()
    };
    let checked = [("IMG_00001.jpg".to_string(), "will be written".to_string())];
    assert_eq!(status_of(&window), checked);
    // The page was checked once and is not listed again by itself: the next check that answers is
    // the one after the change elsewhere, and it waits. The new list is in the window before it.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::PendingChecked(_))));
    stage_elsewhere(&Engine::open(data.path()).unwrap(), &second, "+++fjord");
    window.until_held("the page is listed again and checked");
    let [kept, new] = [checked[0].clone(), ("IMG_00002.jpg".to_string(), String::new())];
    assert_eq!(status_of(&window), [kept, new], "only the new row waits for the check");
    window.hold.release();
    window.until("it is checked again", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let both = ["IMG_00001.jpg", "IMG_00002.jpg"].map(|name| (name.to_string(), "will be written".to_string()));
    assert_eq!(status_of(&window), both);
}

/// The check of the pending changes arrives in the frame of a click on "Save this change": the lines of
/// the selected row grow, and the button stays where it was, so the click is not lost.
#[test]
fn a_correction_is_saved_when_the_check_arrives_with_the_click() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    {
        let engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("it is pending", |app| app.pending_count() == 1);
    // The check that the page asks for by itself waits.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::PendingChecked(_))));
    window.open_pending(1);
    window.until_held("the check is held");
    window.click_role(
        Role::ListBoxOption,
        "IMG_00001.jpg: Keywords: +++glacier",
        Modifiers::NONE,
    );
    window.go_into("The change of the selected row");
    window.key_with(Modifiers::COMMAND, Key::A);
    window.text("+++lake");
    assert!(window.says("Not checked against the photo yet."));
    // The check goes to the window, and a second one is held: the first is there before the click.
    window
        .hold
        .move_to(|seen| matches!(seen, Seen::Worker(Evt::PendingChecked(_))));
    window.harness.state_mut().check_pending();
    assert!(window.hold.reached(), "the second check is held");
    window.click("Save this change");
    window.hold.release();
    window.until("it is corrected", |app| {
        app.pending_rows().first().is_some_and(|row| row.change == "+++lake")
    });
}

#[test]
fn after_a_write_every_photo_is_listed_with_its_outcome_and_reason_and_after_a_restore_too() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    {
        let engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
        stage_elsewhere(&engine, &photos.path().join("IMG_00002.jpg"), "+++glacier");
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("they are pending", |app| app.pending_count() == 2);
    // The second photo is changed by another program after it was staged: a conflict.
    put_photo(photos.path(), "IMG_00002.jpg", 99, &["other"]);
    let status = window.write();
    assert!(status.starts_with("1 photo written, 1 conflict."), "{status}");
    let outcomes: Vec<(String, bool)> = window
        .app()
        .results()
        .iter()
        .map(|entry| (entry.outcome.to_string(), entry.ok))
        .collect();
    assert_eq!(
        outcomes,
        [("Written".to_string(), true), ("Conflict".to_string(), false)]
    );
    assert!(!window.app().results()[1].reason.is_empty());
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, written");
    assert_eq!(window.cell_says("IMG_00002.jpg"), "IMG_00002.jpg, not written");
    assert_eq!(window.app().pending_count(), 1, "the conflict stays pending");
    // The page names each.
    window.click("Result per photo");
    assert_eq!(window.app().page(), Page::Results);
    assert!(window.says("Result of the write (2 photos)"));
    assert!(window.says("IMG_00002.jpg: Conflict"));
    window.click("Back to the photos");

    // Restore last write puts the original back, byte for byte.
    window.select("IMG_00001.jpg");
    window.until("it can be restored", App::can_restore_last);
    window.click("Menu");
    window.click("Restore last write");
    window.until("it is restored", |app| !app.is_writing() && app.is_read());
    assert!(std::fs::read(&photo).unwrap() == original, "the original is back");
    assert_eq!(window.app().results()[0].outcome, "Restored");
    window.until("the panel is read again", |app| !app.can_restore_last());
    window.click("Menu");
    assert!(!window.enabled("Restore last write"), "there is no other write of it");
}

/// When the write has ended, the photo's mark says that it is written: the indicators of the worker come
/// before the end of the write, not after it. The worker stops at its first event after the end.
#[test]
fn a_photo_is_marked_written_as_soon_as_the_write_has_ended() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    {
        let engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("it is pending", |app| app.pending_count() == 1);
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
    let mut ended = false;
    window.hold.arm_at(move |seen| match seen {
        Seen::Worker(Evt::Written(_)) => {
            ended = true;
            false
        }
        Seen::Worker(_) => ended,
        Seen::Folder(_) | Seen::Picture(_) => false,
    });
    window.click("Write Changed Metadata");
    window.until("the write ended", |app| !app.is_writing());
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, written");
    assert_eq!(window.app().pending_count(), 0);
}

#[test]
fn restore_batch_asks_first_and_then_restores_every_photo_of_the_last_write() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    let before: Vec<Vec<u8>> = (1..=3)
        .map(|i| std::fs::read(photos.path().join(format!("IMG_0000{i}.jpg"))).unwrap())
        .collect();
    let now = || -> Vec<Vec<u8>> {
        (1..=3)
            .map(|i| std::fs::read(photos.path().join(format!("IMG_0000{i}.jpg"))).unwrap())
            .collect()
    };
    let mut window = start(data.path());
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    window.tick("delta");
    // Write takes what is ticked along.
    assert_eq!(window.write(), "3 photos written.");
    let written = now();
    assert!(written != before);
    window.until("the batch can be restored", |app| app.restorable_photos() == 3);
    window.click("Menu");
    window.click("Restore batch (3 photos)…");
    assert!(window.says("Restore 3 photos as they were before the last write?"));
    window.click("Leave them as they are");
    assert!(now() == written, "the answer was no");
    window.click("Menu");
    window.click("Restore batch (3 photos)…");
    window.click("Restore them");
    window.until("they are restored", |app| !app.is_writing() && app.results().len() == 3);
    assert_eq!(now(), before);
}

/// FPT's default field, `IPTC:Keywords` alone, writes XMP keywords in a HEIC, and Pending Changes says so for the HEIC
/// and not for the JPEG (SPEC.md §2, §5.7).
#[test]
fn pending_changes_says_that_fpts_keyword_field_writes_xmp_keywords_in_a_heic() {
    let data = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(data.path()).unwrap();
    let mut fields = engine.fields().to_vec();
    for field in fields.iter_mut().filter(|field| field.id == "keywords") {
        field.tags = vec!["IPTC:Keywords".to_string()];
    }
    engine.save_configuration(fields, Settings::default(), "user").unwrap();
    drop(engine);
    let photos = tempfile::tempdir().unwrap();
    std::fs::write(
        photos.path().join("a.jpg"),
        synth::jpeg(&synth::JpegSpec::default()).unwrap(),
    )
    .unwrap();
    std::fs::write(photos.path().join("b.heic"), synth::heic(None)).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    window.type_keywords(" glacier");
    window.stage(2);
    window.open_pending(2);
    window.until("they are checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let note = fasttagger_core::plan::KEYWORDS_IN_XMP;
    for (name, says) in [("b.heic", true), ("a.jpg", false)] {
        let rows = window.app().pending_rows();
        let row = rows.iter().find(|row| row.file == name).expect(name);
        assert!(!row.problem, "{name}: {}", row.status);
        let label = format!("{}: {}: {}", row.file, row.field, row.change);
        window.click_role(Role::ListBoxOption, &label, Modifiers::NONE);
        assert!(window.says(&format!("{name} in")), "{name}: its details are shown");
        assert_eq!(window.says(note), says, "{name}");
    }
    window.click("Back to the photos");
    assert_eq!(window.write(), "2 photos written.");
    let engine = Engine::open(data.path()).unwrap();
    for name in ["a.jpg", "b.heic"] {
        let view = engine.view(&photos.path().join(name)).unwrap();
        assert_eq!(view.text("keywords"), "glacier;", "{name}");
    }
}

/// PNGs and HEICs are shown, read, tagged, written and restored as JPEGs are (SPEC.md §2, §10.7, §10.8; View All
/// Metadata is in `metadata`, the larger view in `larger`). A HEIC's picture is shown where the system can
/// decode it, and otherwise the cell says that it cannot be shown (`larger`).
#[test]
fn photos_of_every_format_in_a_folder_are_tagged_written_and_restored_together() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\n", Options::default());
    let (photos, _) = tagged_folder();
    let png = |name: &str, chunks: Vec<Vec<u8>>| {
        let spec = synth::PngSpec {
            width: 160,
            height: 120,
            seed: 7,
            chunks,
            ..synth::PngSpec::default()
        };
        std::fs::write(photos.path().join(name), synth::png(&spec).unwrap()).unwrap();
    };
    let packet = synth::png_xmp_chunk(&synth::xmp_packet(&["river"])).unwrap();
    png("IMG_00004.png", vec![packet]);
    png("IMG_00005.PNG", vec![]);
    let packet = synth::xmp_packet(&["river"]);
    std::fs::write(photos.path().join("IMG_00006.heic"), synth::heic(Some(&packet))).unwrap();
    std::fs::write(photos.path().join("IMG_00007.HEIC"), synth::heic(None)).unwrap();
    std::fs::write(photos.path().join("IMG_00008.png"), b"not a picture").unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    assert_eq!(window.app().folder_status(), "8 photos");
    let names: Vec<&str> = window.app().entries().iter().map(|entry| entry.name.as_str()).collect();
    let expected = [
        "IMG_00001.jpg",
        "IMG_00002.jpg",
        "IMG_00003.jpg",
        "IMG_00004.png",
        "IMG_00005.PNG",
        "IMG_00006.heic",
        "IMG_00007.HEIC",
        "IMG_00008.png",
    ];
    assert_eq!(names, expected);
    // A picture, or that it cannot be shown.
    window.until("every picture is there", |app| app.pictures_shown() == 8);
    let all = || -> Vec<Vec<u8>> {
        let read = |name| std::fs::read(photos.path().join(name)).unwrap();
        expected.into_iter().map(read).collect()
    };
    let originals = all();

    // One tick for the photos of every format.
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.click_photo("IMG_00007.HEIC", Modifiers::SHIFT);
    window.until("the seven are read", |app| app.is_read() && app.selection().len() == 7);
    window.tick("glacier");
    window.key_with(Modifiers::COMMAND, Key::S);
    window.until("it is staged", |app| !app.is_staging() && app.pending_count() >= 7);
    assert_eq!(all(), originals, "staging changes no photo");
    assert_eq!(window.write(), "7 photos written.");
    for (name, held) in [
        ("IMG_00001.jpg", &["glacier"][..]),
        ("IMG_00003.jpg", &["glacier"]),
        ("IMG_00004.png", &["glacier"]),
        ("IMG_00005.PNG", &["glacier"]),
        ("IMG_00006.heic", &["glacier"]),
        ("IMG_00007.HEIC", &["glacier"]),
    ] {
        window.select(name);
        assert_eq!(window.app().held(), held, "{name}");
    }
    // The flat field is there too, with what the photo held before.
    let engine = Engine::open(data.path()).unwrap();
    for (name, held) in [
        ("IMG_00001.jpg", "river; glacier;"),
        ("IMG_00004.png", "river; glacier;"),
        ("IMG_00005.PNG", "glacier;"),
        ("IMG_00006.heic", "river; glacier;"),
        ("IMG_00007.HEIC", "glacier;"),
    ] {
        let view = engine.view(&photos.path().join(name)).unwrap();
        assert_eq!(view.text("keywords"), held, "{name}");
    }
    drop(engine);
    assert_eq!(all()[7], originals[7], "what is no picture is left as it is");

    // The whole batch goes back, byte for byte.
    window.until("the batch can be restored", |app| app.restorable_photos() == 7);
    window.click("Menu");
    window.click("Restore batch (7 photos)…");
    window.click("Restore them");
    window.until("they are restored", |app| !app.is_writing() && app.results().len() == 7);
    assert_eq!(all(), originals);
}

#[test]
fn an_interrupted_write_is_shown_in_the_recovery_view_at_the_next_start_and_the_user_decides() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    // An earlier run of FastTagger stopped between retaining the original and replacing the photo ...
    {
        let mut engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
        engine.set_fault(Some(Box::new(|step| {
            if step == Step::BeforeReplace {
                Err(Error::internal("stopped by the test"))
            } else {
                Ok(())
            }
        })));
        let report = engine.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert!(matches!(report.files[0].1, FileOutcome::NeedsRecovery { .. }));
    }
    // ... and then the photo disappeared.
    std::fs::remove_file(&photo).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("it is said", |app| {
        app.notices()
            .iter()
            .any(|notice| notice.about == About::Recovery && notice.problem)
    });
    assert!(window.says("FastTagger was interrupted while it worked on 1 photo. 1 photo needs your decision."));
    assert_eq!(window.app().entries().len(), 2);
    assert!(!photo.exists(), "nothing is put back without the user");
    window.click("Recovery");
    assert_eq!(window.app().page(), Page::Recovery);
    window.all_are_named("Recovery");
    assert!(window.has(Role::Button, "Keep as it is: IMG_00001.jpg"));
    // The user decides: the retained copy is put back, exactly.
    window.click("Restore from the copy: IMG_00001.jpg");
    window.until("it is back", |app| app.entries().len() == 3);
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    assert!(window.says("The retained original was restored where the photo was missing."));
    window.click("Back to the photos");
    // The photo that was selected still is, at its new place.
    assert_eq!(
        (window.app().selection(), window.name()),
        (vec![1], "IMG_00002.jpg".to_string())
    );
    // The edit of the interrupted write is still pending; nothing was replayed. Now it is written.
    assert_eq!(window.app().pending_count(), 1);
    assert_eq!(window.write(), "1 photo written.");
    assert_eq!(on_disk(photos.path())[0].1, "river; glacier;");
}

// -------------------------------------------------------------------------------------------------
// With another FastTagger, and with a busy worker

const SECOND_PROCESS: &str = "FASTTAGGER_TEST_SECOND_PROCESS";

/// The second process of the test below: it writes what is pending, and waits before the replace
/// until the file "go" is there. Without its environment it is no test.
#[test]
fn a_second_process() {
    let Some(data) = std::env::var_os(SECOND_PROCESS).map(PathBuf::from) else {
        return;
    };
    let mut engine = Engine::open(&data).expect("the second process opens the store");
    let go = data.join("go");
    let at = data.join("at");
    engine.set_fault(Some(Box::new(move |step| {
        if step == Step::BeforeReplace {
            std::fs::write(&at, b"at").expect("the second process says where it is");
            let since = Instant::now();
            while !go.exists() {
                if since.elapsed() > Duration::from_secs(120) {
                    return Err(Error::internal("nobody told the second process to go on"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        Ok(())
    })));
    let report = engine
        .write(&AtomicBool::new(false), &mut |_, _| {})
        .expect("the second process writes");
    println!("DONE {}", report.count(|o| matches!(o, FileOutcome::Committed { .. })));
}

#[test]
fn a_photo_that_a_second_process_is_writing_is_a_conflict_and_its_pending_change_stays() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.type_keywords(" glacier");
    window.stage(1);
    // A second FastTagger process on the same store starts writing the photo and holds it.
    let mut other = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_second_process", "--nocapture"])
        .env(SECOND_PROCESS, data.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let since = Instant::now();
    while !data.path().join("at").exists() {
        assert!(since.elapsed() < WAIT, "the second process did not start its write");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The window's Write does not touch the photo that the other process holds.
    assert_eq!(
        window.write(),
        "1 conflict. Another FastTagger is writing this photo right now."
    );
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    assert_eq!(window.app().pending_count(), 1);
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, not written");
    // The edit that is being written can be neither corrected nor deleted, and the page says why.
    window.open_pending(1);
    let refused = |window: &mut Window, by: &str| {
        let since = Instant::now();
        while !window.says("This photo is being written right now") {
            assert!(since.elapsed() < WAIT, "{by}");
            window.turn_for(Duration::from_millis(10));
        }
        assert_eq!(window.app().pending_rows().len(), 1, "{by}");
        assert_eq!(window.app().pending_count(), 1, "{by}");
    };
    window.click("Delete all changes");
    refused(&mut window, "Delete all changes");
    window.click_role(
        Role::ListBoxOption,
        "IMG_00001.jpg: Keywords: river; glacier;",
        Modifiers::NONE,
    );
    assert!(!window.says("This photo is being written right now"));
    window.go_into("The change of the selected row");
    window.text("; fjord");
    window.key(Key::Enter);
    refused(&mut window, "a correction");
    window.click("Back to the photos");
    // The other process finishes. Without an action of the user the window finds nothing left to
    // write, and shows the photo as it now is.
    std::fs::write(data.path().join("go"), b"go").unwrap();
    // To its end: a closed pipe would be that process's failure.
    let said: Vec<String> = std::io::BufReader::new(other.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .collect();
    assert!(said.iter().any(|line| line.contains("DONE 1")), "{said:?}");
    assert!(other.wait().unwrap().success());
    window.until("it is written", |app| {
        app.pending_count() == 0 && app.held() == ["river", "glacier"]
    });
    assert_ne!(std::fs::read(&photo).unwrap(), original);
}

const SECOND_WINDOW: &str = "FASTTAGGER_TEST_SECOND_WINDOW";
/// How many photos the two windows write.
const TOGETHER: usize = 60;

/// The second window of the test below: it shows the same folder, and writes when it is told to.
/// Without its environment it is no test.
#[test]
fn a_second_window() {
    let Some(data) = std::env::var_os(SECOND_WINDOW).map(PathBuf::from) else {
        return;
    };
    let folder = PathBuf::from(std::env::var_os("FASTTAGGER_TEST_FOLDER").expect("the folder of photos"));
    let mut window = start(&data);
    window.open(&folder);
    window.until("it sees the staged edits", |app| app.pending_count() == TOGETHER);
    std::fs::write(data.join("ready"), b"ready").expect("the second window says that it is ready");
    let go = data.join("go");
    window.until("somebody says go", move |_| go.exists());
    println!("STATUS {}", window.write());
}

/// SPEC.md §17.3: two FastTagger processes on the same images, GUI + GUI. Both windows share the
/// store, as two windows of one user do, so both have the staged edits, and both write them at the
/// same time. Who writes which photo is not fixed; what must hold is.
#[test]
fn two_windows_that_write_the_same_pending_edits_write_each_photo_once() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), u32::try_from(TOGETHER).unwrap(), 0).unwrap();
    use_list(data.path(), "once\n", Options::default());
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    let files: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();
    let mut originals: Vec<Vec<u8>> = files.iter().map(|file| std::fs::read(file).unwrap()).collect();
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == TOGETHER);
    window.tick("once");
    window.stage(TOGETHER);
    let mut other = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_second_window", "--nocapture"])
        .env(SECOND_WINDOW, data.path())
        .env("FASTTAGGER_TEST_FOLDER", photos.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let since = Instant::now();
    while !data.path().join("ready").exists() {
        assert!(since.elapsed() < WAIT, "the second window did not come up");
        window.turn_for(Duration::from_millis(10));
    }
    // Both write. This window has written its first photo when the second one is told to: the first
    // photo takes about as long as a writer waits for another one, so without the head start chance
    // decides which window goes ahead. After some photos the user of this window presses Cancel: its
    // write stops after the photo in flight, and the second window writes what is left.
    let done = |app: &App| -> usize {
        app.write_status()
            .strip_prefix("Working… ")
            .and_then(|rest| rest.strip_suffix(" done"))
            .and_then(|count| count.parse().ok())
            .unwrap_or(0)
    };
    window.click("Write Changed Metadata");
    window.until("the first photo", |app| done(app) >= 1 || !app.is_writing());
    std::fs::write(data.path().join("go"), b"go").unwrap();
    window.until("some photos", |app| done(app) >= 20 || !app.is_writing());
    if window.app().is_writing() {
        window.click("Cancel");
    }
    window.until("the write ended", |app| !app.is_writing());
    let mine = window.app().write_status().to_string();
    let said: Vec<String> = std::io::BufReader::new(other.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .collect();
    assert!(other.wait().unwrap().success(), "{said:?}");
    let theirs = said
        .iter()
        .find_map(|line| line.split("STATUS ").nth(1))
        .expect("the second window says how its write ended")
        .to_string();

    // Every photo holds the edit exactly once.
    let reader_data = tempfile::tempdir().unwrap();
    let reader = Engine::open(reader_data.path()).unwrap();
    for file in &files {
        assert!(
            reader.view(file).unwrap().text("keywords").ends_with("once;"),
            "{}",
            file.display()
        );
    }
    // Nothing is pending and nothing waits for a review. Each photo was written by one window: it has
    // one retained original, which is the photo as it was.
    let shared = Engine::open(data.path()).unwrap();
    assert!(shared.pending().unwrap().is_empty());
    assert!(shared.recovery_items().unwrap().is_empty());
    let mut retained: Vec<Vec<u8>> = shared
        .store()
        .backup_paths()
        .unwrap()
        .iter()
        .map(|copy| std::fs::read(copy).unwrap())
        .collect();
    assert_eq!(retained.len(), TOGETHER, "{mine} / {theirs}");
    retained.sort();
    originals.sort();
    assert!(retained == originals, "a retained copy is not a photo as it was");
    // What the two windows report adds up to the folder.
    let written = |status: &str| -> usize {
        status
            .split(['.', ','])
            .map(str::trim)
            .find_map(|part| {
                part.strip_suffix(" photos written")
                    .or_else(|| part.strip_suffix(" photo written"))
            })
            .map_or(0, |count| count.parse().expect("a number of photos"))
    };
    assert_eq!(written(&mine) + written(&theirs), TOGETHER, "{mine} / {theirs}");
    assert!(
        written(&mine) >= 1 && written(&theirs) >= 1,
        "both windows wrote photos: {mine} / {theirs}"
    );
}

#[test]
fn what_another_fasttagger_stages_deletes_and_writes_is_shown_without_a_user_action() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "mine\n", Options::default());
    let (photos, photo) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.tick("mine");
    let other = Engine::open(data.path()).unwrap();
    // It stages an edit of the photo that this window shows; what is ticked here stays.
    stage_elsewhere(&other, &photo, "+++glacier");
    window.until("it is shown", |app| {
        app.pending_count() == 1 && app.held() == ["river", "glacier"]
    });
    assert_eq!(window.app().difference().0, ["mine"]);
    window.stage(2);
    // The same on the Pending Changes page: one more change, and then one less.
    window.open_pending(2);
    stage_elsewhere(&other, &photo, "+++delta");
    window.until("one more", |app| app.pending_rows().len() == 3);
    let delta = other.pending().unwrap()[2].id.clone();
    assert_eq!(other.discard(&[delta]).unwrap().discarded, 1);
    window.until("one less", |app| app.pending_rows().len() == 2);
    window.click("Back to the photos");
    // It writes what is pending: both edits, its own and this window's.
    let report = other.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert_eq!(
        report.count(|o| matches!(o, FileOutcome::Committed { .. })),
        1,
        "the other FastTagger's write: {:?}, not started {:?}",
        report.files,
        report.not_started
    );
    window.until("it is written", |app| app.pending_count() == 0 && app.is_read());
    window.until("the photo is as it is", |app| {
        app.held() == ["mine", "river", "glacier"]
    });
    window.until("it can be restored", |app| {
        app.can_restore_last() && app.restorable_photos() == 1
    });
    window.click("Menu");
    assert!(window.enabled("Restore last write"));
    assert!(window.has(Role::Button, "Restore batch (1 photo)…"));
}

#[test]
fn keyword_lists_that_another_fasttagger_saved_are_used_without_a_restart() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    assert!(window.says("There is no keyword list yet"));
    use_list(data.path(), "delta\n", Options::default());
    let since = Instant::now();
    while !window.has(Role::CheckBox, "delta") {
        assert!(since.elapsed() < WAIT, "the list is in use");
        window.turn_for(Duration::from_millis(10));
    }
}

#[test]
fn closing_the_window_during_a_write_finishes_the_photo_in_flight_and_keeps_the_rest_pending() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    let count: usize = 40;
    synth::write_folder(photos.path(), 40, 0).unwrap();
    let files: Vec<PathBuf> = (1..=count)
        .map(|i| photos.path().join(format!("IMG_{i:05}.jpg")))
        .collect();
    let originals: Vec<Vec<u8>> = files.iter().map(|file| std::fs::read(file).unwrap()).collect();
    // Edits of every photo are pending from an earlier run.
    {
        let engine = Engine::open(data.path()).unwrap();
        let staged = engine
            .stage(&StageRequest {
                files: files.clone(),
                field_id: "keywords".to_string(),
                text: "+++closing".to_string(),
            })
            .unwrap();
        assert_eq!(staged.staged.len(), count);
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("they are pending", move |app| app.pending_count() == count);
    // The write starts, and the window is closed while it runs.
    window.click("Write Changed Metadata");
    window.until("it works", |app| {
        app.write_status().starts_with("Working") || !app.is_writing()
    });
    window.harness.state_mut().close();
    drop(window);
    // Every photo is one complete version, nothing was left half done, and what was not written is
    // still pending.
    let engine = Engine::open(data.path()).unwrap();
    assert!(engine.recover().unwrap().is_empty(), "no transaction was left open");
    let written = files
        .iter()
        .zip(&originals)
        .filter(|(file, original)| &std::fs::read(file).unwrap() != *original)
        .count();
    let pending = engine.pending().unwrap().len();
    assert!(written >= 1, "the photo in flight was finished");
    assert_eq!(written + pending, count);
    for file in &files {
        let keywords = engine.view(file).unwrap().text("keywords");
        assert!(keywords.is_empty() || keywords == "closing;", "{keywords}");
    }
    drop(engine);
    // Relaunch: the rest is pending in the window, and a Write completes it.
    if pending > 0 {
        let mut window = start(data.path());
        window.open(photos.path());
        window.until("the rest is pending", move |app| app.pending_count() == pending);
        let status = window.write();
        assert!(status.ends_with("written."), "{status}");
        window.until("nothing is pending", |app| app.pending_count() == 0);
    }
    assert!(
        files
            .iter()
            .zip(&originals)
            .all(|(file, original)| &std::fs::read(file).unwrap() != original)
    );
}

impl Window {
    /// Holds the worker, and fills its queue: 256 commands wait.
    ///
    /// The worker is held at the answer to a check that is sent here. Every command that the
    /// window sent before it has then left the queue: an event of one of those, still on its way
    /// when the hold is armed, would leave that check waiting and the queue one too full.
    /// So no check of the window's own may be in flight.
    fn fill_queue(&mut self) {
        self.hold
            .arm_at(|seen| matches!(seen, Seen::Worker(Evt::PendingChecked(_))));
        self.harness.state_mut().check_pending();
        assert!(self.hold.reached(), "the worker is held");
        for _ in 0..256 {
            self.harness.state_mut().check_pending();
        }
    }
}

#[test]
fn a_command_that_finds_the_queue_full_is_refused_with_its_reason_and_can_be_tried_again() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("delta");
    window.stage(2);
    window.fill_queue();
    assert_eq!(
        window.app().write_status(),
        "",
        "256 commands wait, and none is refused"
    );
    // The user goes on selecting: a selection is never refused.
    window.key(Key::Escape);
    for _ in 0..20 {
        window.key(Key::ArrowRight);
        window.key(Key::ArrowLeft);
    }
    window.key(Key::ArrowRight);
    assert_eq!(window.app().write_status(), "");
    // Write is refused at once: the window says why and does not say that it writes.
    window.click("Write Changed Metadata");
    assert_eq!(window.app().write_status(), "FastTagger is busy; try again in a moment");
    assert!(!window.app().is_writing());
    window.hold.release();
    // The worker goes through what waits, up to the latest selection. Nothing was written, and the
    // edit is still pending.
    window.until("the second photo is read", |app| app.is_read());
    assert_eq!(window.name(), "IMG_00002.jpg");
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    assert_eq!(window.app().pending_count(), 2);
    // Tried again, the write is done.
    assert_eq!(window.write(), "1 photo written.");
    assert_ne!(std::fs::read(&photo).unwrap(), original);
}

#[test]
fn a_tick_that_the_full_queue_refused_stays_and_nothing_goes_past_it() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    let (others, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("delta");
    window.fill_queue();
    // Change is refused with the reason, and the tick stays.
    window.click("Change");
    assert!(window.says("Not staged: FastTagger is busy; try again in a moment"));
    assert_eq!(window.app().difference().0, ["delta"]);
    // Nothing goes past it: not another selection, not a page, not another folder, not a write.
    window.key(Key::Escape);
    window.key(Key::ArrowRight);
    assert_eq!(window.app().selection(), [0]);
    window.click_photo("IMG_00003.jpg", Modifiers::NONE);
    assert_eq!(window.app().selection(), [0]);
    window.click("No pending changes");
    assert_eq!(window.app().page(), Page::Browse);
    window.harness.state_mut().open_folder(others.path());
    window.turn_for(Duration::from_millis(50));
    assert_eq!(window.app().folders(), [photos.path().to_path_buf()]);
    window.click("Write Changed Metadata");
    assert!(!window.app().is_writing());
    assert_eq!(window.app().difference().0, ["delta"]);
    // With room in the queue it is staged.
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    window.click("Change");
    window.until("it is staged", |app| app.pending_count() == 2 && !app.is_staging());
}

#[test]
fn no_page_waits_for_a_command_that_the_full_queue_refused() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    {
        let engine = Engine::open(data.path()).unwrap();
        stage_elsewhere(&engine, &photo, "+++glacier");
    }
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("it is pending", |app| app.pending_count() == 1);
    // The page opens and says why it has no rows, instead of waiting for them.
    window.fill_queue();
    window.click("1 pending change");
    assert_eq!(window.app().page(), Page::Pending);
    assert!(window.says("FastTagger is busy; try again in a moment"));
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    window.click("Back to the photos");
    window.open_pending(1);
    // A check, a correction and a deletion that are refused say so too, and can be tried again.
    window.until("it is checked", |app| !app.pending_rows()[0].status.is_empty());
    window.fill_queue();
    window.click("Delete all changes");
    assert!(window.says("FastTagger is busy; try again in a moment"));
    assert_eq!(window.app().pending_rows().len(), 1);
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    window.click("Delete all changes");
    window.until("it is gone", |app| {
        app.pending_count() == 0 && app.pending_rows().is_empty()
    });
}

#[test]
fn a_folder_that_was_asked_for_is_shown_when_what_was_ticked_has_been_staged() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    let (others, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    // The folder is asked for, and then something is ticked while the queue is full.
    window.fill_queue();
    window.harness.state_mut().open_folder(others.path());
    window.harness.state_mut().tick("delta");
    window.until("it waits", |app| {
        app.folder_status() == "The folder is shown when what was ticked has been staged."
    });
    assert!(
        window
            .app()
            .entries()
            .iter()
            .all(|entry| entry.path.starts_with(photos.path()))
    );
    // The user does nothing for it: when the worker takes the ticks, the folder is shown.
    window.hold.release();
    let wanted = others.path().to_path_buf();
    window.until("the folder is shown", move |app| {
        app.entries().iter().all(|entry| entry.path.starts_with(&wanted)) && app.pending_count() == 2
    });
}

#[test]
fn the_latest_of_many_selections_during_a_write_is_shown_and_the_summary_of_the_write_stays() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), 30, 0).unwrap();
    let files: Vec<PathBuf> = (1..=30)
        .map(|i| photos.path().join(format!("IMG_{i:05}.jpg")))
        .collect();
    {
        let engine = Engine::open(data.path()).unwrap();
        engine
            .stage(&StageRequest {
                files,
                field_id: "keywords".to_string(),
                text: "+++many".to_string(),
            })
            .unwrap();
    }
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("they are pending", |app| app.pending_count() == 30);
    window.click("Write Changed Metadata");
    window.key(Key::Escape);
    for _ in 0..10 {
        window.key(Key::ArrowRight);
    }
    let selected = window.app().selection();
    window.until("the write ended", |app| !app.is_writing() && app.is_read());
    assert_eq!(window.app().write_status(), "30 photos written.");
    assert_eq!((window.app().selection(), selected), (vec![10], vec![10]));
    window.until("the latest selection is shown", |app| app.held() == ["many"]);
}

#[test]
fn after_a_folder_could_not_be_read_the_folder_before_it_is_not_open_any_more() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let staging = photos.path().join(".fasttagger").join("staging").join("left over");
    std::fs::create_dir_all(&staging).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("the leftover folder is found", |app| {
        app.notices()
            .iter()
            .any(|notice| notice.text.contains("leftover working files"))
    });
    window.harness.state_mut().open_folder(&photos.path().join("not there"));
    window.until("it says why", |app| app.folder_status().contains("could not be read"));
    assert!(window.app().entries().is_empty());
    window.until("nothing of the folder before is offered", |app| {
        app.notices().is_empty()
    });
    assert!(staging.exists(), "nothing was removed in a folder that is not shown");
    // The leftover files go when the user says so, in the folder that is open.
    window.open(photos.path());
    window.until("it is found again", |app| !app.notices().is_empty());
    window.click("Recovery");
    window.click("Remove leftover working files");
    let since = Instant::now();
    while staging.exists() {
        assert!(since.elapsed() < WAIT, "it is removed");
        window.turn_for(Duration::from_millis(10));
    }
}

// -------------------------------------------------------------------------------------------------
// Accessible names

impl Window {
    /// Every element that can be used or focused has a name: a screen reader says it, and a test or an
    /// agent finds the element by it (SPEC.md §12.4).
    fn all_are_named(&self, place: &str) {
        let mut seen = 0;
        for node in self.harness.root().children_recursive() {
            let node = node.accesskit_node();
            let used = matches!(
                node.role(),
                Role::Button
                    | Role::CheckBox
                    | Role::RadioButton
                    | Role::Slider
                    | Role::SpinButton
                    | Role::Link
                    | Role::ListBoxOption
                    | Role::ComboBox
                    | Role::TextInput
                    | Role::MultilineTextInput
                    | Role::MenuItem
                    | Role::Image
            );
            // A scroll bar is the toolkit's, and is known by the list that it belongs to.
            let takes = |action| node.role() != Role::ScrollBar && node.data().supports_action(action);
            if used || takes(Action::Click) || takes(Action::Focus) {
                let name = node.label().unwrap_or_default();
                assert!(
                    !name.trim().is_empty(),
                    "{place}: a {:?} at {:?} has no accessible name (value {:?})",
                    node.role(),
                    node.bounding_box(),
                    node.value()
                );
                seen += 1;
            }
        }
        assert!(seen > 3, "{place}: only {seen} elements were found");
    }
}

#[test]
fn every_element_of_every_screen_has_an_accessible_name() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "[Places]\nland\n\tglacier\nsea\n", Options::default());
    let (photos, _) = tagged_folder();
    let inner = photos.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let mut window = start(data.path());
    window.until("the engine is ready", App::is_ready);
    window.all_are_named("the start");
    window.open(photos.path());
    window.all_are_named("a folder");
    for (button, text) in [
        ("Menu", "Appearance"),
        ("Hierarchical Keywords", "Keywords"),
        ("Options of the keyword lists", "Keyword lists in use"),
    ] {
        window.click(button);
        assert!(window.says(text), "{button} opened nothing");
        window.all_are_named(button);
        window.key(Key::Escape);
    }
    // Ticked, with the search in use, then staged.
    window.tick("glacier");
    window.all_are_named("a tick");
    window.stage(2);
    window.go_into("Search the keyword lists");
    window.text("gla");
    window.all_are_named("a search");
    window.key(Key::Escape);
    // Photos that differ.
    window.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    window.until("all are read", App::is_read);
    window.all_are_named("photos that differ");
    // The other fields are shown at first; folded away, the button says so.
    window.all_are_named("the other fields");
    window.click("Hide the other fields");
    window.all_are_named("the other fields folded away");
    window.click("Show the other fields");
    // Pending Changes, with a row chosen.
    window.click("2 pending changes");
    window.until("the page is there", |app| app.page() == Page::Pending);
    window.all_are_named("Pending Changes");
    window.click("Back to the photos");
    // After the write: the results and the question.
    assert_eq!(window.write(), "1 photo written.");
    window.all_are_named("after a write");
    window.click("Result per photo");
    window.all_are_named("the results");
    window.click("Back to the photos");
    window.click("Menu");
    window.click("Restore batch (1 photo)…");
    assert!(window.says("Restore 1 photo"));
    window.all_are_named("the question before a batch is restored");
}
