//! How the photos are arranged: the order, the labels under them and their size, and the page "Sort
//! and Thumbnails" on which that is chosen (FPT: "Change Sorting Method", "Change Thumbnail Label" and
//! "Change Thumbnail Size"). What the labels and the order need is read by the worker while it has
//! nothing else to do.
//!
//! No photo moves away from under the user's hands (SPEC.md §11.4): the photos are put in order when
//! their values have been read, and stay where they are until the user asks for the order again.

use crate::app::{App, Page, grid_photos, headings};
use crate::pages::head;
use crate::theme::{self, TITLE, colors};
use crate::worker::{Cmd, PhotoValues};
use eframe::egui::{self, Id, Key, Margin, Response, ScrollArea, TextEdit, Ui, WidgetInfo, vec2};
use fasttagger_core::sort::{Arrangement, Level, SortBy, SortKey, THUMBNAIL_SIZES};
use fasttagger_core::thumbs::{FileEntry, FolderListing};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// How the photos are arranged, and what is known for it.
#[derive(Default)]
pub(crate) struct Arranging {
    pub arrangement: Arrangement,
    /// It is the user's: what was kept of the last start has arrived, or a new one was chosen.
    pub known: bool,
    /// The fields that there are: ID and label.
    fields: Vec<(String, String)>,
    /// What each photo is sorted by. It stays as it was read, also when the photo is edited.
    keys: HashMap<PathBuf, SortKey>,
    /// The photos are to be put in order, once every key is there and nothing holds them.
    due: bool,
    /// They have been put in order by the keys.
    sorted: bool,
    /// The latest question for values, whether an answer is still to come, and the places near the
    /// screen that it was asked for.
    generation: u64,
    asked: Option<Range<usize>>,
    /// The lists in brackets that there are not.
    unknown: Vec<String>,
    /// How many photos of the listing have their revisions, which are told by place.
    revisions: usize,
    /// The folder is as it was opened: the photo that is selected is not the user's choice.
    pub untouched: bool,
    /// The place of each photo in the listing, and whether the photos are in groups by folder.
    listed: HashMap<PathBuf, usize>,
    pub grouped: bool,
    /// How the photos are sorted, for the line at the bottom; empty when they are not.
    pub status: String,
    /// What the page holds, not in use yet.
    draft: Arrangement,
}

impl Arranging {
    fn note_listing(&mut self, listing: &FolderListing) {
        self.grouped = listing.grouped && listing.folders.len() > 1;
        let paths = listing.entries.iter().map(|entry| entry.path.clone());
        self.listed = paths.zip(0..).collect();
    }

    /// Another folder is shown: its photos are put in order when what they are sorted by has been
    /// read.
    pub fn opened(&mut self, listing: &FolderListing) {
        self.keys.clear();
        self.sorted = false;
        self.generation += 1;
        self.asked = None;
        // What a search found is in no folder, and its revisions are in its listing.
        self.revisions = match listing.folders.is_empty() {
            true => listing.entries.len(),
            false => 0,
        };
        self.untouched = true;
        self.due = !self.arrangement.keeps_order();
        self.note_listing(listing);
    }

    /// The folder is not what it was. A photo that is new stands at the end until its values have
    /// been read.
    pub fn changed(&mut self, listing: &FolderListing) {
        let now: HashSet<&Path> = listing.entries.iter().map(|entry| entry.path.as_path()).collect();
        self.keys.retain(|path, _| now.contains(path.as_path()));
        self.due |= !self.arrangement.keeps_order() && self.keys.len() < now.len();
        self.revisions = listing.entries.len();
        self.note_listing(listing);
    }

    /// So many more photos of the listing have their revisions.
    pub fn revisions_arrived(&mut self, count: usize) {
        self.revisions += count;
    }

    /// Every photo of a listing of `listed` photos has its revision: no picture waits for one.
    pub fn has_revisions(&self, listed: usize) -> bool {
        self.revisions >= listed
    }

