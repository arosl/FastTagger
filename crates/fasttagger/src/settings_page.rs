//! The Settings page: the fields, the keyword lists and the boxes that the keyword panel starts with,
//! the search folders, and the abbreviations. It edits the working copy of [`crate::settings`]. Nothing of it is in use
//! until "Save", and saving never changes an edit that is already staged.
//!
//! What was changed and not saved stays when the user goes to another page, and is there again when
//! the settings are opened again. "Back without saving" drops it.

use crate::app::{App, Page};
use crate::settings::{Draft, FieldDraft};
use crate::text::file_name;
use crate::theme::{self, Icon, SMALL, TITLE, colors};
use crate::worker::Cmd;
use eframe::egui::{self, Align, Id, Layout, Margin, Response, RichText, ScrollArea, TextEdit, Ui, vec2};
use fasttagger_core::engine::{
    CAPTION_FONT, CAPTION_SHARE, CaptionPlace, ConfigurationRevision, Configured, KeywordFileSetting, SLIDE_SECONDS,
    Settings,
};
use fasttagger_core::keywords::Options;
use fasttagger_core::plan::{TagKind, default_fields};
use fasttagger_core::suggest;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A part of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Fields,
    Lists,
    Folders,
    Abbreviations,
    Slideshow,
    Writing,
}

const TABS: [(Tab, &str); 6] = [
    (Tab::Fields, "Fields"),
    (Tab::Lists, "Keyword lists"),
    (Tab::Folders, "Search folders"),
    (Tab::Abbreviations, "Abbreviations"),
    (Tab::Slideshow, "Slideshow"),
    (Tab::Writing, "Writing"),
];

/// Who waits for the answer to [`Cmd::SaveConfiguration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Saver {
    /// The Settings page.
    Page,
    /// "Add a Keyword List…".
    List,
}

/// The label of a field is being changed: the fields that name it as their flat field follow.
struct Renaming {
    row: usize,
    followers: Vec<usize>,
}

#[derive(Default)]
pub struct SettingsPage {
    /// The working copy, once the saved settings have arrived.
    draft: Option<Draft>,
    /// Which saved settings it is a copy of.
    revision: Option<ConfigurationRevision>,
    /// The boxes of the keyword panel as they were saved then.
    chooser: Options,
    tab: Tab,
    /// What the last Save answered, or what keeps the settings from being read or saved.
    note: String,
    note_problem: bool,
    /// Other settings than the ones that the working copy was made of are saved now.
    overtaken: bool,
    /// The saved settings were asked for and have not arrived.
    reading: bool,
    /// A save was sent and is not answered.
    saving: bool,
    /// What is wrong with a keyword list file, by its path.
    problems: HashMap<String, String>,
    /// Counts up when a row may be another one than before: its entry boxes are then new ones, and
    /// none of them has the cursor or the undo of another.
    generation: u64,
    /// The element of a row that takes the keyboard when it is drawn next.
    focus: Option<(&'static str, usize)>,
    renaming: Option<Renaming>,
    /// The file of the suggested keywords, and what is wrong with it, as it is drawn.
    suggestions: (String, String),
}

/// What the user did on the page, once it is drawn.
enum Act {
    Leave,
    Save,
    AddList,
    AddFolder,
    Read,
}

const OVERTAKEN: &str = "Fields or settings were saved elsewhere after this page read them. Saving here would \
                         replace them, so it is refused. Choose \"Back without saving\". Then open the settings again \
                         to see them.";

impl SettingsPage {
    /// The working copy, when there is one.
    pub fn draft(&self) -> Option<&Draft> {
        self.draft.as_ref()
    }

    /// What the page says at its top.
    pub fn note(&self) -> &str {
        if self.note.is_empty() && self.overtaken {
            OVERTAKEN
        } else {
            &self.note
        }
    }

    /// What is wrong with a keyword list file of the page.
    pub fn list_problem(&self, path: &Path) -> Option<&str> {
        let problem = self.problems.get(path.to_str()?)?;
        (!problem.is_empty()).then_some(problem.as_str())
    }

