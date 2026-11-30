//! The thumbnail grid's data (SPEC.md §11.4): which photos are selected, where they lie, and their
//! pictures. The selection is kept here, by photo index; it does not depend on which cells happen
//! to be on screen.

use eframe::egui::TextureHandle;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// A move of the keyboard cursor (FPT's keys: arrows, Home, End; with Shift they select).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Up or down by this many rows (Page Up and Page Down: the rows that fit on screen).
    PageUp(usize),
    PageDown(usize),
}

/// Where the photos lie in the grid: in rows of so many cells, one after the other. With the open
/// folders in groups, each group begins with a cell of its own, its heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    columns: usize,
    /// For each group: its first photo, and its name. A group has at least one photo.
    headings: Vec<(usize, String)>,
}

impl Default for Places {
    fn default() -> Places {
        Places {
            columns: 1,
            headings: Vec::new(),
        }
    }
}

impl Places {
    #[cfg(test)]
    fn new(columns: usize) -> Places {
        Places {
            columns,
            ..Places::default()
        }
    }

    /// The cell of a photo.
    fn cell_of(&self, photo: usize) -> usize {
        photo + self.headings.partition_point(|(first, _)| *first <= photo)
    }

    /// How many groups begin at this cell or before it.
    fn headings_to(&self, cell: usize) -> usize {
        let (mut from, mut to) = (0, self.headings.len());
        while from < to {
            let middle = usize::midpoint(from, to);
            match self.headings.get(middle) {
                Some((first, _)) if first + middle <= cell => from = middle + 1,
                _ => to = middle,
            }
        }
        from
    }

    /// The name of the group that begins at this cell.
    fn heading_at(&self, cell: usize) -> Option<&String> {
        let at = self.headings_to(cell).checked_sub(1)?;
        let (first, name) = self.headings.get(at)?;
        (first + at == cell).then_some(name)
    }

    /// The photo of this cell, or the first one after it.
    fn photo_from(&self, cell: usize) -> usize {
        match self.heading_at(cell) {
            Some(_) => cell + 1 - self.headings_to(cell),
            None => cell - self.headings_to(cell),
        }
    }

    /// The photo so many rows below or above `photo`, in its column. Where that is the heading of a
    /// group, its first photo is meant; on the way up, when that one is not above, the photo before
    /// the heading.
    fn moved(&self, photo: usize, rows: isize, count: usize) -> Option<usize> {
        let cell = self
            .cell_of(photo)
            .checked_add_signed(rows.checked_mul(isize::try_from(self.columns).ok()?)?)?;
        let target = self.photo_from(cell);
        let target = if rows < 0 && self.row_of(target) >= self.row_of(photo) {
            target.checked_sub(1)?
        } else {
            target
        };
        (target < count).then_some(target)
    }

    fn row_of(&self, photo: usize) -> usize {
        self.cell_of(photo) / self.columns
    }
}

/// Which photos of the open folder are selected. `anchor` is where a range starts; `cursor` is
/// the photo that the keyboard is on and that was selected last.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selection {
    selected: Vec<bool>,
    anchor: usize,
    cursor: usize,
}

impl Selection {
    /// The selection of a folder that was just opened: its first photo, if it has one.
    pub fn new(count: usize) -> Selection {
        let mut selected = vec![false; count];
        if let Some(first) = selected.first_mut() {
            *first = true;
        }
        Selection {
            selected,
            anchor: 0,
            cursor: 0,
        }
    }

    pub fn count(&self) -> usize {
        self.selected.len()
    }

    pub fn is_selected(&self, index: usize) -> bool {
        self.selected.get(index).copied().unwrap_or(false)
    }

    /// The photo the keyboard is on, if the folder has photos.
    pub fn cursor(&self) -> Option<usize> {
        (self.cursor < self.selected.len()).then_some(self.cursor)
    }

    /// The selected photos, in the order of the folder.
    pub fn indices(&self) -> Vec<usize> {
        (0..self.selected.len()).filter(|index| self.selected[*index]).collect()
    }