    /// Photos of a listing, which are in its order, in the order of the arrangement; in groups, each
    /// group by itself. Until every key has been read, and without anything to sort by, the order
    /// stays.
    pub fn in_order(&self, entries: Vec<FileEntry>) -> Vec<FileEntry> {
        let ascending = self.arrangement.ascending;
        if self.arrangement.keeps_order() || !self.sorted {
            return entries;
        }
        let mut groups: HashMap<PathBuf, usize> = HashMap::new();
        let mut group_of = |entry: &FileEntry| match entry.path.parent() {
            Some(folder) if self.grouped => match groups.get(folder) {
                Some(group) => *group,
                None => {
                    let group = groups.len();
                    groups.insert(folder.to_path_buf(), group);
                    group
                }
            },
            _ => 0,
        };
        let mut keyed: Vec<(usize, Option<&SortKey>, FileEntry)> = entries
            .into_iter()
            .map(|entry| (group_of(&entry), self.keys.get(&entry.path), entry))
            .collect();
        // The sort keeps the order of the listing where it does not decide.
        keyed.sort_by(|(p, a, _), (q, b, _)| {
            p.cmp(q).then_with(|| match (a, b) {
                (Some(a), Some(b)) => a.cmp_as(b, ascending),
                (a, b) => a.is_none().cmp(&b.is_none()),
            })
        });
        keyed.into_iter().map(|(.., entry)| entry).collect()
    }

    fn say(&mut self, count: usize) {
        let arrangement = &self.arrangement;
        self.status = if arrangement.keeps_order() || count == 0 {
            String::new()
        } else if self.due && !self.sorted && self.keys.len() < count {
            format!("Reading for the sorting… {} of {count}", self.keys.len())
        } else {
            let levels: Vec<&str> = arrangement.levels().map(|level| self.name(&level.by)).collect();
            let mut status = format!("Sorted by {}", levels.join(", "));
            if !arrangement.ascending {
                status.push_str(", descending");
            }
            if let Some(list) = self.unknown.first() {
                status.push_str(&format!("; there is no keyword list \"{list}\""));
            }
            status
        };
    }

    fn name(&self, by: &SortBy) -> &str {
        match by {
            SortBy::FileName => "File name",
            SortBy::DateTaken => DATE_TAKEN,
            SortBy::FileDate => DATE_CHANGED,
            SortBy::Field(id) => self
                .fields
                .iter()
                .find(|(field, _)| field == id)
                .map_or("", |(_, label)| label.as_str()),
        }
    }
}

impl App {
    // ---------------------------------------------------------------------------------------------
    // What the tests ask

    /// How the photos are sorted; empty when they are in the order of their names.
    pub fn sort_status(&self) -> &str {
        &self.arranging.status
    }

    /// What is shown under the photo at this place, a line for each field.
    pub fn label(&self, index: usize) -> &str {
        self.grid.label(index).unwrap_or_default()
    }

    /// The width in pixels of the picture of the photo at this place.
    pub fn picture_width(&self, index: usize) -> Option<usize> {
        self.grid.picture(index).map(|shown| shown.texture.size()[0])
    }

    /// How the photos are arranged.
    pub fn arrangement(&self) -> &Arrangement {
        &self.arranging.arrangement
    }

