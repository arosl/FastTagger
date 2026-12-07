//! The window's file commands (FPT's rename, copy, move and delete of files, and their copy to other
//! programs; SPEC.md §3.2): the menu of a right click on a photo, their keys, what a command asks
//! before it does anything, and what the grid shows afterwards. The work is the
//! core's (`fasttagger_core::files`, through [`Cmd::Files`]); here is only what the window remembers of
//! it. The clipboard and the drag out are the desktop's ([`crate::desktop`]).
//!
//! FPT's own: F2 renames, Delete deletes, one photo after the other for a rename. Nothing is begun while a
//! write runs, on another page or in the larger view, and every command but the clipboard stages what is
//! ticked or typed first: it goes with the photos, and for a photo that is to be deleted it is the reason
//! that it stays.

use crate::app::{About, App, Arrived, FolderRequest, Page};
use crate::desktop::Desktop;
use crate::keys::{self, Keys};
use crate::reveal::Handing;
use crate::text::{file_name, files_busy, files_entries, files_summary, moves_note, photos};
use crate::theme::{self, BODY, SMALL, colors};
use crate::worker::Cmd;
use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{
    self, Align, Event, Id, Key, Layout, Modifiers, PointerButton, PopupAnchor, PopupKind, Pos2, RawInput, ScrollArea,
    TextEdit, Ui, vec2,
};
use fasttagger_core::engine::StageReport;
use fasttagger_core::files::{FileDone, FileOperation, FilesReport, RecoveredMove};
use fasttagger_core::plan::Turn;
use std::collections::HashMap;
use std::path::PathBuf;

/// How far the pointer moves with its button down on a selected photo before the photos are dragged.
pub const DRAG_AFTER: f32 = 8.0;

/// The width of the lines of the menu of photos.
const MENU_WIDTH: f32 = 300.0;

/// In how many frames at most a question asks for the keyboard.
const FOCUS_FRAMES: u8 = 4;

/// What the window remembers of the file commands.
pub struct Filing {
    /// What the desktop does with photos for other programs.
    pub(crate) desktop: Desktop,
    ask: Option<Ask>,
    /// The photos that the command is about: the ones that were selected when it was chosen.
    pub(crate) photos: Vec<PathBuf>,
    /// The one of them that was right-clicked, or that the keyboard is on.
    pub(crate) focused: Option<PathBuf>,
    /// Show in folder, Open with the default program, Copy path, the keywords that were copied.
    pub(crate) handing: Handing,
    /// The photo of them that is being renamed.
    at: usize,
    /// The folder that photos were copied or moved to last.
    folder: String,
    /// What is typed: the new name without its extension, or the folder.
    entry: String,
    /// The extension of the photo that is renamed, which stays.
    extension: String,
    title: String,
    /// Why what was typed was not taken.
    note: String,
    /// Where the menu is.
    menu_at: Pos2,
    /// Each question has an entry of its own: Undo never brings back the text of another one.
    asked: u64,
    /// The entry, the button of a question, or the first line of the menu takes the keyboard in so many
    /// of the next frames, until it has it: the first frame of a question only measures it.
    focus_frames: u8,
    /// New path → the path that the grid still shows: the selection and the picture go with the photo.
    pub(crate) renamed: HashMap<PathBuf, PathBuf>,
    /// The button went down on a photo, and the photos may be dragged out.
    press: Option<Press>,
    /// The system took the pointer for a drag: the window is told that the button is up, here.
    release: Option<Pos2>,
}

/// The button went down on a photo.
#[derive(Debug, Clone, Copy)]
struct Press {
    index: usize,
    from: Pos2,
    /// It was one of several selected photos: it is selected alone when the button is up, unless the photos
    /// were dragged.
    alone_at_release: bool,
}

/// What is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Menu,
    Rename,
    Folder { moving: bool },
    Trash,
    Busy,
}

/// A command of the menu or of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Rename,
    Copy,
    Move,
    Trash,
    Clipboard,
    LargerView,
    AllMetadata,
    ShowInFolder,
    OpenDefault,
    CopyPath,
    CopyKeywords,
    PasteKeywords,
    RotateLeft,
    RotateRight,
}

