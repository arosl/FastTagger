//! The keys of the window: every shortcut of a command is defined here once, and the
//! handlers, the hints of the menus and the list that F1 opens all take it from here. A shortcut is taken
//! only when exactly its modifiers are held: Ctrl-Shift-O is not also Ctrl-O.
//!
//! "Ctrl" is the Command key on a Mac ([`Modifiers::COMMAND`]); the names follow the system.

use crate::app::App;
use crate::theme::{self, BODY, SMALL, colors};
use eframe::egui::{self, Event, Id, InputState, Key, Modifiers, ScrollArea, Ui};

/// A key with exactly these modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keys {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl Keys {
    pub const fn new(modifiers: Modifiers, key: Key) -> Keys {
        Keys { modifiers, key }
    }

    /// Whether the press is this one: the same key, and no modifier more or less.
    pub fn is(self, key: Key, modifiers: Modifiers) -> bool {
        key == self.key && modifiers.matches_exact(self.modifiers)
    }

    /// Takes the presses of these keys out of the frame's input. Whether there was one.
    pub fn take(self, input: &mut InputState) -> bool {
        let mut taken = false;
        input.events.retain(|event| {
            let this = matches!(event, Event::Key { key, modifiers, pressed: true, .. } if self.is(*key, *modifiers));
            taken |= this;
            !this
        });
        taken
    }

    /// The keys as this system names them: "Ctrl-Shift-O", or "Cmd-Shift-O" on a Mac.
    pub fn name(self) -> String {
        self.name_on(cfg!(target_os = "macos"))
    }

    pub fn name_on(self, mac: bool) -> String {
        let m = self.modifiers;
        let mut parts = Vec::new();
        if m.command || m.mac_cmd {
            parts.push(if mac { "Cmd" } else { "Ctrl" });
        } else if m.ctrl {
            parts.push("Ctrl");
        }
        if m.alt {
            parts.push(if mac { "Option" } else { "Alt" });
        }
        if m.shift {
            parts.push("Shift");
        }
        parts.push(key_name(self.key));
        parts.join("-")
    }
}

/// The name of a key as it is printed on keyboards, in letters the window's font has.
fn key_name(key: Key) -> &'static str {
    match key {
        Key::Comma => ",",
        Key::Plus => "+",
        Key::Minus => "-",
        Key::Num0 => "0",
        Key::PageUp => "Page Up",
        Key::PageDown => "Page Down",
        other => other.name(),
    }
}

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;
const SHIFT: Modifiers = Modifiers::SHIFT;
const CTRL_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);

// Wherever the keyboard is.
pub const HELP: Keys = Keys::new(NONE, Key::F1);
pub const LARGER_VIEW: Keys = Keys::new(CTRL, Key::O);
pub const STAGE: Keys = Keys::new(CTRL, Key::S);
pub const FAST_TAGGER: Keys = Keys::new(CTRL, Key::T);
pub const COMMANDS: Keys = Keys::new(CTRL, Key::E);
pub const SETTINGS: Keys = Keys::new(CTRL, Key::Comma);
pub const SEARCH: Keys = Keys::new(CTRL_SHIFT, Key::F);
pub const FIND_KEYWORD: Keys = Keys::new(CTRL, Key::F);
pub const ALL_METADATA: Keys = Keys::new(CTRL, Key::I);

// While the photos have the keyboard: the commands of their menu.
pub const MENU: Keys = Keys::new(SHIFT, Key::F10);
pub const RENAME: Keys = Keys::new(NONE, Key::F2);
pub const DELETE: Keys = Keys::new(NONE, Key::Delete);
/// The Mac's Delete key is called Backspace here.
pub const DELETE_MAC: Keys = Keys::new(Modifiers::MAC_CMD, Key::Backspace);
pub const COPY_FILES: Keys = Keys::new(CTRL, Key::C);
pub const SHOW_IN_FOLDER: Keys = Keys::new(CTRL, Key::R);
pub const OPEN_DEFAULT: Keys = Keys::new(CTRL_SHIFT, Key::O);
pub const COPY_PATH: Keys = Keys::new(CTRL_SHIFT, Key::P);
pub const COPY_KEYWORDS: Keys = Keys::new(CTRL_SHIFT, Key::C);
pub const PASTE_KEYWORDS: Keys = Keys::new(CTRL_SHIFT, Key::V);
pub const SELECT_ALL: Keys = Keys::new(CTRL, Key::A);
/// FastTagger's own: FPT 4.3 has the two commands in the menu of a right click only.
pub const ROTATE_LEFT: Keys = Keys::new(CTRL_SHIFT, Key::L);
pub const ROTATE_RIGHT: Keys = Keys::new(CTRL_SHIFT, Key::R);

