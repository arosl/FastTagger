//! Inspect and Compare (FPT: "Inspect Metadata", "Compare Metadata"; SPEC.md §3.2): a table that
//! is edited like a spreadsheet, cell by cell. Inspect shows one field of many photos, a row for each
//! photo; Compare shows everything of two to eight photos, a column for each. What is selected, changed
//! and found is in [`crate::tables`]; nothing is staged until "Change", and nothing is written here.

use crate::app::{App, Page};
use crate::pages::{cell as paint_cell, head};
use crate::tables::{self, CellView, Done, MOST_COMPARED, Place, Table};
use crate::text::{file_name, photos};
use crate::theme::{self, BODY, Colors, Icon, SMALL, colors};
use crate::worker::Cmd;
use eframe::egui::{
    self, Align, Color32, Event, EventFilter, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Panel,
    Rect, RichText, Role, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextFormat, TextureHandle, Ui, WidgetInfo,
    pos2, vec2,
};
use fasttagger_core::table::{CellEdit, CellOutcome};
use fasttagger_core::thumbs::{Thumb, ThumbKey};
use std::collections::HashMap;
use std::path::PathBuf;

/// The longer side of the pictures of the table, in pixels. The grid has none of this size, so a picture
/// is known by it.
pub(crate) const TABLE_EDGE: u32 = 320;
const ROW: f32 = 28.0;
const TITLES: f32 = 26.0;
/// The height of a picture above its column in Compare.
const PICTURE: f32 = 110.0;
/// The scroll bar's part of the width.
const BAR: f32 = 14.0;

const ABOUT_INSPECT: &str = "What the photos will hold, with pending changes. Type into a cell, or press Enter; \
                             \"Change\" stages. A pencil is changed here; slanted is staged and not written.";
const ABOUT_COMPARE: &str = "What differs is red. The rows of the fields show what the photos will hold, with pending \
                             changes; the tags show the files. Type into a keyword cell, or press Enter; \"Change\" \
                             stages.";
const STAGING: &str = "The changes are being staged. Try again in a moment.";
const READING: &str = "Reading the metadata…";

/// The table, while it is open.
#[derive(Default)]
pub struct TablePage {
    table: Option<Table>,
    /// The number of the latest request; also of tables that were open before.
    generation: u64,
    /// What happened last; what the page is for is said when it is empty.
    note: String,
    search: String,
    with: String,
    /// The cell that is typed into.
    edit: Option<Edit>,
    /// Counts up with each entry, so that none has the cursor or the undo of another.
    edits: u64,
    /// The pictures that are there, by the places of their photos in the folder.
    pictures: HashMap<usize, TextureHandle>,
    /// What is shown of the whole table, until something in it changes.
    changed: usize,
    words: Vec<(String, usize)>,
    /// The table takes the keyboard.
    take_focus: bool,
    /// The current cell is brought into view.
    reveal: bool,
    /// How far the rows are scrolled, and the height of what is seen of them, as they were drawn last.
    top: f32,
    height: f32,
}

/// An entry that is being typed. Its cell is named by photo and field, so that it stays the same one
/// whatever arrives meanwhile.
struct Edit {
    text: String,
    photo: PathBuf,
    field_id: String,
    /// It takes the keyboard when it is drawn next.
    begins: bool,
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Field(usize),
    Filter(bool, bool),
    /// The tags show what their values mean.
    Describe(bool),
    Sort(usize),
    Select(Place, bool),
    Edit(Option<String>),
    /// The entry lost the keyboard; with Enter, the cell below is the current one.
    Typed(bool),
    Find,
    Word(String),
    Replace(bool),
    CopyTo(Option<usize>),
    Discard,
    Change,
    Copy,
    Paste(String),
    /// A key of the table, with Shift.
    Key(&'static str, bool),
    All,
}

impl TablePage {
    /// The table is open.
    pub fn is_open(&self) -> bool {
        self.table.is_some()
    }

    /// "Inspect Metadata: 5 photos".
    pub fn title(&self) -> String {
        let Some(table) = &self.table else {
            return String::new();
        };
        let what = if table.is_compare() {
            "Compare Metadata"
        } else {
            "Inspect Metadata"
        };
        format!("{what}: {}", photos(table.photos.len()))
    }

    /// The rows that are shown: the heads, and the texts of the cells.
    pub fn rows(&self) -> Vec<Vec<String>> {
        let Some(table) = &self.table else {
            return Vec::new();
        };
        let row = |at: usize| {
            let texts = (0..table.columns()).map(|column| table.text((at, column)));
            table.heads(at).iter().cloned().chain(texts).collect()
        };
        (0..table.height()).map(row).collect()
    }

    /// How many rows are shown.
    pub fn row_count(&self) -> usize {
        self.table.as_ref().map_or(0, Table::height)
    }

    /// The cells of a row, as the window shows them.
    pub fn cells(&self, at: usize) -> Vec<CellView> {
        self.table.as_ref().map(|table| table.views(at)).unwrap_or_default()
    }

