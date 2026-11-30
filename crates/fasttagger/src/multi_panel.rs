//! The MultiTagger (FPT's matrix of boxes, with its lists edited in place; SPEC.md §3.2): one
//! column for each list, beside the photos, in the place of the keyword panel. A click on a box stages
//! at once for the selected photos; only fields that hold keywords are ticked, the boxes of the others
//! show what the photos hold. The lists are edited here too. They are a working copy: their file is
//! written by "Save Lists" only. What a box shows and what a tick stages is decided in
//! [`fasttagger_core::multitag`].

use crate::app::{About, App, Arrived, FileRequest, Page};
use crate::grid::Move;
use crate::text::{file_name, photos};
use crate::theme::{self, BODY, Icon, SMALL, TITLE, colors};
use crate::view::for_photos;
use crate::worker::Cmd;
use eframe::egui::accesskit::Toggled;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align, EventFilter, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Panel, Rect, Role,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};
use fasttagger_core::engine::{SelectionField, SelectionView, StageReport};
use fasttagger_core::keywords::Tick;
use fasttagger_core::model::EditAction;
use fasttagger_core::multitag::{Cell, Column, Lists, cells, list_value, project, toggle};
use std::collections::HashMap;
use std::path::PathBuf;

const ROW: f32 = 27.0;
/// The name of a list with its tag, and the entry box below it.
const HEADER: f32 = 42.0;
const ENTRY: f32 = 36.0;
/// The width of a column, at least.
const COLUMN: f32 = 156.0;
/// How many lines of a file that are no lists are named.
const PROBLEMS: usize = 4;

/// The tag of a list and its name: two lists never have both alike.
type Name = (String, String);

/// The MultiTagger: its lists, and what the selected photos hold. What was changed in the lists stays
/// while it is closed.
#[derive(Default)]
pub(crate) struct MultiTagger {
    open: bool,
    /// The lists as their file holds them. `None` until they were read.
    lists: Option<Lists>,
    /// The lists as the user has them here.
    columns: Vec<Column>,
    /// The lists were asked for, or sent to be saved, and the worker has not answered. They are not
    /// changed meanwhile.
    reading: bool,
    saving: bool,
    /// What the question about changed lists is asked before, and what the save that was sent is for.
    asks: Option<Leave>,
    then: Option<Leave>,
    /// "Read Again" was pressed once while there are changes that it would drop.
    dropping: bool,
    /// The fields of the selected photos, with the ticks that are on their way to be staged. Empty
    /// while the photos are read.
    fields: Vec<SelectionField>,
    /// How many ticks are on their way.
    ticking: usize,
    /// The value in the edit line: its list and its place there. No place: the list itself.
    chosen: Option<(usize, Option<usize>)>,
    edit: String,
    /// What is typed into the entry boxes below the names of the lists.
    typed: HashMap<Name, Typed>,
    /// The entry box of this list takes the keyboard.
    focus_entry: Option<Name>,
    /// The edit line takes the keyboard.
    focus_edit: bool,
    /// The line that makes a list.
    adding: Option<Adding>,
    focus_adding: bool,
    note: String,
    note_problem: bool,
    /// The box that the keyboard is on: its list and its row.
    cursor: Option<(usize, usize)>,
    /// What is to be brought into view: a list, and a row of it.
    reveal: Option<(usize, Option<usize>)>,
    /// How far the matrix was scrolled to the right when it was drawn last.
    scrolled: f32,
    /// The boxes, until something changes them.
    matrix: Option<Matrix>,
    /// Counts the texts that are put into entry boxes: each has a box of its own, so that Undo does
    /// not bring back what was there before.
    count: u64,
}

/// What is left when nothing is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leave {
    Panel,
    Window,
}

#[derive(Default)]
struct Typed {
    text: String,
    entry_box: u64,
}

#[derive(Default, Clone)]
struct Adding {
    /// The tag that was chosen. `None`: the first one.
    tag: Option<String>,
    name: String,
}

struct Matrix {
    cells: Vec<Vec<Cell>>,
    /// Why nothing can be ticked in a list, and whether that is a problem.
    notes: Vec<Option<(String, bool)>>,
    /// Save Lists would write something.
    can_save: bool,
}

/// What the MultiTagger shows, for the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiTaggerView {
    /// The boxes: list, value, tick, and whether the value is in the list.
    pub boxes: Vec<(usize, String, Tick, bool)>,
    pub note: String,
    /// Why nothing can be ticked in lists.
    pub list_notes: Vec<String>,
    /// What in the file is no list.
    pub problems: Vec<String>,
    /// The lists can be changed.
    pub editable: bool,
    pub can_save: bool,
    /// The value in the edit line.
    pub chosen: Option<String>,
    /// The question about changed lists is asked.
    pub asks: bool,
    /// What the photos hold is known, and no tick is on its way.
    pub settled: bool,
}

/// What the user did in the panel, once it is drawn.
enum Act {
    Tick(usize, String),
    Cursor(usize, usize),
    Choose(usize, Option<usize>),
    Typed(usize, String),
    AddValue(usize),
    Sort(usize),
    Reveal(usize),
    Edit(String),
    Rename,
    Remove,
    Shift(isize),
    DeleteList,
    Adding(Option<Adding>),
    AddList,
    Step(Option<Move>),
    Open,
    ReadAgain,
    Save,
    Done,
}

fn name_of(column: &Column) -> Name {
    (column.tag.to_ascii_uppercase(), column.category.clone())
}

/// Ticks for this field are staged from here: it holds keywords and can be edited.
fn is_ticked_for(field: &SelectionField) -> bool {
    field.keywords && field.read_only.is_none()
}

/// None of the photos can be edited.
fn all_read_only(view: &SelectionView) -> bool {
    view.read_only.len() >= view.count
}

impl MultiTagger {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The question about changed lists is asked.
    pub(crate) fn is_asking(&self) -> bool {
        self.asks.is_some()
    }

    /// The lists here are not those of the file.
    pub(crate) fn is_changed(&self) -> bool {
        self.lists.as_ref().is_some_and(|lists| lists.columns != self.columns)
    }

    /// The lists can be changed: nothing in their file would be lost, and they are not on their way.
    fn editable(&self) -> bool {
        !self.saving && !self.reading && self.lists.as_ref().is_some_and(|lists| lists.problems.is_empty())
    }

