//! The menus of the window in the menu bar of macOS (SPEC.md §12.2). On a Mac the commands are found in
//! the menu bar, and macOS gives its own items, key equivalents and accessibility there. Every command of
//! the window's own menus has an item: the menu of the "Menu" button, the folder button's menu, the menu
//! of the order, the options of the keyword lists and the menu of a photo. On other systems the window
//! keeps its own menus, and nothing here is installed.
//!
//! [`bar`] describes the menus from what the window shows ([`State`]); the module `appkit` makes the
//! description the application's menu bar through muda and keeps it in step.
//!
//! An item that has keys in the window ([`crate::keys`]) gives the window that key press when it is
//! chosen: the window's own rules decide what it does, as on every system, and no key does two things.
//! The window never sees such a key itself, because macOS gives it to the menu first. A command of the
//! photos is the exception when it is clicked: it is about the selected photos wherever the keyboard is,
//! as in the window's menu of a photo. Cut, Copy and Paste are the system's, as their keys give them.

use crate::app::{App, Page};
use crate::filing;
use crate::keys::{self, Keys};
use crate::look::Brightness;
use crate::text::file_name;
use crate::view::Ask;
use eframe::egui::{Event, Key, Modifiers, RawInput, ViewportCommand};
use fasttagger_core::keywords::Options;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

const COMMAND: Modifiers = Modifiers::COMMAND;
const COMMAND_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);

/// The keys of the system's items, which the window has not.
pub const UNDO: Keys = Keys::new(COMMAND, Key::Z);
pub const REDO: Keys = Keys::new(COMMAND_SHIFT, Key::Z);
pub const CUT: Keys = Keys::new(COMMAND, Key::X);
pub const PASTE: Keys = Keys::new(COMMAND, Key::V);
pub const QUIT: Keys = Keys::new(COMMAND, Key::Q);

/// A command of the menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    About,
    Settings,
    Quit,
    OpenFolder,
    SeveralFolders,
    /// A line of the list of recent folders.
    Recent(usize),
    /// A line of the list of subfolders.
    Subfolder(usize),
    PreviousFolder,
    NextFolder,
    UpOneFolder,
    ImportSettings,
    ExportSettings,
    KeepSettingsBeside,
    ExportSlideshow,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    FindKeyword,
    Slideshow,
    /// A line of what the photos can be sorted by ([`App::sort_lines`]).
    SortBy(usize),
    /// Ascending, or descending.
    Ascending(bool),
    SortAndThumbnails,
    Appearance(Brightness),
    Grouped,
    /// A command of the menu of a photo.
    Photo(filing::Command),
    Stage,
    Write,
    PendingChanges,
    FastTagger,
    MultiTagger,
    Inspect,
    Compare,
    Search,
    CommandBuilder,
    KeywordOption(KeywordOption),
    /// A keyword list file, on or off for this run.
    KeywordList(usize),
    AddKeywordList,
    RestoreLast,
    RestoreBatch,
    Results,
    Recovery,
    Retained,
    KeyboardShortcuts,
}

/// The boxes "Include …" of the keyword lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeywordOption {
    Categories,
    Parents,
    Synonyms,
}

impl KeywordOption {
    fn label(self) -> &'static str {
        match self {
            KeywordOption::Categories => "Include Parent [Categories]",
            KeywordOption::Parents => "Include Parent Keywords",
            KeywordOption::Synonyms => "Include {Synonyms}",
        }
    }

    fn of(self, options: &mut Options) -> &mut bool {
        match self {
            KeywordOption::Categories => &mut options.categories,
            KeywordOption::Parents => &mut options.parents,
            KeywordOption::Synonyms => &mut options.synonyms,
        }
    }
}

impl Command {
    /// The keys of the item. Every one but Quit's is a key of the window too.
    pub fn keys(self) -> Option<Keys> {
        Some(match self {
            Command::Settings => keys::SETTINGS,
            Command::Quit => QUIT,
            Command::Undo => UNDO,
            Command::Redo => REDO,
            Command::Cut => CUT,
            // In the window it copies the selected text, or the photos when they have the keyboard.
            Command::Copy => keys::COPY_FILES,
            Command::Paste => PASTE,
            Command::SelectAll => keys::SELECT_ALL,
            Command::FindKeyword => keys::FIND_KEYWORD,
            // Its key is Copy's, in the Edit menu.
            Command::Photo(filing::Command::Clipboard) => return None,
            // A Mac's: Delete alone stays the key of typing.
            Command::Photo(filing::Command::Trash) => keys::DELETE_MAC,
            Command::Photo(command) => return command.keys(),
            Command::Stage => keys::STAGE,
            Command::FastTagger => keys::FAST_TAGGER,
            Command::Search => keys::SEARCH,
            Command::CommandBuilder => keys::COMMANDS,
            Command::KeyboardShortcuts => keys::HELP,
            _ => return None,
        })
    }

    /// A command about the selected photos, whose keys the photos take only while they have the keyboard.
    fn of_the_photos(self) -> bool {
        matches!(self, Command::Photo(command)
            if !matches!(command, filing::Command::LargerView | filing::Command::AllMetadata))
    }
}

/// What choosing an item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// The window is given the item's key press: its own key rules decide.
    Press(Keys),
    /// The system's cut, copy or paste, as their keys give them.
    Clipboard(ViewportCommand),
    /// The command is run.
    Run,
}

/// What choosing the item of `command` does, by its keys or by a click.
pub fn effect(command: Command, by_key: bool) -> Effect {
    match command {
        Command::Cut => Effect::Clipboard(ViewportCommand::RequestCut),
        Command::Copy => Effect::Clipboard(ViewportCommand::RequestCopy),
        Command::Paste => Effect::Clipboard(ViewportCommand::RequestPaste),
        Command::Quit => Effect::Run,
        _ => match command.keys() {
            Some(keys) if by_key || !command.of_the_photos() => Effect::Press(keys),
            _ => Effect::Run,
        },
    }
}