    /// Something was changed and is not saved.
    pub fn is_changed(&self) -> bool {
        self.draft.as_ref().is_some_and(Draft::changed)
    }

    fn say(&mut self, note: impl Into<String>, problem: bool) {
        self.note = note.into();
        self.note_problem = problem;
    }

    /// Forgets the working copy.
    fn drop_changes(&mut self) {
        let tab = self.tab;
        *self = SettingsPage {
            tab,
            generation: self.generation + 1,
            saving: self.saving,
            ..SettingsPage::default()
        };
    }

    /// A working copy of what is saved.
    fn fill(&mut self, configured: Configured) {
        self.draft = Some(Draft::new(&configured.fields, &configured.settings));
        self.revision = Some(configured.revision);
        self.chooser = configured.settings.chooser;
        self.overtaken = false;
        self.generation += 1;
        self.renaming = None;
    }

    /// Rows came or went.
    fn rows_changed(&mut self) {
        self.generation += 1;
        self.renaming = None;
    }
}

impl App {
    /// The settings page.
    pub fn settings(&self) -> &SettingsPage {
        &self.settings
    }

    /// The page opens: with what was changed before and not saved, else with what is saved.
    pub(crate) fn open_settings(&mut self) {
        if self.settings.saving || self.settings.is_changed() {
            return;
        }
        self.settings.drop_changes();
        self.read_settings();
    }

    fn read_settings(&mut self) {
        match self.try_send(Cmd::Configuration) {
            Ok(()) => {
                self.settings.reading = true;
                self.settings.say("Reading the settings…", false);
            }
            Err(why) => self.settings.say(why, true),
        }
    }

    /// The saved fields and settings arrived, when the page asked for them.
    pub(crate) fn settings_arrived(&mut self, result: &fasttagger_core::Result<Configured>) {
        if !std::mem::take(&mut self.settings.reading) || self.settings.is_changed() {
            return;
        }
        match result {
            Ok(configured) => {
                self.settings.fill(configured.clone());
                self.settings.say("", false);
                self.check_list_files();
            }
            Err(e) => self.settings.say(e.message.as_str(), true),
        }
    }

    /// The answer to Save.
    pub(crate) fn settings_saved(&mut self, result: fasttagger_core::Result<Configured>) {
        self.settings.saving = false;
        match result {
            Ok(configured) => {
                let chooser = configured.settings.chooser;
                // The boxes that were saved are the ones of the panel, not those of its start.
                if chooser != self.settings.chooser {
                    self.set_options(chooser);
                }
                self.settings.fill(configured);
                self.settings
                    .say("Saved. Changes that are already pending stay as they are.", false);
                self.check_list_files();
            }
            // What was typed stays as it is, so that it can be corrected.
            Err(e) => self.settings.say(e.message, true),
        }
    }

    /// Other fields and settings are in use now: another FastTagger saved them, or this window did
    /// with "Add a Keyword List…" or an import. The page shows them when nothing was changed on it.
    /// Otherwise what was typed stays, and the page says that it cannot replace what was saved.
    pub(crate) fn settings_in_use(&mut self, configured: Configured) {
        let page = &mut self.settings;
        if page.draft.is_none() || page.revision.as_ref() == Some(&configured.revision) {
            return;
        }
        if page.is_changed() {
            page.overtaken = true;
        } else {
            page.fill(configured);
            page.say(
                "Fields or settings were saved elsewhere. They are shown here now.",
                false,
            );
            self.check_list_files();
        }
    }

    /// What is wrong with a list file is found by reading it: the worker does that.
    fn check_list_files(&mut self) {
        let files = self.settings.draft.iter().flat_map(|draft| &draft.files);
        let paths: Vec<String> = files.map(|file| file.path.clone()).collect();
        if !paths.is_empty() {
            // Without room in the queue, the files are listed and nothing is said about them.
            let _ = self.worker.send(Cmd::CheckKeywordFiles { paths });
        }
    }

    pub(crate) fn list_files_checked(&mut self, problems: Vec<(String, String)>) {
        self.settings.problems.extend(problems);
    }