    /// The lists with the values that only the selected photos hold, which Save Lists adds (FPT
    /// does): those that a line of the file can hold.
    fn to_save(&self) -> Vec<Column> {
        let mut columns = self.columns.clone();
        for (column, cells) in columns.iter_mut().zip(cells(&self.columns, &self.fields)) {
            let fits = cells.into_iter().filter(|cell| !cell.listed);
            let fits = fits.filter(|cell| list_value(&cell.text).is_ok_and(|value| value == cell.text));
            column.values.extend(fits.map(|cell| cell.text));
        }
        columns
    }

    /// Closes the edit line or the line that makes a list, if one is open.
    pub(crate) fn close_line(&mut self) -> bool {
        let open = self.adding.is_some() || self.chosen.is_some();
        self.adding = None;
        self.chosen = None;
        open
    }

    fn say(&mut self, note: impl Into<String>, problem: bool) {
        self.note = note.into();
        self.note_problem = problem;
    }

    /// The boxes are made again when they are drawn next.
    fn changed(&mut self) {
        self.matrix = None;
    }

    /// The photos are not read yet.
    pub(crate) fn unread(&mut self) {
        self.fields.clear();
        self.changed();
    }

    /// The lists as they are in their file take the place of those here.
    fn take(&mut self, lists: Lists) {
        self.columns.clone_from(&lists.columns);
        self.lists = Some(lists);
        self.chosen = None;
        self.dropping = false;
        self.changed();
    }

    fn column_note(&self, column: &Column) -> Option<(String, bool)> {
        let name = &column.category;
        match column.field(&self.fields) {
            None if self.fields.is_empty() => None,
            None => Some((
                format!("{name}: no field of the settings has the tag {}.", column.tag),
                true,
            )),
            Some(field) => match &field.read_only {
                Some(refusal) => Some((format!("{name}: {}", refusal.message), true)),
                None if !field.keywords => {
                    let note = format!("{name}: only keywords are edited; {} is shown.", field.label);
                    Some((note, false))
                }
                None => None,
            },
        }
    }

    /// The boxes as they are now.
    fn matrix(&mut self, editable_photos: bool) -> &Matrix {
        if self.matrix.is_none() {
            let mut boxes = cells(&self.columns, &self.fields);
            for (column, cells) in self.columns.iter().zip(&mut boxes) {
                let ticks = editable_photos && column.field(&self.fields).is_some_and(is_ticked_for);
                cells.iter_mut().for_each(|cell| cell.enabled &= ticks);
            }
            let notes = self.columns.iter().map(|column| self.column_note(column)).collect();
            let can_save = self.editable() && (self.is_changed() || self.to_save() != self.columns);
            self.matrix = Some(Matrix {
                cells: boxes,
                notes,
                can_save,
            });
        }
        self.matrix.get_or_insert_with(|| Matrix {
            cells: Vec::new(),
            notes: Vec::new(),
            can_save: false,
        })
    }

    /// The value or the list in the edit line, its list, and whether it is the list itself.
    fn chosen_text(&self) -> Option<(&str, &Column, bool)> {
        let (at, place) = self.chosen?;
        let column = self.columns.get(at)?;
        let text = match place {
            None => &column.category,
            Some(place) => column.values.get(place)?,
        };
        Some((text, column, place.is_none()))
    }

    /// The fields that a list can be made for: label and tag.
    fn list_fields(&self) -> Vec<(String, String)> {
        let fields = self.fields.iter().filter(|field| is_ticked_for(field));
        fields
            .filter_map(|field| Some((field.label.clone(), field.tags.first()?.trim().to_uppercase())))
            .collect()
    }

    fn problems(&self) -> Vec<String> {
        let problems = self.lists.as_ref().map_or(&[][..], |lists| &lists.problems);
        let mut said: Vec<String> = problems
            .iter()
            .take(PROBLEMS)
            .map(|found| format!("Line {}: “{}”: {}", found.line, found.keyword, found.cause))
            .collect();
        if problems.len() > PROBLEMS {
            said.push(format!("and {} more", problems.len() - PROBLEMS));
        }
        said
    }

    // ---------------------------------------------------------------------------------------------
    // Editing the lists. Their file and the photos stay as they are.

    /// The text goes to the edit line.
    fn put_edit(&mut self) {
        self.edit = self
            .chosen_text()
            .map(|(text, ..)| text.to_string())
            .unwrap_or_default();
        self.count += 1;
    }

    fn choose(&mut self, column: usize, place: Option<usize>) {
        self.chosen = Some((column, place));
        self.adding = None;
        self.put_edit();
        self.focus_edit = true;
        self.note.clear();
    }

    fn add_value(&mut self, at: usize) -> Result<(), String> {
        let name = self.columns.get(at).map(name_of).ok_or("There is no such list.")?;
        self.focus_entry = Some(name.clone());
        let typed = self.typed.entry(name).or_default();
        let value = list_value(&typed.text)?;
        let list = &mut self.columns[at];
        if list.values.contains(&value) {
            return Err(format!("“{value}” is in the list already."));
        }
        list.values.push(value);
        self.count += 1;
        *typed = Typed {
            text: String::new(),
            entry_box: self.count,
        };
        self.reveal = Some((at, Some(self.columns[at].values.len())));
        Ok(())
    }

    /// Renames the chosen value or list.
    fn rename(&mut self) -> Result<(), String> {
        let Some((at, place)) = self.chosen.filter(|_| self.chosen_text().is_some()) else {
            return Ok(());
        };
        self.focus_edit = true;
        let value = list_value(&self.edit)?;
        let list = &self.columns[at];
        match place {
            Some(place) => {
                let same = |(other, held): (usize, &String)| other != place && *held == value;
                if list.values.iter().enumerate().any(same) {
                    return Err(format!("“{value}” is in the list already."));
                }
                self.columns[at].values[place] = value;
            }
            None => {
                let renamed = Column {
                    category: value,
                    ..list.clone()
                };
                let (from, to) = (name_of(list), name_of(&renamed));
                let same = |(other, column): (usize, &Column)| other != at && name_of(column) == to;
                if self.columns.iter().enumerate().any(same) {
                    return Err(format!(
                        "There is a list “{}” for this field already.",
                        renamed.category
                    ));
                }
                if let Some(typed) = self.typed.remove(&from) {
                    self.typed.insert(to, typed);
                }
                self.columns[at] = renamed;
            }
        }
        self.focus_edit = false;
        self.chosen = None;
        Ok(())
    }

    /// Takes the chosen value out of its list.
    fn remove(&mut self) {
        if let Some((at, Some(place))) = self.chosen.take()
            && let Some(list) = self.columns.get_mut(at)
            && place < list.values.len()
        {
            list.values.remove(place);
        }
    }