    /// The same selection after the folder changed: `came_from` has, for each photo of the new
    /// listing, its place in the old one. A photo that is gone is selected no more; when that
    /// leaves nothing, the photo at its place is selected.
    pub fn moved(&self, came_from: &[Option<usize>]) -> Selection {
        if self.selected.is_empty() {
            return Selection::new(came_from.len());
        }
        let now_at = |old: usize| came_from.iter().position(|from| *from == Some(old));
        // The photo itself, or the next one that is still there, or the last.
        let near = |old: usize| {
            now_at(old)
                .or_else(|| came_from.iter().position(|from| from.is_some_and(|from| from > old)))
                .unwrap_or(came_from.len().saturating_sub(1))
        };
        let mut selected: Vec<bool> = came_from
            .iter()
            .map(|from| from.is_some_and(|from| self.is_selected(from)))
            .collect();
        let cursor = near(self.cursor);
        if self.selected.contains(&true)
            && !selected.contains(&true)
            && let Some(at_cursor) = selected.get_mut(cursor)
        {
            *at_cursor = true;
        }
        Selection {
            selected,
            anchor: near(self.anchor),
            cursor,
        }
    }

    fn only(&mut self, index: usize) {
        self.selected.fill(false);
        self.selected[index] = true;
        self.anchor = index;
        self.cursor = index;
    }

    fn range_to(&mut self, index: usize) {
        self.selected.fill(false);
        let (from, to) = (self.anchor.min(index), self.anchor.max(index));
        self.selected[from..=to].fill(true);
        self.cursor = index;
    }

    /// A click on a photo: alone it selects that photo; with Ctrl it adds or removes it; with
    /// Shift it selects from the anchor to it.
    pub fn click(&mut self, index: usize, ctrl: bool, shift: bool) {
        if index >= self.selected.len() {
            return;
        }
        if shift {
            self.range_to(index);
        } else if ctrl {
            self.selected[index] = !self.selected[index];
            self.anchor = index;
            self.cursor = index;
        } else {
            self.only(index);
        }
    }

    /// A cursor key: it moves to the neighbour in the grid and selects it alone; with Shift it
    /// extends the selection from the anchor.
    pub fn key(&mut self, movement: Move, shift: bool, places: &Places) {
        let count = self.selected.len();
        if count == 0 {
            return;
        }
        let at = self.cursor.min(count - 1);
        // As many whole rows as there are, in the same column.
        let by_rows = |rows: usize, sign: isize| {
            (1..=rows)
                .rev()
                .filter_map(|rows| places.moved(at, sign * isize::try_from(rows).ok()?, count))
                .next()
                .unwrap_or(at)
        };
        let target = match movement {
            Move::Left => at.saturating_sub(1),
            Move::Right => (at + 1).min(count - 1),
            Move::Up => by_rows(1, -1),
            Move::Down => by_rows(1, 1),
            Move::Home => 0,
            Move::End => count - 1,
            Move::PageUp(rows) => by_rows(rows, -1),
            Move::PageDown(rows) => by_rows(rows, 1),
        };
        if shift {
            self.range_to(target);
        } else {
            self.only(target);
        }
    }

    /// Ctrl-A.
    pub fn select_all(&mut self) {
        self.selected.fill(true);
        self.anchor = 0;
        if !self.selected.is_empty() {
            self.cursor = self.selected.len() - 1;
        }
    }
}

/// What the grid shows of a photo besides its picture.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhotoCell {
    pub name: String,
    /// The photo can only be looked at (a link, a name that cannot be passed on).
    pub browse_only: bool,
    /// A file next to it looks like its XMP sidecar.
    pub sidecar: bool,
}

/// A cell of the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cell<'a> {
    /// A group of photos begins, with this name.
    Heading(&'a str),
    /// The photo at this place of the folder.
    Photo(usize),
}

/// A picture of a photo, and the edge that it was asked for with.
#[derive(Clone)]
pub struct Shown {
    pub texture: TextureHandle,
    pub edge: u32,
}