    /// What was read is in the table, and nothing is on its way to be staged.
    pub fn is_settled(&self) -> bool {
        let there = |table: &Table| table.has_rows() && !table.staging;
        self.table.as_ref().is_some_and(there) && !self.note.starts_with("Reading")
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// How many cells are changed and not staged.
    pub fn changed(&self) -> usize {
        self.changed
    }

    /// A cell is being typed into.
    pub fn is_editing(&self) -> bool {
        self.edit.is_some()
    }

    /// The current cell.
    pub fn current(&self) -> Place {
        self.table.as_ref().map(|table| table.current).unwrap_or_default()
    }

    /// The first and the last cell of the selection.
    pub fn selected(&self) -> (Place, Place) {
        self.table.as_ref().map(Table::selection).unwrap_or_default()
    }

    /// The whole text of the current cell; and what is stored, where the cell shows what it means.
    pub fn current_text(&self) -> String {
        let text = |table: &Table| match table.stored(table.current) {
            Some(stored) => format!("{} (stored as {stored})", table.text(table.current)),
            None => table.text(table.current),
        };
        self.table.as_ref().map(text).unwrap_or_default()
    }

    /// Why the current cell cannot be edited.
    pub fn current_note(&self) -> String {
        let why = |table: &Table| table.read_only(table.current).map(str::to_string);
        self.table.as_ref().and_then(why).unwrap_or_default()
    }

    /// Each word of Inspect, and how often it is there.
    pub fn words(&self) -> &[(String, usize)] {
        &self.words
    }

    /// The text that is searched for.
    pub fn search(&self) -> &str {
        &self.search
    }

    /// How many photos of the table show their picture.
    pub fn pictures(&self) -> usize {
        self.pictures.len()
    }

    /// What is said of the whole table is counted again.
    fn recount(&mut self) {
        let Some(table) = &self.table else { return };
        self.changed = table.changed();
        if !table.is_compare() {
            self.words = table.words();
        }
    }

    /// The photos whose pictures the table shows, by their places in the folder: all of Compare, the
    /// current one of Inspect.
    fn pictured(&self) -> Vec<usize> {
        match &self.table {
            None => Vec::new(),
            Some(table) if table.is_compare() => table.photos.iter().map(|photo| photo.index).collect(),
            Some(table) => table
                .photo(table.current)
                .map(|photo| photo.index)
                .into_iter()
                .collect(),
        }
    }

    /// What is typed into a cell is taken over, before anything else happens. A cell that became
    /// read-only meanwhile stays as it is.
    fn take_typed(&mut self) {
        let (Some(edit), Some(table)) = (self.edit.take(), &mut self.table) else {
            return;
        };
        if !table.type_at(&edit.photo, &edit.field_id, &edit.text) {
            self.note = "This cell cannot be edited.".to_string();
        }
        self.recount();
    }

    /// Esc: what is being typed is given up. `false` when nothing was.
    pub(crate) fn give_up_entry(&mut self) -> bool {
        let was = self.edit.take().is_some();
        self.take_focus |= was;
        was
    }

    /// Changes cells of the table, and says what `change` says.
    fn change(&mut self, change: impl FnOnce(&mut Table) -> String) {
        self.take_typed();
        match &mut self.table {
            None => return,
            // The answer says which of the changes of now are staged.
            Some(table) if table.staging => self.note = STAGING.to_string(),
            Some(table) => self.note = change(table),
        }
        self.recount();
    }

    /// Moves the selection. Returns what `to` returns.
    fn go(&mut self, to: impl FnOnce(&mut Table) -> bool) -> bool {
        self.take_typed();
        self.reveal = true;
        self.table.as_mut().is_some_and(to)
    }

    /// Starts to type into the current cell: with this text, or with its own.
    fn begin_entry(&mut self, text: Option<String>) {
        self.take_typed();
        let Some(table) = &self.table else { return };
        if table.staging || table.read_only(table.current).is_some() {
            return;
        }
        let Some((photo, field_id)) = table.cell_id(table.current) else {
            return;
        };
        self.edit = Some(Edit {
            text: text.unwrap_or_else(|| table.text(table.current)),
            photo,
            field_id,
            begins: true,
        });
        self.edits += 1;
        self.reveal = true;
    }

    fn find(&mut self, find: impl FnOnce(&mut Table, &str) -> bool) {
        let search = self.search.clone();
        let found = self.go(|table| find(table, &search));
        self.note = if found || search.trim().is_empty() {
            String::new()
        } else {
            "Not found.".to_string()
        };
    }

    /// Replace: in the selected cells, and on to the next cell that holds the text. Replace All: in every
    /// cell that is shown.
    fn replace(&mut self, all: bool) {
        let (search, with) = (self.search.clone(), self.with.clone());
        self.change(|table| {
            let done = if all {
                table.replace_all(&search, &with)
            } else {
                table.replace(&search, &with)
            };
            if done == Done::default() {
                "Nothing was replaced. Replace is exact in upper and lower case, and changes only keywords.".to_string()
            } else {
                done_note(done, "changed")
            }
        });
        if !all {
            self.go(|table| table.find(&search));
        }
    }

    /// Whether the table can be left: nothing in it is changed and not staged. Otherwise the note says
    /// what to do.
    fn may_leave(&mut self) -> bool {
        self.take_typed();
        self.note = match &self.table {
            Some(table) if table.staging => STAGING,
            Some(_) if self.changed > 0 => {
                "Changed cells are not staged. Press Change to stage them. Press Discard to drop them."
            }
            _ => return true,
        }
        .to_string();
        false
    }

    /// Rows arrived: `load` puts them into the table. `false` when they are of an older request.
    fn arrived(&mut self, generation: u64, load: fasttagger_core::Result<impl FnOnce(&mut Table) -> usize>) -> bool {
        let Some(table) = self.table.as_mut().filter(|table| table.generation == generation) else {
            return false;
        };
        // The first rows put their own note in the place of "Reading…"; later ones leave the note of the
        // last action.
        let reading = !table.has_rows() || self.note.starts_with("Reading");
        match load {
            Err(e) => self.note = e.message,
            Ok(load) => match load(table) {
                0 if reading => self.note.clear(),
                0 => {}
                gone => {
                    self.note = format!(
                        "Other fields were saved in the meantime. {gone} changed cells are of a field that is not \
                         there any more, and are gone."
                    );
                }
            },
        }
        // What is being typed goes on as long as its cell is the current one.
        let here = table.cell_id(table.current);
        let typed = self.edit.as_ref();
        if typed.is_some_and(|edit| here != Some((edit.photo.clone(), edit.field_id.clone()))) {
            self.take_typed();
        }
        self.recount();
        true
    }
}

/// What an action on cells of a table did, in words.
fn done_note(done: Done, what: &str) -> String {
    let mut note = match done.changed {
        1 => format!("1 cell {what}."),
        many => format!("{many} cells {what}."),
    };
    if done.read_only > 0 {
        note.push_str(&format!(" Not editable, and left as they are: {}.", done.read_only));
    }
    note
}

impl App {
    /// The table of Inspect and Compare.
    pub fn table_page(&self) -> &TablePage {
        &self.tables
    }