impl Command {
    /// Its keys, where it has some.
    pub(crate) fn keys(self) -> Option<Keys> {
        Some(match self {
            Command::Rename => keys::RENAME,
            Command::Trash => match cfg!(target_os = "macos") {
                true => keys::DELETE_MAC,
                false => keys::DELETE,
            },
            Command::Clipboard => keys::COPY_FILES,
            Command::LargerView => keys::LARGER_VIEW,
            Command::AllMetadata => keys::ALL_METADATA,
            Command::ShowInFolder => keys::SHOW_IN_FOLDER,
            Command::OpenDefault => keys::OPEN_DEFAULT,
            Command::CopyPath => keys::COPY_PATH,
            Command::CopyKeywords => keys::COPY_KEYWORDS,
            Command::PasteKeywords => keys::PASTE_KEYWORDS,
            Command::RotateLeft => keys::ROTATE_LEFT,
            Command::RotateRight => keys::ROTATE_RIGHT,
            Command::Copy | Command::Move => return None,
        })
    }
}

/// The lines of the menu of photos, in groups: the command, its name and what it does.
const MENU_LINES: &[&[(Command, &str, &str)]] = &[
    // The first two of FPT 4.3's menu (rotate left and right).
    &[
        (
            Command::RotateLeft,
            "Rotate left",
            "A quarter turn by the orientation: staged, not written",
        ),
        (Command::RotateRight, "Rotate right", "The same, the other way"),
    ],
    &[
        (Command::LargerView, "Larger view", "The photo in the whole window"),
        (
            Command::AllMetadata,
            "View All Metadata",
            "What the files hold, tag by tag",
        ),
    ],
    &[
        (
            Command::ShowInFolder,
            "Show in folder",
            "The folder in the file manager of the system, with the photo marked where it can",
        ),
        (
            Command::OpenDefault,
            "Open with the default program",
            "The photo in the program that the system opens it with",
        ),
        (
            Command::CopyPath,
            "Copy path",
            "The paths of the photos as text, one per line",
        ),
    ],
    &[
        (
            Command::CopyKeywords,
            "Copy keywords",
            "The keywords of this photo, with what is staged for it",
        ),
        (
            Command::PasteKeywords,
            "Paste keywords",
            "Adds the copied keywords to the selected photos: staged, not written",
        ),
    ],
    &[
        (Command::Rename, "Rename…", "One photo after the other"),
        (Command::Copy, "Copy to…", "Copies in another folder"),
        (
            Command::Move,
            "Move to…",
            "Into another folder. What is staged moves with the photos.",
        ),
        (
            Command::Trash,
            "Delete…",
            "Into the trash of the system, after a question",
        ),
        (
            Command::Clipboard,
            "Copy for another program",
            "Onto the clipboard, to be pasted into a folder window or a program",
        ),
    ],
];

/// The commands of the menu of photos and their names, in its order.
pub(crate) fn menu_lines() -> impl Iterator<Item = (Command, &'static str)> {
    MENU_LINES
        .iter()
        .flat_map(|lines| lines.iter().map(|(command, name, _)| (*command, *name)))
}

/// What a click on a photo was.
pub(crate) struct PhotoClick {
    /// The button went down on it.
    pub pressed: bool,
    /// A whole click: the button went up on it, or a screen reader clicked.
    pub clicked: bool,
    /// The click was without a pointer (a screen reader).
    pub without_pointer: bool,
    pub secondary: bool,
    pub at: Option<Pos2>,
    pub modifiers: Modifiers,
}

impl Filing {
    pub fn new(desktop: Desktop) -> Filing {
        Filing {
            desktop,
            ask: None,
            photos: Vec::new(),
            focused: None,
            handing: Handing::default(),
            at: 0,
            folder: String::new(),
            entry: String::new(),
            extension: String::new(),
            title: String::new(),
            note: String::new(),
            menu_at: Pos2::ZERO,
            asked: 0,
            focus_frames: 0,
            renamed: HashMap::new(),
            press: None,
            release: None,
        }
    }

    /// A question or the menu is open: the photos and the keys under it wait.
    pub fn is_asking(&self) -> bool {
        self.ask.is_some()
    }

    fn entry_id(&self) -> Id {
        Id::unique("file command entry").with(self.asked)
    }

    /// What should have the keyboard was drawn: it has it, or it is asked for again in the next frame.
    fn took_focus(&mut self, focused: bool) {
        self.focus_frames = match focused {
            true => 0,
            false => self.focus_frames.saturating_sub(1),
        };
    }
}

impl App {
    /// Puts another desktop in the place of the system's: the window tests answer themselves.
    pub fn set_desktop(&mut self, desktop: Desktop) {
        self.filing.desktop = desktop;
    }