/// The photos of the open folders as the grid shows them.
#[derive(Default)]
pub struct Grid {
    photos: Vec<PhotoCell>,
    selection: Selection,
    places: Places,
    pictures: HashMap<usize, Shown>,
    /// Photos that cannot be shown, with the line that their cell says of why (`thumbs::cell_line`).
    failed: HashMap<usize, &'static str>,
    /// Photos whose small picture (the thumbnail in the file) was asked for and has not come yet.
    small_coming: HashSet<usize>,
    /// Photos whose larger picture failed while their small one was still on its way, with the edge that
    /// failed: the decoders work side by side, and the photo keeps its small picture if that one comes
    /// Until then the cell says nothing, and the small picture is still wanted; if it fails too,
    /// the cell says why.
    failed_unless_small: HashMap<usize, u32>,
    /// Photos that changed since their picture was made: it stays until the new one is there.
    stale: HashSet<usize>,
    /// Photos with staged edits.
    pending: HashSet<usize>,
    /// What is shown under the names, and of which photos it is up to date.
    labels: HashMap<usize, String>,
    fresh_labels: HashSet<usize>,
}

impl Grid {
    /// Shows other folders, with the first photo and the name of each group, if they are shown in
    /// groups.
    pub fn set_photos(&mut self, photos: Vec<PhotoCell>, headings: Vec<(usize, String)>) {
        self.places.headings = headings;
        self.selection = Selection::new(photos.len());
        self.photos = photos;
        self.pictures.clear();
        self.failed.clear();
        self.small_coming.clear();
        self.failed_unless_small.clear();
        self.stale.clear();
        self.pending.clear();
        self.labels.clear();
        self.fresh_labels.clear();
    }

    /// Shows the same folders after they changed. `came_from` has, for each photo, its place before
    /// and whether the file is still the same. The selection and the pictures go with the photos.
    pub fn replace_photos(
        &mut self,
        photos: Vec<PhotoCell>,
        headings: Vec<(usize, String)>,
        came_from: &[Option<(usize, bool)>],
    ) {
        self.places.headings = headings;
        let places: Vec<Option<usize>> = came_from.iter().map(|from| from.map(|(old, _)| old)).collect();
        self.selection = self.selection.moved(&places);
        self.photos = photos;
        let mut pictures = std::mem::take(&mut self.pictures);
        let failed = std::mem::take(&mut self.failed);
        // What waited for a small picture is asked for again at the new places.
        self.small_coming.clear();
        self.failed_unless_small.clear();
        let stale = std::mem::take(&mut self.stale);
        let mut labels = std::mem::take(&mut self.labels);
        let fresh = std::mem::take(&mut self.fresh_labels);
        self.pending.clear();
        for (index, from) in came_from.iter().enumerate() {
            let Some((old, same)) = *from else { continue };
            if let Some(label) = labels.remove(&old) {
                self.labels.insert(index, label);
                if same && fresh.contains(&old) {
                    self.fresh_labels.insert(index);
                }
            }
            if let Some(picture) = pictures.remove(&old) {
                self.pictures.insert(index, picture);
                if !same || stale.contains(&old) {
                    self.stale.insert(index);
                }
            } else if let Some(line) = failed.get(&old).filter(|_| same) {
                self.failed.insert(index, line);
            }
        }
    }

    pub fn count(&self) -> usize {
        self.photos.len()
    }

    pub fn photo(&self, index: usize) -> Option<&PhotoCell> {
        self.photos.get(index)
    }

    pub fn columns(&self) -> usize {
        self.places.columns
    }

    /// Other numbers of columns show the same photos in other rows.
    pub fn set_columns(&mut self, columns: usize) {
        self.places.columns = columns.max(1);
    }

    pub fn row_count(&self) -> usize {
        (self.photos.len() + self.places.headings.len()).div_ceil(self.places.columns)
    }

    /// The row that a photo lies in.
    pub fn row_of(&self, photo: usize) -> usize {
        self.places.row_of(photo)
    }

    /// The first photo in this row, or in a row below it; the number of photos when there is none.
    pub fn first_in_row(&self, row: usize) -> usize {
        let cell = row.saturating_mul(self.places.columns);
        self.places.photo_from(cell).min(self.photos.len())
    }

    /// The cells of a row; none where there is no such row.
    pub fn cells_of(&self, row: usize) -> Vec<Cell<'_>> {
        let count = self.photos.len() + self.places.headings.len();
        let first = row.saturating_mul(self.places.columns).min(count);
        let last = first.saturating_add(self.places.columns).min(count);
        (first..last)
            .map(|cell| match self.places.heading_at(cell) {
                Some(name) => Cell::Heading(name),
                None => Cell::Photo(self.places.photo_from(cell)),
            })
            .collect()
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// Changes the selection.
    pub fn select(&mut self, change: impl FnOnce(&mut Selection, &Places)) {
        change(&mut self.selection, &self.places);
    }