/// The press and release of these keys, as a Mac's keyboard gives them: the Command key is both
/// `mac_cmd` and `command`.
pub fn key_events(keys: Keys) -> Vec<Event> {
    let mut modifiers = keys.modifiers;
    let command = modifiers.command || modifiers.mac_cmd;
    modifiers.command = command;
    modifiers.mac_cmd = command;
    [true, false]
        .into_iter()
        .map(|pressed| Event::Key {
            key: keys.key,
            physical_key: Some(keys.key),
            pressed,
            repeat: false,
            modifiers,
        })
        .collect()
}

/// The name of a key as the W3C names its place ("KeyO", "Comma", "F1"), which the menu bar takes.
pub fn key_code(key: Key) -> Option<&'static str> {
    Some(match key {
        Key::A => "KeyA",
        Key::C => "KeyC",
        Key::E => "KeyE",
        Key::F => "KeyF",
        Key::H => "KeyH",
        Key::I => "KeyI",
        Key::L => "KeyL",
        Key::M => "KeyM",
        Key::O => "KeyO",
        Key::P => "KeyP",
        Key::Q => "KeyQ",
        Key::R => "KeyR",
        Key::S => "KeyS",
        Key::T => "KeyT",
        Key::V => "KeyV",
        Key::W => "KeyW",
        Key::X => "KeyX",
        Key::Z => "KeyZ",
        Key::Comma => "Comma",
        Key::Backspace => "Backspace",
        Key::F1 => "F1",
        Key::F2 => "F2",
        _ => return None,
    })
}

/// An item that the user can choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub command: Command,
    pub label: String,
    pub enabled: bool,
    /// `Some` for an item with a check mark.
    pub checked: Option<bool>,
    pub keys: Option<Keys>,
}

impl Item {
    /// Unique in the bar.
    pub fn id(&self) -> String {
        format!("{:?}", self.command)
    }
}

/// The items that macOS has and does itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum System {
    Services,
    Hide,
    HideOthers,
    ShowAll,
    CloseWindow,
    Minimize,
    Zoom,
    BringAllToFront,
}

impl System {
    /// The keys that macOS gives the item.
    pub fn keys(self) -> Option<Keys> {
        Some(match self {
            System::Hide => Keys::new(COMMAND, Key::H),
            System::HideOthers => Keys::new(COMMAND.plus(Modifiers::ALT), Key::H),
            System::CloseWindow => Keys::new(COMMAND, Key::W),
            System::Minimize => Keys::new(COMMAND, Key::M),
            _ => return None,
        })
    }
}

/// A line of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Item(Item),
    Separator,
    Submenu(&'static str, Vec<Line>),
    System(System),
}

/// What macOS does with a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// The first menu, with the name of the application.
    Application,
    Plain,
    /// macOS lists the windows in it.
    Window,
    /// macOS adds its search field to it.
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub title: &'static str,
    pub role: Role,
    pub lines: Vec<Line>,
}

/// The menu bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bar {
    pub menus: Vec<Menu>,
}

impl Bar {
    /// Every item, depth first.
    pub fn items(&self) -> Vec<&Item> {
        fn walk<'a>(lines: &'a [Line], out: &mut Vec<&'a Item>) {
            for line in lines {
                match line {
                    Line::Item(item) => out.push(item),
                    Line::Submenu(_, lines) => walk(lines, out),
                    Line::Separator | Line::System(_) => {}
                }
            }
        }
        let mut out = Vec::new();
        for menu in &self.menus {
            walk(&menu.lines, &mut out);
        }
        out
    }

    /// The item with this id.
    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items().into_iter().find(|item| item.id() == id)
    }

    /// Changes when the menus, their items, check marks or keys change, and not with a label, an enabled
    /// state or a check: those are changed in place.
    pub fn structure(&self) -> u64 {
        fn walk(lines: &[Line], hasher: &mut DefaultHasher) {
            for line in lines {
                match line {
                    Line::Item(item) => {
                        (0u8, item.id(), item.checked.is_some()).hash(hasher);
                        item.keys.map(|keys| keys.name_on(true)).hash(hasher);
                    }
                    Line::Separator => 1u8.hash(hasher),
                    Line::Submenu(title, lines) => {
                        (2u8, title, lines.len()).hash(hasher);
                        walk(lines, hasher);
                    }
                    Line::System(system) => (3u8, system).hash(hasher),
                }
            }
        }
        let mut hasher = DefaultHasher::new();
        for menu in &self.menus {
            (menu.title, menu.role, menu.lines.len()).hash(&mut hasher);
            walk(&menu.lines, &mut hasher);
        }
        hasher.finish()
    }
}

/// What the menus show of the window: whether each command can be chosen now, what is checked, and the
/// lines that come and go. Each is as the window's own menus and buttons have it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub settings_changed: bool,
    pub recent: Vec<String>,
    /// `None` while no folder is open.
    pub subfolders: Option<Vec<String>>,
    pub previous_folder: bool,
    pub next_folder: bool,
    pub up_one_folder: bool,
    /// Keep Settings Next to the Program is offered.
    pub keep_beside: bool,
    pub export_slideshow: bool,
    /// A command of the menu of photos can be chosen.
    pub photos: bool,
    pub paste_keywords: bool,
    pub larger_view: bool,
    pub slideshow: bool,
    pub sort: bool,
    pub sort_lines: Vec<String>,
    pub sorted_by: Option<usize>,
    pub ascending: bool,
    pub arranging: bool,
    /// `Some` while several folders are open.
    pub grouped: Option<bool>,
    pub brightness: Brightness,
    pub write: bool,
    pub pending_changes: bool,
    pub fast_tagger: bool,
    pub multi_tagger: bool,
    pub multi_changed: bool,
    pub all_metadata: bool,
    pub inspect: bool,
    pub compare: bool,
    pub command_builder: bool,
    pub options: Options,
    /// The keyword list files: their names, and whether they are read.
    pub lists: Vec<(String, bool)>,
    pub restore_last: bool,
    pub no_copy_kept: bool,
    /// The photos of the last batch that can be restored, if there is one.
    pub restore_batch: Option<usize>,
    pub writing: bool,
    pub results: bool,
    pub recovery: bool,
}

fn item(command: Command, label: impl Into<String>, enabled: bool) -> Line {
    Line::Item(Item {
        command,
        label: label.into(),
        enabled,
        checked: None,
        keys: command.keys(),
    })
}