    /// The menu of the file commands or one of their questions is open.
    pub fn is_filing(&self) -> bool {
        self.filing.is_asking()
    }

    /// What a question of the file commands says about what was typed, or nothing.
    pub fn files_note(&self) -> &str {
        &self.filing.note
    }

    /// The heading of the menu or question that is open.
    pub fn files_title(&self) -> &str {
        &self.filing.title
    }

    /// Nothing is written, nothing else is asked, and the photos are what the window shows.
    fn may_file(&self) -> bool {
        !self.writing
            && self.page == Page::Browse
            && self.viewing.is_none()
            && !self.filing.is_asking()
            && !self.shown.is_empty()
    }

    fn filed_title(&self) -> String {
        match self.filing.photos.as_slice() {
            [one] => file_name(&one.to_string_lossy()),
            many => photos(many.len()),
        }
    }

    fn show_ask(&mut self, ask: Ask) {
        self.filing.ask = Some(ask);
        self.filing.note.clear();
        self.filing.asked += 1;
        self.filing.focus_frames = FOCUS_FRAMES;
    }

    fn close_files(&mut self) {
        self.filing.ask = None;
        self.filing.note.clear();
        self.filing.title.clear();
        self.focus_photos = true;
    }

    // ---------------------------------------------------------------------------------------------
    // The pointer and the keys of the grid

    /// A click on a photo. A right click selects a photo that is not selected and opens the menu about the
    /// selected ones. Where the photos can be dragged out, a press on a selected photo waits for the
    /// release before it selects that one alone: a move of more than [`DRAG_AFTER`] drags them all.
    pub(crate) fn photo_clicked(&mut self, index: usize, click: &PhotoClick, twice: bool) {
        let (command, shift) = (click.modifiers.command, click.modifiers.shift);
        if click.secondary {
            if self.page != Page::Browse || self.viewing.is_some() || self.writing {
                return;
            }
            if !self.grid.selection().is_selected(index) {
                self.select(|selection, _| selection.click(index, false, false));
            }
            let at = click.at.unwrap_or(self.geometry_center());
            self.files_menu(at, Some(index), false);
            return;
        }
        let drags = self.filing.desktop.drag.is_some() && !command && !shift;
        if click.pressed {
            let selected = self.grid.selection().is_selected(index);
            if !(drags && selected) {
                self.select(|selection, _| selection.click(index, command, shift));
            }
            self.filing.press = match (drags, click.at) {
                (true, Some(from)) => Some(Press {
                    index,
                    from,
                    alone_at_release: selected,
                }),
                _ => None,
            };
        }
        if click.clicked {
            if click.without_pointer {
                // A screen reader clicks without a pointer: there is nothing to drag.
                self.select(|selection, _| selection.click(index, command, shift));
            } else if let Some(press) = self.filing.press.take()
                && press.index == index
                && press.alone_at_release
            {
                self.select(|selection, _| selection.click(index, false, false));
            }
        }
        // FPT: a double click opens the larger view.
        if twice && !command && !shift {
            self.open_larger_view(index, true);
        }
    }

    /// Looked at every frame of the grid: the pointer may have moved far enough to drag the photos.
    pub(crate) fn may_drag(&mut self, ui: &Ui) {
        let Some(press) = self.filing.press else { return };
        let (down, now) = ui.input(|input| (input.pointer.primary_down(), input.pointer.latest_pos()));
        if !down {
            self.filing.press = None;
            return;
        }
        if now.is_some_and(|now| now.distance(press.from) > DRAG_AFTER) {
            self.filing.press = None;
            self.files_dragged(now.unwrap_or(press.from));
        }
    }

