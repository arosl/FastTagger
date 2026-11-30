//! The table of Inspect and Compare as the window holds it: its rows, what is selected, what was
//! changed and not staged yet. Plain state, with no window in it; reading and staging are the
//! worker's.
//!
//! Inspect has a row for each photo and one column, the field. Compare has a row for each field
//! and each tag, and a column for each photo. A row keeps its place in `rows`; sorting and
//! filtering only change the order in which rows are shown, so what is changed and staged never
//! depends on it (SPEC.md §11.4).

use fasttagger_core::model::{EditAction, FieldValue};
use fasttagger_core::plan::{self, TagKind};
use fasttagger_core::table::{
    CellEdit, CellEntry, CellOutcome, Comparison, FieldTable, Needle, TableCell, TableField, word_counts,
};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;

/// The most photos that Compare shows side by side (FPT: two to eight).
pub const MOST_COMPARED: usize = 8;

/// A photo of the table, and its place in the folder.
#[derive(Debug, Clone)]
pub struct Photo {
    pub index: usize,
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone)]
struct Draft {
    entry: CellEntry,
    /// The value that the cell showed when it was first changed.
    shown: FieldValue,
}

#[derive(Debug, Clone)]
struct Cell {
    read: TableCell,
    draft: Option<Draft>,
    /// What the value of a tag means, where that is known (`fasttagger_core::meanings`).
    meaning: Option<String>,
}

impl Cell {
    fn new(read: TableCell) -> Cell {
        Cell {
            read,
            draft: None,
            meaning: None,
        }
    }

    fn text(&self) -> String {
        match &self.draft {
            Some(draft) => draft.entry.text(),
            None => plan::display(&self.read.value),
        }
    }

    /// The text as the cell shows it: what the value means, where that is known and asked for.
    fn shown(&self, descriptive: bool) -> String {
        match &self.meaning {
            Some(meaning) if descriptive && self.draft.is_none() => meaning.clone(),
            _ => self.text(),
        }
    }

    /// The cell holds what is searched for, in its value or in the meaning that it shows.
    fn shows(&self, needle: &Needle, descriptive: bool) -> bool {
        self.has(needle)
            || (descriptive && self.draft.is_none() && self.meaning.as_ref().is_some_and(|m| needle.is_in_text(m)))
    }

    /// The value as it is changed, or `None` for an entry that adds to a value or takes away
    /// from it, or that is none.
    fn now(&self) -> Option<FieldValue> {
        let items = |items: &[String]| match items {
            [] => FieldValue::Missing,
            items => FieldValue::List(items.to_vec()),
        };
        match self.draft.as_ref().map(|draft| &draft.entry) {
            None => Some(self.read.value.clone()),
            Some(CellEntry::Copied(new) | CellEntry::Replaced(new)) => Some(items(new)),
            // Only keyword fields are edited, which hold lists.
            Some(CellEntry::Typed(text)) => match plan::parse_entry(text, TagKind::List) {
                Ok(EditAction::Set(value)) => Some(value),
                Ok(EditAction::Clear) => Some(FieldValue::Missing),
                _ => None,
            },
        }
    }

    fn has(&self, needle: &Needle) -> bool {
        match self.now() {
            Some(value) => needle.is_in(&value),
            None => needle.is_in_text(&self.text()),
        }
    }

    /// Changes the cell; a change to what it holds is none. `false` when it is read-only.
    fn change(&mut self, entry: CellEntry) -> bool {
        if self.read.read_only.is_some() {
            return false;
        }
        let shown = match self.draft.take() {
            Some(draft) => draft.shown,
            None => self.read.value.clone(),
        };
        let same = match &entry {
            CellEntry::Typed(text) => *text == plan::display(&shown),
            CellEntry::Copied(items) | CellEntry::Replaced(items) => match &shown {
                FieldValue::Missing => items.is_empty(),
                FieldValue::List(held) => held == items,
                _ => false,
            },
        };
        if !same {
            self.draft = Some(Draft { entry, shown });
        }
        true
    }
}

#[derive(Debug, Clone)]
struct Row {
    heads: Vec<String>,
    /// The place of its field among the fields of the settings; `None` for a tag of the files.
    field: Option<usize>,
    cells: Vec<Cell>,
}

impl Row {
    /// The photos do not all hold the same. A photo that cannot be read says nothing.
    fn differs(&self) -> bool {
        let mut read = self.cells.iter().filter(|cell| !cell.read.unreadable);
        let first = read.next().map(Cell::text);
        read.any(|cell| Some(cell.text()) != first)
    }
}

/// A cell as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellView {
    pub text: String,
    pub changed: bool,
    pub staged: bool,
    pub differs: bool,
    pub found: bool,
}

/// What an action on several cells did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Done {
    pub changed: usize,
    pub read_only: usize,
}

impl Done {
    fn count(&mut self, changed: bool) {
        if changed {
            self.changed += 1;
        } else {
            self.read_only += 1;
        }
    }
}

/// A place in the table as it is shown: the row among those that are shown, and the column.
pub type Place = (usize, usize);