    /// What the button of the order says: what the photos are sorted by first.
    pub fn sorted_by(&self) -> &str {
        match &self.arranging.arrangement.first.by {
            SortBy::FileName => "Name",
            by => self.arranging.name(by),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // The arrangement

    /// The fields that there are and, at the start, the arrangement that was kept. A window that is
    /// open stays arranged as it is, whatever another one keeps; its page goes on with what was
    /// chosen on it, as far as that is still there.
    pub(crate) fn arrangement_arrived(&mut self, kept: Arrangement, fields: Vec<(String, String)>) {
        let ids: Vec<&str> = fields.iter().map(|(id, _)| id.as_str()).collect();
        let first = !self.arranging.known;
        let arrangement = match first {
            true => kept,
            false => self.arranging.arrangement.clone().with_fields(&ids),
        };
        self.arranging.draft = self.arranging.draft.clone().with_fields(&ids);
        self.arranging.fields = fields;
        self.arrange_by(arrangement, first);
    }

    /// Arranges the photos. They are sorted again when it is asked for, or the order is another.
    fn arrange_by(&mut self, arrangement: Arrangement, sort: bool) {
        let arranging = &mut self.arranging;
        let before = std::mem::replace(&mut arranging.arrangement, arrangement.clone());
        let order = |of: &Arrangement| (of.ascending, of.first.clone(), of.second.clone());
        if sort || order(&before) != order(&arrangement) {
            arranging.keys.clear();
            arranging.sorted = false;
            arranging.due = true;
            arranging.unknown.clear();
        }
        arranging.known = true;
        // What was asked for is about the arrangement before.
        arranging.generation += 1;
        arranging.asked = None;
        let lines = |of: &Arrangement| (of.labels.clone(), of.date_label);
        self.grid.renew_labels(lines(&before) != lines(&arrangement));
        self.request_values();
        self.say_order();
        self.ctx.request_repaint();
    }

    /// What is chosen is in use from now on, and kept for the next start.
    fn use_arrangement(&mut self, mut chosen: Arrangement) {
        // The labels are in the order of the fields.
        let fields = &self.arranging.fields;
        let labels = fields.iter().map(|(id, _)| id.clone());
        chosen.labels = labels.filter(|id| chosen.labels.contains(id)).collect();
        for level in std::iter::once(&mut chosen.first).chain(&mut chosen.second) {
            level.promote = match level.by.is_date() {
                true => String::new(),
                false => level.promote.trim().to_string(),
            };
        }
        self.open_page(Page::Browse);
        if self.page == Page::Browse {
            self.arrange_by(chosen.clone(), true);
            self.keep_arrangement(chosen);
        }
    }

    /// The button of the order: the photos are sorted by this first, or in this direction, at once,
    /// and so at the next start. What else was chosen on the page stays, but for the terms of a first
    /// level that goes by something else now, and a second level that goes by the same.
    pub(crate) fn sort_by(&mut self, by: Option<SortBy>, ascending: Option<bool>) {
        let mut chosen = self.arranging.arrangement.clone();
        if let Some(by) = by.filter(|by| *by != chosen.first.by) {
            chosen.first = Level {
                by,
                promote: String::new(),
            };
            if chosen
                .second
                .as_ref()
                .is_some_and(|second| second.by == chosen.first.by)
            {
                chosen.second = None;
            }
        }
        chosen.ascending = ascending.unwrap_or(chosen.ascending);
        self.arranging.draft = chosen.clone();
        // The keyboard is back at the photos.
        self.focus_photos = true;
        self.arrange_by(chosen.clone(), true);
        self.keep_arrangement(chosen);
    }

    /// Another size of the photos: at once, and nothing else changes.
    pub(crate) fn set_photo_size(&mut self, size: u32) {
        if size != self.arranging.arrangement.thumbnail_size {
            self.arranging.arrangement.thumbnail_size = size;
            // The selected photo stays in view.
            self.reveal_cursor = true;
            self.keep_arrangement(self.arranging.arrangement.clone());
        }
    }

    fn keep_arrangement(&mut self, arrangement: Arrangement) {
        if let Err(why) = self.try_send(Cmd::SaveArrangement(arrangement)) {
            self.write_status = format!("The arrangement is not kept: {why}");
        }
    }

    /// What is staged may be other values now.
    pub(crate) fn labels_may_differ(&mut self) {
        if self.arranging.arrangement.has_labels() {
            self.grid.renew_labels(false);
            self.arranging.asked = None;
            self.request_values();
        }
    }

    /// Asks for what the labels near the screen and the order still need. The photos near the
    /// screen come first.
    pub(crate) fn request_values(&mut self) {
        let near = self.near_screen();
        let arranging = &self.arranging;
        // While an answer is on its way, only what came on screen is worth another question.
        if !arranging.known || arranging.asked.as_ref() == Some(&near) {
            return;
        }
        let labelled = arranging.arrangement.has_labels();
        let sorted = !arranging.arrangement.keeps_order();
        let on_screen: Vec<usize> = near
            .clone()
            .filter(|index| labelled && !self.grid.has_label(*index))
            .collect();
        if on_screen.is_empty() && (arranging.asked.is_some() || !sorted) {
            return;
        }
        let first: HashSet<usize> = on_screen.iter().copied().collect();
        let keys = &arranging.keys;
        let entries = self.entries();
        let rest = (0..entries.len())
            .filter(|index| sorted && !first.contains(index) && !keys.contains_key(&entries[*index].path));
        let photos: Vec<(usize, PathBuf)> = on_screen
            .iter()
            .copied()
            .chain(rest)
            .map(|index| (index, entries[index].path.clone()))
            .collect();
        if photos.is_empty() {
            return;
        }
        let arranging = &mut self.arranging;
        arranging.generation += 1;
        arranging.asked = Some(near);
        let cmd = Cmd::ReadValues {
            generation: arranging.generation,
            arrangement: arranging.arrangement.clone(),
            photos,
        };
        if self.try_send(cmd).is_err() {
            self.arranging.asked = None;
        }
    }

    /// Values were read. A photo that is at another place now has its label asked for again.
    pub(crate) fn values_arrived(
        &mut self,
        generation: u64,
        values: Vec<PhotoValues>,
        left: usize,
        unknown: Vec<String>,
    ) {
        if generation != self.arranging.generation {
            return;
        }
        let labelled = self.arranging.arrangement.has_labels();
        let sorted = !self.arranging.arrangement.keeps_order();
        for photo in values {
            let entry = self.entries().get(photo.index);
            if labelled && entry.is_some_and(|entry| entry.path == photo.path) {
                self.grid.set_label(photo.index, photo.label);
            }
            // A key stays as it was read first.
            if sorted {
                self.arranging.keys.entry(photo.path).or_insert(photo.key);
            }
        }
        self.arranging.unknown = unknown;
        self.say_order();
        if left == 0 {
            self.arranging.asked = None;
            self.request_values();
        }
    }

    pub(crate) fn say_order(&mut self) {
        let count = self.entries().len();
        self.arranging.say(count);
    }

    // ---------------------------------------------------------------------------------------------
    // The order

    /// Something goes through the photos of the folder by their places.
    pub(crate) fn goes_through_photos(&self) -> bool {
        self.viewing.is_some() || self.is_fast_tagging() || self.tables.is_open()
    }

    /// Puts the photos in order, if that is due and possible now: every key is there, the revisions
    /// (which are told by place) have arrived, and the photos are not being tagged. A photo that is
    /// new gets its place at any time: the others stay in their order.
    pub(crate) fn arrange_if_due(&mut self) {
        let arranging = &self.arranging;
        if !arranging.due || arranging.revisions < self.entries().len() || self.goes_through_photos() {
            return;
        }
        if !arranging.sorted && self.is_changed() {
            return;
        }
        let has_key = |entry: &FileEntry| arranging.keys.contains_key(&entry.path);
        if !arranging.arrangement.keeps_order()
            && (arranging.keys.len() < self.entries().len() || !self.entries().iter().all(has_key))
        {
            return;
        }
        let untouched = arranging.untouched && !self.is_changed();
        let again = arranging.sorted;
        self.arranging.due = false;
        self.arranging.sorted = true;
        // The order of the listing first: what the keys do not decide is as there.
        let mut entries = self.entries().to_vec();
        entries.sort_by_key(|entry| self.arranging.listed.get(&entry.path).copied());
        let entries = self.arranging.in_order(entries);
        let moved = entries
            .iter()
            .zip(self.entries())
            .any(|(now, before)| now.path != before.path);
        if moved {
            // A photo that came has its place now, or everything is in another order.
            self.place_entries(entries, again);
            if untouched {
                // The folder was just opened: its first photo is selected, whatever that is now.
                self.grid.select(|selection, _| selection.click(0, false, false));
                self.scroll_to = Some(0.0);
            } else if !again {
                self.reveal_cursor = true;
            }
            self.selection_changed();
        }
        self.say_order();
        self.ctx.request_repaint();
    }

    /// Puts these photos in the place of those of the grid. The selection, the pictures and the
    /// labels go with the photos; with `keep_top`, the photo at the top left of the screen stays
    /// there, or the one after it, and at the top it stays the top. Gives for each photo its place
    /// before, and whether it is still the same file.
    pub(crate) fn place_entries(&mut self, entries: Vec<FileEntry>, keep_top: bool) -> Vec<Option<(usize, bool)>> {
        let old = self.replace_entries(entries);
        let places: HashMap<&Path, usize> = old
            .iter()
            .enumerate()
            .map(|(place, entry)| (entry.path.as_path(), place))
            .collect();
        // A photo that was renamed or moved by a file command is the one under its old path.
        let renamed = &self.filing.renamed;
        let mut other_path = Vec::new();
        let came_from: Vec<Option<(usize, bool)>> = self
            .entries()
            .iter()
            .enumerate()
            .map(|(now, entry)| {
                let before = renamed.get(&entry.path).and_then(|before| places.get(before.as_path()));
                if before.is_some() {
                    other_path.push(now);
                }
                let place = *before.or_else(|| places.get(entry.path.as_path()))?;
                Some((place, old.get(place)?.revision == entry.revision))
            })
            .collect();
        // From now on the photos are listed under their new names.
        if !self.filing.renamed.is_empty() {
            let listed: HashSet<PathBuf> = self.entries().iter().map(|entry| entry.path.clone()).collect();
            self.filing.renamed.retain(|photo, _| !listed.contains(photo));
        }
        let row_height = self.geometry.row_height.max(1.0);
        let scrolled = self.geometry.top;
        let top_row = (scrolled / row_height).floor().max(0.0);
        let top = self.grid.first_in_row(top_row as usize);
        let top_now = came_from
            .iter()
            .enumerate()
            .filter_map(|(now, from)| Some((from.map(|(old, _)| old).filter(|old| *old >= top)?, now)))
            .min()
            .map(|(_, now)| now);
        let groups = headings(self.arranging.grouped, self.entries());
        let photos = grid_photos(self.entries());
        self.grid.replace_photos(photos, groups, &came_from);
        // Its picture may have been asked for under the old path after the file left it.
        for index in other_path {
            self.grid.under_other_path(index);
        }
        let rows = self.grid.row_count() as f32;
        let last_top = (rows * row_height - self.geometry.height).max(0.0);
        let top_row_now = top_now.map_or(rows, |place| self.grid.row_of(place) as f32);
        let shift = (top_row_now - top_row) * row_height;
        if keep_top && scrolled > 0.0 && (shift != 0.0 || scrolled > last_top) {
            self.scroll_to = Some((scrolled + shift).clamp(0.0, last_top));
        }
        self.mark_pending();
        self.arranging.asked = None;
        self.pictures_moved();
        self.request_values();
        came_from
    }

    // ---------------------------------------------------------------------------------------------
    // The page

    /// The page begins with the arrangement that is in use.
    pub(crate) fn open_arrange(&mut self) {
        self.arranging.draft = self.arranging.arrangement.clone();
    }

    pub(crate) fn arrange_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let mut draft = self.arranging.draft.clone();
        let (mut used, mut reset) = (false, false);
        let back = head(ui, "Sort and Thumbnails", |ui| {
            used = theme::primary(ui, "Use this arrangement", true).clicked();
            reset = theme::button(ui, "Default", true)
                .accessible_name("The arrangement of a new installation")
                .on_hover_text("As in a new installation. Nothing changes before \"Use this arrangement\".")
                .clicked();
        });
        let quiet = |text: &str| egui::RichText::new(text).color(c.quiet);
        ui.add(egui::Label::new(quiet("How the photos are shown. No photo is changed.")).wrap());
        ui.add_space(6.0);
        theme::rule(ui);
        let fields = &self.arranging.fields;
        ScrollArea::vertical()
            .id_salt("arrangement")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.set_max_width(820.0);
                ui.add_space(10.0);
                ui.label(theme::strong("Sorting", TITLE));
                ui.add_space(4.0);
                let grid = egui::Grid::new("levels").num_columns(4).spacing(vec2(10.0, 8.0));
                grid.show(ui, |ui| {
                    ui.label("Sort by");
                    first_box(ui, &mut draft.first, fields);
                    ui.label("Promote");
                    used |= promote_box(ui, "Promote", terms(&mut draft.first));
                    ui.end_row();
                    ui.label("Then by");
                    second_box(ui, &mut draft.second, fields);
                    ui.label("Promote");
                    let promote = draft.second.as_mut().and_then(terms);
                    used |= promote_box(ui, "Promote in the second level", promote);
                    ui.end_row();
                });
                ui.add_space(4.0);
                ui.checkbox(&mut draft.ascending, "Ascending");
                ui.add_space(4.0);
                ui.add(egui::Label::new(quiet(ABOUT)).wrap());
                ui.add_space(16.0);
                ui.label(theme::strong("Labels under the photos", TITLE));
                ui.add(egui::Label::new(quiet("A line for each field, below the file name.")).wrap());
                ui.add_space(4.0);
                let date = ui
                    .checkbox(&mut draft.date_label, DATE_TAKEN)
                    .accessible_name(format!("Label {DATE_TAKEN}"));
                in_view(&date);
                for (id, label) in fields {
                    let mut chosen = draft.labels.contains(id);
                    let row = ui
                        .checkbox(&mut chosen, label.as_str())
                        .accessible_name(format!("Label {label}"));
                    in_view(&row);
                    if row.changed() {
                        draft.labels.retain(|other| other != id);
                        if chosen {
                            draft.labels.push(id.clone());
                        }
                    }
                }
                ui.add_space(16.0);
                ui.label(theme::strong("Size of the photos", TITLE));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    in_view(&size_slider(ui, &mut draft.thumbnail_size, 260.0, "Thumbnail size"));
                    ui.label(format!("{} pixels", draft.thumbnail_size));
                });
            });
        self.arranging.draft = if reset { Arrangement::default() } else { draft };
        if used {
            self.use_arrangement(self.arranging.draft.clone());
        } else if back {
            self.open_page(Page::Browse);
        }
    }
}