    /// The keys of the commands of the menu, while the photos have the keyboard ([`crate::keys`]): F2
    /// renames, Delete (and Command-Backspace on a Mac) deletes, Ctrl-C copies the photos for another
    /// program, Shift-F10 opens the menu, and so on.
    pub(crate) fn files_keys(&mut self, ui: &Ui, cursor_at: Option<Pos2>) {
        let mut command = None;
        let mut menu = false;
        ui.input_mut(|input| {
            for lines in MENU_LINES {
                for (line, _, _) in *lines {
                    let taken = match line {
                        // The keys of everywhere ([`App::shortcuts`]) are taken before the photos'.
                        Command::LargerView | Command::AllMetadata => false,
                        // Both, on every system: a keyboard of a Mac may be used elsewhere.
                        Command::Trash => keys::DELETE.take(input) | keys::DELETE_MAC.take(input),
                        _ => line.keys().is_some_and(|keys| keys.take(input)),
                    };
                    if taken {
                        command = Some(*line);
                    }
                }
            }
            // The system makes Ctrl-C a "copy"; a test presses the keys.
            let copy = input.events.iter().any(|event| matches!(event, Event::Copy));
            input.events.retain(|event| !matches!(event, Event::Copy));
            if copy {
                command = Some(Command::Clipboard);
            }
            menu = keys::MENU.take(input);
        });
        let cursor = self.grid.selection().cursor();
        if menu {
            let at = cursor_at.unwrap_or(self.geometry_center());
            return self.files_menu(at, cursor, true);
        }
        if let Some(command) = command
            && self.may_file()
        {
            self.filing.photos = self.shown.clone();
            self.filing.focused = self.focused_photo(cursor);
            self.files_chosen(command);
        }
    }

    /// A command of the menu of photos, chosen in the menu bar: about the selected photos, as by its keys.
    pub(crate) fn files_command(&mut self, command: Command) {
        if self.may_file() {
            self.filing.photos = self.shown.clone();
            self.filing.focused = self.focused_photo(self.grid.selection().cursor());
            self.files_chosen(command);
        }
    }

    /// Whether a command of the menu of photos can be chosen now.
    pub(crate) fn files_command_enabled(&self, command: Command) -> bool {
        self.may_file() && (command != Command::PasteKeywords || self.can_paste_keywords())
    }

    /// The photo at this place of the grid when it is one of the selected ones, or else the first of them.
    fn focused_photo(&self, index: Option<usize>) -> Option<PathBuf> {
        let at = index.and_then(|index| self.entries.get(index)).map(|entry| &entry.path);
        at.filter(|path| self.filing.photos.contains(path))
            .or_else(|| self.filing.photos.first())
            .cloned()
    }

    fn geometry_center(&self) -> Pos2 {
        self.ctx.content_rect().center()
    }

    /// Opens the menu about the selected photos; `index` is the place of the one that it is opened at.
    fn files_menu(&mut self, at: Pos2, index: Option<usize>, by_keyboard: bool) {
        if !self.may_file() {
            return;
        }
        self.filing.photos = self.shown.clone();
        self.filing.focused = self.focused_photo(index);
        self.filing.menu_at = at;
        self.filing.title = self.filed_title();
        self.show_ask(Ask::Menu);
        self.filing.focus_frames = if by_keyboard { FOCUS_FRAMES } else { 0 };
    }

    // ---------------------------------------------------------------------------------------------
    // The commands

    /// A command was chosen. What was ticked or typed for the photos is staged first: it goes with them,
    /// and for a photo that is to be deleted it is the reason that it stays.
    pub(crate) fn files_chosen(&mut self, command: Command) {
        // These leave the photos and what is ticked or typed for them as they are.
        match command {
            Command::LargerView => {
                self.close_files();
                return self.toggle_larger_view();
            }
            Command::AllMetadata => {
                self.close_files();
                return self.open_page(Page::Metadata);
            }
            Command::ShowInFolder | Command::OpenDefault | Command::CopyPath => {
                self.close_files();
                return self.hand_out(command);
            }
            // What is ticked or typed is staged first: it is copied with the rest, and nothing that is
            // pasted takes its place.
            Command::CopyKeywords | Command::PasteKeywords => {
                self.close_files();
                if self.stage_edits() {
                    self.hand_out(command);
                }
                return;
            }
            // What is ticked or typed is staged first, as before any other change of the photos.
            Command::RotateLeft | Command::RotateRight => {
                let photos = self.filing.photos.clone();
                self.close_files();
                if self.stage_edits() {
                    let turn = match command {
                        Command::RotateLeft => Turn::Left,
                        _ => Turn::Right,
                    };
                    if self.try_send(Cmd::Rotate { photos, turn }).is_ok() {
                        self.arranging.untouched = false;
                        self.write_status = "Turning…".to_string();
                    }
                }
                return;
            }
            Command::Rename | Command::Copy | Command::Move | Command::Trash | Command::Clipboard => {}
        }
        if command == Command::Clipboard {
            // Nothing becomes of the photos, so what is ticked or typed for them stays as it is.
            let photos = self.filing.photos.clone();
            self.close_files();
            self.write_status = match (self.filing.desktop.copy)(&photos) {
                Ok(()) => format!(
                    "{} can be pasted into a folder window or another program.",
                    crate::text::photos(photos.len())
                ),
                Err(why) => format!("Not copied: {why}"),
            };
            return;
        }
        if !self.stage_edits() {
            self.close_files();
            return;
        }
        let title = self.filed_title();
        match command {
            Command::Rename => {
                self.filing.at = 0;
                self.ask_name();
            }
            Command::Copy | Command::Move => {
                let moving = command == Command::Move;
                self.filing.title = match moving {
                    true => format!("Move {title} to this folder"),
                    false => format!("Copy {title} to this folder"),
                };
                self.filing.entry.clone_from(&self.filing.folder);
                self.show_ask(Ask::Folder { moving });
            }
            Command::Trash => {
                self.filing.title = match self.filing.photos.len() {
                    1 => "Move this photo to the trash?".to_string(),
                    n => format!("Move these {n} photos to the trash?"),
                };
                self.show_ask(Ask::Trash);
            }
            Command::Clipboard
            | Command::LargerView
            | Command::AllMetadata
            | Command::ShowInFolder
            | Command::OpenDefault
            | Command::CopyPath
            | Command::CopyKeywords
            | Command::PasteKeywords
            | Command::RotateLeft
            | Command::RotateRight => {}
        }
    }