    /// A keyword list file was chosen. On the Settings page, and while its changes are not saved, it
    /// goes into the working copy: saved on its own, it would overtake them.
    pub(crate) fn list_file_for_settings(&mut self, file: &Path) -> bool {
        if self.page != Page::Settings && !self.settings.is_changed() {
            return false;
        }
        let Some(draft) = &mut self.settings.draft else {
            return false;
        };
        let Some(path) = file.to_str().map(str::to_string) else {
            self.settings
                .say("The list was not added: its name is not valid Unicode.", true);
            return true;
        };
        match draft.files.iter_mut().find(|known| known.path == path) {
            Some(known) => known.active = true,
            None => draft.files.push(KeywordFileSetting {
                path: path.clone(),
                active: true,
            }),
        }
        self.settings.say("", false);
        self.settings.tab = Tab::Lists;
        if self.page != Page::Settings {
            self.open_page(Page::Settings);
        }
        let _ = self.worker.send(Cmd::CheckKeywordFiles { paths: vec![path] });
        true
    }

    /// The settings open at the search folders.
    pub(crate) fn open_search_folders(&mut self) {
        self.open_page(Page::Settings);
        if self.page == Page::Settings {
            self.settings.tab = Tab::Folders;
        }
    }

    /// Folders for the search index were chosen: they go into the working copy.
    pub(crate) fn search_folders_chosen(&mut self, folders: &[PathBuf]) {
        if self.settings.draft.is_none() || self.settings.saving || folders.is_empty() {
            return;
        }
        if self.page != Page::Settings {
            self.open_page(Page::Settings);
        }
        self.settings.tab = Tab::Folders;
        #[cfg(feature = "ui-test")]
        if let Some(root) = &self.photo_root
            && !folders.iter().all(|folder| crate::agent::is_inside(root, folder))
        {
            let why = "Not added: this test build uses only folders inside --photo-root.";
            return self.settings.say(why, true);
        }
        let page = &mut self.settings;
        let Some(draft) = &mut page.draft else { return };
        let mut unnamed = 0;
        for folder in folders {
            match folder.to_str() {
                Some(path) if draft.repositories.iter().any(|known| known == path) => {}
                Some(path) => draft.repositories.push(path.to_string()),
                None => unnamed += 1,
            }
        }
        match unnamed {
            0 => page.say("", false),
            1 => page.say("1 folder was not added: its name is not valid Unicode.", true),
            n => page.say(
                format!("{n} folders were not added: their names are not valid Unicode."),
                true,
            ),
        }
    }

    /// "Back": what was not saved is dropped, and the button says so.
    fn leave_settings(&mut self) {
        self.open_page(Page::Browse);
        // The page may have to stay: what is ticked could not be staged.
        if self.page == Page::Browse && !self.settings.saving {
            self.settings.drop_changes();
        }
    }