const ABOUT: &str = "Promote brings the photos whose value contains one of the terms to the top. Spain France^2 puts \
                     France before Spain. \"John Smith\" is that text. \"John Smith\"~1 is both words in any order, with at \
                     most one other word between them. [animal] is any keyword of the keyword list animal. [animal:dog] \
                     is only dog and what is under it.\n\nDate taken is the date in the photo's metadata (EXIF first), as \
                     the camera's clock had it. Date changed is the date of its file. A photo without a date comes last, \
                     in both directions.\n\nSorting by a field or by the date taken reads the metadata of every photo of \
                     the folder. Edits that are staged count for the fields. FastTagger sorts the photos when a folder is \
                     opened and when an arrangement is used here. A photo that you edit stays where it is until then.";

/// What the order and the labels call the dates.
pub(crate) const DATE_TAKEN: &str = "Date taken";
pub(crate) const DATE_CHANGED: &str = "Date changed";

/// What the keyboard comes to is on screen.
fn in_view(response: &Response) {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
}

/// A slider that goes through the sizes of the photos.
pub(crate) fn size_slider(ui: &mut Ui, size: &mut u32, width: f32, name: &str) -> Response {
    let at = THUMBNAIL_SIZES.iter().position(|known| known == size).unwrap_or(0);
    let mut chosen = at;
    ui.spacing_mut().slider_width = width;
    let slider = egui::Slider::new(&mut chosen, 0..=THUMBNAIL_SIZES.len() - 1).show_value(false);
    let slider = ui.add(slider).on_hover_text(name);
    slider.widget_info(|| WidgetInfo::slider(true, f64::from(*size), name));
    // Its places are the sizes, which is what a screen reader says.
    ui.ctx().accesskit_node_builder(slider.id, |node| {
        let [smallest, .., largest] = THUMBNAIL_SIZES;
        node.set_min_numeric_value(f64::from(smallest));
        node.set_max_numeric_value(f64::from(largest));
    });
    if chosen != at
        && let Some(chosen) = THUMBNAIL_SIZES.get(chosen)
    {
        *size = *chosen;
    }
    slider
}