    /// What became of a turn: staged for so many photos, or why not. The grid shows them turned once the
    /// status that follows says so.
    pub(crate) fn rotated(&mut self, turn: Turn, result: fasttagger_core::Result<StageReport>) {
        let way = match turn {
            Turn::Left => "left",
            Turn::Right => "right",
        };
        self.write_status = match result {
            Err(e) => format!("Not turned: {}", e.message),
            Ok(report) => {
                let mut said = match report.staged.len() {
                    0 => "Nothing was turned.".to_string(),
                    n => format!("{} turned {way}: staged, not written.", photos(n)),
                };
                if let Some((path, why)) = report.not_staged.first() {
                    said = format!(
                        "{said} Not turned: {}: {}: {}",
                        photos(report.not_staged.len()),
                        file_name(path),
                        why.message()
                    );
                }
                said
            }
        };
        self.refresh_view();
    }

    /// Asks for the new name of the next photo (FPT: one after the other). The name is selected, so that
    /// typing replaces it; the extension stays.
    fn ask_name(&mut self) {
        let Some(photo) = self.filing.photos.get(self.filing.at) else {
            return self.close_files();
        };
        let place = match self.filing.photos.len() {
            1 => String::new(),
            n => format!(" ({} of {n})", self.filing.at + 1),
        };
        let name = file_name(&photo.to_string_lossy());
        let dot = name.rfind('.').filter(|at| *at > 0).unwrap_or(name.len());
        self.filing.title = format!("Rename {name}{place}");
        self.filing.entry = name[..dot].to_string();
        self.filing.extension = name[dot..].to_string();
        self.show_ask(Ask::Rename);
        let mut state = TextEditState::default();
        let end = self.filing.entry.chars().count();
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(end))));
        state.store(&self.ctx, self.filing.entry_id());
    }

    /// What was asked is confirmed.
    fn files_confirmed(&mut self) {
        let Some(ask) = self.filing.ask else { return };
        let entry = self.filing.entry.clone();
        let photos = self.filing.photos.clone();
        let operation = match ask {
            Ask::Rename => match photos.get(self.filing.at) {
                Some(photo) => FileOperation::Rename {
                    photo: photo.clone(),
                    stem: entry,
                },
                None => return,
            },
            Ask::Folder { moving } => {
                let folder = PathBuf::from(entry.trim());
                #[cfg(feature = "ui-test")]
                if let Some(root) = &self.photo_root
                    && !crate::agent::is_inside(root, &folder)
                {
                    self.filing.note = "This test build uses only folders inside --photo-root.".to_string();
                    return;
                }
                self.filing.folder = entry.trim().to_string();
                match moving {
                    true => FileOperation::Move { photos, folder },
                    false => FileOperation::Copy { photos, folder },
                }
            }
            Ask::Trash => FileOperation::Trash { photos },
            Ask::Menu | Ask::Busy => return,
        };
        let busy = files_busy(&operation);
        match self.try_send(Cmd::Files(operation)) {
            Ok(()) => {
                self.writing = true;
                self.write_status.clone_from(&busy);
                self.filing.title = busy;
                self.results.clear();
                self.show_ask(Ask::Busy);
            }
            Err(why) => self.filing.note = why,
        }
    }

    /// The system's dialog for the folder.
    fn files_browse(&mut self) {
        let typed = PathBuf::from(self.filing.entry.trim());
        let request = FolderRequest {
            several: false,
            start: match typed.is_absolute() {
                true => Some(typed),
                false => self.folders.first().cloned(),
            },
            title: None,
        };
        let post = self.post.clone();
        (self.pick_folder)(request, Box::new(move |choice| post.send(Arrived::FilesFolder(choice))));
    }

    /// The folder dialog was answered.
    pub(crate) fn files_folder_chosen(&mut self, choice: &[PathBuf]) {
        if let (Some(Ask::Folder { .. }), Some(folder)) = (self.filing.ask, choice.first()) {
            self.filing.entry = folder.to_string_lossy().into_owned();
            self.filing.note.clear();
            self.filing.asked += 1;
        }
    }

    /// Esc, Cancel, or a click beside the question. While it is being done, no further photo is begun.
    fn files_cancelled(&mut self) {
        match self.filing.ask {
            Some(Ask::Busy) => self.worker.cancel(),
            Some(_) => self.close_files(),
            None => {}
        }
    }

    /// The worker is done with a command.
    pub(crate) fn files_done(&mut self, operation: &FileOperation, result: fasttagger_core::Result<FilesReport>) {
        self.writing = false;
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                let why = format!("Nothing was done: {}", e.message);
                self.write_status.clone_from(&why);
                return self.ask_again(operation, why);
            }
        };
        let summary = files_summary(operation, &report);
        self.write_status.clone_from(&summary);
        self.results = files_entries(operation, &report);
        self.results_of = match operation {
            FileOperation::Rename { .. } => "renaming",
            FileOperation::Copy { .. } => "copying",
            FileOperation::Move { .. } => "move",
            FileOperation::Trash { .. } => "deletion",
        };
        self.photos_went(operation, &report);
        let failed = report
            .files
            .iter()
            .any(|(_, done)| matches!(done, FileDone::NotDone { .. } | FileDone::Interrupted { .. }));
        if matches!(operation, FileOperation::Rename { .. }) {
            if failed {
                return self.ask_again(operation, summary);
            }
            self.filing.at += 1;
            if self.filing.at < self.filing.photos.len() {
                // The photos that are still to be renamed are those of before.
                return self.ask_name();
            }
        }
        self.close_files();
    }

    /// A name or a folder that was not taken is asked for again, with the reason and what was typed.
    fn ask_again(&mut self, operation: &FileOperation, why: String) {
        match operation {
            FileOperation::Rename { stem, .. } => {
                self.ask_name();
                self.filing.entry.clone_from(stem);
            }
            FileOperation::Copy { folder, .. } | FileOperation::Move { folder, .. } => {
                let moving = matches!(operation, FileOperation::Move { .. });
                let title = self.filed_title();
                self.filing.title = match moving {
                    true => format!("Move {title} to this folder"),
                    false => format!("Copy {title} to this folder"),
                };
                self.show_ask(Ask::Folder { moving });
                self.filing.entry = folder.to_string_lossy().into_owned();
            }
            FileOperation::Trash { .. } => return self.close_files(),
        }
        self.filing.note = why;
    }

    /// The photos that are not under their old paths any more leave the grid at once. One that has
    /// another name in its folder, or went into another open folder, stays selected with its picture.
    /// What a search found is a list of photos, and not of a folder: it goes with them.
    fn photos_went(&mut self, operation: &FileOperation, report: &FilesReport) {
        if matches!(operation, FileOperation::Copy { .. }) {
            // The copies may be in a folder that is open.
            return self.list_again();
        }
        let mut gone = Vec::new();
        for (path, done) in &report.files {
            let old = PathBuf::from(path);
            match done {
                FileDone::At { path, .. } => {
                    let new = PathBuf::from(path);
                    if let Some(found) = self.found.as_mut() {
                        for photo in found.iter_mut().filter(|photo| **photo == old) {
                            photo.clone_from(&new);
                        }
                    }
                    let open = new
                        .parent()
                        .is_some_and(|folder| self.folders.iter().any(|other| other == folder));
                    if self.found.is_some() || new.parent() == old.parent() || open {
                        for photo in self.shown.iter_mut().filter(|photo| **photo == old) {
                            photo.clone_from(&new);
                        }
                        // Also when the photo was renamed before the grid has seen it.
                        let first = self.filing.renamed.remove(&old).unwrap_or_else(|| old.clone());
                        self.filing.renamed.insert(new, first);
                    }
                }
                FileDone::InTrash => {
                    if let Some(found) = self.found.as_mut() {
                        found.retain(|photo| *photo != old);
                    }
                }
                FileDone::NotDone { .. } | FileDone::Interrupted { .. } => continue,
            }
            gone.push(old);
        }
        match self.found.is_some() {
            true => self.list_again(),
            false => self.indexer.gone(&gone),
        }
        self.refresh_view();
    }

    /// The selected photos are dragged: they can be dropped on a folder window or another program. The
    /// system takes the pointer over, so the window is told afterwards that the button is up.
    fn files_dragged(&mut self, at: Pos2) {
        let Some(drag) = self.filing.desktop.drag.clone() else {
            return;
        };
        if !self.may_file() {
            return;
        }
        let photos = self.shown.clone();
        if let Err(why) = drag(&photos) {
            self.write_status = format!("Not dragged: {why}");
        }
        self.filing.release = Some(at);
        self.ctx.request_repaint();
    }

    /// Before a frame: after a drag of the system, the button is up.
    pub(crate) fn release_after_drag(&mut self, input: &mut RawInput) {
        if let Some(pos) = self.filing.release.take() {
            input.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            });
            input.events.push(Event::PointerGone);
        }
    }

    /// At the start: what became of renames and moves that were interrupted.
    pub(crate) fn moves_recovered(&mut self, result: &fasttagger_core::Result<Vec<RecoveredMove>>) {
        let note = moves_note(result);
        if !note.is_empty() {
            let text = format!("Interrupted renames and moves were settled. {note}");
            self.notice(About::Moves, text, result.is_err());
        }
    }

    // ---------------------------------------------------------------------------------------------
    // What is drawn

    /// The menu or the question that is open, over everything else.
    pub(crate) fn files_questions(&mut self, ui: &Ui) {
        match self.filing.ask {
            None => {}
            Some(Ask::Menu) => self.photo_menu(ui),
            Some(ask) => self.files_question(ui, ask),
        }
    }

    fn photo_menu(&mut self, ui: &Ui) {
        let mut open = true;
        let mut chosen = None;
        let focus = self.filing.focus_frames > 0;
        let mut focused = false;
        let title = self.filing.title.clone();
        let can_paste = self.can_paste_keywords();
        let mut first = true;
        egui::Popup::new(
            Id::unique("photo menu"),
            ui.ctx().clone(),
            PopupAnchor::Position(self.filing.menu_at),
            ui.layer_id(),
        )
        .kind(PopupKind::Menu)
        .open_bool(&mut open)
        .accessible_name(format!("Commands for {title}"))
        .show(|ui| {
            ui.set_min_width(MENU_WIDTH);
            ui.label(theme::strong(&title, SMALL).color(colors(ui).quiet));
            for (group, lines) in MENU_LINES.iter().enumerate() {
                if group > 0 {
                    ui.separator();
                }
                for (command, name, hint) in *lines {
                    let enabled = *command != Command::PasteKeywords || can_paste;
                    let keys = command.keys().map(Keys::name).unwrap_or_default();
                    // As wide as the menu: the keys line up on the right.
                    let button = egui::Button::new(*name)
                        .shortcut_text(keys.as_str())
                        .min_size(vec2(MENU_WIDTH, 0.0));
                    let line = ui
                        .add_enabled(enabled, button)
                        .accessible_name(*name)
                        .on_hover_text(*hint);
                    if first && focus {
                        line.request_focus();
                        focused = line.has_focus();
                    }
                    first = false;
                    if line.clicked() {
                        chosen = Some(*command);
                    }
                }
            }
        });
        self.filing.took_focus(focused);
        if let Some(command) = chosen {
            // The menu is closed by its click; the command decides what is asked next.
            self.filing.ask = None;
            self.files_chosen(command);
        } else if !open {
            self.close_files();
        }
    }

    fn files_question(&mut self, ui: &Ui, ask: Ask) {
        enum Act {
            Confirm,
            Cancel,
            Browse,
        }
        let mut act = None;
        let c = colors(ui);
        let frame = egui::Frame::popup(ui.style()).inner_margin(18.0);
        let modal = egui::Modal::new(Id::unique("file command question")).frame(frame);
        let take_focus = self.filing.focus_frames > 0;
        let mut focused = ask == Ask::Busy;
        let entry_id = self.filing.entry_id();
        let busy_text = self.write_status.clone();
        let filing = &mut self.filing;
        let answer = modal.show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.label(theme::strong(&filing.title, BODY + 2.0));
            ui.add_space(10.0);
            let entry = |ui: &mut Ui, text: &mut String, name: &str, hint: &str| {
                let edit = TextEdit::singleline(text)
                    .id(entry_id)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY);
                // Before it is drawn: an entry that has no keyboard yet does not keep its selection.
                if take_focus {
                    ui.memory_mut(|memory| memory.request_focus(entry_id));
                }
                let response = ui.add(edit).accessible_name(name);
                let entered = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                (response.changed(), entered, response.has_focus())
            };
            let (mut typed, mut entered) = (false, false);
            let action = match ask {
                Ask::Rename => {
                    ui.horizontal(|ui| {
                        let width = ui.available_width() - 70.0;
                        ui.allocate_ui_with_layout(vec2(width, 30.0), Layout::left_to_right(Align::Center), |ui| {
                            (typed, entered, focused) =
                                entry(ui, &mut filing.entry, "New name", "the name without its extension");
                        });
                        ui.label(egui::RichText::new(&filing.extension).color(c.quiet));
                    });
                    Some("Rename")
                }
                Ask::Folder { moving } => {
                    ui.horizontal(|ui| {
                        let width = ui.available_width() - 100.0;
                        ui.allocate_ui_with_layout(vec2(width, 30.0), Layout::left_to_right(Align::Center), |ui| {
                            (typed, entered, focused) =
                                entry(ui, &mut filing.entry, "Folder", "the folder that they go to");
                        });
                        if theme::button(ui, "Choose…", true).clicked() {
                            act = Some(Act::Browse);
                        }
                    });
                    let words = if moving {
                        "What is staged for them moves with them. Nothing there is overwritten."
                    } else {
                        "The copies are as the photos are on the disk. Nothing there is overwritten."
                    };
                    ui.label(egui::RichText::new(words).size(SMALL).color(c.quiet));
                    Some(if moving { "Move" } else { "Copy" })
                }
                Ask::Trash => {
                    ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                        for photo in &filing.photos {
                            ui.label(file_name(&photo.to_string_lossy()));
                        }
                    });
                    ui.add_space(4.0);
                    let words = "A photo with pending changes stays. You can recover the other photos from the trash.";
                    ui.label(egui::RichText::new(words).size(SMALL).color(c.quiet));
                    Some("Move to the trash")
                }
                Ask::Busy => {
                    ui.label(egui::RichText::new(&busy_text).color(c.quiet));
                    None
                }
                Ask::Menu => None,
            };
            if typed {
                filing.note.clear();
            }
            if entered {
                act = Some(Act::Confirm);
            }
            if !filing.note.is_empty() {
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(&filing.note).color(c.problem)).wrap());
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| match action {
                Some(action) => {
                    let ready = ask != Ask::Rename || !filing.entry.trim().is_empty();
                    let confirm = theme::primary(ui, action, ready);
                    if take_focus && ask == Ask::Trash {
                        confirm.request_focus();
                        focused = confirm.has_focus();
                    }
                    if confirm.clicked() {
                        act = Some(Act::Confirm);
                    }
                    if theme::button(ui, "Cancel", true).clicked() {
                        act = Some(Act::Cancel);
                    }
                }
                None => {
                    let stop = theme::button(ui, "Stop", true)
                        .on_hover_text("FastTagger starts no further photo. It finishes the current one.");
                    if stop.clicked() {
                        act = Some(Act::Cancel);
                    }
                }
            });
        });
        self.filing.took_focus(focused);
        // A click beside a question gives it up, as Esc does; a running command is stopped only on purpose.
        let escape = ui.input(|input| input.key_pressed(Key::Escape));
        if answer.should_close() && (ask != Ask::Busy || escape) {
            act = Some(Act::Cancel);
        }
        match act {
            Some(Act::Confirm) => self.files_confirmed(),
            Some(Act::Cancel) => self.files_cancelled(),
            Some(Act::Browse) => self.files_browse(),
            None => {}
        }
    }
}