    /// The selected photos can be inspected.
    pub(crate) fn can_inspect(&self) -> bool {
        self.page == Page::Browse && !self.shown.is_empty()
    }

    /// The selected photos can be compared.
    pub(crate) fn can_compare(&self) -> bool {
        self.page == Page::Browse && (2..=MOST_COMPARED).contains(&self.shown.len())
    }

    /// Opens the table on the selected photos.
    pub(crate) fn open_table(&mut self, compare: bool) {
        let photo = |index: usize| {
            let entry = self.entries().get(index)?;
            Some(tables::Photo {
                index,
                path: entry.path.clone(),
                name: entry.name.clone(),
            })
        };
        let photos: Vec<tables::Photo> = self.selection().into_iter().filter_map(photo).collect();
        let table = if compare {
            let mut table = Table::compare(photos);
            table.descriptive = self.look.descriptive;
            table
        } else {
            Table::inspect(photos)
        };
        self.tables = TablePage {
            table: Some(table),
            generation: self.tables.generation,
            edits: self.tables.edits,
            note: READING.to_string(),
            take_focus: true,
            ..TablePage::default()
        };
        self.read_table();
        self.request_table_pictures();
    }

    /// Whether the table can be left, if it is open.
    pub(crate) fn may_leave_table(&mut self) -> bool {
        self.tables.may_leave()
    }

    /// Closes the table. `true` when it was open.
    pub(crate) fn close_table(&mut self) -> bool {
        if !self.tables.is_open() {
            return false;
        }
        self.worker.leave_table();
        self.tables = TablePage {
            generation: self.tables.generation,
            edits: self.tables.edits,
            ..TablePage::default()
        };
        true
    }

    /// Asks the worker for what the table shows. What is there stays until it arrives.
    pub(crate) fn read_table(&mut self) {
        let Some(table) = &mut self.tables.table else { return };
        self.tables.generation += 1;
        let generation = self.tables.generation;
        table.generation = generation;
        let photos = table.photos.iter().map(|photo| photo.path.clone()).collect();
        let cmd = if table.is_compare() {
            Cmd::Compare { generation, photos }
        } else {
            let field_id = table.field_id();
            Cmd::Inspect {
                generation,
                photos,
                field_id,
            }
        };
        if let Err(why) = self.try_send(cmd) {
            self.tables.note = why;
        }
    }

    /// What was read of the photos arrived.
    pub(crate) fn table_arrived(
        &mut self,
        generation: u64,
        load: fasttagger_core::Result<impl FnOnce(&mut Table) -> usize>,
    ) {
        if self.tables.arrived(generation, load) {
            // Which row of Inspect is the current one is known now.
            self.table_moved();
        }
    }

    /// Photos of the table have been read.
    pub(crate) fn table_progress(&mut self, generation: u64, done: usize, total: usize) {
        // Rows that are read again are there; the note of the last action stays.
        let first = |table: &Table| table.generation == generation && !table.has_rows();
        if self.tables.table.as_ref().is_some_and(first) {
            self.tables.note = format!("Reading the metadata… {done} of {total}");
        }
    }

    /// Asks for the pictures of the table that are not there.
    pub(crate) fn request_table_pictures(&mut self) {
        let mut wanted = self.tables.pictured();
        wanted.retain(|index| !self.tables.pictures.contains_key(index));
        let key = |index: &usize| {
            let entry = self.entries().get(*index)?;
            let key = ThumbKey {
                path: entry.path.clone(),
                revision: entry.revision?,
                edge: TABLE_EDGE,
            };
            Some((*index, key))
        };
        let keys = wanted.iter().filter_map(key).collect();
        if let Some(first) = wanted.first() {
            self.ask_pictures(*first, keys);
        }
    }