/// A box that unfolds to the file name and the fields, behind a line for none where there is one.
/// Gives what was chosen: `Some(None)` is none.
fn unfolds<'a>(
    ui: &mut Ui,
    name: &str,
    chosen: Option<&SortBy>,
    none: Option<&'a str>,
    fields: &'a [(String, String)],
) -> Option<Option<SortBy>> {
    let mut lines: Vec<(Option<SortBy>, &'a str)> = none.into_iter().map(|text| (None, text)).collect();
    lines.push((Some(SortBy::FileName), "File name"));
    lines.push((Some(SortBy::DateTaken), DATE_TAKEN));
    lines.push((Some(SortBy::FileDate), DATE_CHANGED));
    let by_field = |(id, label): &'a (String, String)| (Some(SortBy::Field(id.clone())), label.as_str());
    lines.extend(fields.iter().map(by_field));
    let shown = lines
        .iter()
        .find(|(by, _)| by.as_ref() == chosen)
        .map_or("", |(_, text)| text);
    let mut answer = None;
    // Long enough for the dates and the default fields without a scroll.
    let unfolded = egui::ComboBox::from_id_salt(name)
        .width(240.0)
        .height(420.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for (by, text) in &lines {
                if ui.selectable_label(by.as_ref() == chosen, *text).clicked() {
                    answer = Some(by.clone());
                }
            }
        });
    unfolded.response.accessible_name(name);
    answer
}