fn check(command: Command, label: impl Into<String>, enabled: bool, checked: bool) -> Line {
    Line::Item(Item {
        command,
        label: label.into(),
        enabled,
        checked: Some(checked),
        keys: command.keys(),
    })
}

/// A command of the menu of a photo, named as there.
fn photo(command: filing::Command, enabled: bool) -> Line {
    let label = filing::menu_lines()
        .find(|(line, _)| *line == command)
        .map_or("", |(_, label)| label);
    item(Command::Photo(command), label, enabled)
}

/// The menu bar for the window as `state` has it.
pub fn bar(state: &State) -> Bar {
    use filing::Command as F;
    let menu = |title, role, lines| Menu { title, role, lines };
    let settings = match state.settings_changed {
        true => "Settings (not saved)…",
        false => "Settings…",
    };
    let application = vec![
        item(Command::About, "About FastTagger", true),
        Line::Separator,
        item(Command::Settings, settings, true),
        Line::Separator,
        Line::System(System::Services),
        Line::Separator,
        Line::System(System::Hide),
        Line::System(System::HideOthers),
        Line::System(System::ShowAll),
        Line::Separator,
        item(Command::Quit, "Quit FastTagger", true),
    ];

    let lines = |make: fn(usize) -> Command, labels: &[String]| -> Vec<Line> {
        labels
            .iter()
            .enumerate()
            .map(|(at, label)| item(make(at), label.as_str(), true))
            .collect()
    };
    let mut file = vec![
        item(Command::OpenFolder, "Open Image Folder…", true),
        item(Command::SeveralFolders, "Several Folders…", true),
        Line::Submenu("Recent folders", lines(Command::Recent, &state.recent)),
    ];
    if let Some(subfolders) = &state.subfolders {
        file.push(Line::Submenu("Subfolders", lines(Command::Subfolder, subfolders)));
    }
    file.extend([
        Line::Separator,
        item(Command::PreviousFolder, "Previous folder", state.previous_folder),
        item(Command::NextFolder, "Next folder", state.next_folder),
        item(Command::UpOneFolder, "Up one folder", state.up_one_folder),
        Line::Separator,
        item(Command::ImportSettings, "Import Settings…", true),
        item(Command::ExportSettings, "Export Settings…", true),
    ]);
    if state.keep_beside {
        file.push(item(
            Command::KeepSettingsBeside,
            "Keep Settings Next to the Program",
            true,
        ));
    }
    file.extend([
        Line::Separator,
        item(Command::ExportSlideshow, "Export Slideshow…", state.export_slideshow),
        Line::Separator,
        Line::System(System::CloseWindow),
    ]);

    let edit = vec![
        item(Command::Undo, "Undo", true),
        item(Command::Redo, "Redo", true),
        Line::Separator,
        item(Command::Cut, "Cut", true),
        item(Command::Copy, "Copy", true),
        item(Command::Paste, "Paste", true),
        item(Command::SelectAll, "Select All", true),
        Line::Separator,
        photo(F::CopyKeywords, state.photos),
        photo(F::PasteKeywords, state.photos && state.paste_keywords),
        Line::Separator,
        item(Command::FindKeyword, "Search the keyword lists", true),
    ];

    let mut sort: Vec<Line> = state
        .sort_lines
        .iter()
        .enumerate()
        .map(|(at, label)| {
            check(
                Command::SortBy(at),
                label.as_str(),
                state.sort,
                state.sorted_by == Some(at),
            )
        })
        .collect();
    sort.extend([
        Line::Separator,
        check(Command::Ascending(true), "Ascending", state.sort, state.ascending),
        check(Command::Ascending(false), "Descending", state.sort, !state.ascending),
        Line::Separator,
        item(Command::SortAndThumbnails, "Sort and Thumbnails…", state.arranging),
    ]);
    let appearance = [
        (Brightness::System, "As the system"),
        (Brightness::Light, "Light"),
        (Brightness::Dark, "Dark"),
    ]
    .into_iter()
    .map(|(brightness, label)| {
        check(
            Command::Appearance(brightness),
            label,
            true,
            state.brightness == brightness,
        )
    })
    .collect();
    let view = vec![
        photo(F::LargerView, state.larger_view),
        item(Command::Slideshow, "Slideshow", state.slideshow),
        Line::Separator,
        Line::Submenu("Sort", sort),
        check(
            Command::Grouped,
            "Grouped by folder",
            state.grouped.is_some(),
            state.grouped.unwrap_or(false),
        ),
        Line::Separator,
        Line::Submenu("Appearance", appearance),
    ];

    let photos = vec![
        photo(F::RotateLeft, state.photos),
        photo(F::RotateRight, state.photos),
        Line::Separator,
        photo(F::ShowInFolder, state.photos),
        photo(F::OpenDefault, state.photos),
        photo(F::CopyPath, state.photos),
        Line::Separator,
        photo(F::Rename, state.photos),
        photo(F::Copy, state.photos),
        photo(F::Move, state.photos),
        photo(F::Trash, state.photos),
        photo(F::Clipboard, state.photos),
    ];

    let mut lists: Vec<Line> = [
        KeywordOption::Categories,
        KeywordOption::Parents,
        KeywordOption::Synonyms,
    ]
    .into_iter()
    .map(|option| {
        let mut options = state.options;
        let on = *option.of(&mut options);
        check(Command::KeywordOption(option), option.label(), true, on)
    })
    .collect();
    if !state.lists.is_empty() {
        lists.push(Line::Separator);
    }
    for (at, (name, active)) in state.lists.iter().enumerate() {
        lists.push(check(Command::KeywordList(at), name.as_str(), true, *active));
    }
    lists.extend([
        Line::Separator,
        item(Command::AddKeywordList, "Add a Keyword List…", true),
    ]);
    let multi = match state.multi_changed {
        true => "MultiTagger (lists not saved)",
        false => "MultiTagger",
    };
    let restore_last = match state.no_copy_kept {
        true => "Restore last write (no copy kept)",
        false => "Restore last write",
    };
    let batch = state.restore_batch.map_or_else(
        || "Restore batch…".to_string(),
        |files| format!("Restore batch ({})…", crate::text::photos(files)),
    );
    let free = !state.writing;
    let metadata = vec![
        item(Command::Stage, "Stage", true),
        item(Command::Write, "Write Changed Metadata", state.write),
        item(Command::PendingChanges, "Pending Changes", state.pending_changes),
        Line::Separator,
        item(Command::FastTagger, "Fast Tagger", state.fast_tagger),
        item(Command::MultiTagger, multi, state.multi_tagger),
        Line::Separator,
        photo(F::AllMetadata, state.all_metadata),
        item(Command::Inspect, "Inspect Metadata", state.inspect),
        item(Command::Compare, "Compare Metadata", state.compare),
        item(Command::Search, "Search Metadata", true),
        item(Command::CommandBuilder, "Command Builder", state.command_builder),
        Line::Separator,
        Line::Submenu("Keyword lists", lists),
        Line::Separator,
        item(Command::RestoreLast, restore_last, state.restore_last && free),
        item(Command::RestoreBatch, batch, state.restore_batch.is_some() && free),
        item(Command::Results, "Result per photo", state.results),
        item(Command::Recovery, "Recovery", state.recovery),
        item(Command::Retained, "Retained Originals", true),
    ];

    let window = vec![
        Line::System(System::Minimize),
        Line::System(System::Zoom),
        Line::Separator,
        Line::System(System::BringAllToFront),
    ];
    let help = vec![item(Command::KeyboardShortcuts, "Keyboard shortcuts", true)];

    Bar {
        menus: vec![
            menu("FastTagger", Role::Application, application),
            menu("File", Role::Plain, file),
            menu("Edit", Role::Plain, edit),
            menu("View", Role::Plain, view),
            menu("Photo", Role::Plain, photos),
            menu("Metadata", Role::Plain, metadata),
            menu("Window", Role::Window, window),
            menu("Help", Role::Help, help),
        ],
    }
}