    /// Moves the chosen value to the list before or after, or the chosen list to that place. It stays
    /// chosen there.
    fn shift(&mut self, by: isize) -> Result<(), String> {
        let Some((at, place)) = self.chosen.filter(|_| self.chosen_text().is_some()) else {
            return Ok(());
        };
        let to = at.checked_add_signed(by).filter(|to| *to < self.columns.len());
        let to = to.ok_or("There is no list on that side.")?;
        match place {
            None => {
                self.columns.swap(at, to);
                self.chosen = Some((to, None));
                self.reveal = Some((to, None));
            }
            Some(place) => {
                let value = &self.columns[at].values[place];
                if self.columns[to].values.contains(value) {
                    return Err(format!("“{value}” is in that list already."));
                }
                let value = self.columns[at].values.remove(place);
                self.columns[to].values.push(value);
                let place = self.columns[to].values.len() - 1;
                self.chosen = Some((to, Some(place)));
                self.reveal = Some((to, Some(place + 1)));
            }
        }
        Ok(())
    }

    /// FPT: a click on the header of a list sorts it.
    fn sort(&mut self, at: usize) {
        if let Some(list) = self.columns.get_mut(at) {
            list.values
                .sort_by_cached_key(|value| (value.to_lowercase(), value.clone()));
            self.chosen = None;
        }
    }

    /// A new list. Without a name it gets the name of its tag, as in FPT.
    fn add_list(&mut self) -> Result<(), String> {
        let Some(adding) = &self.adding else { return Ok(()) };
        let fields = self.list_fields();
        let chosen = match &adding.tag {
            Some(tag) => fields.iter().find(|(_, known)| known == tag),
            None => fields.first(),
        };
        let (_, tag) = chosen.ok_or("Choose the field of the list.")?;
        let column = Column {
            tag: tag.clone(),
            category: if adding.name.trim().is_empty() {
                tag.clone()
            } else {
                list_value(&adding.name)?
            },
            values: Vec::new(),
        };
        if self.columns.iter().any(|other| name_of(other) == name_of(&column)) {
            return Err(format!("There is a list “{}” for this field already.", column.category));
        }
        self.focus_entry = Some(name_of(&column));
        self.reveal = Some((self.columns.len(), None));
        self.columns.push(column);
        self.adding = None;
        Ok(())
    }

    fn delete_list(&mut self) {
        if let Some((at, _)) = self.chosen.take().filter(|(at, _)| *at < self.columns.len()) {
            let gone = self.columns.remove(at);
            self.typed.remove(&name_of(&gone));
            self.cursor = None;
        }
    }
}

impl App {
    /// What the MultiTagger shows, while it is open.
    pub fn multi_tagger(&self) -> Option<MultiTaggerView> {
        let multi = Some(&self.multi).filter(|multi| multi.open)?;
        let matrix = multi.matrix.as_ref()?;
        let boxes = matrix.cells.iter().enumerate().flat_map(|(at, cells)| {
            let of_list = move |cell: &Cell| (at, cell.text.clone(), cell.tick, cell.listed);
            cells.iter().map(of_list)
        });
        Some(MultiTaggerView {
            boxes: boxes.collect(),
            note: multi.note.clone(),
            list_notes: matrix.notes.iter().flatten().map(|(note, _)| note.clone()).collect(),
            problems: multi.problems(),
            editable: multi.editable(),
            can_save: matrix.can_save,
            chosen: multi.chosen_text().map(|(text, ..)| text.to_string()),
            asks: multi.is_asking(),
            settled: !multi.fields.is_empty() && multi.ticking == 0,
        })
    }

    /// The MultiTagger is on screen.
    fn is_multi_shown(&self) -> bool {
        self.multi.open && self.page == Page::Browse && self.viewing.is_none()
    }

    /// Says something about the lists or a tick, where the user sees it.
    fn say_multi(&mut self, about: About, note: String, problem: bool) {
        if problem && !self.is_multi_shown() {
            self.notice(about, note.clone(), true);
        }
        self.multi.say(note, problem);
    }

    // ---------------------------------------------------------------------------------------------
    // Opening and closing

    /// Opens the MultiTagger beside the photos. What is ticked or typed elsewhere is staged first.
    pub fn open_multi_tagger(&mut self) {
        if self.page != Page::Browse {
            self.open_page(Page::Browse);
        } else if !self.stage_edits() {
            return;
        }
        if self.page != Page::Browse {
            return;
        }
        self.multi.open = true;
        self.multi.note.clear();
        // What was changed and not saved stays as it is.
        if !self.multi.is_changed() && !self.multi.saving {
            self.read_multi_lists(None);
        }
        self.refresh_view();
        self.multi_refresh();
        self.focus_photos = true;
    }

    /// Closes the MultiTagger. Lists that were changed stay as they are here.
    pub(crate) fn close_multi_tagger(&mut self) {
        self.multi.open = false;
        self.multi.close_line();
        if self.multi.ticking > 0 {
            // The keyword panel ticks nothing over what its photos held before the last tick.
            self.show(self.shown.clone());
        }
        self.multi.unread();
        self.focus_photos = true;
    }

    /// Whether this can be left now. Lists that were changed are asked about first, as in FPT; those
    /// that are being saved are waited for.
    fn may_leave_lists(&mut self, leave: Leave) -> bool {
        if self.multi.saving {
            self.multi.then = Some(leave);
        } else if self.multi.is_changed() {
            self.multi.asks = Some(leave);
        } else {
            return true;
        }
        false
    }

    /// The window may be closed. If not, the question is asked.
    pub(crate) fn may_lists_go(&mut self) -> bool {
        self.may_leave_lists(Leave::Window)
    }