    /// A picture of the table is ready. One that is not shown any more is not kept.
    pub(crate) fn show_table_picture(&mut self, thumb: &Thumb) {
        if !self.tables.pictured().contains(&thumb.index) {
            return;
        }
        if let Ok(picture) = &thumb.picture {
            let texture = self.texture(&thumb.key, picture);
            self.tables.pictures.insert(thumb.index, texture);
        }
    }

    /// The current cell may be another photo's.
    fn table_moved(&mut self) {
        let pictured = self.tables.pictured();
        self.tables.pictures.retain(|index, _| pictured.contains(index));
        self.request_table_pictures();
    }

    /// Change: the changed cells are staged. No photo is touched.
    pub(crate) fn stage_table(&mut self) {
        self.tables.take_typed();
        let edits = match &self.tables.table {
            Some(table) if !table.staging => table.edits(),
            _ => return,
        };
        if edits.is_empty() {
            return;
        }
        match self.try_send(Cmd::StageCells { edits }) {
            Ok(()) => {
                if let Some(table) = &mut self.tables.table {
                    table.staging = true;
                }
            }
            Err(why) => self.tables.note = format!("Not staged: {why}"),
        }
    }

    /// What was staged is read again; what was not stays in its cell, with the reason.
    pub(crate) fn cells_staged(&mut self, outcomes: &[(CellEdit, CellOutcome)]) {
        let Some(table) = &mut self.tables.table else { return };
        table.staging = false;
        table.staged(outcomes);
        let staged = outcomes.iter().filter(|(_, o)| *o == CellOutcome::Staged).count();
        let mut refused = outcomes.iter().filter_map(|(edit, outcome)| match outcome {
            CellOutcome::NotStaged(why) => Some((edit, why)),
            _ => None,
        });
        let mut note = match staged {
            0 => String::new(),
            1 => "1 change is staged.".to_string(),
            many => format!("{many} changes are staged."),
        };
        if let Some((edit, why)) = refused.next() {
            let cells = match 1 + refused.count() {
                1 => "1 changed cell".to_string(),
                many => format!("{many} changed cells"),
            };
            let name = file_name(&edit.photo.to_string_lossy());
            note = format!("{note} {cells} not staged. {name}: {why}");
        }
        self.tables.note = note.trim().to_string();
        self.tables.recount();
        self.read_table();
    }