/// The keys of a line of the list.
#[derive(Debug, Clone, Copy)]
pub enum Shown {
    Keys(&'static [Keys]),
    /// Keys that are no single shortcut, such as the arrow keys.
    Words(&'static str),
}

/// What F1 shows: groups of lines, the keys and what they do.
pub const LIST: &[(&str, &[(Shown, &str)])] = &[
    (
        "Everywhere",
        &[
            (Shown::Keys(&[HELP]), "This list"),
            (
                Shown::Keys(&[LARGER_VIEW]),
                "The larger photo beside the keywords, and back",
            ),
            (Shown::Keys(&[STAGE]), "Stage what is ticked or typed"),
            (Shown::Keys(&[FAST_TAGGER]), "Fast Tagger"),
            (Shown::Keys(&[COMMANDS]), "Command Builder"),
            (Shown::Keys(&[SETTINGS]), "Settings"),
            (Shown::Keys(&[SEARCH]), "Search Metadata"),
            (Shown::Words("Esc"), "Back to the photos"),
        ],
    ),
    (
        "The photos",
        &[
            (
                Shown::Words("Arrow keys"),
                "Another photo; Home, End, Page Up and Down too",
            ),
            (Shown::Words("Shift with them"), "Select the photos on the way"),
            (Shown::Keys(&[SELECT_ALL]), "Select every photo"),
            (Shown::Words("Space"), "Slideshow of the selected photos"),
            (Shown::Keys(&[FIND_KEYWORD]), "Search the keyword lists"),
            (Shown::Keys(&[ALL_METADATA]), "View All Metadata"),
            (
                Shown::Keys(&[MENU]),
                "The menu of the selected photos (as a right click)",
            ),
            (
                Shown::Keys(&[ROTATE_LEFT, ROTATE_RIGHT]),
                "Turn the selected photos left or right (staged)",
            ),
            (Shown::Keys(&[SHOW_IN_FOLDER]), "Show in folder"),
            (Shown::Keys(&[OPEN_DEFAULT]), "Open with the default program"),
            (Shown::Keys(&[COPY_PATH]), "Copy path"),
            (Shown::Keys(&[COPY_KEYWORDS]), "Copy the keywords of the photo"),
            (
                Shown::Keys(&[PASTE_KEYWORDS]),
                "Paste keywords onto the selected photos (staged)",
            ),
            (Shown::Keys(&[COPY_FILES]), "Copy the photos for another program"),
            (Shown::Keys(&[RENAME]), "Rename"),
            (
                Shown::Keys(&[DELETE, DELETE_MAC]),
                "Delete: into the trash, after a question",
            ),
        ],
    ),
    (
        "The keyword lists",
        &[
            (Shown::Words("Up, Down, Home, End"), "Go to another keyword"),
            (Shown::Words("Space"), "Tick or untick it"),
            (Shown::Words("Right, Left"), "Open or close a branch"),
            (Shown::Words("Enter in the search box"), "The next match"),
        ],
    ),
    (
        "The larger view and the slideshow",
        &[
            (
                Shown::Words("Left, Right"),
                "The photo before or after; beside the keywords it is selected",
            ),
            (Shown::Words("+ and -"), "Zoom in or out"),
            (Shown::Words("Ctrl-0"), "Fit the photo"),
            (Shown::Words("Shift with an arrow key"), "Move a zoomed photo"),
            (
                Shown::Words("Double click"),
                "The photo fills the window; on a photo of the grid too",
            ),
            (Shown::Words("Up, Down, Space"), "Slideshow: play, wait, the other"),
            (Shown::Words("Ctrl-F"), "Slideshow: the Fast Tagger"),
            (
                Shown::Words("Esc, the Back button of the mouse"),
                "Back, one step at a time",
            ),
        ],
    ),
    (
        "The Preview box",
        &[
            (Shown::Words("Wheel or pinch"), "Zoom in or out around the pointer"),
            (Shown::Words("Drag"), "Move a zoomed photo"),
            (
                Shown::Words("After a click: Ctrl with + and -, Ctrl-0"),
                "Zoom in or out, fit the photo",
            ),
            (
                Shown::Words("After a click: Shift with an arrow key"),
                "Move a zoomed photo; other keys are the photos' again",
            ),
            (Shown::Words("Double click"), "The larger view"),
        ],
    ),
];

/// The keys of a line, as this system names them.
pub fn shown_name(shown: Shown) -> String {
    let mac = cfg!(target_os = "macos");
    match shown {
        Shown::Keys(keys) => keys
            .iter()
            .filter(|keys| mac || !keys.modifiers.mac_cmd)
            .map(|keys| keys.name_on(mac))
            .collect::<Vec<_>>()
            .join(" or "),
        Shown::Words(words) if mac => words.replace("Ctrl", "Cmd"),
        Shown::Words(words) => words.to_string(),
    }
}

/// A hint or label that names shortcuts in words ("Ctrl-S"), written for this system: a Mac says
/// "Cmd-S".
pub fn text(text: &str) -> String {
    text_for(text, cfg!(target_os = "macos"))
}

/// [`text`] for a system that the caller names.
pub fn text_for(text: &str, mac: bool) -> String {
    if mac {
        text.replace("Ctrl-", "Cmd-")
    } else {
        text.to_string()
    }
}

/// Whether the list of the keys is open.
#[derive(Default)]
pub struct KeysList {
    open: bool,
    /// In so many of the next frames the photos ask for the keyboard: for a frame after the list is
    /// closed, egui still keeps it from what was under it.
    refocus: u8,
}

impl App {
    /// The list of the keys is open.
    pub fn keys_open(&self) -> bool {
        self.keys.open
    }

    pub(crate) fn open_keys(&mut self) {
        self.keys.open = true;
    }

    /// F1 opens the list, over whatever is shown; F1 or Esc closes it. While it is open, it has the keys:
    /// nothing under it is begun.
    pub(crate) fn keys_list(&mut self, ui: &Ui) {
        if self.keys.refocus > 0 {
            self.keys.refocus -= 1;
            self.focus_photos = true;
        }
        if !self.keys.open {
            if !self.is_filing() && ui.input_mut(|input| HELP.take(input)) {
                self.keys.open = true;
            }
            if !self.keys.open {
                return;
            }
        }
        let mut close = false;
        let frame = egui::Frame::popup(ui.style()).inner_margin(18.0);
        let list = egui::Modal::new(Id::unique("keyboard shortcuts")).frame(frame);
        let answer = list.show(ui.ctx(), |ui| {
            ui.set_width(560.0);
            ui.label(theme::strong("Keyboard shortcuts", BODY + 2.0));
            ui.add_space(6.0);
            let height = (ui.ctx().content_rect().height() - 160.0).max(160.0);
            ScrollArea::vertical().max_height(height).show(ui, |ui| {
                // One grid for all groups: the keys of all are in one column.
                egui::Grid::new("keys")
                    .num_columns(2)
                    .spacing([18.0, 4.0])
                    .show(ui, |ui| {
                        for (group, lines) in LIST {
                            ui.vertical(|ui| {
                                ui.add_space(8.0);
                                ui.label(theme::strong(*group, SMALL).color(colors(ui).quiet));
                            });
                            ui.end_row();
                            for (shown, what) in *lines {
                                ui.label(theme::strong(shown_name(*shown), BODY));
                                ui.label(*what);
                                ui.end_row();
                            }
                        }
                    });
            });
            ui.add_space(12.0);
            if theme::button(ui, "Close", true).clicked() {
                close = true;
            }
        });
        let (help, escape) = ui.input(|input| {
            let help = input.events.iter().any(
                |event| matches!(event, Event::Key { key, modifiers, pressed: true, .. } if HELP.is(*key, *modifiers)),
            );
            (help, input.key_pressed(Key::Escape))
        });
        if close || help || escape || answer.should_close() {
            self.keys.open = false;
            self.keys.refocus = 3;
        }
        // Nothing under the list takes a key of this frame.
        ui.input_mut(|input| {
            input.events.retain(|event| {
                !matches!(
                    event,
                    Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Paste(_)
                )
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_texts_name_the_key_of_the_system() {
        let texts = [
            "Selects all photos (Ctrl-A).",
            "Stage what is ticked for the selected photos (Ctrl-S). Nothing is written.",
            "Ctrl-S. Nothing is written until \"Write Changed Metadata\".",
            "Ctrl-F opens the Fast Tagger on the photo, Esc ends it.",
        ];
        for t in texts {
            let mac = text_for(t, true);
            assert!(!mac.contains("Ctrl") && mac.contains("Cmd-"), "{mac}");
            assert_eq!(text_for(t, false), t);
        }
    }

    #[test]
    fn the_names_follow_the_system() {
        assert_eq!(OPEN_DEFAULT.name_on(false), "Ctrl-Shift-O");
        assert_eq!(OPEN_DEFAULT.name_on(true), "Cmd-Shift-O");
        assert_eq!(SETTINGS.name_on(false), "Ctrl-,");
        assert_eq!(DELETE.name_on(true), "Delete");
        assert_eq!(DELETE_MAC.name_on(true), "Cmd-Backspace");
        assert_eq!(MENU.name_on(false), "Shift-F10");
    }

    #[test]
    fn a_shortcut_is_taken_only_with_exactly_its_modifiers() {
        assert!(LARGER_VIEW.is(Key::O, Modifiers::COMMAND));
        assert!(LARGER_VIEW.is(Key::O, Modifiers::CTRL.plus(Modifiers::COMMAND)));
        assert!(!LARGER_VIEW.is(Key::O, Modifiers::COMMAND.plus(Modifiers::SHIFT)));
        assert!(OPEN_DEFAULT.is(Key::O, Modifiers::COMMAND.plus(Modifiers::SHIFT)));
        assert!(!COPY_FILES.is(Key::C, Modifiers::COMMAND.plus(Modifiers::SHIFT)));
        assert!(!RENAME.is(Key::F2, Modifiers::SHIFT));
    }

    #[test]
    fn no_two_commands_share_keys() {
        let mut seen: Vec<Keys> = Vec::new();
        for (_, lines) in LIST {
            for (shown, what) in *lines {
                if let Shown::Keys(keys) = shown {
                    for keys in *keys {
                        assert!(!seen.contains(keys), "{} is listed twice ({what})", keys.name());
                        seen.push(*keys);
                    }
                }
            }
        }
    }
}