#[derive(Debug, Default)]
pub struct Table {
    compare: bool,
    pub photos: Vec<Photo>,
    /// The place of each photo among them.
    places: HashMap<PathBuf, usize>,
    pub fields: Vec<TableField>,
    /// The field that Inspect shows.
    pub shown: Option<usize>,
    rows: Vec<Row>,
    /// The rows that are shown, in their order.
    order: Vec<usize>,
    /// The column that the rows are sorted by (the heads come first), and whether the order is
    /// reversed.
    sort: Option<(usize, bool)>,
    /// Compare's filter: only the fields of the settings, only what differs.
    pub only_fields: bool,
    pub only_differences: bool,
    /// The tags of Compare show what their values mean, where that is known. What differs is what
    /// is stored.
    pub descriptive: bool,
    pub current: Place,
    pub anchor: Place,
    needle: Needle,
    /// The number of the request whose answer fills the table.
    pub generation: u64,
    /// Changed cells are on their way to be staged.
    pub staging: bool,
}

impl Table {
    pub fn inspect(photos: Vec<Photo>) -> Table {
        let places = photos.iter().enumerate();
        Table {
            places: places.map(|(at, photo)| (photo.path.clone(), at)).collect(),
            photos,
            ..Table::default()
        }
    }

    pub fn compare(photos: Vec<Photo>) -> Table {
        Table {
            compare: true,
            ..Table::inspect(photos)
        }
    }

    pub fn is_compare(&self) -> bool {
        self.compare
    }

    pub fn has_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    /// The ID of the field that Inspect shows; empty for none.
    pub fn field_id(&self) -> String {
        let shown = self.shown.and_then(|at| self.fields.get(at));
        shown.map(|field| field.field_id.clone()).unwrap_or_default()
    }

    fn photo_of(&self, row: usize, column: usize) -> Option<&Photo> {
        self.photos.get(if self.compare { column } else { row })
    }

    fn field_of(&self, row: usize) -> Option<&TableField> {
        let at = if self.compare {
            self.rows.get(row)?.field
        } else {
            self.shown
        };
        self.fields.get(at?)
    }

    /// The rows arrived, at first or again. What was changed and not staged stays where its cell
    /// is still there; the number of changes whose cell is gone is returned.
    pub fn load_inspect(&mut self, read: FieldTable) -> usize {
        let drafts = self.take_drafts();
        self.fields = read.fields;
        self.shown = read.shown;
        self.rows = self
            .photos
            .iter()
            .zip(read.cells)
            .map(|(photo, cell)| Row {
                heads: vec![photo.name.clone()],
                field: None,
                cells: vec![Cell::new(cell)],
            })
            .collect();
        self.keep(drafts)
    }

    pub fn load_compare(&mut self, read: Comparison) -> usize {
        let drafts = self.take_drafts();
        let (fields, cells): (Vec<_>, Vec<_>) = read.fields.into_iter().unzip();
        let of_fields = cells.into_iter().enumerate().map(|(at, cells)| Row {
            heads: vec!["Field".to_string(), fields[at].label.clone()],
            field: Some(at),
            cells: cells.into_iter().map(Cell::new).collect(),
        });
        let on_disk = "This row shows a tag of the files as it is on disk. Keywords are changed in the rows of \
                       the fields, at the top.";
        let of_tags = read.tags.into_iter().map(|row| Row {
            heads: vec![row.group, row.tag],
            field: None,
            cells: row
                .values
                .into_iter()
                .zip(row.meanings)
                .map(|(value, meaning)| Cell {
                    meaning,
                    ..Cell::new(TableCell {
                        value: value.map_or(FieldValue::Missing, FieldValue::Text),
                        staged: false,
                        read_only: Some(on_disk.to_string()),
                        unreadable: false,
                    })
                })
                .collect(),
        });
        self.rows = of_fields.chain(of_tags).collect();
        // The photos that cannot be read say nothing in the rows of the tags either.
        let unreadable: Vec<bool> = self.rows.first().map_or(Vec::new(), |row| {
            row.cells.iter().map(|cell| cell.read.unreadable).collect()
        });
        for row in &mut self.rows {
            for (cell, unreadable) in row.cells.iter_mut().zip(&unreadable) {
                cell.read.unreadable = *unreadable;
            }
        }
        self.fields = fields;
        self.keep(drafts)
    }

    /// What was changed and not staged, with the photo and the field of each cell.
    fn take_drafts(&mut self) -> Vec<(PathBuf, String, Draft)> {
        let mut drafts = Vec::new();
        for row in 0..self.rows.len() {
            for column in 0..self.rows[row].cells.len() {
                let Some(draft) = self.rows[row].cells[column].draft.take() else {
                    continue;
                };
                if let (Some(photo), Some(field)) = (self.photo_of(row, column), self.field_of(row)) {
                    drafts.push((photo.path.clone(), field.field_id.clone(), draft));
                }
            }
        }
        drafts
    }

    fn keep(&mut self, drafts: Vec<(PathBuf, String, Draft)>) -> usize {
        let mut gone = 0;
        for (path, field_id, draft) in drafts {
            match self.cell_of(&path, &field_id) {
                Some(cell) => cell.draft = Some(draft),
                None => gone += 1,
            }
        }
        self.arrange();
        gone
    }