    /// Another field is inspected. What is changed is of the one before, and is staged or discarded first.
    fn choose_table_field(&mut self, at: usize) {
        if !self.may_leave_table() {
            return;
        }
        let Some(table) = &mut self.tables.table else { return };
        if at < table.fields.len() {
            table.shown = Some(at);
            self.tables.note = READING.to_string();
            self.tables.take_focus = true;
            self.read_table();
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn table_window(&mut self, ui: &mut Ui) {
        let mut acts = Vec::new();
        self.tables.draw(ui, &mut acts);
        for act in acts {
            self.do_in_table(act);
        }
    }

    fn do_in_table(&mut self, act: Act) {
        let page = &mut self.tables;
        match act {
            Act::Back => return self.open_page(Page::Browse),
            Act::Field(at) => return self.choose_table_field(at),
            Act::Change => {
                self.stage_table();
                self.tables.take_focus = true;
                return;
            }
            Act::Copy => {
                let copied = page.table.as_ref().map(Table::copied).unwrap_or_default();
                return self.ctx.copy_text(copied);
            }
            Act::Edit(text) => return page.begin_entry(text),
            Act::Filter(fields, differences) => {
                page.go(|table| {
                    (table.only_fields, table.only_differences) = (fields, differences);
                    table.arrange();
                    true
                });
            }
            Act::Describe(descriptive) => {
                self.look.descriptive = descriptive;
                self.tables.go(|table| {
                    table.descriptive = descriptive;
                    table.arrange();
                    true
                });
            }
            Act::Sort(column) => {
                page.go(|table| {
                    table.sort_by(column);
                    true
                });
            }
            Act::Select(place, shift) => {
                page.go(|table| {
                    table.select(place, shift);
                    true
                });
                page.take_focus = true;
            }
            Act::Typed(enter) => {
                page.take_typed();
                if enter {
                    page.go(|table| table.key("down", false, 1));
                    page.take_focus = true;
                }
            }
            Act::Key(name, shift) => {
                // A window of any size shows fewer rows than this.
                let rows = (page.height / ROW).floor().clamp(1.0, 1000.0) as usize;
                page.go(|table| table.key(name, shift, rows));
            }
            Act::All => {
                page.go(|table| {
                    table.select_column();
                    true
                });
            }
            Act::Find => page.find(|table, search| table.find(search)),
            Act::Word(word) => {
                page.search = word;
                page.find(|table, search| table.find_first(search));
                page.take_focus = true;
            }
            Act::Replace(all) => page.replace(all),
            Act::CopyTo(target) => {
                page.change(|table| done_note(table.copy_to(target), "copied"));
                page.take_focus = true;
            }
            Act::Paste(text) => page.change(|table| done_note(table.paste(&text), "pasted")),
            Act::Discard => {
                page.edit = None;
                page.change(|table| {
                    table.discard();
                    String::new()
                });
                page.take_focus = true;
            }
        }
        self.table_moved();
    }
}

impl TablePage {
    fn draw(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let title = self.title();
        let Some(table) = &self.table else { return };
        let compare = table.is_compare();
        let back = head(ui, &title, |ui| {
            if compare {
                let (mut fields, mut differences) = (table.only_fields, table.only_differences);
                let before = (fields, differences);
                ui.checkbox(&mut differences, "Only differences");
                ui.checkbox(&mut fields, "Only the fields of the settings");
                if (fields, differences) != before {
                    acts.push(Act::Filter(fields, differences));
                }
                let mut descriptive = table.descriptive;
                if ui
                    .checkbox(&mut descriptive, crate::metadata_page::DESCRIPTIVE)
                    .changed()
                {
                    acts.push(Act::Describe(descriptive));
                }
            } else {
                field_box(ui, table, acts);
            }
        });
        if back {
            acts.push(Act::Back);
        }
        let c = colors(ui);
        match self.note.as_str() {
            "" if compare => text_lines(ui, "", ABOUT_COMPARE, 2, c.quiet),
            "" => text_lines(ui, "", ABOUT_INSPECT, 2, c.quiet),
            note => text_lines(ui, "", note, 2, c.text),
        }
        ui.add_space(4.0);
        // What is under the table has always the same height: nothing moves under the pointer.
        Panel::bottom("table actions")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { top: 8, ..Margin::ZERO }))
            .show(ui, |ui| self.actions(ui, acts));
        if !compare {
            Panel::left("table words")
                .resizable(false)
                .exact_size(232.0)
                .show_separator_line(false)
                .frame(Frame::new().inner_margin(Margin {
                    right: 12,
                    ..Margin::ZERO
                }))
                .show(ui, |ui| self.picture_and_words(ui, acts));
        }
        egui::CentralPanel::default().frame(Frame::new()).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let Some(table) = &self.table else { return };
            let heads: &'static [&'static str] = if compare { &["Group", "Tag"] } else { &["File"] };
            let head = if compare { 140.0 } else { 220.0 };
            let left = head * heads.len() as f32;
            let room = ui.available_width() - BAR - left;
            let shape = Shape {
                heads,
                head,
                left,
                cell: (room / table.columns().max(1) as f32).max(40.0),
            };
            self.titles(ui, &shape, acts);
            theme::rule(ui);
            self.lines(ui, &shape, acts);
        });
    }

    /// The titles of the columns, with the pictures of Compare.
    fn titles(&self, ui: &mut Ui, shape: &Shape, acts: &mut Vec<Act>) {
        let Some(table) = &self.table else { return };
        let c = colors(ui);
        let compare = table.is_compare();
        let height = if compare { PICTURE + TITLES } else { TITLES };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let mut titles: Vec<&str> = shape.heads.to_vec();
        if compare {
            titles.extend(table.photos.iter().map(|photo| photo.name.as_str()));
        } else {
            let shown = table.shown.and_then(|at| table.fields.get(at));
            titles.push(shown.map_or("", |field| field.label.as_str()));
        }
        for (at, title) in titles.into_iter().enumerate() {
            let column = at.checked_sub(shape.heads.len());
            let (left, width) = match column {
                None => (shape.head * at as f32, shape.head),
                Some(column) => (shape.left + shape.cell * column as f32, shape.cell),
            };
            let corner = pos2(rect.left() + left, rect.bottom() - TITLES);
            let place = Rect::from_min_size(corner, vec2(width, TITLES));
            if compare && let Some(photo) = column.and_then(|column| table.photos.get(column)) {
                let above = Rect::from_min_size(pos2(place.left(), rect.top()), vec2(width, PICTURE));
                self.paint_picture(ui, above.shrink(4.0), photo.index);
            }
            let response = ui.interact(place, Id::unique("table column").with(at), Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Sort by {title}")));
            let ink = if response.hovered() || response.has_focus() {
                c.accent
            } else {
                c.quiet
            };
            let text_at = place.with_max_x(place.right() - 14.0);
            paint_cell(ui, text_at, title, ink, theme::medium());
            if let Some((_, reversed)) = table.sorted().filter(|(sorted, _)| *sorted == at) {
                let mark = Rect::from_center_size(pos2(place.right() - 12.0, place.center().y), vec2(8.0, 8.0));
                let icon = if reversed { Icon::Up } else { Icon::Down };
                theme::paint_icon(ui.painter(), icon, mark, ink);
            }
            if response.on_hover_text(title).clicked() {
                acts.push(Act::Sort(at));
            }
        }
    }

    fn paint_picture(&self, ui: &Ui, place: Rect, index: usize) {
        let Some(texture) = self.pictures.get(&index) else {
            ui.painter()
                .rect_filled(place, 4.0, colors(ui).line.gamma_multiply(0.6));
            return;
        };
        let size = texture.size_vec2();
        let scale = (place.width() / size.x).min(place.height() / size.y);
        let at = Rect::from_center_size(place.center(), size * scale);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let shape = egui::epaint::RectShape::filled(at, 3.0, Color32::WHITE).with_texture(texture.id(), uv);
        ui.painter().add(shape);
    }

    /// The rows. They take the keyboard as one.
    fn lines(&mut self, ui: &mut Ui, shape: &Shape, acts: &mut Vec<Act>) {
        let ground = ui.interact(ui.available_rect_before_wrap(), ground_id(), Sense::click());
        ground.widget_info(|| WidgetInfo::labeled(Role::List, true, "The table"));
        let wanted = self.edit.is_none() && std::mem::take(&mut self.take_focus);
        if ground.clicked() || wanted {
            ground.request_focus();
        }
        let focused = ground.has_focus() && self.edit.is_none();
        if focused {
            let filter = EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
                ..EventFilter::default()
            };
            ui.memory_mut(|memory| memory.set_focus_lock_filter(ground_id(), filter));
            keys(ui, acts);
        }
        let Some(table) = &self.table else { return };
        let mut scroll = ScrollArea::vertical().id_salt("table rows").auto_shrink(false);
        if std::mem::take(&mut self.reveal) {
            let y = table.current.0 as f32 * ROW;
            let visible = self.height.max(ROW);
            if y < self.top {
                scroll = scroll.vertical_scroll_offset(y);
            } else if y + ROW > self.top + visible {
                scroll = scroll.vertical_scroll_offset(y + ROW - visible);
            }
        }
        let mut lines = Lines {
            table,
            shape,
            focused,
            edit: &mut self.edit,
            entry: entry_id(self.edits),
        };
        let output = scroll.show_rows(ui, ROW, table.height(), |ui, range| {
            for at in range {
                lines.row(ui, at, acts);
            }
        });
        self.top = output.state.clamped_offset().y;
        self.height = output.inner_rect.height();
        if let Some(edit) = &mut self.edit {
            if std::mem::take(&mut edit.begins) {
                ui.ctx().request_repaint();
            } else if !ui.memory(|memory| memory.has_focus(entry_id(self.edits))) {
                // Whatever took the keyboard from the entry, what was typed is taken over.
                let enter = ui.input(|input| input.key_pressed(Key::Enter));
                acts.push(Act::Typed(enter));
            }
        }
    }

    /// Beside the rows of Inspect: the photo of the current one, and the words of the column.
    fn picture_and_words(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let (place, _) = ui.allocate_exact_size(vec2(ui.available_width(), 156.0), Sense::hover());
        if let Some(index) = self.pictured().first() {
            self.paint_picture(ui, place, *index);
        }
        ui.horizontal(|ui| {
            ui.label(theme::strong("Word", SMALL).color(c.quiet));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(BAR);
                ui.label(theme::strong("Count", SMALL).color(c.quiet));
            });
        });
        theme::rule(ui);
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical()
            .id_salt("table words")
            .auto_shrink(false)
            .show_rows(ui, 24.0, self.words.len(), |ui, range| {
                for (word, count) in self.words.get(range).unwrap_or_default() {
                    let size = vec2(ui.available_width() - BAR, 24.0);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    let name = format!("Find {word} {count}");
                    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name.as_str()));
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 4.0, c.hover);
                    }
                    if response.gained_focus() {
                        response.scroll_to_me(None);
                    }
                    let word_at = rect.with_max_x(rect.right() - 50.0);
                    paint_cell(ui, word_at, word, c.text, FontFamily::Proportional);
                    let font = FontId::new(BODY, FontFamily::Proportional);
                    let right = pos2(rect.right() - 4.0, rect.center().y);
                    ui.painter()
                        .text(right, egui::Align2::RIGHT_CENTER, count, font, c.quiet);
                    if response.on_hover_text(word.as_str()).clicked() {
                        acts.push(Act::Word(word.clone()));
                    }
                }
            });
    }

    /// Under the table: the whole text of the current cell, the search, and what is done with the cells.
    fn actions(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        text_lines(ui, "The current cell: ", &self.current_text(), 2, c.text);
        text_lines(ui, "", &self.current_note(), 1, c.accent);
        let Some(table) = &self.table else { return };
        let staging = table.staging;
        let usable = !self.search.trim().is_empty();
        let width = ((ui.available_width() - 340.0) / 2.0).max(80.0);
        let entry_box = |ui: &mut Ui, text: &mut String, name: &str, hint: &str| {
            let edit = TextEdit::singleline(text)
                .id(Id::unique(name))
                .hint_text(hint)
                .margin(Margin::symmetric(8, 6))
                .desired_width(width);
            ui.add(edit).accessible_name(name)
        };
        ui.horizontal(|ui| {
            let search = entry_box(ui, &mut self.search, "Search for", "Search (upper or lower case)");
            if search.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                acts.push(Act::Find);
                // One may go on typing.
                search.request_focus();
            }
            if theme::button(ui, "Search", usable).clicked() {
                acts.push(Act::Find);
            }
            entry_box(ui, &mut self.with, "Replace with", "Replace with");
            if theme::button(ui, "Replace", usable && !staging).clicked() {
                acts.push(Act::Replace(false));
            }
            if theme::button(ui, "Replace All", usable && !staging).clicked() {
                acts.push(Act::Replace(true));
            }
        });
        if table.is_compare() {
            copy_buttons(ui, table, acts);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let change = (self.changed > 0 || self.edit.is_some()) && !staging;
            let change = theme::primary(ui, "Change", change).on_hover_text(crate::keys::text(
                "Ctrl-S. Nothing is written until \"Write Changed Metadata\".",
            ));
            if change.accessible_name("Stage the changed cells").clicked() {
                acts.push(Act::Change);
            }
            let discard = theme::button(ui, "Discard", self.changed > 0 && !staging);
            if discard.accessible_name("Discard the changed cells").clicked() {
                acts.push(Act::Discard);
            }
            let state = match self.changed {
                _ if staging => "Staging…".to_string(),
                0 => "Nothing is changed".to_string(),
                1 => "1 changed cell".to_string(),
                many => format!("{many} changed cells"),
            };
            ui.label(RichText::new(state).color(c.quiet));
        });
    }
}