    fn leave_lists(&mut self, leave: Leave) {
        match leave {
            Leave::Panel => self.close_multi_tagger(),
            Leave::Window => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// The answer to the question. `None`: back to the lists.
    fn answer_lists(&mut self, save: Option<bool>) {
        let Some(leave) = self.multi.asks.take() else { return };
        match save {
            None => {}
            Some(true) => {
                self.multi.then = Some(leave);
                self.save_multi_lists();
            }
            Some(false) => {
                // The lists are as their file holds them when the MultiTagger opens again.
                if let Some(lists) = self.multi.lists.take() {
                    self.multi.take(lists);
                }
                self.multi.typed.clear();
                self.leave_lists(leave);
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // What the photos hold, and ticks

    /// The photos have been read: the boxes show what they hold. While ticks are on their way, the
    /// boxes show them already; the reading after their answer has them.
    pub(crate) fn multi_refresh(&mut self) {
        if !self.multi.open || self.multi.ticking > 0 || self.is_staging() {
            return;
        }
        let fields = self.view.as_ref().map(|view| view.fields.clone());
        self.multi.fields = fields.unwrap_or_default();
        self.multi.changed();
    }

    fn multi_matrix(&mut self) -> &Matrix {
        let editable = self.view.as_ref().is_some_and(|view| !all_read_only(view));
        self.multi.matrix(editable)
    }

    /// A click on a box: the value is staged for the selected photos.
    pub fn tick_box(&mut self, column: usize, value: &str) {
        let cells = self.multi_matrix().cells.get(column);
        let cell = cells.and_then(|cells| cells.iter().find(|cell| cell.text == value));
        if !cell.is_some_and(|cell| cell.enabled) || self.shown.is_empty() {
            return;
        }
        let action = toggle(&self.multi.columns, column, value, &self.multi.fields);
        let field = self.multi.columns[column].field(&self.multi.fields);
        let (Some(action), Some(field_id)) = (action, field.map(|field| field.field_id.clone())) else {
            return;
        };
        let cmd = Cmd::StageTick {
            photos: self.shown.clone(),
            field_id: field_id.clone(),
            action: action.clone(),
        };
        if let Err(why) = self.try_send(cmd) {
            return self.multi.say(format!("Not staged: {why}"), true);
        }
        let multi = &mut self.multi;
        multi.ticking += 1;
        multi.note.clear();
        // A value that only the photos held is in the list from now on when it is ticked.
        let list = &multi.columns[column];
        let listed = list.category == value || list.values.iter().any(|other| other == value);
        let fits = list_value(value).is_ok_and(|fits| fits == value);
        if !listed && fits && multi.editable() && matches!(action, EditAction::Append(_)) {
            multi.columns[column].values.push(value.to_string());
        }
        if let Some(field) = multi.fields.iter_mut().find(|field| field.field_id == field_id) {
            project(field, &action);
        }
        multi.changed();
    }

    /// A tick was staged, or it was not: then the boxes show again what the photos hold.
    pub(crate) fn multi_ticked(&mut self, result: fasttagger_core::Result<StageReport>) {
        let refused = match &result {
            Err(e) => Some(format!("Not staged: {}", e.message)),
            Ok(report) => match report.not_staged.as_slice() {
                [] => None,
                [(path, why)] => Some(format!("Not staged for {}: {}", file_name(path), why.message())),
                [(path, why), ..] => Some(format!(
                    "Not staged for {}. {}: {}",
                    photos(report.not_staged.len()),
                    file_name(path),
                    why.message()
                )),
            },
        };
        if result.map_or(true, |report| report.staged.is_empty()) && refused.is_some() {
            // What the boxes show is not so. Until the photos have been read, they show nothing.
            self.multi.unread();
        }
        if let Some(why) = refused {
            self.say_multi(About::Staging, why, true);
        }
        self.multi.ticking = self.multi.ticking.saturating_sub(1);
        if self.multi.ticking == 0 {
            self.refresh_view();
        }
    }

    // ---------------------------------------------------------------------------------------------
    // The lists and their file

    /// Reads the lists, from another file or from the one in use. They take the place of those here.
    fn read_multi_lists(&mut self, file: Option<PathBuf>) {
        match self.try_send(Cmd::OpenLists { file }) {
            Ok(()) => {
                self.multi.reading = true;
                self.multi.say("Reading the lists…", false);
            }
            Err(why) => self.multi.say(why, true),
        }
        self.multi.changed();
    }

    pub(crate) fn multi_lists_arrived(&mut self, result: fasttagger_core::Result<Lists>) {
        self.multi.reading = false;
        match result {
            Ok(lists) => {
                let note = if lists.problems.is_empty() {
                    String::new()
                } else {
                    format!(
                        "The lists can be ticked and not changed: {} holds lines that saving would lose.",
                        lists.path.display()
                    )
                };
                let problem = !note.is_empty();
                self.multi.take(lists);
                self.say_multi(About::Lists, note, problem);
            }
            // The lists that are here stay.
            Err(e) => self.say_multi(About::Lists, e.message, true),
        }
        self.multi.changed();
    }

    /// Asks for another file of lists.
    fn ask_multi_lists(&mut self) {
        if self.multi.is_changed() || self.multi.saving {
            let note = "The lists here were changed. Save them first, or read them again.";
            return self.multi.say(note, true);
        }
        let post = self.post.clone();
        (self.pick_file)(
            FileRequest::MultiLists,
            Box::new(move |choice| {
                if let Some(file) = choice {
                    post.send(Arrived::MultiLists(file));
                }
            }),
        );
    }

    /// The dialog answered. The lists may have been changed meanwhile.
    pub(crate) fn multi_lists_chosen(&mut self, file: PathBuf) {
        if self.multi.is_changed() || self.multi.saving {
            let note = "The file was not opened: the lists here were changed in the meantime.".to_string();
            return self.say_multi(About::Lists, note, true);
        }
        self.read_multi_lists(Some(file));
    }

    /// Reads the file again. Changes are dropped only when it is pressed twice.
    fn read_multi_lists_again(&mut self) {
        let multi = &mut self.multi;
        if multi.is_changed() && !multi.dropping {
            multi.dropping = true;
            let note = "The lists here were changed and not saved. Press “Read Again” once more to drop the changes.";
            return multi.say(note, true);
        }
        self.read_multi_lists(None);
        if self.multi.reading
            && let Some(lists) = self.multi.lists.take()
        {
            self.multi.take(lists);
        }
    }

    /// Save Lists: the one action that writes the list file.
    fn save_multi_lists(&mut self) {
        let columns = self.multi.to_save();
        let Some(lists) = self.multi.lists.as_ref().filter(|_| self.multi.editable()) else {
            self.multi.then = None;
            return;
        };
        let cmd = Cmd::SaveLists {
            path: lists.path.clone(),
            based_on: lists.sha256.clone(),
            columns,
        };
        match self.try_send(cmd) {
            Ok(()) => {
                self.multi.saving = true;
                self.multi.chosen = None;
                self.multi.adding = None;
                self.multi.say("Saving the lists…", false);
            }
            Err(why) => {
                self.multi.then = None;
                self.say_multi(About::Lists, format!("The lists were not saved: {why}"), true);
            }
        }
        self.multi.changed();
    }

    pub(crate) fn multi_saved(&mut self, result: fasttagger_core::Result<Lists>) {
        self.multi.saving = false;
        let then = self.multi.then.take();
        match result {
            Ok(lists) => {
                let note = format!("The lists were saved in {}.", lists.path.display());
                self.multi.take(lists);
                self.say_multi(About::Lists, note, false);
                if let Some(leave) = then {
                    self.leave_lists(leave);
                }
            }
            // What was changed here stays, to be saved again.
            Err(e) => {
                let note = format!("The lists were not saved: {}", e.message);
                self.say_multi(About::Lists, note, true);
            }
        }
        self.multi.changed();
    }

    /// Changes the lists in the window; their file stays as it is. A reason why not is shown.
    fn edit_lists(&mut self, change: impl FnOnce(&mut MultiTagger) -> Result<(), String>) {
        if !self.multi.editable() {
            return;
        }
        self.multi.dropping = false;
        match change(&mut self.multi) {
            Ok(()) => self.multi.say("", false),
            Err(why) => self.multi.say(why, true),
        }
        self.multi.changed();
    }

    fn multi_act(&mut self, act: Act) {
        match act {
            Act::Tick(column, value) => self.tick_box(column, &value),
            Act::Cursor(column, row) => self.multi.cursor = Some((column, row)),
            Act::Choose(column, place) => self.multi.choose(column, place),
            Act::Typed(column, text) => {
                if let Some(column) = self.multi.columns.get(column) {
                    self.multi.typed.entry(name_of(column)).or_default().text = text;
                }
            }
            Act::AddValue(column) => self.edit_lists(|multi| multi.add_value(column)),
            Act::Sort(column) => self.edit_lists(|multi| {
                multi.sort(column);
                Ok(())
            }),
            Act::Reveal(column) => self.multi.reveal = Some((column, None)),
            Act::Edit(text) => self.multi.edit = text,
            Act::Rename => self.edit_lists(MultiTagger::rename),
            Act::Remove => self.edit_lists(|multi| {
                multi.remove();
                Ok(())
            }),
            Act::Shift(by) => self.edit_lists(|multi| multi.shift(by)),
            Act::DeleteList => self.edit_lists(|multi| {
                multi.delete_list();
                Ok(())
            }),
            Act::Adding(adding) => {
                self.multi.focus_adding = adding.is_some() && self.multi.adding.is_none();
                self.multi.adding = adding;
                self.multi.chosen = None;
            }
            Act::AddList => self.edit_lists(MultiTagger::add_list),
            Act::Step(movement) => self.grid_key(movement, false),
            Act::Open => self.ask_multi_lists(),
            Act::ReadAgain => self.read_multi_lists_again(),
            Act::Save => self.save_multi_lists(),
            Act::Done => {
                if self.may_leave_lists(Leave::Panel) {
                    self.close_multi_tagger();
                }
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    /// The MultiTagger at the right of the photos.
    pub(crate) fn multi_panel(&mut self, ui: &mut Ui) {
        let ground = Frame::new().fill(colors(ui).panel);
        Panel::right("multitagger")
            .frame(ground)
            .default_size(580.0)
            .size_range(360.0..=1100.0)
            .show(ui, |ui| self.multi_content(ui));
    }

    fn multi_content(&mut self, ui: &mut Ui) {
        self.multi_matrix();
        let mut acts = Vec::new();
        let sides = Margin::symmetric(14, 0);
        Panel::bottom("multitagger foot")
            .frame(Frame::new().inner_margin(Margin {
                top: 8,
                bottom: 10,
                ..sides
            }))
            .show_separator_line(true)
            .show(ui, |ui| self.multi_foot(ui, &mut acts));
        Frame::new().inner_margin(Margin { top: 10, ..sides }).show(ui, |ui| {
            self.multi_head(ui, &mut acts);
        });
        self.multi_boxes(ui, &mut acts);
        for act in acts {
            self.multi_act(act);
        }
    }

    fn multi_head(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let multi = &self.multi;
        ui.horizontal(|ui| {
            ui.label(theme::strong("MultiTagger", TITLE));
            if self.shown.len() > 1 {
                theme::pill(ui, "+++", c.accent, c.hover)
                    .on_hover_text("A tick is added to what each of the photos holds.");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let there = !self.entries().is_empty();
                let all = theme::button(ui, "Select All", there)
                    .on_hover_text(crate::keys::text("Selects all photos (Ctrl-A)."));
                if all.clicked() {
                    acts.push(Act::Step(None));
                }
                ui.spacing_mut().item_spacing.x = 2.0;
                for (icon, name, movement) in [
                    (Icon::Right, "Select the photo after", Move::Right),
                    (Icon::Left, "Select the photo before", Move::Left),
                ] {
                    if theme::icon_button(ui, icon, name, there).clicked() {
                        acts.push(Act::Step(Some(movement)));
                    }
                }
                let of_lists = |field: &&SelectionField| field.staged_text.is_some() && field.keywords;
                if multi.fields.iter().any(|field| of_lists(&field)) {
                    theme::pill(ui, "staged, not written", c.staged, c.staged_ground);
                }
            });
        });
        let about = match self.shown.as_slice() {
            [] => "No photo is selected.".to_string(),
            shown => for_photos(shown),
        };
        theme::elided(ui, egui::RichText::new(about).color(c.quiet));
        let mut lines = Vec::new();
        if !self.photo_note.is_empty() {
            lines.push((self.photo_note.as_str(), self.view.is_some()));
        }
        // What the folder check found of the photos' folders and is no refusal.
        let folder_notes = self.view.iter().flat_map(|view| &view.folder_notes);
        lines.extend(folder_notes.map(|note| (note.as_str(), false)));
        if !multi.note.is_empty() {
            lines.push((multi.note.as_str(), multi.note_problem));
        }
        let problems = multi.problems();
        lines.extend(problems.iter().map(|problem| (problem.as_str(), true)));
        let notes = multi.matrix.iter().flat_map(|matrix| matrix.notes.iter().flatten());
        lines.extend(notes.map(|(note, problem)| (note.as_str(), *problem)));
        if lines.is_empty() {
            return;
        }
        ScrollArea::vertical()
            .id_salt("multitagger notes")
            .max_height(112.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (line, problem) in lines {
                    let ink = if problem { c.problem } else { c.quiet };
                    ui.add(egui::Label::new(egui::RichText::new(line).color(ink)).wrap());
                }
            });
    }

    /// The names of the lists with the entry boxes for new values, and the boxes below them.
    fn multi_boxes(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        ui.add_space(6.0);
        let c = colors(ui);
        let area = ui.available_rect_before_wrap();
        if self.multi.columns.is_empty() {
            if self.multi.lists.is_some() {
                Frame::new().inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
                    let text = "There is no list yet. “Add List” makes one for a field of keywords. “Open Lists…” uses \
                                the lists of a file, also FastPhotoTagger's multikeywords.txt.";
                    ui.add(egui::Label::new(egui::RichText::new(text).color(c.quiet)).wrap());
                });
            }
            return;
        }
        const SIDE: f32 = 10.0;
        const BAR: f32 = 10.0;
        let columns = self.multi.columns.len();
        let width = ((area.width() - 2.0 * SIDE - BAR) / columns as f32).max(COLUMN);
        let editable = self.multi.editable();
        let height = if editable { HEADER + ENTRY } else { HEADER };
        let head = Rect::from_min_size(area.min + vec2(SIDE, 0.0), vec2(area.width() - 2.0 * SIDE, height));
        let rows = Rect::from_min_max(pos2(head.left(), head.bottom()), area.max - vec2(SIDE, 0.0));

        let mut names = ui.new_child(UiBuilder::new().id_salt("names of lists").max_rect(head));
        names.set_clip_rect(head.intersect(ui.clip_rect()));
        for at in 0..columns {
            let left = head.left() + at as f32 * width - self.multi.scrolled;
            let place = Rect::from_min_size(pos2(left, head.top()), vec2(width - 6.0, height));
            self.list_name(&mut names, at, place, editable, acts);
        }
        self.multi.focus_entry = None;

        let ground_id = Id::unique("boxes of the lists");
        let ground = ui.interact(rows, ground_id, Sense::click());
        ground.widget_info(|| WidgetInfo::labeled(Role::Grid, true, "Boxes of the lists"));
        let focused = ground.has_focus();
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    ground_id,
                    EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..EventFilter::default()
                    },
                );
            });
            self.box_keys(ui, acts);
        }
        let Some(matrix) = &self.multi.matrix else { return };
        let count = matrix.cells.iter().map(Vec::len).max().unwrap_or(0);
        let reveal = self.multi.reveal.take();
        let mut place = ui.new_child(UiBuilder::new().id_salt("rows of boxes").max_rect(rows));
        let output =
            ScrollArea::both()
                .id_salt("boxes")
                .auto_shrink(false)
                .show_viewport(&mut place, |ui, viewport| {
                    ui.set_width(columns as f32 * width);
                    ui.set_height(count as f32 * ROW + 8.0);
                    let origin = ui.max_rect().min;
                    let rect_of = |at: usize, row: usize| {
                        let corner = origin + vec2(at as f32 * width, row as f32 * ROW);
                        Rect::from_min_size(corner, vec2(width - 6.0, ROW))
                    };
                    if let Some((at, row)) = reveal {
                        let mut rect = rect_of(at, row.unwrap_or(0));
                        if row.is_none() {
                            // The list, at the height that is on screen.
                            rect = rect.translate(vec2(0.0, viewport.top()));
                        }
                        ui.scroll_to_rect_animation(rect, None, egui::style::ScrollAnimation::none());
                    }
                    let first = (viewport.top() / ROW).floor().max(0.0) as usize;
                    let last = ((viewport.bottom() / ROW).ceil().max(0.0) as usize).min(count);
                    for (at, cells) in matrix.cells.iter().enumerate() {
                        let left = at as f32 * width;
                        if left > viewport.right() || left + width < viewport.left() {
                            continue;
                        }
                        for (row, cell) in cells.iter().enumerate().take(last).skip(first) {
                            let chosen = self.multi.chosen == Some((at, row.checked_sub(1)));
                            let drawn = BoxCell {
                                cell,
                                list: &self.multi.columns[at].category,
                                id: ground_id.with((at, row)),
                                place: (at, row),
                                chosen,
                                current: focused && self.multi.cursor == Some((at, row)),
                                editable,
                            };
                            if drawn.show(ui, rect_of(at, row), acts) {
                                ui.memory_mut(|memory| memory.request_focus(ground_id));
                            }
                        }
                    }
                });
        let scrolled = output.state.clamped_offset().x;
        if scrolled != self.multi.scrolled {
            // The names go with their boxes.
            self.multi.scrolled = scrolled;
            ui.ctx().request_repaint();
        }
    }

    /// The name of a list, which sorts it, and the entry box for a new value.
    fn list_name(&self, ui: &mut Ui, at: usize, place: Rect, editable: bool, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let multi = &self.multi;
        let column = &multi.columns[at];
        let key = name_of(column);
        let id = Id::unique("name of a list").with(&key);
        let rect = Rect::from_min_size(place.min, vec2(place.width(), HEADER - 4.0));
        let sense = if editable { Sense::click() } else { Sense::hover() };
        let response = ui.interact(rect, id, sense);
        let name = format!("Sort the list {}", column.category);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, editable, name.as_str()));
        if editable && (response.hovered() || response.has_focus()) {
            ui.painter().rect_filled(rect, 5.0, c.hover);
        }
        if response.has_focus() {
            ui.painter()
                .rect_stroke(rect, 5.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
        }
        let note = multi.matrix.as_ref().and_then(|matrix| matrix.notes.get(at)?.as_ref());
        let icon = if note.is_some() { 18.0 } else { 0.0 };
        let line = |text: &str, font: FontId, ink, top: f32| {
            let mut job = LayoutJob::simple_singleline(text.to_string(), font, ink);
            job.wrap = TextWrapping::truncate_at_width((rect.width() - 12.0 - icon).max(20.0));
            let galley = ui.painter().layout_job(job);
            ui.painter().galley(rect.min + vec2(6.0, top), galley, ink);
        };
        line(&column.category, FontId::new(BODY, theme::medium()), c.text, 2.0);
        line(&column.tag, FontId::new(11.0, FontFamily::Proportional), c.quiet, 21.0);
        let mut about = format!("{} [{}]", column.category, column.tag);
        if let Some((note, problem)) = note {
            let at = Rect::from_center_size(pos2(rect.right() - 12.0, rect.top() + 12.0), vec2(12.0, 12.0));
            let (icon, ink) = if *problem {
                (Icon::Alert, c.problem)
            } else {
                (Icon::Lock, c.quiet)
            };
            theme::paint_icon(ui.painter(), icon, at, ink);
            about = format!("{about}\n{note}");
        }
        if editable {
            about.push_str("\nA click sorts the list.");
        }
        if response.on_hover_text(about).clicked() {
            acts.push(Act::Sort(at));
        }
        if !editable {
            return;
        }
        let typed = multi.typed.get(&key);
        let mut text = typed.map(|typed| typed.text.clone()).unwrap_or_default();
        let entry_box = typed.map_or(0, |typed| typed.entry_box);
        let edit = TextEdit::singleline(&mut text)
            .id(id.with(("new value", entry_box)))
            .hint_text("new value")
            .margin(Margin::symmetric(7, 5))
            .desired_width(place.width() - 14.0);
        let rect = Rect::from_min_size(pos2(place.left(), place.top() + HEADER), vec2(place.width(), 30.0));
        let entry = ui.put(rect, edit);
        let entry = entry.accessible_name(format!("New value in the list {}", column.category));
        if entry.changed() {
            acts.push(Act::Typed(at, text));
        }
        if entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
            acts.push(Act::AddValue(at));
        }
        if multi.focus_entry.as_ref() == Some(&key) {
            entry.request_focus();
        }
        if entry.gained_focus() {
            acts.push(Act::Reveal(at));
        }
    }

    /// The keys of the boxes: arrows, Home and End, Space to tick, F2 and Enter to edit the list.
    fn box_keys(&mut self, ui: &Ui, acts: &mut Vec<Act>) {
        let editable = self.multi.editable();
        let Some(matrix) = &self.multi.matrix else { return };
        let longest = |at: usize| matrix.cells.get(at).map_or(0, Vec::len);
        let columns = matrix.cells.len();
        let (at, row) = self.multi.cursor.unwrap_or_default();
        let at = at.min(columns.saturating_sub(1));
        let row = row.min(longest(at).saturating_sub(1));
        let pressed = |key| ui.input_mut(|input| input.consume_key(Modifiers::NONE, key));
        let moves = [
            (Key::ArrowLeft, (at.saturating_sub(1), row)),
            (Key::ArrowRight, ((at + 1).min(columns.saturating_sub(1)), row)),
            (Key::ArrowUp, (at, row.saturating_sub(1))),
            (Key::ArrowDown, (at, row + 1)),
            (Key::Home, (at, 0)),
            (Key::End, (at, usize::MAX)),
        ];
        let mut to = (at, row);
        for (key, target) in moves {
            if pressed(key) {
                to = target;
            }
        }
        let to = (to.0, to.1.min(longest(to.0).saturating_sub(1)));
        if self.multi.cursor != Some(to) {
            self.multi.cursor = Some(to);
            self.multi.reveal = Some((to.0, Some(to.1)));
        }
        let Some(cell) = matrix.cells.get(to.0).and_then(|cells| cells.get(to.1)) else {
            return;
        };
        if pressed(Key::Space) && cell.enabled {
            acts.push(Act::Tick(to.0, cell.text.clone()));
        }
        let edits = pressed(Key::F2) | pressed(Key::Enter);
        if edits && editable && cell.listed {
            acts.push(Act::Choose(to.0, to.1.checked_sub(1)));
        }
    }

    fn multi_foot(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        if self.multi.editable() {
            self.edit_line(ui, acts);
            self.adding_line(ui, acts);
        }
        let multi = &self.multi;
        let editable = multi.editable();
        let can_save = multi.matrix.as_ref().is_some_and(|matrix| matrix.can_save);
        ui.horizontal_wrapped(|ui| {
            let save = theme::primary(ui, "Save Lists", can_save);
            let save = save.on_hover_text("Only this saves the lists in their file. The earlier file is kept.");
            if save.clicked() {
                acts.push(Act::Save);
            }
            let makes = editable && multi.adding.is_none() && !multi.list_fields().is_empty();
            let add = theme::button(ui, "Add List", makes).on_hover_text("A new list for a field of the photos");
            if add.clicked() {
                acts.push(Act::Adding(Some(Adding::default())));
            }
            let idle = !multi.reading && !multi.saving;
            if theme::button(ui, "Open Lists…", idle)
                .on_hover_text("Uses the lists of another file from now on.")
                .clicked()
            {
                acts.push(Act::Open);
            }
            if theme::button(ui, "Read Again", idle)
                .on_hover_text("Reads the lists from their file again.")
                .clicked()
            {
                acts.push(Act::ReadAgain);
            }
            if theme::button(ui, "Done", true)
                .on_hover_text("Closes the MultiTagger.")
                .clicked()
            {
                acts.push(Act::Done);
            }
        });
        if let Some(lists) = &multi.lists {
            ui.horizontal(|ui| {
                let path = lists.path.to_string_lossy();
                if multi.is_changed() {
                    ui.label(egui::RichText::new("Not saved:").size(SMALL).color(c.staged));
                }
                let name = egui::RichText::new(file_name(&path)).size(SMALL).color(c.quiet);
                theme::elided(ui, name).on_hover_text(path);
            });
        }
    }

    /// The value or the list that was chosen with the pencil.
    fn edit_line(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let multi = &self.multi;
        let Some((text, column, is_list)) = multi.chosen_text() else {
            return;
        };
        let c = colors(ui);
        let what = if is_list {
            format!("The name of the list {}", column.category)
        } else {
            format!("The value of the list {}", column.category)
        };
        let title = if is_list {
            format!("The list “{text}”")
        } else {
            format!("“{text}” in the list {}", column.category)
        };
        theme::elided(ui, theme::strong(title, SMALL).color(c.quiet));
        let mut edited = multi.edit.clone();
        let takes_focus = multi.focus_edit;
        let at = multi.chosen.map_or(0, |(at, _)| at);
        let last = at + 1 >= multi.columns.len();
        let delete = format!("Remove the list {}", column.category);
        let edit = TextEdit::singleline(&mut edited)
            .id(Id::unique("the edit line of the lists").with(multi.count))
            .margin(Margin::symmetric(8, 6))
            .desired_width(f32::INFINITY);
        let entry = ui.add(edit).accessible_name(what);
        if entry.changed() {
            acts.push(Act::Edit(edited));
        }
        if entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
            acts.push(Act::Rename);
        }
        if takes_focus {
            entry.request_focus();
        }
        self.multi.focus_edit = false;
        ui.horizontal_wrapped(|ui| {
            if theme::button(ui, "Rename", true)
                .on_hover_text("In the list. The photos stay as they are.")
                .clicked()
            {
                acts.push(Act::Rename);
            }
            if !is_list
                && theme::button(ui, "Remove", true)
                    .on_hover_text("Out of the list. The photos stay as they are.")
                    .clicked()
            {
                acts.push(Act::Remove);
            }
            let (before, after) = if is_list {
                ("Move the list to the left", "Move the list to the right")
            } else {
                ("Move to the list before", "Move to the list after")
            };
            ui.spacing_mut().item_spacing.x = 2.0;
            if theme::icon_button(ui, Icon::Left, before, at > 0).clicked() {
                acts.push(Act::Shift(-1));
            }
            if theme::icon_button(ui, Icon::Right, after, !last).clicked() {
                acts.push(Act::Shift(1));
            }
            ui.spacing_mut().item_spacing.x = 8.0;
            if is_list && theme::button(ui, &delete, true).clicked() {
                acts.push(Act::DeleteList);
            }
        });
        theme::rule(ui);
    }

    /// The line that makes a list.
    fn adding_line(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let Some(adding) = &self.multi.adding else { return };
        let fields = self.multi.list_fields();
        let mut now = adding.clone();
        let chosen = fields.iter().find(|(_, tag)| Some(tag) == now.tag.as_ref());
        let chosen = chosen.or(fields.first()).cloned().unwrap_or_default();
        let takes_focus = std::mem::take(&mut self.multi.focus_adding);
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            let combo = egui::ComboBox::from_id_salt("the field of the new list")
                .selected_text(chosen.0.as_str())
                .show_ui(ui, |ui| {
                    for (label, tag) in &fields {
                        if ui.selectable_label(*tag == chosen.1, label.as_str()).clicked() {
                            now.tag = Some(tag.clone());
                            changed = true;
                        }
                    }
                });
            combo.response.accessible_name("The field of the new list");
            let edit = TextEdit::singleline(&mut now.name)
                .id(Id::unique("the name of the new list"))
                .hint_text("name of the list")
                .margin(Margin::symmetric(8, 6))
                .desired_width(170.0);
            let entry = ui.add(edit).accessible_name("The name of the new list");
            changed |= entry.changed();
            let entered = entry.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            if takes_focus || entered {
                entry.request_focus();
            }
            let add = theme::button(ui, "Add", true);
            add.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add the list"));
            let cancel = theme::button(ui, "Cancel", true);
            cancel.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add no list"));
            if changed {
                acts.push(Act::Adding(Some(now)));
            }
            if entered || add.clicked() {
                acts.push(Act::AddList);
            }
            if cancel.clicked() {
                acts.push(Act::Adding(None));
            }
        });
        theme::rule(ui);
    }

    /// The question before lists that were changed and not saved are left.
    pub(crate) fn lists_question(&mut self, ui: &Ui) {
        if !self.multi.is_asking() {
            return;
        }
        let mut answered = None;
        let frame = Frame::popup(ui.style()).inner_margin(18.0);
        let question = egui::Modal::new(Id::unique("changed lists")).frame(frame);
        let answer = question.show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.label("Save the changed lists of the MultiTagger?");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::primary(ui, "Save the lists", true).clicked() {
                    answered = Some(Some(true));
                }
                if theme::button(ui, "Do not save them", true).clicked() {
                    answered = Some(Some(false));
                }
                if theme::button(ui, "Back to the lists", true).clicked() {
                    answered = Some(None);
                }
            });
        });
        if answered.is_none() && answer.should_close() {
            answered = Some(None);
        }
        if let Some(answer) = answered {
            self.answer_lists(answer);
        }
    }
}