    fn cell_of(&mut self, path: &std::path::Path, field_id: &str) -> Option<&mut Cell> {
        let photo = *self.places.get(path)?;
        let (row, column) = if self.compare {
            let field = self.fields.iter().position(|field| field.field_id == field_id)?;
            (self.rows.iter().position(|row| row.field == Some(field))?, photo)
        } else {
            ((self.field_id() == field_id).then_some(photo)?, 0)
        };
        self.rows.get_mut(row)?.cells.get_mut(column)
    }

    /// Filters and sorts the rows. The current cell stays the current one.
    pub fn arrange(&mut self) {
        let current = self.order.get(self.current.0).copied();
        self.order = (0..self.rows.len())
            .filter(|at| {
                let row = &self.rows[*at];
                let of_settings = !self.compare || !self.only_fields || row.field.is_some();
                of_settings && (!self.compare || !self.only_differences || row.differs())
            })
            .collect();
        if let Some((column, reversed)) = self.sort {
            let key = |at: &usize| {
                let row = &self.rows[*at];
                match column.checked_sub(row.heads.len()) {
                    None => row.heads[column].to_lowercase(),
                    Some(cell) => row
                        .cells
                        .get(cell)
                        .map(|cell| cell.shown(self.descriptive))
                        .unwrap_or_default()
                        .to_lowercase(),
                }
            };
            // Rows with the same text keep their order, forwards and backwards.
            if reversed {
                self.order.sort_by_cached_key(|at| Reverse(key(at)));
            } else {
                self.order.sort_by_cached_key(key);
            }
        }
        let row = current.and_then(|row| self.order.iter().position(|at| *at == row));
        let column = self.current.1.min(self.columns().saturating_sub(1));
        self.current = (row.unwrap_or(0), column);
        self.anchor = self.current;
    }

    pub fn sort_by(&mut self, column: usize) {
        let reversed = self.sort.is_some_and(|(by, reversed)| by == column && !reversed);
        self.sort = Some((column, reversed));
        self.arrange();
    }

    /// How many rows are shown.
    pub fn height(&self) -> usize {
        self.order.len()
    }

    pub fn columns(&self) -> usize {
        if self.compare { self.photos.len() } else { 1 }
    }

    fn cell(&self, (at, column): Place) -> Option<&Cell> {
        self.rows.get(*self.order.get(at)?)?.cells.get(column)
    }

    fn cell_mut(&mut self, (at, column): Place) -> Option<&mut Cell> {
        self.rows.get_mut(*self.order.get(at)?)?.cells.get_mut(column)
    }

    pub fn heads(&self, at: usize) -> &[String] {
        self.order.get(at).map_or(&[], |row| &self.rows[*row].heads)
    }

    /// The photo of a cell.
    pub fn photo(&self, (at, column): Place) -> Option<&Photo> {
        self.photo_of(*self.order.get(at)?, column)
    }

    pub fn text(&self, place: Place) -> String {
        self.cell(place)
            .map(|cell| cell.shown(self.descriptive))
            .unwrap_or_default()
    }

    /// The text of a cell as it is stored, where the cell shows what it means.
    pub fn stored(&self, place: Place) -> Option<String> {
        let cell = self.cell(place)?;
        (self.descriptive && cell.draft.is_none() && cell.meaning.is_some()).then(|| cell.text())
    }

    pub fn read_only(&self, place: Place) -> Option<&str> {
        self.cell(place)?.read.read_only.as_deref()
    }

    pub fn views(&self, at: usize) -> Vec<CellView> {
        let Some(row) = self.order.get(at).map(|row| &self.rows[*row]) else {
            return Vec::new();
        };
        let differs = self.compare && row.differs();
        let view = |cell: &Cell| CellView {
            text: cell.shown(self.descriptive),
            changed: cell.draft.is_some(),
            staged: cell.read.staged,
            differs: differs && !cell.read.unreadable,
            found: cell.shows(&self.needle, self.descriptive),
        };
        row.cells.iter().map(view).collect()
    }