/// Where the columns are.
struct Shape {
    /// The titles in front of the cells.
    heads: &'static [&'static str],
    /// The width of each of them, and of all.
    head: f32,
    left: f32,
    /// The width of a cell.
    cell: f32,
}

/// The rows, while they are drawn.
struct Lines<'a> {
    table: &'a Table,
    shape: &'a Shape,
    focused: bool,
    edit: &'a mut Option<Edit>,
    entry: Id,
}

impl Lines<'_> {
    fn row(&mut self, ui: &mut Ui, at: usize, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        for (place, head) in self.table.heads(at).iter().enumerate() {
            let left = rect.left() + self.shape.head * place as f32;
            let place = Rect::from_min_size(pos2(left, rect.top()), vec2(self.shape.head, ROW));
            paint_cell(ui, place, head, c.text, FontFamily::Proportional);
        }
        for (column, view) in self.table.views(at).iter().enumerate() {
            let left = rect.left() + self.shape.left + self.shape.cell * column as f32;
            let place = Rect::from_min_size(pos2(left, rect.top()), vec2(self.shape.cell, ROW));
            match self.edit.as_mut().filter(|_| self.table.current == (at, column)) {
                Some(edit) => entry(ui, place, edit, self.entry),
                None => self.cell(ui, place, (at, column), view, acts),
            }
        }
    }

    fn cell(&self, ui: &Ui, rect: Rect, place: Place, view: &CellView, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let (first, last) = self.table.selection();
        let selected = (first.0..=last.0).contains(&place.0) && (first.1..=last.1).contains(&place.1);
        let response = ui.interact(rect, Id::unique("table cell").with(place), Sense::CLICK);
        theme::say_option(&response, &cell_label(self.table, place, view), selected);
        paint(ui, rect, view, selected);
        let edge = match self.table.current == place {
            true if self.focused => Stroke::new(2.0, c.accent),
            true => Stroke::new(1.0, c.accent),
            false => Stroke::new(0.5, c.line),
        };
        ui.painter().rect_stroke(rect, 0.0, edge, StrokeKind::Inside);
        // On the press, as in a spreadsheet. A screen reader or a test clicks without a pointer.
        let pressed = response.contains_pointer() && ui.input(|input| input.pointer.primary_pressed());
        let released = ui.input(|input| input.pointer.primary_released());
        if response.double_clicked() {
            acts.push(Act::Edit(None));
        } else if pressed || (response.clicked() && !released) {
            acts.push(Act::Select(place, ui.input(|input| input.modifiers.shift)));
        } else if response.clicked() {
            // The toolkit takes the keyboard away at the end of a click.
            ui.memory_mut(|memory| memory.request_focus(ground_id()));
        }
    }
}