/// The first level.
fn first_box(ui: &mut Ui, first: &mut Level, fields: &[(String, String)]) {
    if let Some(Some(by)) = unfolds(ui, "Sort by", Some(&first.by), None, fields) {
        first.by = by;
    }
}

/// The second level, or none.
fn second_box(ui: &mut Ui, second: &mut Option<Level>, fields: &[(String, String)]) {
    let chosen = unfolds(
        ui,
        "Then by",
        second.as_ref().map(|level| &level.by),
        Some("Nothing else"),
        fields,
    );
    match chosen {
        Some(Some(by)) => second.get_or_insert_default().by = by,
        Some(None) => *second = None,
        None => {}
    }
}

/// The terms of a level, which a date has none of.
fn terms(level: &mut Level) -> Option<&mut String> {
    (!level.by.is_date()).then_some(&mut level.promote)
}

/// The terms of a level; `None` where there is no such level. Whether Enter was pressed in it.
fn promote_box(ui: &mut Ui, name: &str, promote: Option<&mut String>) -> bool {
    let there = promote.is_some();
    let mut nothing = String::new();
    let edit = TextEdit::singleline(promote.unwrap_or(&mut nothing))
        .id(Id::unique(name))
        .margin(Margin::symmetric(8, 6))
        .desired_width(330.0);
    let box_ = ui.add_enabled(there, edit).accessible_name(name);
    box_.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter))
}