    /// The picture of a photo, also the old one of a photo that changed, until the new one is there.
    pub fn picture(&self, index: usize) -> Option<&Shown> {
        self.pictures.get(&index)
    }

    /// `Err`: the photo cannot be shown, with the line that its cell says of why. A smaller picture
    /// than the one that is there changes nothing, unless that one is of the photo as it was before.
    pub fn set_picture(&mut self, index: usize, picture: Result<Shown, &'static str>) {
        let stale = self.stale.remove(&index);
        self.failed_unless_small.remove(&index);
        match picture {
            Ok(picture) => {
                let better = |shown: &Shown| shown.edge > picture.edge;
                if !stale && self.pictures.get(&index).is_some_and(better) {
                    return;
                }
                self.failed.remove(&index);
                self.pictures.insert(index, picture);
            }
            Err(line) => {
                self.pictures.remove(&index);
                self.failed.insert(index, line);
            }
        }
    }

    /// The picture of the photo at this place is to be made again (it is shown turned otherwise now). The
    /// one that is there stays until then.
    pub fn renew_picture(&mut self, index: usize) {
        self.stale.insert(index);
    }

    /// The photo at this place is the same file under another path now. Its picture stays, but why it
    /// could not be shown was of the old path, where the file may have been gone already: it is asked
    /// for again.
    pub fn under_other_path(&mut self, index: usize) {
        self.failed.remove(&index);
        self.failed_unless_small.remove(&index);
    }

    /// The small picture of the photo at this place has been asked for.
    pub fn small_asked(&mut self, index: usize) {
        self.small_coming.insert(index);
    }

    pub fn small_coming(&self, index: usize) -> bool {
        self.small_coming.contains(&index)
    }

    /// A larger picture of the photo at this place failed at `edge` before its small one came: the cell
    /// waits for the small one ([`Grid::small_came`]).
    pub fn fail_unless_small(&mut self, index: usize, edge: u32) {
        self.failed_unless_small.insert(index, edge);
    }

    /// The answer for the small picture of the photo at this place is there: the larger edge that failed
    /// meanwhile, if one did.
    pub fn small_came(&mut self, index: usize) -> Option<u32> {
        self.small_coming.remove(&index);
        self.failed_unless_small.remove(&index)
    }

    pub fn has_failed(&self, index: usize) -> bool {
        self.failed.contains_key(&index)
    }