    /// "Save": the working copy goes to the worker, unless the core's rules refuse it.
    pub(crate) fn save_settings(&mut self) {
        let page = &mut self.settings;
        if page.saving || !page.is_changed() {
            return;
        }
        let (Some(draft), Some(revision)) = (&page.draft, &page.revision) else {
            return;
        };
        if let Some(why) = draft.refusal() {
            return page.say(format!("Nothing was saved: {why}"), true);
        }
        let (fields, settings) = draft.configuration();
        let configured = Configured {
            fields,
            settings,
            revision: revision.clone(),
        };
        match self.save_configuration(configured, Saver::Page) {
            Ok(()) => {
                self.settings.saving = true;
                self.settings.say("Saving…", false);
            }
            Err(why) => self.settings.say(format!("Nothing was saved: {why}"), true),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn settings_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let mut acts = Vec::new();
        let beside = self
            .settings_file
            .as_ref()
            .filter(|state| state.kept)
            .map(|state| state.file.clone());
        let page = &mut self.settings;
        let file = self.data_dir.join(suggest::FILE).to_string_lossy().into_owned();
        page.suggestions = (file, self.suggest.problem.clone());
        let changed = page.is_changed();
        ui.horizontal(|ui| {
            let back = if changed {
                "Back without saving"
            } else {
                "Back to the photos"
            };
            if theme::button(ui, back, true).clicked() {
                acts.push(Act::Leave);
            }
            ui.add_space(6.0);
            ui.label(theme::strong("Settings", TITLE));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::primary(ui, "Save", changed && !page.saving).clicked() {
                    acts.push(Act::Save);
                }
                if changed {
                    theme::pill(ui, "not saved", c.staged, c.staged_ground);
                }
            });
        });
        ui.add_space(6.0);
        if let Some(beside) = beside {
            let text = format!(
                "Save keeps these settings on this computer and in {}, next to the program.",
                beside.display()
            );
            ui.add(egui::Label::new(RichText::new(text).color(c.quiet)).wrap());
            ui.add_space(6.0);
        }
        let note = page.note();
        if !note.is_empty() {
            let problem = page.note_problem || page.note.is_empty();
            let ink = if problem { c.problem } else { c.quiet };
            ui.add(egui::Label::new(RichText::new(note).color(ink)).wrap());
            ui.add_space(6.0);
        }
        if page.draft.is_none() {
            if !page.reading && theme::button(ui, "Read the settings again", true).clicked() {
                acts.push(Act::Read);
            }
        } else {
            page.tabs(ui);
            theme::rule(ui);
            ui.add_space(6.0);
            ui.add_enabled_ui(!page.saving, |ui| page.tab(ui, &mut acts));
        }
        for act in acts {
            match act {
                Act::Leave => self.leave_settings(),
                Act::Save => self.save_settings(),
                Act::AddList => self.ask_keyword_list(),
                Act::AddFolder => self.ask_search_folders(),
                Act::Read => self.read_settings(),
            }
        }
    }
}