/// The menu bar as the window has it.
#[derive(Default)]
pub struct MenuBar {
    #[cfg(target_os = "macos")]
    installed: Option<appkit::Installed>,
    /// Items chosen and not taken yet: the id, and whether a key press chose it. macOS adds to it between
    /// frames.
    chosen: Arc<Mutex<Vec<(String, bool)>>>,
    /// Commands to run at the start of the next frame.
    run: Vec<Command>,
}

/// What a chosen item became.
enum Taken {
    Events(Vec<Event>),
    Run(Command),
    Nothing,
}

impl App {
    /// The menus of the menu bar for the window as it is now.
    pub fn menu_bar(&self) -> Bar {
        bar(&self.menu_state())
    }

    /// The menus are in the menu bar of the system, and the window has no "Menu" button.
    pub fn has_menu_bar(&self) -> bool {
        #[cfg(target_os = "macos")]
        let installed = self.menu.installed.is_some();
        #[cfg(not(target_os = "macos"))]
        let installed = false;
        installed
    }

    /// Makes the menus the application's menu bar, on macOS; elsewhere it does nothing. Once, on the main
    /// thread, after the window is made. Whether they are there.
    pub fn install_menu_bar(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if self.menu.installed.is_none() {
            let bar = self.menu_bar();
            self.menu.installed = appkit::Installed::install(&bar, self.menu.chosen.clone(), self.ctx.clone());
        }
        self.has_menu_bar()
    }

    /// Chooses the item `id` as the user does, by its keys or by a click, between two frames. The key
    /// presses that the window is to be given, if the item gives them.
    pub fn choose_in_menu_bar(&mut self, id: &str, by_key: bool) -> Vec<Event> {
        match self.take_chosen(id, by_key) {
            Taken::Events(events) => events,
            Taken::Run(command) => {
                self.run_command(command);
                Vec::new()
            }
            Taken::Nothing => Vec::new(),
        }
    }

    fn take_chosen(&mut self, id: &str, by_key: bool) -> Taken {
        let bar = self.menu_bar();
        // An item that is off now is not done: the window changed since the menu was drawn.
        let Some(item) = bar.item(id).filter(|item| item.enabled) else {
            return Taken::Nothing;
        };
        match effect(item.command, by_key) {
            Effect::Press(keys) => Taken::Events(key_events(keys)),
            Effect::Clipboard(command) => {
                self.ctx.send_viewport_cmd(command);
                Taken::Nothing
            }
            Effect::Run => Taken::Run(item.command),
        }
    }

    /// Before a frame: the key presses of the items chosen since the last one go into its input, and the
    /// other commands wait for it.
    pub(crate) fn menu_bar_input(&mut self, raw_input: &mut RawInput) {
        let chosen = std::mem::take(&mut *self.menu.chosen.lock().unwrap_or_else(PoisonError::into_inner));
        for (id, by_key) in chosen {
            match self.take_chosen(&id, by_key) {
                Taken::Events(events) => raw_input.events.extend(events),
                Taken::Run(command) => self.menu.run.push(command),
                Taken::Nothing => {}
            }
        }
    }