    /// Why the photo cannot be shown, in the one line of its cell.
    pub fn failure(&self, index: usize) -> Option<&'static str> {
        self.failed.get(&index).copied()
    }

    /// The photo shows its picture as it is now (or that it has none), at this edge or larger.
    pub fn has_picture(&self, index: usize, edge: u32) -> bool {
        let shown = |index| self.pictures.get(index).is_some_and(|shown| shown.edge >= edge);
        // A larger edge that failed is not asked for again; the small picture still is.
        let failed_larger = || {
            self.failed_unless_small
                .get(&index)
                .is_some_and(|failed| edge >= *failed)
        };
        !self.stale.contains(&index) && (self.failed.contains_key(&index) || shown(&index) || failed_larger())
    }

    /// Forgets the pictures outside `keep`, so that the window holds only those near what is on
    /// screen. (The thumbnail service keeps its own memory, within its budget.)
    pub fn keep_pictures(&mut self, keep: &Range<usize>) {
        self.pictures.retain(|index, _| keep.contains(index));
    }

    /// What is shown under the name of a photo, a line for each field.
    pub fn label(&self, index: usize) -> Option<&str> {
        self.labels.get(&index).map(String::as_str)
    }

    pub fn set_label(&mut self, index: usize, label: String) {
        self.fresh_labels.insert(index);
        self.labels.insert(index, label);
    }

    /// Whether the label of a photo is up to date.
    pub fn has_label(&self, index: usize) -> bool {
        self.fresh_labels.contains(&index)
    }

    /// Every label is to be read again. Those that are there stay until then, unless they are of
    /// other fields.
    pub fn renew_labels(&mut self, other_fields: bool) {
        self.fresh_labels.clear();
        if other_fields {
            self.labels.clear();
        }
    }

    /// Marks the photos that have staged edits.
    pub fn set_pending(&mut self, pending: HashSet<usize>) {
        self.pending = pending;
    }

    pub fn is_pending(&self, index: usize) -> bool {
        self.pending.contains(&index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_select_as_in_a_file_manager() {
        let mut selection = Selection::new(10);
        assert_eq!((selection.indices(), selection.cursor()), (vec![0], Some(0)));
        selection.click(4, false, false);
        assert_eq!(selection.indices(), [4]);
        // Ctrl adds and removes single photos.
        selection.click(7, true, false);
        selection.click(2, true, false);
        assert_eq!(selection.indices(), [2, 4, 7]);
        selection.click(4, true, false);
        assert_eq!(selection.indices(), [2, 7]);
        // Shift selects the range from the photo that was clicked last without Shift.
        selection.click(5, false, true);
        assert_eq!(selection.indices(), [4, 5]);
        selection.click(1, false, true);
        assert_eq!(selection.indices(), [1, 2, 3, 4], "the anchor stays");
        assert_eq!(selection.cursor(), Some(1));
        // A click outside the photos changes nothing.
        selection.click(10, false, false);
        assert_eq!(selection.indices(), [1, 2, 3, 4]);
    }

    #[test]
    fn the_cursor_keys_move_and_with_shift_they_select() {
        // Ten photos in rows of four: 0 1 2 3 / 4 5 6 7 / 8 9.
        let four = Places::new(4);
        let mut selection = Selection::new(10);
        selection.key(Move::Right, false, &four);
        selection.key(Move::Down, false, &four);
        assert_eq!((selection.indices(), selection.cursor()), (vec![5], Some(5)));
        selection.key(Move::Down, false, &four);
        assert_eq!(selection.indices(), [9]);
        selection.key(Move::Down, false, &four);
        assert_eq!(selection.indices(), [9], "there is no row below");
        selection.key(Move::Up, false, &four);
        selection.key(Move::Left, false, &four);
        assert_eq!(selection.indices(), [4]);
        // Shift extends from where the selection started, and shrinks again.
        selection.key(Move::Right, true, &four);
        selection.key(Move::Down, true, &four);
        assert_eq!(selection.indices(), [4, 5, 6, 7, 8, 9]);
        selection.key(Move::Up, true, &four);
        assert_eq!(selection.indices(), [4, 5]);
        selection.key(Move::Up, true, &four);
        assert_eq!(
            selection.indices(),
            [1, 2, 3, 4],
            "past the anchor it selects the other way"
        );
        // Home and End, plain and with Shift.
        selection.key(Move::End, true, &four);
        assert_eq!(selection.indices(), [4, 5, 6, 7, 8, 9]);
        selection.key(Move::Home, false, &four);
        assert_eq!(selection.indices(), [0]);
        selection.key(Move::Left, false, &four);
        selection.key(Move::Up, false, &four);
        assert_eq!(selection.indices(), [0], "the first photo is the first");
        selection.key(Move::End, false, &four);
        selection.key(Move::Home, true, &four);
        assert_eq!(selection.indices().len(), 10);
        // Page Down and Page Up move by rows, stay in their column and stop at the last row
        // that has one.
        selection.key(Move::Home, false, &four);
        selection.key(Move::Right, false, &four);
        selection.key(Move::PageDown(2), false, &four);
        assert_eq!(selection.indices(), [9]);
        selection.key(Move::PageDown(2), false, &four);
        assert_eq!(selection.indices(), [9]);
        selection.key(Move::Right, false, &four);
        selection.key(Move::PageUp(1), false, &four);
        assert_eq!(selection.indices(), [5]);
        selection.key(Move::Right, false, &four);
        selection.key(Move::PageDown(5), true, &four);
        assert_eq!(selection.indices(), [6], "there is no photo below this one");
        selection.key(Move::PageUp(5), true, &four);
        assert_eq!(selection.indices(), [2, 3, 4, 5, 6]);
        // Ctrl-A.
        let mut selection = Selection::new(3);
        selection.select_all();
        assert_eq!(selection.indices(), [0, 1, 2]);
        // An empty folder has no selection, and no key changes that.
        let mut empty = Selection::new(0);
        empty.key(Move::Down, true, &four);
        empty.select_all();
        assert_eq!((empty.indices(), empty.cursor()), (vec![], None));
    }

    /// Groups that begin with these photos.
    fn groups(firsts: &[usize]) -> Vec<(usize, String)> {
        firsts
            .iter()
            .map(|first| (*first, format!("group of {first}")))
            .collect()
    }

    fn photos(names: impl Iterator<Item = String>) -> Vec<PhotoCell> {
        names
            .map(|name| PhotoCell {
                name,
                ..PhotoCell::default()
            })
            .collect()
    }

    fn picture(edge: u32) -> Result<Shown, &'static str> {
        let pixels = eframe::egui::ColorImage::filled([1, 1], eframe::egui::Color32::WHITE);
        let texture = eframe::egui::Context::default().load_texture("test", pixels, Default::default());
        Ok(Shown { texture, edge })
    }

    #[test]
    fn a_group_begins_with_a_cell_of_its_own_and_the_keys_step_over_it() {
        // H 0 1 2 / 3 H 4 H / 5 6 7 8 / 9
        let places = Places {
            columns: 4,
            headings: groups(&[0, 4, 5]),
        };
        let cells: Vec<usize> = (0..10).map(|photo| places.cell_of(photo)).collect();
        assert_eq!(cells, [1, 2, 3, 4, 6, 8, 9, 10, 11, 12]);
        let headings: Vec<usize> = (0..14).filter(|cell| places.heading_at(*cell).is_some()).collect();
        assert_eq!(headings, [0, 5, 7]);
        let photos: Vec<usize> = (0..13).map(|cell| places.photo_from(cell)).collect();
        assert_eq!(photos, [0, 0, 1, 2, 3, 4, 4, 5, 5, 6, 7, 8, 9]);

        let moved = |from: usize, movement: Move| {
            let mut selection = Selection::new(10);
            selection.click(from, false, false);
            selection.key(movement, false, &places);
            selection.indices()[0]
        };
        // Down and up in a column; onto a heading, to the first photo of its group.
        assert_eq!(moved(1, Move::Down), 4);
        assert_eq!(moved(0, Move::Down), 4);
        assert_eq!(moved(2, Move::Down), 5);
        assert_eq!(moved(4, Move::Up), 1);
        assert_eq!(moved(3, Move::Up), 0);
        assert_eq!(moved(6, Move::Up), 4);
        // The first photo of that group is not above: the photo before the heading.
        assert_eq!(moved(8, Move::Up), 4);
        assert_eq!(moved(0, Move::Up), 0);
        assert_eq!(moved(6, Move::Down), 6, "there is no photo below this one");
        assert_eq!(moved(5, Move::Down), 9);
        assert_eq!(moved(9, Move::PageUp(2)), 3);
        assert_eq!(moved(9, Move::PageUp(20)), 0);
        assert_eq!(moved(1, Move::PageDown(20)), 7);
        // Left, Right and Shift go by the photos alone.
        assert_eq!((moved(3, Move::Right), moved(4, Move::Left)), (4, 3));
        let mut selection = Selection::new(10);
        selection.key(Move::Down, true, &places);
        assert_eq!(selection.indices(), [0, 1, 2, 3, 4]);

        // In one column every key moves on.
        let column = Places {
            columns: 1,
            headings: groups(&[0, 2]),
        };
        let walk = |movement: Move, from: usize| -> Vec<usize> {
            let mut selection = Selection::new(4);
            selection.click(from, false, false);
            (0..4)
                .map(|_| {
                    selection.key(movement, false, &column);
                    selection.indices()[0]
                })
                .collect()
        };
        assert_eq!(walk(Move::Down, 0), [1, 2, 3, 3]);
        assert_eq!(walk(Move::Up, 3), [2, 1, 0, 0]);
    }

    #[test]
    fn ten_thousand_photos_in_groups_have_each_their_cell() {
        let mut model = Grid::default();
        model.set_columns(7);
        let firsts: Vec<usize> = (0..10_000).step_by(37).collect();
        model.set_photos(photos((0..10_000).map(|i: usize| format!("p{i}.jpg"))), groups(&firsts));
        assert_eq!(model.row_count(), (10_000 + firsts.len()).div_ceil(7));
        let mut seen = 0;
        let mut headings = 0;
        for row in 0..model.row_count() {
            for cell in model.cells_of(row) {
                match cell {
                    Cell::Heading(name) => {
                        assert_eq!(name, format!("group of {seen}"));
                        headings += 1;
                    }
                    Cell::Photo(index) => {
                        assert_eq!((index, model.row_of(index)), (seen, row));
                        seen += 1;
                    }
                }
            }
        }
        assert_eq!((seen, headings), (10_000, firsts.len()));
        assert_eq!(model.first_in_row(0), 0);
        assert_eq!(model.first_in_row(5), 34, "the heading of the first group is before it");
        assert_eq!(model.first_in_row(10_000), 10_000);
        // Merged again: the same photos without the headings.
        let same: Vec<Option<(usize, bool)>> = (0..10_000).map(|i| Some((i, true))).collect();
        model.select(|selection, _| selection.click(5_000, false, false));
        model.replace_photos(photos((0..10_000).map(|_| String::new())), Vec::new(), &same);
        assert_eq!(model.row_count(), 10_000usize.div_ceil(7));
        assert_eq!(model.selection().indices(), [5_000]);
    }

    #[test]
    fn the_selection_goes_with_the_photos_when_the_folder_changes() {
        let mut selection = Selection::new(5);
        selection.click(1, false, false);
        selection.click(3, true, false);
        // A photo came before the first, and photo 2 is gone.
        let moved = selection.moved(&[None, Some(0), Some(1), Some(3), Some(4)]);
        assert_eq!((moved.indices(), moved.cursor()), (vec![2, 3], Some(3)));
        // One of the selected photos is gone: the other stays selected.
        let moved = selection.moved(&[Some(0), Some(1), Some(2), Some(4)]);
        assert_eq!((moved.indices(), moved.cursor()), (vec![1], Some(3)));
        // Both are gone: the photo after the cursor's is selected, or the last.
        let moved = selection.moved(&[Some(0), Some(2), Some(4)]);
        assert_eq!((moved.indices(), moved.cursor()), (vec![2], Some(2)));
        let moved = selection.moved(&[Some(0), Some(2)]);
        assert_eq!((moved.indices(), moved.cursor()), (vec![1], Some(1)));
        // An empty folder, and the first photos of a folder that was empty.
        let empty = selection.moved(&[]);
        assert_eq!((empty.indices(), empty.cursor()), (vec![], None));
        assert_eq!(empty.moved(&[None, None]).indices(), [0]);
        // Nothing was selected: nothing is selected now.
        let mut none = Selection::new(2);
        none.click(0, true, false);
        assert!(none.moved(&[Some(0), None, Some(1)]).indices().is_empty());
    }

    #[test]
    fn thumbnails_go_with_their_photos_and_a_changed_photo_gets_a_new_one() {
        let mut model = Grid::default();
        let named = |names: &[&str]| photos(names.iter().map(|name| (*name).to_string()));
        model.set_columns(4);
        model.set_photos(named(&["a", "b", "c", "d"]), Vec::new());
        for index in 0..3 {
            model.set_picture(index, picture(160));
        }
        model.set_picture(3, Err("no HEVC decoder"));
        // "a" is gone, "b" changed, "new" came, "c" and "d" (which cannot be shown) are the same.
        model.replace_photos(
            named(&["b", "c", "d", "new"]),
            Vec::new(),
            &[Some((1, false)), Some((2, true)), Some((3, true)), None],
        );
        let shown: Vec<(bool, bool)> = (0..4)
            .map(|index| (model.picture(index).is_some(), model.has_failed(index)))
            .collect();
        assert_eq!(shown, [(true, false), (true, false), (false, true), (false, false)]);
        assert_eq!(model.failure(2), Some("no HEVC decoder"), "why goes with the photo");
        let settled: Vec<bool> = (0..4).map(|index| model.has_picture(index, 160)).collect();
        assert_eq!(
            settled,
            [false, true, true, false],
            "the changed and the new photo are asked for"
        );
        // The old picture of a changed photo goes away when the photo cannot be shown any more.
        model.set_picture(0, Err("cannot be shown"));
        assert!(model.has_picture(0, 160) && model.has_failed(0) && model.picture(0).is_none());
    }

    #[test]
    fn labels_go_with_their_photos_and_are_read_again_when_they_are_old() {
        let mut model = Grid::default();
        let named = |names: &[&str]| photos(names.iter().map(|name| (*name).to_string()));
        model.set_photos(named(&["a", "b", "c"]), Vec::new());
        for (index, label) in ["one", "two", "three"].into_iter().enumerate() {
            model.set_label(index, label.to_string());
        }
        let shown = |model: &Grid| -> Vec<Option<String>> {
            (0..4).map(|index| model.label(index).map(str::to_string)).collect()
        };
        let fresh = |model: &Grid| -> Vec<bool> { (0..4).map(|index| model.has_label(index)).collect() };
        let some = |label: &str| Some(label.to_string());
        assert_eq!(shown(&model), [some("one"), some("two"), some("three"), None]);
        // Another order, with one photo that changed and one that is new.
        model.replace_photos(
            named(&["c", "new", "b", "a"]),
            Vec::new(),
            &[Some((2, true)), None, Some((1, false)), Some((0, true))],
        );
        assert_eq!(shown(&model), [some("three"), None, some("two"), some("one")]);
        assert_eq!(fresh(&model), [true, false, false, true]);
        // What is staged changed: the labels stay until the new ones are there.
        model.renew_labels(false);
        assert_eq!(
            (shown(&model)[0].clone(), fresh(&model)),
            (some("three"), vec![false; 4])
        );
        // Other fields: nothing is shown in their place.
        model.renew_labels(true);
        assert_eq!(shown(&model), [None, None, None, None]);
        // Another folder has labels of its own.
        model.set_label(0, "old".to_string());
        model.set_photos(named(&["z"]), Vec::new());
        assert_eq!((shown(&model)[0].clone(), model.has_label(0)), (None, false));
    }

    #[test]
    fn a_larger_picture_stays_when_a_smaller_one_arrives_after_it() {
        let mut model = Grid::default();
        model.set_photos(photos(["a".to_string()].into_iter()), Vec::new());
        let edge = |model: &Grid| model.picture(0).map(|shown| shown.edge);
        model.set_picture(0, picture(160));
        assert!(model.has_picture(0, 160) && !model.has_picture(0, 512));
        model.set_picture(0, picture(512));
        model.set_picture(0, picture(160));
        assert_eq!(edge(&model), Some(512));
        // Unless it shows the photo as it was before.
        model.replace_photos(photos(["a".to_string()].into_iter()), Vec::new(), &[Some((0, false))]);
        assert!(!model.has_picture(0, 160));
        model.set_picture(0, picture(160));
        assert_eq!(edge(&model), Some(160));
        model.keep_pictures(&(1..5));
        assert_eq!(edge(&model), None);
    }

    #[test]
    fn the_grid_has_rows_of_cells_and_follows_the_selection() {
        let mut model = Grid::default();
        model.set_photos(photos((0..10).map(|i: usize| format!("p{i}.jpg"))), Vec::new());
        model.set_columns(4);
        assert_eq!(model.row_count(), 3);
        assert_eq!(model.cells_of(2), [Cell::Photo(8), Cell::Photo(9)], "what is left");
        assert!(model.cells_of(3).is_empty());
        assert_eq!(model.photo(0).map(|photo| photo.name.as_str()), Some("p0.jpg"));
        assert_eq!(
            (model.selection().indices(), model.selection().cursor()),
            (vec![0], Some(0))
        );
        model.select(|selection, places| selection.key(Move::Down, true, places));
        assert_eq!(model.selection().indices(), [0, 1, 2, 3, 4]);
        assert_eq!(model.selection().cursor(), Some(4));
        // Another number of columns shows the same photos in other rows.
        model.set_columns(5);
        assert_eq!((model.row_count(), model.row_of(7)), (2, 1));
        assert_eq!(model.selection().indices(), [0, 1, 2, 3, 4]);
        model.set_pending(HashSet::from([7]));
        assert!(model.is_pending(7) && !model.is_pending(6));
        assert!(!model.has_picture(1, 160));
        model.set_picture(1, Err("cannot be shown"));
        assert!(model.has_picture(1, 160) && model.has_failed(1));
    }
}