/// A one-line entry box of a row. `what` and `row` name it.
fn entry(
    ui: &mut Ui,
    generation: u64,
    (what, row): (&'static str, usize),
    text: &mut String,
    hint: &str,
    width: f32,
) -> Response {
    let edit = TextEdit::singleline(text)
        .id(Id::unique("setting").with((what, row, generation)))
        .hint_text(hint)
        .margin(Margin::symmetric(8, 6))
        .desired_width(width);
    ui.add(edit).accessible_name(format!("{what} {}", row + 1))
}

/// The element takes the keyboard if it is the one that was asked for, and comes into view.
fn take_focus(response: &Response, focus: &mut Option<(&'static str, usize)>, what: &'static str, row: usize) {
    if *focus == Some((what, row)) {
        *focus = None;
        response.request_focus();
        response.scroll_to_me(None);
    }
}

/// After a row went, the keyboard is on the same button of the row that is there now.
fn next_focus(what: &'static str, row: usize, rows: usize) -> Option<(&'static str, usize)> {
    let last = rows.checked_sub(1)?;
    Some((what, row.min(last)))
}

/// What a part of the page is about.
fn about(ui: &mut Ui, text: &str) {
    let c = colors(ui);
    ui.add(egui::Label::new(RichText::new(text).color(c.quiet)).wrap());
    ui.add_space(8.0);
}

/// The titles of columns of these widths.
fn titles(ui: &mut Ui, columns: &[(&str, f32)]) {
    let c = colors(ui);
    ui.horizontal(|ui| {
        for (title, width) in columns {
            ui.allocate_ui_with_layout(vec2(*width, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(*width);
                ui.label(theme::strong(*title, SMALL).color(c.quiet));
            });
        }
    });
}

/// What a row says under itself.
fn row_problem(ui: &mut Ui, problem: &str) {
    if !problem.is_empty() {
        let c = colors(ui);
        ui.add(egui::Label::new(RichText::new(problem).size(SMALL).color(c.problem)).wrap());
        ui.add_space(4.0);
    }
}

impl SettingsPage {
    fn tabs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let c = colors(ui);
            ui.visuals_mut().selection.bg_fill = c.selected;
            for (tab, name) in TABS {
                let name = RichText::new(name).color(c.text);
                if ui.selectable_label(self.tab == tab, name).clicked() {
                    self.tab = tab;
                    self.focus = None;
                }
            }
        });
    }

    fn tab(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        ScrollArea::vertical()
            .id_salt(("settings", self.tab as u8))
            .auto_shrink(false)
            .show(ui, |ui| {
                // The scroll bar is beside the rows and not on them.
                ui.set_max_width(ui.available_width() - 14.0);
                match self.tab {
                    Tab::Fields => self.fields(ui),
                    Tab::Lists => self.lists(ui, acts),
                    Tab::Folders => self.folders(ui, acts),
                    Tab::Abbreviations => self.abbreviations(ui),
                    Tab::Slideshow => self.slideshow(ui),
                    Tab::Writing => self.writing(ui),
                }
            });
    }

    fn fields(&mut self, ui: &mut Ui) {
        about(
            ui,
            "A field is a label and one or more tags with their groups, separated by commas (for example \
             \"IPTC:Keywords, XMP-dc:Subject\"). The first tag is shown, all are written. A field stays read-only \
             until every one of its tags is one that FastTagger can write and check. A hierarchical keyword field \
             names the field that receives its single keywords.",
        );
        let Some(draft) = &self.draft else { return };
        let (count, notes) = (draft.fields.len(), draft.field_notes());
        // The fields that can receive single keywords.
        let lists: Vec<(usize, String)> = draft
            .configuration()
            .0
            .iter()
            .enumerate()
            .filter(|(_, field)| field.kind() == TagKind::List && !field.holds_paths() && !field.label.is_empty())
            .map(|(row, field)| (row, field.label.clone()))
            .collect();
        let gaps = 4.0 * ui.spacing().item_spacing.x;
        let (box_and_button, flat) = (80.0 + 30.0, 190.0);
        let room = (ui.available_width() - gaps - box_and_button - flat).max(260.0);
        let (label, tags) = (room * 0.32, room * 0.68);
        titles(ui, &[("Label", label), ("Tags", tags), ("Flat list field", flat)]);
        let mut removed = None;
        for (row, note) in (0..count).zip(&notes) {
            ui.horizontal(|ui| {
                self.field_label(ui, row, label);
                let generation = self.generation;
                let Some(field) = self.draft.as_mut().and_then(|draft| draft.fields.get_mut(row)) else {
                    return;
                };
                let place = ("Tags of field", row);
                let mut changed = entry(ui, generation, place, &mut field.tags, "Group:Tag, Group:Tag", tags).changed();
                changed |= flat_field(ui, row, field, &lists, flat);
                let large = ui
                    .checkbox(&mut field.large, "large")
                    .on_hover_text("A large entry box, where the field has one.");
                changed |= large
                    .accessible_name(format!("Large entry box for field {}", row + 1))
                    .changed();
                if changed {
                    self.say("", false);
                }
                let name = format!("Remove field {}", row + 1);
                let remove = theme::icon_button(ui, Icon::Close, &name, true);
                take_focus(&remove, &mut self.focus, "Remove", row);
                if remove.clicked() {
                    removed = Some(row);
                }
            });
            row_problem(ui, note);
        }
        ui.add_space(8.0);
        let mut add = false;
        let mut reset = false;
        ui.horizontal(|ui| {
            add = theme::button(ui, "Add a field", true).clicked();
            reset = theme::button(ui, "Use the fields of a new installation", true).clicked();
        });
        let Some(draft) = &mut self.draft else { return };
        if let Some(row) = removed {
            draft.fields.remove(row);
            self.focus = next_focus("Remove", row, draft.fields.len());
        } else if add {
            draft.fields.push(FieldDraft::default());
            self.focus = Some(("Label of field", count));
        } else if reset {
            draft.fields = Draft::new(&default_fields(), &Settings::default()).fields;
        } else {
            return;
        }
        self.rows_changed();
        self.say("", false);
    }

    /// The label of a field. Where another field names it as its flat field, that name follows.
    fn field_label(&mut self, ui: &mut Ui, row: usize, width: f32) {
        let Some(draft) = &mut self.draft else { return };
        let before = draft.fields[row].label.clone();
        let text = &mut draft.fields[row].label;
        let place = ("Label of field", row);
        let response = entry(ui, self.generation, place, text, "Label", width);
        take_focus(&response, &mut self.focus, "Label of field", row);
        if response.changed() {
            if self.renaming.as_ref().is_none_or(|renaming| renaming.row != row) {
                let followers = followers(&draft.fields, row, &before);
                self.renaming = Some(Renaming { row, followers });
            }
            let now = draft.fields[row].label.clone();
            for follower in self.renaming.iter().flat_map(|renaming| &renaming.followers) {
                if let Some(field) = draft.fields.get_mut(*follower) {
                    field.flat.clone_from(&now);
                }
            }
            self.say("", false);
        }
        if response.lost_focus() {
            self.renaming = None;
        }
    }

    fn lists(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        about(
            ui,
            "Keyword list files are text files with one keyword per line. A keyword under another is indented by one \
             space or tab. The files are read where they are and never changed. A file that is not ticked stays in \
             this list and is not read.",
        );
        let Some(draft) = &mut self.draft else { return };
        let mut removed = None;
        let mut changed = false;
        if draft.files.is_empty() {
            ui.label(RichText::new("There is no keyword list yet.").color(c.quiet));
        }
        for (row, file) in draft.files.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let tick = ui.checkbox(&mut file.active, file_name(&file.path));
                changed |= tick.accessible_name(format!("Use {}", file.path)).changed();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let name = format!("Remove keyword list {}", row + 1);
                    let remove = theme::icon_button(ui, Icon::Close, &name, true);
                    take_focus(&remove, &mut self.focus, "Remove", row);
                    if remove.clicked() {
                        removed = Some(row);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let path = RichText::new(&file.path).color(c.quiet);
                        theme::elided(ui, path).on_hover_text(file.path.as_str());
                    });
                });
            });
            row_problem(ui, self.problems.get(&file.path).map_or("", String::as_str));
        }
        if let Some(row) = removed {
            draft.files.remove(row);
            self.focus = next_focus("Remove", row, draft.files.len());
            changed = true;
        }
        ui.add_space(4.0);
        if theme::button(ui, "Add a keyword list file…", true).clicked() {
            acts.push(Act::AddList);
        }
        ui.add_space(14.0);
        ui.label(theme::strong("The keyword panel starts with", SMALL).color(c.quiet));
        let options = &mut draft.chooser;
        changed |= ui
            .checkbox(&mut options.categories, "Include Parent [Categories]")
            .changed();
        changed |= ui.checkbox(&mut options.parents, "Include Parent Keywords").changed();
        changed |= ui.checkbox(&mut options.synonyms, "Include {Synonyms}").changed();
        ui.add_space(14.0);
        ui.label(theme::strong("While a keyword is typed", SMALL).color(c.quiet));
        changed |= ui.checkbox(&mut draft.use_suggestions, "Use Suggestions").changed();
        let (file, problem) = &self.suggestions;
        let text = format!(
            "The keywords that were used before are listed under the entry. They are kept in {file}, one per line. \
             You can edit this file with a text editor. FastTagger only adds lines to it."
        );
        ui.add(egui::Label::new(RichText::new(text).color(c.quiet)).wrap());
        row_problem(ui, problem);
        if changed {
            self.say("", false);
        }
    }

    fn folders(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        about(
            ui,
            "The photos of these folders, and of all folders in them, are in the search index. The page \"Search \
             Metadata\" makes the index and updates it. Nothing is written into the photos or their folders.",
        );
        let Some(draft) = &mut self.draft else { return };
        if draft.repositories.is_empty() {
            ui.label(RichText::new("There is no search folder yet.").color(c.quiet));
        }
        let mut removed = None;
        for (row, folder) in draft.repositories.iter().enumerate() {
            let size = vec2(ui.available_width(), 32.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                let name = format!("Remove search folder {}", row + 1);
                let remove = theme::icon_button(ui, Icon::Close, &name, true);
                take_focus(&remove, &mut self.focus, "Remove", row);
                if remove.clicked() {
                    removed = Some(row);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    theme::elided(ui, folder.as_str()).on_hover_text(folder.as_str());
                });
            });
        }
        ui.add_space(4.0);
        if theme::button(ui, "Add search folders…", true).clicked() {
            acts.push(Act::AddFolder);
        }
        if let Some(row) = removed {
            draft.repositories.remove(row);
            self.focus = next_focus("Remove", row, draft.repositories.len());
            self.say("", false);
        }
    }

    fn abbreviations(&mut self, ui: &mut Ui) {
        about(
            ui,
            "A short word that stands alone in an entry is replaced by its expansion when the entry is staged. An \
             expansion for a keyword field ends with a semicolon.",
        );
        let Some(draft) = &mut self.draft else { return };
        let mut changed = ui.checkbox(&mut draft.use_abbreviations, "Use Abbreviations").changed();
        ui.add_space(6.0);
        let gaps = 2.0 * ui.spacing().item_spacing.x;
        let room = (ui.available_width() - gaps - 30.0).max(260.0);
        let (short, long) = (room * 0.25, room * 0.75);
        let count = draft.abbreviations.len();
        if count > 0 {
            titles(ui, &[("Abbreviation", short), ("Expands to", long)]);
        }
        let mut removed = None;
        for (row, pair) in draft.abbreviations.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let place = ("Abbreviation", row);
                let word = entry(ui, self.generation, place, &mut pair.0, "Abbreviation", short);
                take_focus(&word, &mut self.focus, "Abbreviation", row);
                changed |= word.changed();
                let place = ("Expansion", row);
                changed |= entry(ui, self.generation, place, &mut pair.1, "Expands to", long).changed();
                let name = format!("Remove abbreviation {}", row + 1);
                let remove = theme::icon_button(ui, Icon::Close, &name, true);
                take_focus(&remove, &mut self.focus, "Remove", row);
                if remove.clicked() {
                    removed = Some(row);
                }
            });
        }
        ui.add_space(4.0);
        if theme::button(ui, "Add an abbreviation", true).clicked() {
            draft.abbreviations.push((String::new(), String::new()));
            self.focus = Some(("Abbreviation", count));
            changed = true;
        }
        if let Some(row) = removed {
            draft.abbreviations.remove(row);
            self.focus = next_focus("Remove", row, draft.abbreviations.len());
            self.rows_changed();
            changed = true;
        }
        if changed {
            self.say("", false);
        }
    }

    /// FPT's "Program Settings / Slideshow".
    fn slideshow(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        about(
            ui,
            "How the slideshow shows the selected photos (Space, or \"Slideshow\" in the menu), and how \"Export \
             Slideshow…\" writes them. The caption is the values of the ticked fields, one line for each field that \
             has a value. A field that was just added can be ticked after \"Save\".",
        );
        let Some(draft) = &mut self.draft else { return };
        let show = &mut draft.slideshow;
        let mut changed = false;
        ui.label(theme::strong("Caption", SMALL).color(c.quiet));
        let mut ticked: Option<Vec<String>> = None;
        for field in &draft.fields {
            let Some(id) = &field.id else { continue };
            let mut on = show.caption_fields.contains(id);
            let label = if field.label.trim().is_empty() {
                id.as_str()
            } else {
                field.label.trim()
            };
            let tick = ui.checkbox(&mut on, label);
            if tick.accessible_name(format!("Caption from {label}")).changed() {
                let mut now: Vec<String> = show.caption_fields.clone();
                now.retain(|other| other != id);
                if on {
                    now.push(id.clone());
                }
                ticked = Some(now);
            }
        }
        if let Some(now) = ticked {
            // In the order of the fields.
            show.caption_fields = draft
                .fields
                .iter()
                .filter_map(|field| field.id.clone())
                .filter(|id| now.contains(id))
                .collect();
            changed = true;
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Where");
            for (place, name) in [
                (CaptionPlace::Below, "Below"),
                (CaptionPlace::Above, "Above"),
                (CaptionPlace::Left, "Left"),
                (CaptionPlace::Right, "Right"),
            ] {
                changed |= ui.radio_value(&mut show.caption_place, place, name).changed();
            }
        });
        changed |= ui
            .checkbox(&mut show.overlay, "Over the photo, on a dark band")
            .changed();
        let (least, most) = CAPTION_SHARE;
        changed |= number_row(
            ui,
            "Size of the caption, in % of the screen",
            &mut show.caption_share,
            least..=most,
        );
        let (least, most) = CAPTION_FONT;
        changed |= number_row(ui, "Size of the letters, in points", &mut show.font_size, least..=most);
        ui.add_space(12.0);
        ui.label(theme::strong("Playing", SMALL).color(c.quiet));
        let (least, most) = SLIDE_SECONDS;
        changed |= number_row(ui, "Seconds for each photo", &mut show.seconds, least..=most);
        changed |= ui
            .checkbox(
                &mut show.auto_start,
                "Plays from the start (else it waits on the first photo)",
            )
            .changed();
        changed |= ui
            .checkbox(&mut show.controls, "Buttons at the bottom of the slideshow")
            .changed();
        ui.add_space(6.0);
        let keys = "Keys in the slideshow: Right and Left go to the next and the previous photo. Up plays, Down waits, \
                    and Space does the other. The keys + and - zoom. Ctrl-F opens the Fast Tagger on the photo. Esc \
                    ends the slideshow.";
        ui.add(egui::Label::new(RichText::new(crate::keys::text(keys)).color(c.quiet)).wrap());
        if changed {
            self.say("", false);
        }
    }

    /// What a write keeps of the photos that it replaces (SPEC.md §8.8).
    fn writing(&mut self, ui: &mut Ui) {
        about(
            ui,
            "Before a write replaces a photo, FastTagger makes a copy of the photo and checks it. FastTagger \
             reads each new photo again and checks it before the replace. When the write is complete, \
             FastTagger removes the copy. A write that is not complete always keeps its copy. Tick the box to \
             keep each copy after a complete write, for example to check the writes. Then the copies are under \
             Retained Originals, and \"Restore last write\" and \"Restore batch\" use them. Copies that are kept \
             stay until you remove them in Retained Originals.",
        );
        let Some(draft) = &mut self.draft else { return };
        if ui.checkbox(&mut draft.keep_originals, KEEP_ORIGINALS).changed() {
            self.say("", false);
        }
    }
}