    /// The first and the last cell of the selection.
    pub fn selection(&self) -> (Place, Place) {
        let (a, b) = (self.anchor, self.current);
        ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)))
    }

    fn selected(&self) -> Vec<Place> {
        let (first, last) = self.selection();
        let rows = first.0..=last.0;
        rows.flat_map(|row| (first.1..=last.1).map(move |column| (row, column)))
            .collect()
    }

    /// Makes a cell the current one; with `extend`, the selection reaches to it.
    pub fn select(&mut self, (at, column): Place, extend: bool) {
        self.current = (
            at.min(self.height().saturating_sub(1)),
            column.min(self.columns().saturating_sub(1)),
        );
        if !extend {
            self.anchor = self.current;
        }
    }

    /// Selects the whole of the current column.
    pub fn select_column(&mut self) {
        self.anchor = (0, self.current.1);
        self.current = (self.height().saturating_sub(1), self.current.1);
    }

    /// A key of the table; `page` is the number of rows on screen.
    pub fn key(&mut self, name: &str, extend: bool, page: usize) -> bool {
        let (at, column) = self.current;
        let place = match name {
            "up" => (at.saturating_sub(1), column),
            "down" => (at + 1, column),
            "left" => (at, column.saturating_sub(1)),
            "right" => (at, column + 1),
            "home" => (0, column),
            "end" => (usize::MAX, column),
            "page-up" => (at.saturating_sub(page), column),
            "page-down" => (at.saturating_add(page), column),
            _ => return false,
        };
        self.select(place, extend);
        true
    }

    /// What is typed into the current cell.
    #[cfg(test)]
    fn type_into(&mut self, text: &str) -> bool {
        self.cell_id(self.current)
            .is_some_and(|(photo, field_id)| self.type_at(&photo, &field_id, text))
    }

    /// The column that the rows are sorted by, and whether the order is reversed.
    pub fn sorted(&self) -> Option<(usize, bool)> {
        self.sort
    }

    /// The photo and the field of a cell; `None` for a tag of the files.
    pub fn cell_id(&self, (at, column): Place) -> Option<(PathBuf, String)> {
        let row = *self.order.get(at)?;
        let (photo, field) = (self.photo_of(row, column)?, self.field_of(row)?);
        Some((photo.path.clone(), field.field_id.clone()))
    }

    /// What is typed into the cell of this photo and field, also when the filter hides it by now.
    pub fn type_at(&mut self, photo: &std::path::Path, field_id: &str, text: &str) -> bool {
        self.cell_of(photo, field_id)
            .is_some_and(|cell| cell.text() == text || cell.change(CellEntry::Typed(text.to_string())))
    }

    /// Searches from the cell after the current one, row by row, to the end and from the start
    /// (FPT: "starts at the selected cell and wraps around"). In Compare, a tag is found by its
    /// name too. Makes what was found the current cell.
    pub fn find(&mut self, text: &str) -> bool {
        self.needle = Needle::new(text);
        let (columns, all) = (self.columns(), self.columns() * self.height());
        let start = self.current.0 * columns + self.current.1;
        let found = (1..=all).map(|step| (start + step) % all).find_map(|at| {
            let place = (at / columns, at % columns);
            let named = || {
                self.compare && place.1 == 0 && {
                    let names = self.heads(place.0);
                    names.last().is_some_and(|tag| self.needle.is_in_text(tag))
                }
            };
            let cell = self.cell(place)?;
            (cell.shows(&self.needle, self.descriptive) || named()).then_some(place)
        });
        if let Some(place) = found {
            self.select(place, false);
        }
        found.is_some()
    }

    /// Goes to the first cell that holds a word (FPT: a click in the word frequency table).
    pub fn find_first(&mut self, text: &str) -> bool {
        let before = self.current;
        let last = self.height().saturating_sub(1);
        self.current = (last, self.columns().saturating_sub(1));
        let found = self.find(text);
        if !found {
            self.current = before;
        }
        found
    }

    fn replace_in(&mut self, places: &[Place], search: &str, with: &str) -> Done {
        self.needle = Needle::new(search);
        let needle = self.needle.clone();
        let mut done = Done::default();
        for place in places {
            let Some(cell) = self.cell_mut(*place) else { continue };
            let Some(FieldValue::List(items)) = cell.now() else {
                continue;
            };
            let Some(new) = needle.replaced(&items, with) else {
                continue;
            };
            // On top of what was typed or copied, which replaces the whole value.
            let whole = matches!(
                cell.draft.as_ref().map(|draft| &draft.entry),
                Some(CellEntry::Typed(_) | CellEntry::Copied(_))
            );
            let entry = if whole {
                CellEntry::Copied(new)
            } else {
                CellEntry::Replaced(new)
            };
            done.count(cell.change(entry));
        }
        done
    }

    /// Replaces in the selected cells.
    pub fn replace(&mut self, search: &str, with: &str) -> Done {
        let places = self.selected();
        self.replace_in(&places, search, with)
    }

    /// Replaces in every cell that is shown.
    pub fn replace_all(&mut self, search: &str, with: &str) -> Done {
        let columns = self.columns();
        let places: Vec<Place> = (0..self.height())
            .flat_map(|row| (0..columns).map(move |column| (row, column)))
            .collect();
        self.replace_in(&places, search, with)
    }

    /// The selected cells as text: a line for each row, a tab between columns.
    pub fn copied(&self) -> String {
        let (first, last) = self.selection();
        let line = |row: usize| -> String {
            let texts: Vec<String> = (first.1..=last.1).map(|column| self.text((row, column))).collect();
            // A line break or a tab in a value would be another cell.
            let one = |text: &String| text.replace(['\n', '\r', '\t'], " ");
            texts.iter().map(one).collect::<Vec<String>>().join("\t")
        };
        let lines: Vec<String> = (first.0..=last.0).map(line).collect();
        lines.join("\n")
    }

    /// Puts text into the cells from the first selected one on; one value alone goes into every
    /// selected cell.
    pub fn paste(&mut self, text: &str) -> Done {
        let text = text.strip_suffix('\n').unwrap_or(text);
        let lines: Vec<Vec<&str>> = text
            .split('\n')
            .map(|line| line.trim_end_matches('\r').split('\t').collect())
            .collect();
        let mut entries: Vec<(Place, &str)> = Vec::new();
        match lines.as_slice() {
            [line] if line.len() == 1 => entries.extend(self.selected().into_iter().map(|place| (place, line[0]))),
            lines => {
                let (first, _) = self.selection();
                for (row, line) in lines.iter().enumerate() {
                    for (column, text) in line.iter().enumerate() {
                        entries.push(((first.0 + row, first.1 + column), text));
                    }
                }
            }
        }
        let mut done = Done::default();
        for (place, text) in entries {
            if let Some(cell) = self.cell_mut(place) {
                done.count(cell.text() == text || cell.change(CellEntry::Typed(text.to_string())));
            }
        }
        done
    }

    /// Copies the selected values to the same rows of another photo, or of all others.
    pub fn copy_to(&mut self, target: Option<usize>) -> Done {
        let (first, last) = self.selection();
        let column = self.current.1;
        let mut done = Done::default();
        for row in first.0..=last.0 {
            let Some(from) = self.cell((row, column)) else { continue };
            let entry = match from.now() {
                Some(FieldValue::List(items)) => CellEntry::Copied(items),
                Some(FieldValue::Missing) => CellEntry::Copied(Vec::new()),
                // An entry that adds or removes does the same in the other photo.
                None => CellEntry::Typed(from.text()),
                // Only keywords are copied; the target's own reason says so.
                Some(FieldValue::Text(_) | FieldValue::Unsupported(_)) => {
                    done.read_only += 1;
                    continue;
                }
            };
            for other in (0..self.columns()).filter(|other| *other != column) {
                if target.is_none_or(|target| target == other)
                    && let Some(cell) = self.cell_mut((row, other))
                {
                    done.count(cell.change(entry.clone()));
                }
            }
        }
        done
    }

    /// How often each word is in the column of Inspect, what is changed included.
    pub fn words(&self) -> Vec<(String, usize)> {
        let values: Vec<FieldValue> = self
            .rows
            .iter()
            .flat_map(|row| &row.cells)
            .filter_map(Cell::now)
            .collect();
        word_counts(values.iter())
    }

    /// How many cells are changed and not staged.
    pub fn changed(&self) -> usize {
        let cells = self.rows.iter().flat_map(|row| &row.cells);
        cells.filter(|cell| cell.draft.is_some()).count()
    }

    pub fn discard(&mut self) {
        for cell in self.rows.iter_mut().flat_map(|row| &mut row.cells) {
            cell.draft = None;
        }
    }

    /// The changed cells, to be staged.
    pub fn edits(&self) -> Vec<CellEdit> {
        let mut edits = Vec::new();
        for (at, row) in self.rows.iter().enumerate() {
            for (column, cell) in row.cells.iter().enumerate() {
                if let (Some(draft), Some(photo), Some(field)) =
                    (&cell.draft, self.photo_of(at, column), self.field_of(at))
                {
                    edits.push(CellEdit {
                        photo: photo.path.clone(),
                        field_id: field.field_id.clone(),
                        shown: draft.shown.clone(),
                        entry: draft.entry.clone(),
                    });
                }
            }
        }
        edits
    }

    /// The changes that were staged, or that were none, are not changes any more. The others stay
    /// in their cells.
    pub fn staged(&mut self, outcomes: &[(CellEdit, CellOutcome)]) {
        for (edit, outcome) in outcomes {
            if !matches!(outcome, CellOutcome::NotStaged(_))
                && let Some(cell) = self.cell_of(&edit.photo, &edit.field_id)
            {
                cell.draft = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> FieldValue {
        match items {
            [] => FieldValue::Missing,
            items => FieldValue::List(items.iter().map(|item| item.to_string()).collect()),
        }
    }

    fn read(value: FieldValue) -> TableCell {
        TableCell {
            value,
            staged: false,
            read_only: None,
            unreadable: false,
        }
    }

    fn field(id: &str, read_only: bool) -> TableField {
        TableField {
            field_id: id.to_string(),
            label: id.to_uppercase(),
            read_only: read_only.then(|| "read-only".to_string()),
        }
    }

    fn photos(count: usize) -> Vec<Photo> {
        let photo = |index: usize| Photo {
            index,
            path: PathBuf::from(format!("/photos/{index}.jpg")),
            name: format!("{index}.jpg"),
        };
        (0..count).map(photo).collect()
    }

    fn field_table(cells: Vec<TableCell>) -> FieldTable {
        FieldTable {
            fields: vec![field("title", true), field("keywords", false)],
            shown: Some(1),
            cells,
        }
    }

    fn inspecting(values: &[&[&str]]) -> Table {
        let mut table = Table::inspect(photos(values.len()));
        table.load_inspect(field_table(values.iter().map(|items| read(list(items))).collect()));
        table
    }

    fn column(table: &Table) -> Vec<String> {
        (0..table.height()).map(|at| table.text((at, 0))).collect()
    }

    #[test]
    fn sorting_puts_blanks_on_top_and_keeps_the_cell_and_what_was_changed() {
        let mut table = inspecting(&[&["b"], &["a"], &[], &["C"]]);
        table.select((1, 0), false);
        assert!(table.type_into("z"));
        table.sort_by(1);
        assert_eq!(column(&table), ["", "b;", "C;", "z"]);
        assert_eq!(table.current, (3, 0), "the cell that was current is current");
        table.sort_by(1);
        assert_eq!(column(&table), ["z", "C;", "b;", ""]);
        table.sort_by(0);
        assert_eq!(column(&table), ["b;", "z", "", "C;"]);
        let edits = table.edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].photo, PathBuf::from("/photos/1.jpg"));
        assert_eq!(edits[0].shown, list(&["a"]));
    }

    #[test]
    fn what_is_typed_goes_into_its_cell_wherever_that_is_shown() {
        let mut table = inspecting(&[&["b"], &["a"]]);
        let (photo, field_id) = table.cell_id((0, 0)).unwrap();
        table.sort_by(1);
        assert_eq!(table.sorted(), Some((1, false)));
        assert!(table.type_at(&photo, &field_id, "typed"));
        assert_eq!(column(&table), ["a;", "typed"]);
        assert!(!table.type_at(&photo, "another field", "typed"));
        assert!(!table.type_at(std::path::Path::new("/photos/gone.jpg"), &field_id, "typed"));
        // Also where the filter hides it; a tag of the files is no such cell.
        let mut table = comparing();
        let (photo, field_id) = table.cell_id((1, 0)).unwrap();
        let tags = (0..table.height()).filter(|at| table.cell_id((*at, 0)).is_none());
        assert_eq!(tags.count(), table.height() - table.fields.len());
        // The first photo now holds the same as the second, so the filter hides the row.
        assert!(table.type_at(&photo, &field_id, "b; c;"));
        table.only_differences = true;
        table.only_fields = true;
        table.arrange();
        assert_eq!(table.height(), 0);
        assert!(table.type_at(&photo, &field_id, "typed"));
        assert_eq!(table.edits().len(), 1);
        assert_eq!(table.edits()[0].entry, CellEntry::Typed("typed".to_string()));
    }

    #[test]
    fn a_change_back_to_what_the_photo_holds_is_none() {
        let mut table = inspecting(&[&["a", "b"]]);
        assert!(table.type_into("x"));
        assert_eq!(table.changed(), 1);
        assert!(table.type_into("a; b;"));
        assert_eq!(table.changed(), 0);
        assert_eq!(table.replace_all("a;", "c;").changed, 1);
        assert_eq!(table.replace_all("c;", "a;").changed, 1);
        assert_eq!(table.changed(), 0);
    }

    #[test]
    fn search_wraps_around_from_the_current_cell() {
        let mut table = inspecting(&[&["dog"], &["cat"], &["Dog", "ox"], &["cow"]]);
        assert!(table.find("DOG"));
        assert_eq!(table.current, (2, 0));
        assert!(table.find("dog"));
        assert_eq!(table.current, (0, 0));
        assert!(table.find("cow"));
        assert!(table.find("cow"), "the only one is found again");
        assert_eq!(table.current, (3, 0));
        assert!(!table.find("horse"));
        assert_eq!(table.current, (3, 0));
        assert!(table.find_first("dog;"));
        assert_eq!(table.current, (0, 0));
        assert!(table.views(0)[0].found && table.views(2)[0].found && !table.views(1)[0].found);
        assert!(!table.find_first("horse;"));
        assert_eq!(table.current, (0, 0));
        assert!(!Table::inspect(Vec::new()).find("x"));
    }

    #[test]
    fn replace_works_in_the_selection_and_replace_all_everywhere() {
        let mut table = inspecting(&[&["dog"], &["dog", "ox"], &["Dog"], &[]]);
        table.select((0, 0), false);
        assert_eq!(
            table.replace("dog;", "cat;"),
            Done {
                changed: 1,
                read_only: 0
            }
        );
        assert_eq!(column(&table), ["cat;", "dog; ox;", "Dog;", ""]);
        assert_eq!(
            table.replace_all("dog;", "cat;"),
            Done {
                changed: 1,
                read_only: 0
            }
        );
        assert_eq!(column(&table), ["cat;", "cat; ox;", "Dog;", ""], "case counts");
        assert!(matches!(table.edits()[1].entry, CellEntry::Replaced(_)));

        // Read-only cells are counted and left as they are.
        let mut cells = vec![read(list(&["dog"])), read(list(&["dog"]))];
        cells[1].read_only = Some("a sidecar".to_string());
        let mut table = Table::inspect(photos(2));
        table.load_inspect(field_table(cells));
        assert_eq!(
            table.replace_all("dog", "cat"),
            Done {
                changed: 1,
                read_only: 1
            }
        );
        assert_eq!(column(&table), ["cat;", "dog;"]);

        // On top of typed text it is a change of the whole value; an entry that adds is left.
        let mut table = inspecting(&[&["a"], &["a"]]);
        table.type_into("dog; a");
        table.select((1, 0), false);
        table.type_into("+++dog");
        assert_eq!(table.replace_all("dog", "cat").changed, 1);
        assert_eq!(column(&table), ["cat; a;", "+++dog"]);
        assert!(matches!(table.edits()[0].entry, CellEntry::Copied(_)));
    }

    #[test]
    fn groups_of_cells_are_copied_and_pasted() {
        let mut table = inspecting(&[&["a"], &["b", "c"], &[], &["d"]]);
        table.select((0, 0), false);
        table.key("down", true, 10);
        assert_eq!(table.copied(), "a;\nb; c;");
        table.select((2, 0), false);
        assert_eq!(table.paste("a;\r\nb; c;\n").changed, 2);
        assert_eq!(column(&table), ["a;", "b; c;", "a;", "b; c;"]);
        // Past the end there is nothing; one value goes into every selected cell.
        table.select((3, 0), false);
        assert_eq!(
            table.paste("x\ny"),
            Done {
                changed: 1,
                read_only: 0
            }
        );
        table.select_column();
        assert_eq!(table.paste("all").changed, 4);
        assert_eq!(column(&table), ["all"; 4]);
        table.discard();
        assert_eq!(table.changed(), 0);
    }

    #[test]
    fn keys_stay_inside_the_table() {
        let mut table = inspecting(&[&["a"], &["b"], &["c"]]);
        for (key, expected) in [
            ("up", 0),
            ("down", 1),
            ("end", 2),
            ("down", 2),
            ("page-up", 0),
            ("page-down", 2),
            ("home", 0),
            ("left", 0),
            ("right", 0),
        ] {
            assert!(table.key(key, false, 5));
            assert_eq!(table.current, (expected, 0), "{key}");
        }
        assert!(!table.key("other", false, 5));
        let mut empty = Table::inspect(Vec::new());
        assert!(empty.key("end", false, 5));
        assert_eq!(empty.current, (0, 0));
        assert_eq!(empty.paste("x"), Done::default());
        assert_eq!(empty.copied(), "");
    }

    #[test]
    fn what_is_changed_stays_when_the_rows_are_read_again() {
        let mut table = inspecting(&[&["a"], &["b"]]);
        table.type_into("mine");
        let again = |values: [&[&str]; 2]| field_table(values.map(|items| read(list(items))).to_vec());
        // Another FastTagger staged an edit of this photo: the change keeps the value that it
        // was made on, so that it is not staged over that edit.
        assert_eq!(table.load_inspect(again([&["theirs"], &["b"]])), 0);
        assert_eq!(column(&table), ["mine", "b;"]);
        assert_eq!(table.edits()[0].shown, list(&["a"]));
        table.type_into("mine again");
        assert_eq!(table.edits()[0].shown, list(&["a"]));
        // The field is gone: so is the change, and that is counted.
        let other = FieldTable {
            shown: Some(0),
            ..again([&[], &[]])
        };
        assert_eq!(table.load_inspect(other), 1);
        assert_eq!(table.changed(), 0);
    }

    #[test]
    fn only_what_was_staged_is_not_a_change_any_more() {
        let mut table = inspecting(&[&["a"], &["b"], &["c"]]);
        assert_eq!(table.replace_all("a", "x").changed, 1);
        table.select((1, 0), false);
        table.type_into("y");
        let edits = table.edits();
        let refused = fasttagger_core::Error::internal("no");
        let outcomes = vec![
            (edits[0].clone(), CellOutcome::Staged),
            (edits[1].clone(), CellOutcome::NotStaged(refused.into())),
        ];
        table.staged(&outcomes);
        assert_eq!(column(&table), ["a;", "y", "c;"]);
        assert_eq!(table.changed(), 1);
    }

    #[test]
    fn words_count_what_is_changed() {
        let mut table = inspecting(&[&["zoo", "ape"], &["zoo"], &[]]);
        let words = |table: &Table| -> Vec<String> {
            let words = table.words().into_iter();
            words.map(|(word, count)| format!("{word} {count}")).collect()
        };
        assert_eq!(words(&table), ["ape; 1", "zoo; 2"]);
        table.replace_all("zoo;", "park;");
        assert_eq!(words(&table), ["ape; 1", "park; 2"]);
    }

    fn comparing() -> Table {
        let mut table = Table::compare(photos(3));
        let gone = TableCell {
            value: FieldValue::Unsupported("gone".to_string()),
            staged: false,
            read_only: Some("gone".to_string()),
            unreadable: true,
        };
        let read_only = |text: &str| TableCell {
            read_only: Some("only keywords".to_string()),
            ..read(FieldValue::Text(text.to_string()))
        };
        table.load_compare(Comparison {
            fields: vec![
                (
                    field("title", true),
                    vec![read_only("same"), read_only("same"), gone.clone()],
                ),
                (
                    field("keywords", false),
                    vec![read(list(&["a"])), read(list(&["b", "c"])), gone],
                ),
            ],
            tags: vec![
                fasttagger_core::table::ComparedTag {
                    group: "EXIF:IFD0".to_string(),
                    tag: "Model".to_string(),
                    values: vec![Some("X1".to_string()), Some("X1".to_string()), None],
                    meanings: vec![None; 3],
                },
                fasttagger_core::table::ComparedTag {
                    group: "IPTC".to_string(),
                    tag: "Keywords".to_string(),
                    values: vec![Some("a".to_string()), None, None],
                    meanings: vec![None; 3],
                },
            ],
        });
        table
    }

    #[test]
    fn compare_shows_what_values_mean_and_what_differs_is_what_is_stored() {
        let mut table = Table::compare(photos(3));
        let some = |text: &str| Some(text.to_string());
        table.load_compare(Comparison {
            fields: Vec::new(),
            tags: vec![
                fasttagger_core::table::ComparedTag {
                    group: "EXIF:ExifIFD".to_string(),
                    tag: "ColorSpace".to_string(),
                    values: vec![some("1"), some("65535"), some("7")],
                    meanings: vec![some("sRGB"), some("Uncalibrated"), None],
                },
                fasttagger_core::table::ComparedTag {
                    group: "EXIF:IFD0".to_string(),
                    tag: "Orientation".to_string(),
                    values: vec![some("1"), some("1"), some("1")],
                    meanings: vec![some("Horizontal (normal)"); 3],
                },
            ],
        });
        let texts =
            |table: &Table, at: usize| -> Vec<String> { table.views(at).into_iter().map(|view| view.text).collect() };
        assert_eq!(texts(&table, 0), ["1", "65535", "7"]);
        assert_eq!(table.stored((0, 0)), None);
        assert!(!table.find("srgb"), "what is not shown is not found");
        table.descriptive = true;
        assert_eq!(texts(&table, 0), ["sRGB", "Uncalibrated", "7"]);
        assert_eq!(table.text((0, 1)), "Uncalibrated");
        assert_eq!(table.stored((0, 1)).as_deref(), Some("65535"));
        assert_eq!(
            table.stored((0, 2)),
            None,
            "a value without a meaning is shown as stored"
        );
        assert!(table.find("srgb"));
        assert_eq!(table.current, (0, 0));
        assert!(table.views(0)[0].found);
        let differs = |table: &Table| -> Vec<bool> { (0..2).map(|at| table.views(at)[0].differs).collect() };
        assert_eq!(differs(&table), [true, false]);
        // Sorted by what is shown.
        table.sort_by(2);
        assert_eq!(table.heads(0)[1], "Orientation");
        table.descriptive = false;
        table.arrange();
        assert_eq!(table.heads(0)[1], "ColorSpace");
    }

    #[test]
    fn compare_marks_what_differs_among_the_photos_that_could_be_read() {
        let mut table = comparing();
        let differs: Vec<bool> = (0..4).map(|at| table.views(at)[0].differs).collect();
        assert_eq!(differs, [false, true, false, true]);
        assert!(!table.views(1)[2].differs, "nothing is known of this photo");
        table.only_differences = true;
        table.arrange();
        assert_eq!(table.height(), 2);
        table.only_fields = true;
        table.arrange();
        assert_eq!((table.height(), table.heads(0)[1].as_str()), (1, "KEYWORDS"));
        table.only_differences = false;
        table.arrange();
        assert_eq!(table.height(), 2);
    }

    #[test]
    fn compare_copies_keywords_to_the_other_photos_and_nothing_else() {
        let mut table = comparing();
        // Of the two other photos one cannot be read.
        table.select((1, 1), false);
        assert_eq!(
            table.copy_to(None),
            Done {
                changed: 1,
                read_only: 1
            }
        );
        assert_eq!(table.text((1, 0)), "b; c;");
        assert!(!table.views(1)[0].differs, "what is changed counts");
        // To one photo; a field that does not hold keywords is not copied.
        table.discard();
        table.select((0, 0), false);
        table.select((1, 0), true);
        assert_eq!(
            table.copy_to(Some(1)),
            Done {
                changed: 1,
                read_only: 1
            }
        );
        assert_eq!((table.text((0, 1)), table.text((1, 1))), ("same".into(), "a;".into()));
        let edits = table.edits();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].photo, PathBuf::from("/photos/1.jpg"));
        assert_eq!(edits[0].shown, list(&["b", "c"]));
        // A row of a tag is never changed.
        table.select((3, 0), false);
        assert!(!table.type_into("x"));
        assert_eq!(table.copy_to(None).changed, 0);
        assert!(table.read_only((3, 0)).is_some());
        assert_eq!(
            table.replace_all("a", "x"),
            Done {
                changed: 2,
                read_only: 0
            }
        );
    }

    #[test]
    fn compare_finds_values_and_tags_by_name() {
        let mut table = comparing();
        assert!(table.find("model"));
        assert_eq!(table.current, (2, 0));
        assert!(table.find("b;"));
        assert_eq!(table.current, (1, 1));
        table.sort_by(1);
        let tags: Vec<&str> = (0..4).map(|at| table.heads(at)[1].as_str()).collect();
        assert_eq!(tags, ["KEYWORDS", "Keywords", "Model", "TITLE"]);
        assert_eq!(table.current, (0, 1));
    }
}