fn ground_id() -> Id {
    Id::unique("the table")
}

fn entry_id(number: u64) -> Id {
    Id::unique("table entry").with(number)
}

/// The field that Inspect shows, to choose another.
fn field_box(ui: &mut Ui, table: &Table, acts: &mut Vec<Act>) {
    let label = |at: usize| table.fields.get(at).map(|field| field.label.as_str());
    let combo = egui::ComboBox::from_id_salt("the field to inspect")
        .width(220.0)
        .truncate()
        .selected_text(table.shown.and_then(label).unwrap_or_default())
        .show_ui(ui, |ui| {
            for (at, field) in table.fields.iter().enumerate() {
                let shown = table.shown == Some(at);
                if ui.selectable_label(shown, field.label.as_str()).clicked() && !shown {
                    acts.push(Act::Field(at));
                }
            }
        });
    combo.response.accessible_name("The field to inspect");
}

/// Compare: the ways from the current photo to the others.
fn copy_buttons(ui: &mut Ui, table: &Table, acts: &mut Vec<Act>) {
    ui.horizontal(|ui| {
        ui.label("Copy the selected keywords to:");
        let others = table.photos.len().saturating_sub(1).max(1) as f32;
        let width = ((ui.available_width() - 110.0) / others - 8.0).clamp(30.0, 140.0);
        for (at, photo) in table.photos.iter().enumerate() {
            if at == table.current.1 {
                continue;
            }
            let button = egui::Button::new(photo.name.as_str()).truncate();
            let button = ui.add_enabled_ui(!table.staging, |ui| ui.add_sized(vec2(width, 30.0), button));
            let button = button.inner.on_hover_text(photo.name.as_str());
            if button.accessible_name(format!("Copy to {}", photo.name)).clicked() {
                acts.push(Act::CopyTo(Some(at)));
            }
        }
        let all = theme::button(ui, "All others", !table.staging);
        if all.accessible_name("Copy to all others").clicked() {
            acts.push(Act::CopyTo(None));
        }
    });
}