/// The box of the setting that keeps the copies of the originals.
pub const KEEP_ORIGINALS: &str = "Keep a copy of each original after a write";

/// A number with its label, from `range`.
fn number_row<T: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
) -> bool {
    ui.horizontal(|ui| {
        let drag = egui::DragValue::new(value).range(range).speed(0.2);
        let changed = ui.add(drag).accessible_name(label).changed();
        ui.label(label);
        changed
    })
    .inner
}

/// The fields that name the field of this row as their flat field, by the label that it had.
fn followers(fields: &[FieldDraft], row: usize, label: &str) -> Vec<usize> {
    let same = |other: &str| other.trim().to_lowercase() == label.trim().to_lowercase();
    let another = fields
        .iter()
        .enumerate()
        .any(|(at, field)| at != row && same(&field.label));
    if label.trim().is_empty() || another {
        return Vec::new();
    }
    let names_it = |(_, field): &(usize, &FieldDraft)| same(&field.flat);
    fields.iter().enumerate().filter(names_it).map(|(at, _)| at).collect()
}

/// The field that receives the single keywords, chosen from those that can. Whether it was changed.
fn flat_field(ui: &mut Ui, row: usize, field: &mut FieldDraft, lists: &[(usize, String)], width: f32) -> bool {
    let before = field.flat.clone();
    let shown = if before.is_empty() { "none" } else { before.as_str() };
    let combo = egui::ComboBox::from_id_salt(("flat field", row))
        .width(width)
        .truncate()
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut field.flat, String::new(), "none");
            for (_, label) in lists.iter().filter(|(at, _)| *at != row) {
                ui.selectable_value(&mut field.flat, label.clone(), label.as_str());
            }
        });
    combo
        .response
        .accessible_name(format!("Flat list field of field {}", row + 1));
    field.flat != before
}