/// A box of the matrix.
struct BoxCell<'a> {
    cell: &'a Cell,
    list: &'a str,
    id: Id,
    /// Its list and its row.
    place: (usize, usize),
    /// It is in the edit line.
    chosen: bool,
    /// The keyboard is on it.
    current: bool,
    /// The lists can be changed.
    editable: bool,
}

impl BoxCell<'_> {
    /// Draws the box and says whether it was clicked.
    fn show(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) -> bool {
        let c = colors(ui);
        let cell = self.cell;
        let (at, row) = self.place;
        let edits = self.editable && cell.listed;
        let pencil = Rect::from_min_max(pos2(rect.right() - 26.0, rect.top()), rect.max);
        let mut ticks = rect;
        if edits {
            ticks.set_right(pencil.left());
        }
        let response = ui.interact(ticks, self.id, Sense::CLICK);
        let name = format!("{}: {}", self.list, cell.text);
        let ticked = cell.tick == Tick::Checked;
        response.widget_info(|| WidgetInfo::selected(Role::CheckBox, cell.enabled, ticked, name.as_str()));
        if cell.tick == Tick::Partial {
            let some = |node: &mut egui::accesskit::Node| node.set_toggled(Toggled::Mixed);
            ui.ctx().accesskit_node_builder(response.id, some);
        }
        let over = ui.rect_contains_pointer(rect);
        let painter = ui.painter();
        if self.chosen {
            painter.rect_filled(rect, 5.0, c.selected);
        } else if over {
            painter.rect_filled(rect, 5.0, c.hover);
        }
        if self.current {
            painter.rect_stroke(rect, 5.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
        }
        let tick = Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(16.0, 16.0));
        theme::paint_tick(painter, tick, ticked, cell.tick == Tick::Partial, cell.enabled, c);
        let ink = if cell.enabled { c.text } else { c.disabled };
        let family = if row == 0 {
            theme::medium()
        } else {
            FontFamily::Proportional
        };
        let mut format = TextFormat::simple(FontId::new(BODY, family), ink);
        // What only the photos hold is in no list.
        format.italics = !cell.listed;
        let mut job = LayoutJob::single_section(cell.text.clone(), format);
        let left = rect.left() + 28.0;
        job.wrap = TextWrapping::truncate_at_width((ticks.right() - left - 2.0).max(20.0));
        let galley = painter.layout_job(job);
        let elided = galley.elided;
        painter.galley(pos2(left, rect.center().y - galley.size().y / 2.0), galley, ink);
        let clicked = response.clicked();
        if edits {
            let edit = ui.interact(pencil, self.id.with("edit"), Sense::CLICK);
            let name = format!("Edit {} in the list {}", cell.text, self.list);
            edit.widget_info(|| WidgetInfo::labeled(Role::Button, true, name.as_str()));
            // The pencil is where it can be used now: many of them would be in the way of the values.
            if over || self.current || self.chosen {
                let ink = if edit.hovered() { c.accent } else { c.quiet };
                let icon = Rect::from_center_size(pencil.center(), vec2(12.0, 12.0));
                theme::paint_icon(ui.painter(), Icon::Pencil, icon, ink);
            }
            if edit.on_hover_text("Edit the list").clicked() || response.secondary_clicked() {
                acts.push(Act::Choose(at, row.checked_sub(1)));
                acts.push(Act::Cursor(at, row));
                return false;
            }
        }
        if clicked && cell.enabled {
            acts.push(Act::Tick(at, cell.text.clone()));
        }
        if clicked {
            acts.push(Act::Cursor(at, row));
        }
        if !cell.listed {
            response.on_hover_text(format!(
                "{}: the photos hold it, and it is in no list of the field.",
                cell.text
            ));
        } else if elided {
            response.on_hover_text(cell.text.as_str());
        }
        clicked
    }
}