/// The keys of the table, while it has the keyboard.
fn keys(ui: &Ui, acts: &mut Vec<Act>) {
    const KEYS: [(Key, &str); 8] = [
        (Key::ArrowLeft, "left"),
        (Key::ArrowRight, "right"),
        (Key::ArrowUp, "up"),
        (Key::ArrowDown, "down"),
        (Key::Home, "home"),
        (Key::End, "end"),
        (Key::PageUp, "page-up"),
        (Key::PageDown, "page-down"),
    ];
    ui.input_mut(|input| {
        for (key, name) in KEYS {
            for (modifiers, shift) in [(Modifiers::SHIFT, true), (Modifiers::NONE, false)] {
                for _ in 0..input.count_and_consume_key(modifiers, key) {
                    acts.push(Act::Key(name, shift));
                }
            }
        }
        if input.consume_key(Modifiers::COMMAND, Key::A) {
            acts.push(Act::All);
        }
        // What can be typed starts an entry with it. The entry would get it a second time.
        let mut typed = String::new();
        input.events.retain(|event| match event {
            Event::Text(text) => {
                typed.push_str(text);
                false
            }
            Event::Copy => {
                acts.push(Act::Copy);
                false
            }
            Event::Paste(text) => {
                acts.push(Act::Paste(text.clone()));
                false
            }
            _ => true,
        });
        let enter = input.consume_key(Modifiers::NONE, Key::Enter) || input.consume_key(Modifiers::NONE, Key::F2);
        if !typed.is_empty() {
            acts.push(Act::Edit(Some(typed)));
        } else if enter {
            acts.push(Act::Edit(None));
        }
    });
}

/// What a screen reader says of a cell: the row, the column, the text, what is special about it.
fn cell_label(table: &Table, place: Place, view: &CellView) -> String {
    let heads = table.heads(place.0).join(" ");
    let mut label = match (table.is_compare(), table.photo(place)) {
        (true, Some(photo)) => format!("{heads} of {}: {}", photo.name, view.text),
        _ => format!("{heads}: {}", view.text),
    };
    for (is, what) in [
        (view.differs, " (differs)"),
        (view.changed, " (changed)"),
        (view.staged, " (staged)"),
        (view.found, " (found)"),
    ] {
        if is {
            label.push_str(what);
        }
    }
    label
}

/// The ground and the text of a cell.
fn paint(ui: &Ui, rect: Rect, view: &CellView, selected: bool) {
    let c: &Colors = colors(ui);
    let ground = match view {
        view if view.found => c.found,
        _ if selected => c.selected,
        view if view.changed => c.line,
        view if view.staged => c.staged_ground,
        _ => Color32::TRANSPARENT,
    };
    ui.painter().rect_filled(rect, 0.0, ground);
    if view.found && selected {
        let mark = rect.with_max_x(rect.left() + 4.0);
        ui.painter().rect_filled(mark, 0.0, c.accent);
    }
    let ink = match view {
        view if view.differs => c.problem,
        view if view.staged => c.staged,
        _ => c.text,
    };
    let format = TextFormat {
        italics: view.staged,
        ..TextFormat::simple(FontId::new(BODY, FontFamily::Proportional), ink)
    };
    let text = view.text.replace(['\r', '\n'], " ");
    let mut job = egui::text::LayoutJob::single_section(text, format);
    let pencil = if view.changed { 20.0 } else { 0.0 };
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 14.0 - pencil).max(10.0));
    let galley = ui.painter().layout_job(job);
    let top = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(rect.left() + 8.0, top), galley, ink);
    if view.changed {
        let at = Rect::from_center_size(pos2(rect.right() - 13.0, rect.center().y), vec2(11.0, 11.0));
        theme::paint_icon(ui.painter(), Icon::Pencil, at, c.text);
    }
}

/// The cell that is typed into.
fn entry(ui: &mut Ui, rect: Rect, edit: &mut Edit, id: Id) {
    if edit.begins {
        // The cursor is behind what is there.
        let end = egui::text::CCursor::new(edit.text.chars().count());
        let mut state = egui::text_edit::TextEditState::default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), id);
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    let text = TextEdit::singleline(&mut edit.text)
        .id(id)
        .margin(Margin::symmetric(7, 3))
        .align(egui::Align2::LEFT_CENTER)
        .min_size(rect.size())
        .desired_width(rect.width() - 14.0);
    // It takes no room of its own: the rows below it stay where they are.
    let mut cell = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    cell.spacing_mut().interact_size.y = ROW;
    cell.add(text).accessible_name("The cell that is typed into");
}

/// A text in a place of so many lines, whatever it says.
fn text_lines(ui: &mut Ui, name: &str, text: &str, rows: usize, ink: Color32) {
    let size = vec2(ui.available_width(), 19.0 * rows as f32);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    if text.is_empty() {
        return;
    }
    let font = FontId::new(BODY, FontFamily::Proportional);
    let one = text.replace(['\r', '\n'], " ");
    let mut job = egui::text::LayoutJob::simple(one, font, ink, rect.width());
    job.wrap.max_rows = rows;
    let galley = ui.painter().layout_job(job);
    let elided = galley.elided;
    ui.painter().galley(rect.min, galley, ink);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name}{text}")));
    if elided {
        response.on_hover_text(text);
    }
}