    /// At the start of a frame: the commands that were chosen run, and the menus follow the window.
    pub(crate) fn menu_bar_step(&mut self) {
        for command in std::mem::take(&mut self.menu.run) {
            self.run_command(command);
        }
        #[cfg(target_os = "macos")]
        if self.menu.installed.is_some() {
            let bar = self.menu_bar();
            if let Some(installed) = &mut self.menu.installed
                && !installed.apply(&bar)
            {
                // A menu is open: it is changed when it is closed.
                self.ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
    }

    /// The window as the menus show it.
    pub(crate) fn menu_state(&self) -> State {
        let browse = self.page == Page::Browse;
        let cursor = self.grid.selection().cursor();
        let arrangement = self.arrangement();
        let first = &arrangement.first.by;
        let sort_lines = self.sort_lines();
        let one_folder = self.folders.len() <= 1;
        let (options, lists) = (
            self.panel.options.unwrap_or_default(),
            self.panel.lists.as_ref().map_or_else(Vec::new, |lists| {
                let files = lists.files.iter();
                files.map(|file| (file_name(&file.path), file.active)).collect()
            }),
        );
        let changed = self.is_changed() || self.is_entry_changed();
        State {
            settings_changed: self.settings.is_changed(),
            recent: self.recent_lines().into_iter().map(|(label, _)| label).collect(),
            subfolders: self
                .subfolder_lines()
                .map(|lines| lines.into_iter().map(|(label, _)| label).collect()),
            previous_folder: one_folder && self.around.previous.is_some(),
            next_folder: one_folder && self.around.next.is_some(),
            up_one_folder: one_folder && self.around.up.is_some(),
            keep_beside: self.settings_file.as_ref().is_some_and(|state| !state.kept),
            export_slideshow: self.can_export_slides(),
            photos: self.files_command_enabled(filing::Command::Rename),
            paste_keywords: self.can_paste_keywords(),
            larger_view: (browse && cursor.is_some()) || self.viewing.is_some(),
            slideshow: self.can_show_slides(),
            sort: self.arranging.known && browse,
            sorted_by: sort_lines.iter().position(|(by, _)| by == first),
            sort_lines: sort_lines.into_iter().map(|(_, label)| label).collect(),
            ascending: arrangement.ascending,
            arranging: self.arranging.known,
            grouped: (!one_folder).then_some(self.grouped),
            brightness: self.look.brightness,
            write: (self.pending_count > 0 || changed) && !self.writing,
            pending_changes: !self.writing,
            fast_tagger: self.can_fast_tag(),
            multi_tagger: !(self.multi.is_open() && browse) && !self.entries().is_empty(),
            multi_changed: self.multi.is_changed(),
            all_metadata: !self.shown.is_empty(),
            inspect: self.can_inspect(),
            compare: self.can_compare(),
            command_builder: self.can_command(),
            options,
            lists,
            restore_last: self.can_restore,
            no_copy_kept: self.no_copy_kept,
            restore_batch: self.restorable.as_ref().map(|batch| batch.files),
            writing: self.writing,
            results: !self.results.is_empty(),
            recovery: self.needs_recovery(),
        }
    }

    /// Runs a command of the menu bar as the window's menus and buttons do.
    fn run_command(&mut self, command: Command) {
        use filing::Command as F;
        let ask = match command {
            Command::About => Ask::Page(Page::About),
            Command::Settings => Ask::Page(Page::Settings),
            Command::Quit => {
                // As the button of the window that closes it: what is not saved is asked about first.
                self.ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            Command::OpenFolder => Ask::Folder,
            Command::SeveralFolders => Ask::Page(Page::Several),
            Command::Recent(at) => match self.recent_lines().into_iter().nth(at) {
                Some((_, folders)) => Ask::Open(folders),
                None => return,
            },
            Command::Subfolder(at) => match self.subfolder_lines().and_then(|lines| lines.into_iter().nth(at)) {
                Some((_, folders)) => Ask::Open(folders),
                None => return,
            },
            Command::PreviousFolder | Command::NextFolder | Command::UpOneFolder => {
                let around = &self.around;
                let folder = match command {
                    Command::PreviousFolder => &around.previous,
                    Command::NextFolder => &around.next,
                    _ => &around.up,
                };
                match folder {
                    Some(folder) => Ask::Open(vec![folder.clone()]),
                    None => return,
                }
            }
            Command::ImportSettings => Ask::Page(Page::Import),
            Command::ExportSettings => Ask::ExportSettings,
            Command::KeepSettingsBeside => Ask::KeepSettingsBeside,
            Command::ExportSlideshow => Ask::ExportSlideshow,
            // These are always their keys ([`effect`]).
            Command::Undo
            | Command::Redo
            | Command::Cut
            | Command::Copy
            | Command::Paste
            | Command::SelectAll
            | Command::Stage => return,
            Command::FindKeyword => {
                self.panel.focus_search = true;
                return;
            }
            Command::Slideshow => Ask::Slideshow,
            Command::SortBy(at) => match self.sort_lines().into_iter().nth(at) {
                Some((by, _)) => Ask::Sort(Some(by), None),
                None => return,
            },
            Command::Ascending(ascending) => Ask::Sort(None, Some(ascending)),
            Command::SortAndThumbnails => Ask::Page(Page::Arrange),
            Command::Appearance(brightness) => Ask::Brightness(brightness),
            Command::Grouped => Ask::Grouped(!self.grouped),
            Command::Photo(F::LargerView) => Ask::LargerView,
            Command::Photo(F::AllMetadata) => Ask::Page(Page::Metadata),
            Command::Photo(command) => {
                self.files_command(command);
                return;
            }
            Command::Write => Ask::Write,
            Command::PendingChanges => Ask::Page(Page::Pending),
            Command::FastTagger => Ask::Page(Page::FastTagger),
            Command::MultiTagger => Ask::MultiTagger,
            Command::Inspect => Ask::Page(Page::Inspect),
            Command::Compare => Ask::Page(Page::Compare),
            Command::Search => Ask::Page(Page::Search),
            Command::CommandBuilder => Ask::Page(Page::Commands),
            Command::KeywordOption(option) => {
                let mut options = self.panel.options.unwrap_or_default();
                let on = option.of(&mut options);
                *on = !*on;
                self.set_options(options);
                return;
            }
            Command::KeywordList(at) => {
                let file = self.panel.lists.as_ref().and_then(|lists| lists.files.get(at));
                if let Some(file) = file.map(|file| (file.path.clone(), !file.active)) {
                    self.read_lists(Some(file));
                }
                return;
            }
            Command::AddKeywordList => Ask::AddList,
            Command::RestoreLast => Ask::RestoreLast,
            Command::RestoreBatch => Ask::RestoreBatch(None),
            Command::Results => Ask::Page(Page::Results),
            Command::Recovery => Ask::Page(Page::Recovery),
            Command::Retained => Ask::Page(Page::Retained),
            Command::KeyboardShortcuts => Ask::Keys,
        };
        self.asked(ask);
    }
}

/// The menu bar of macOS through muda.
#[cfg(target_os = "macos")]
mod appkit {
    use super::{Bar, Line, Role, System, key_code};
    use eframe::egui::Context;
    use muda::accelerator::{Accelerator, Code, Modifiers};
    use muda::{CheckMenuItem, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSEventType};
    use std::collections::HashMap;
    use std::str::FromStr;
    use std::sync::{Arc, Mutex, PoisonError};

    enum Native {
        Plain(MenuItem),
        Check(CheckMenuItem),
    }

    /// The menus as they are in the menu bar.
    pub struct Installed {
        /// muda's items must live as long as the menus that show them.
        _menu: muda::Menu,
        items: HashMap<String, (Native, super::Item)>,
        structure: u64,
    }

    impl Installed {
        /// `None` off the main thread, or when macOS refused the menus: the window keeps its own.
        pub fn install(bar: &Bar, chosen: Arc<Mutex<Vec<(String, bool)>>>, ctx: Context) -> Option<Installed> {
            MainThreadMarker::new()?;
            let installed = build(bar).ok()?;
            let handler: Arc<dyn Fn(MenuEvent) + Send + Sync> = Arc::new(move |event: MenuEvent| {
                let by_key = chosen_by_key();
                chosen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((event.id.0, by_key));
                ctx.request_repaint();
            });
            MenuEvent::set_event_handler(Some(handler));
            Some(installed)
        }

        /// Brings the menus in step with `bar`: labels, enabled states and checks in place, anything else by
        /// making them anew. `false` when they are to be made anew while a menu is open: that waits.
        pub fn apply(&mut self, bar: &Bar) -> bool {
            if bar.structure() != self.structure {
                if menu_is_open() {
                    return false;
                }
                // When macOS refuses, the menus stay as they were, and the next frame tries again.
                if let Ok(installed) = build(bar) {
                    *self = installed;
                }
                return true;
            }
            for item in bar.items() {
                let Some((native, was)) = self.items.get_mut(&item.id()) else {
                    continue;
                };
                if was.label != item.label {
                    match native {
                        Native::Plain(native) => native.set_text(escape(&item.label)),
                        Native::Check(native) => native.set_text(escape(&item.label)),
                    }
                }
                if was.enabled != item.enabled {
                    match native {
                        Native::Plain(native) => native.set_enabled(item.enabled),
                        Native::Check(native) => native.set_enabled(item.enabled),
                    }
                }
                // macOS turns a check when it is chosen; the window's state wins.
                if let (Native::Check(native), Some(checked)) = (&*native, item.checked)
                    && native.is_checked() != checked
                {
                    native.set_checked(checked);
                }
                *was = item.clone();
            }
            true
        }
    }

    /// Whether a key press chose the item: macOS's current event says so.
    fn chosen_by_key() -> bool {
        MainThreadMarker::new()
            .and_then(|mtm| NSApplication::sharedApplication(mtm).currentEvent())
            .is_some_and(|event| event.r#type() == NSEventType::KeyDown)
    }

    /// A menu of the bar is open: making the menus anew now could leave it on the screen.
    fn menu_is_open() -> bool {
        MainThreadMarker::new()
            .and_then(|mtm| NSApplication::sharedApplication(mtm).mainMenu())
            .is_some_and(|menu| menu.highlightedItem().is_some())
    }

    fn build(bar: &Bar) -> muda::Result<Installed> {
        let menu = muda::Menu::new();
        let mut items = HashMap::new();
        let mut special = Vec::new();
        for described in &bar.menus {
            let submenu = Submenu::new(escape(described.title), true);
            append(&submenu, &described.lines, &mut items)?;
            menu.append(&submenu)?;
            if matches!(described.role, Role::Window | Role::Help) {
                special.push((described.role, submenu));
            }
        }
        menu.init_for_nsapp();
        // Only once the menu is the application's: muda looks for them in it.
        for (role, submenu) in special {
            match role {
                Role::Window => submenu.set_as_windows_menu_for_nsapp(),
                _ => submenu.set_as_help_menu_for_nsapp(),
            }
        }
        Ok(Installed {
            _menu: menu,
            items,
            structure: bar.structure(),
        })
    }

    fn append(
        submenu: &Submenu,
        lines: &[Line],
        items: &mut HashMap<String, (Native, super::Item)>,
    ) -> muda::Result<()> {
        for line in lines {
            match line {
                Line::Separator => submenu.append(&PredefinedMenuItem::separator())?,
                Line::Submenu(title, lines) => {
                    let inner = Submenu::new(escape(title), !lines.is_empty());
                    append(&inner, lines, items)?;
                    submenu.append(&inner)?;
                }
                Line::System(system) => submenu.append(&system_item(*system))?,
                Line::Item(item) => {
                    let id = item.id();
                    let keys = item.keys.and_then(accelerator);
                    let native = match item.checked {
                        Some(checked) => {
                            let native =
                                CheckMenuItem::with_id(id.clone(), escape(&item.label), item.enabled, checked, keys);
                            submenu.append(&native)?;
                            Native::Check(native)
                        }
                        None => {
                            let native = MenuItem::with_id(id.clone(), escape(&item.label), item.enabled, keys);
                            submenu.append(&native)?;
                            Native::Plain(native)
                        }
                    };
                    items.insert(id, (native, item.clone()));
                }
            }
        }
        Ok(())
    }

    fn system_item(system: System) -> PredefinedMenuItem {
        match system {
            System::Services => PredefinedMenuItem::services(Some("Services")),
            System::Hide => PredefinedMenuItem::hide(Some("Hide FastTagger")),
            System::HideOthers => PredefinedMenuItem::hide_others(Some("Hide Others")),
            System::ShowAll => PredefinedMenuItem::show_all(Some("Show All")),
            System::CloseWindow => PredefinedMenuItem::close_window(Some("Close Window")),
            System::Minimize => PredefinedMenuItem::minimize(Some("Minimize")),
            System::Zoom => PredefinedMenuItem::maximize(Some("Zoom")),
            System::BringAllToFront => PredefinedMenuItem::bring_all_to_front(Some("Bring All to Front")),
        }
    }

    /// The key equivalent of the keys: Command is ⌘, Ctrl ⌃.
    fn accelerator(keys: crate::keys::Keys) -> Option<Accelerator> {
        let m = keys.modifiers;
        let mut modifiers = Modifiers::empty();
        for (on, flag) in [
            (m.command || m.mac_cmd, Modifiers::META),
            (m.ctrl, Modifiers::CONTROL),
            (m.alt, Modifiers::ALT),
            (m.shift, Modifiers::SHIFT),
        ] {
            if on {
                modifiers |= flag;
            }
        }
        let code = Code::from_str(key_code(keys.key)?).ok()?;
        Some(Accelerator::new(modifiers, code))
    }

    /// `&` marks a mnemonic in muda's labels.
    fn escape(label: &str) -> String {
        label.replace('&', "&&")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Everything that comes and goes is there, and everything can be chosen.
    fn full() -> State {
        State {
            settings_changed: true,
            recent: vec!["Holiday".into(), "Work+1: a; b".into()],
            subfolders: Some(vec!["Day 1".into(), "Day 2".into()]),
            previous_folder: true,
            next_folder: true,
            up_one_folder: true,
            keep_beside: true,
            export_slideshow: true,
            photos: true,
            paste_keywords: true,
            larger_view: true,
            slideshow: true,
            sort: true,
            sort_lines: vec![
                "Name".into(),
                "Date taken".into(),
                "Date changed".into(),
                "Rating".into(),
            ],
            sorted_by: Some(3),
            ascending: false,
            arranging: true,
            grouped: Some(true),
            brightness: Brightness::Dark,
            write: true,
            pending_changes: true,
            fast_tagger: true,
            multi_tagger: true,
            multi_changed: true,
            all_metadata: true,
            inspect: true,
            compare: true,
            command_builder: true,
            options: Options {
                parents: true,
                categories: false,
                synonyms: true,
            },
            lists: vec![("Animals.txt".into(), true), ("Places.txt".into(), false)],
            restore_last: true,
            no_copy_kept: true,
            restore_batch: Some(3),
            writing: false,
            results: true,
            recovery: true,
        }
    }

    /// The place of every kind of command: adding one without a place here does not build.
    fn kind(command: Command) -> usize {
        match command {
            Command::About => 0,
            Command::Settings => 1,
            Command::Quit => 2,
            Command::OpenFolder => 3,
            Command::SeveralFolders => 4,
            Command::Recent(_) => 5,
            Command::Subfolder(_) => 6,
            Command::PreviousFolder => 7,
            Command::NextFolder => 8,
            Command::UpOneFolder => 9,
            Command::ImportSettings => 10,
            Command::ExportSettings => 11,
            Command::KeepSettingsBeside => 12,
            Command::ExportSlideshow => 13,
            Command::Undo => 14,
            Command::Redo => 15,
            Command::Cut => 16,
            Command::Copy => 17,
            Command::Paste => 18,
            Command::SelectAll => 19,
            Command::FindKeyword => 20,
            Command::Slideshow => 21,
            Command::SortBy(_) => 22,
            Command::Ascending(_) => 23,
            Command::SortAndThumbnails => 24,
            Command::Appearance(_) => 25,
            Command::Grouped => 26,
            Command::Photo(_) => 27,
            Command::Stage => 28,
            Command::Write => 29,
            Command::PendingChanges => 30,
            Command::FastTagger => 31,
            Command::MultiTagger => 32,
            Command::Inspect => 33,
            Command::Compare => 34,
            Command::Search => 35,
            Command::CommandBuilder => 36,
            Command::KeywordOption(_) => 37,
            Command::KeywordList(_) => 38,
            Command::AddKeywordList => 39,
            Command::RestoreLast => 40,
            Command::RestoreBatch => 41,
            Command::Results => 42,
            Command::Recovery => 43,
            Command::Retained => 44,
            Command::KeyboardShortcuts => 45,
        }
    }
    const KINDS: usize = 46;

    #[test]
    fn every_command_of_the_window_menus_is_in_the_bar_once() {
        let bar = bar(&full());
        let commands: Vec<Command> = bar.items().iter().map(|item| item.command).collect();
        let kinds: HashSet<usize> = commands.iter().map(|command| kind(*command)).collect();
        assert_eq!(kinds.len(), KINDS, "every kind of command has an item");
        // Every line of the menu of a photo.
        for (command, label) in filing::menu_lines() {
            let item = bar
                .items()
                .into_iter()
                .find(|item| item.command == Command::Photo(command));
            let item = item.unwrap_or_else(|| unreachable!("{label} is in the bar"));
            assert_eq!(item.label, label, "named as in the menu of a photo");
        }
        // Every line that comes and goes.
        for command in [
            Command::Recent(1),
            Command::Subfolder(1),
            Command::SortBy(3),
            Command::KeywordList(1),
            Command::Appearance(Brightness::System),
            Command::KeywordOption(KeywordOption::Synonyms),
        ] {
            assert!(commands.contains(&command), "{command:?}");
        }
        // Each id is unique, and it is the id of its command.
        let ids: HashSet<String> = bar.items().iter().map(|item| item.id()).collect();
        assert_eq!(ids.len(), commands.len(), "no id twice");
        for item in bar.items() {
            assert_eq!(bar.item(&item.id()).map(|found| found.command), Some(item.command));
        }
        // Without a folder there are no subfolders, and Keep Settings is there only while it is offered.
        let mut fewer = full();
        fewer.subfolders = None;
        fewer.keep_beside = false;
        let fewer = super::bar(&fewer);
        assert!(
            fewer
                .items()
                .iter()
                .all(|item| !matches!(item.command, Command::Subfolder(_) | Command::KeepSettingsBeside))
        );
        assert_ne!(fewer.structure(), bar.structure(), "the bar is made anew");
    }

    #[test]
    fn no_key_does_two_things_and_every_key_is_shown() {
        let bar = bar(&full());
        let mut seen: Vec<Keys> = Vec::new();
        let mut add = |keys: Keys, what: String| {
            assert!(
                !seen.contains(&keys),
                "{} is the key of two items ({what})",
                keys.name_on(true)
            );
            assert!(
                key_code(keys.key).is_some(),
                "{} can be a key equivalent ({what})",
                keys.name_on(true)
            );
            seen.push(keys);
        };
        fn systems(lines: &[Line], out: &mut Vec<System>) {
            for line in lines {
                match line {
                    Line::System(system) => out.push(*system),
                    Line::Submenu(_, lines) => systems(lines, out),
                    Line::Item(_) | Line::Separator => {}
                }
            }
        }
        let mut found = Vec::new();
        for menu in &bar.menus {
            systems(&menu.lines, &mut found);
        }
        for system in found {
            if let Some(keys) = system.keys() {
                add(keys, format!("{system:?}"));
            }
        }
        for item in bar.items() {
            if let Some(keys) = item.keys {
                add(keys, item.label.clone());
            }
        }
        // The keys of the window's own commands are all in the bar, each with its command.
        for keys in [
            keys::HELP,
            keys::LARGER_VIEW,
            keys::STAGE,
            keys::FAST_TAGGER,
            keys::COMMANDS,
            keys::SETTINGS,
            keys::SEARCH,
            keys::FIND_KEYWORD,
            keys::ALL_METADATA,
            keys::RENAME,
            keys::DELETE_MAC,
            keys::COPY_FILES,
            keys::SHOW_IN_FOLDER,
            keys::OPEN_DEFAULT,
            keys::COPY_PATH,
            keys::COPY_KEYWORDS,
            keys::PASTE_KEYWORDS,
            keys::SELECT_ALL,
            keys::ROTATE_LEFT,
            keys::ROTATE_RIGHT,
        ] {
            assert!(seen.contains(&keys), "{} is in the menu bar", keys.name_on(true));
        }
        // Open Image Folder has no key: Ctrl-O is the larger view's (FPT's keys stay).
        let open = bar.items().into_iter().find(|item| item.command == Command::OpenFolder);
        assert_eq!(open.and_then(|item| item.keys), None);
    }

    #[test]
    fn an_item_with_keys_gives_the_window_its_keys_and_a_command_of_the_photos_runs_when_clicked() {
        let bar = bar(&full());
        for item in bar.items() {
            let (by_key, by_click) = (effect(item.command, true), effect(item.command, false));
            match (item.command, item.keys) {
                (Command::Cut | Command::Copy | Command::Paste, _) => {
                    assert!(matches!(by_key, Effect::Clipboard(_)), "{}", item.label);
                    assert_eq!(by_key, by_click);
                }
                (Command::Quit, _) | (_, None) => {
                    assert_eq!((&by_key, &by_click), (&Effect::Run, &Effect::Run), "{}", item.label);
                }
                (command, Some(keys)) => {
                    assert_eq!(by_key, Effect::Press(keys), "{}", item.label);
                    let expected = match command.of_the_photos() {
                        true => Effect::Run,
                        false => Effect::Press(keys),
                    };
                    assert_eq!(by_click, expected, "{}", item.label);
                }
            }
        }
        // The press is the one that the window takes for the keys, as a Mac's keyboard gives it.
        for keys in [keys::STAGE, keys::DELETE_MAC, keys::HELP, keys::COPY_KEYWORDS, REDO] {
            let events = key_events(keys);
            let [
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                },
                Event::Key { pressed: false, .. },
            ] = events.as_slice()
            else {
                unreachable!("a press and a release: {events:?}")
            };
            assert!(keys.is(*key, *modifiers), "{}", keys.name_on(true));
            assert_eq!(modifiers.mac_cmd, modifiers.command, "{}", keys.name_on(true));
        }
    }

    #[test]
    fn enabled_states_and_checks_follow_the_window() {
        let find = |state: &State, command: Command| {
            let bar = bar(state);
            let item = bar.items().into_iter().find(|item| item.command == command).cloned();
            item.unwrap_or_else(|| unreachable!("{command:?} is in the bar"))
        };
        let full = full();
        assert!(find(&full, Command::Write).enabled);
        let mut state = full.clone();
        state.write = false;
        assert!(
            !find(&state, Command::Write).enabled,
            "no pending change: nothing to write"
        );
        // While a write runs, nothing is restored.
        let mut writing = full.clone();
        writing.writing = true;
        assert!(!find(&writing, Command::RestoreLast).enabled);
        assert!(!find(&writing, Command::RestoreBatch).enabled);
        assert_eq!(find(&full, Command::RestoreBatch).label, "Restore batch (3 photos)…");
        assert_eq!(
            find(&full, Command::RestoreLast).label,
            "Restore last write (no copy kept)"
        );
        assert_eq!(find(&full, Command::Settings).label, "Settings (not saved)…");
        // Paste keywords needs copied keywords; the photos' commands need the photos.
        let mut nothing_copied = full.clone();
        nothing_copied.paste_keywords = false;
        let paste = Command::Photo(filing::Command::PasteKeywords);
        assert!(find(&full, paste).enabled && !find(&nothing_copied, paste).enabled);
        let mut no_photos = full.clone();
        no_photos.photos = false;
        for (command, _) in filing::menu_lines() {
            let item = find(&no_photos, Command::Photo(command));
            match command {
                filing::Command::LargerView | filing::Command::AllMetadata => assert!(item.enabled),
                _ => assert!(!item.enabled, "{}", item.label),
            }
        }
        // Checks: the order, the look, the groups and the keyword lists.
        assert_eq!(find(&full, Command::SortBy(3)).checked, Some(true));
        assert_eq!(find(&full, Command::SortBy(0)).checked, Some(false));
        assert_eq!(find(&full, Command::Ascending(false)).checked, Some(true));
        assert_eq!(find(&full, Command::Appearance(Brightness::Dark)).checked, Some(true));
        assert_eq!(find(&full, Command::Grouped).checked, Some(true));
        assert_eq!(find(&full, Command::KeywordList(1)).checked, Some(false));
        let synonyms = Command::KeywordOption(KeywordOption::Synonyms);
        let categories = Command::KeywordOption(KeywordOption::Categories);
        assert_eq!(find(&full, synonyms).checked, Some(true));
        assert_eq!(find(&full, categories).checked, Some(false));
        let mut one_folder = full.clone();
        one_folder.grouped = None;
        assert!(!find(&one_folder, Command::Grouped).enabled);
        // A change of state alone keeps the structure: the menus are changed in place.
        assert_eq!(super::bar(&state).structure(), super::bar(&full).structure());
        assert_eq!(super::bar(&no_photos).structure(), super::bar(&full).structure());
    }
}
