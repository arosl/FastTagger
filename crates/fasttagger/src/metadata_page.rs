//! View All Metadata (FPT: "View All Metadata For Selected Photos"): every tag that the file holds, as
//! it is on disk (SPEC.md §3.3). Staged edits are not part of it, and nothing is edited here.
//! "Descriptive values" shows what a value means where the standard says it (as FPT's option does), and the
//! stored value under the chosen line.

use crate::app::{App, Page};
use crate::pages::{cell, columns, head};
use crate::text::file_name;
use crate::theme::{self, Icon, SMALL, colors};
use crate::worker::Cmd;
use eframe::egui::{
    self, EventFilter, FontFamily, FontId, Frame, Id, Key, Margin, Modifiers, Rect, Role, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::engine::MetadataRow;
use std::path::PathBuf;

/// A column that the lines can be sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Group,
    Tag,
    Value,
}

/// The photos that the page steps through, and the lines of the one that is shown. The photos are known
/// by their paths: the folder may change while the page is open.
#[derive(Default)]
pub struct MetadataPage {
    photos: Vec<PathBuf>,
    at: usize,
    /// In the order of the file.
    rows: Vec<MetadataRow>,
    /// The places of the rows, in the order that they are shown in.
    shown: Vec<usize>,
    order: Option<(Column, bool)>,
    /// The line that the keyboard is on: its place in the order that is shown.
    cursor: Option<usize>,
    /// That line is brought into view.
    reveal: bool,
    /// The list takes the keyboard.
    focus: bool,
    /// The number of the latest request. An answer to an older one is dropped.
    generation: u64,
    /// That the file is being read, or why it could not be.
    note: String,
    problem: bool,
    /// The values are shown by what they mean, where that is known.
    descriptive: bool,
}

/// The value of a line as it is shown: what it means, where that is known and asked for.
pub fn shown(row: &MetadataRow, descriptive: bool) -> &str {
    match &row.meaning {
        Some(meaning) if descriptive => meaning,
        _ => &row.value,
    }
}

impl MetadataPage {
    /// The file name of the photo that is shown.
    pub fn name(&self) -> String {
        self.photos
            .get(self.at)
            .map(|photo| file_name(&photo.to_string_lossy()))
            .unwrap_or_default()
    }

    /// Its place among the selected photos: "2 of 3".
    pub fn position(&self) -> String {
        format!("{} of {}", self.at + 1, self.photos.len())
    }

    /// The file has been read, or could not be.
    pub fn is_read(&self) -> bool {
        self.problem || self.note.is_empty()
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// The lines in the order that they are shown in.
    pub fn lines(&self) -> Vec<&MetadataRow> {
        self.shown.iter().filter_map(|row| self.rows.get(*row)).collect()
    }

    /// The values are shown by what they mean.
    pub fn is_descriptive(&self) -> bool {
        self.descriptive
    }

    /// The value of a line as the page shows it.
    pub fn shown_value<'a>(&self, row: &'a MetadataRow) -> &'a str {
        shown(row, self.descriptive)
    }

    fn line(&self, place: usize) -> Option<&MetadataRow> {
        self.rows.get(*self.shown.get(place)?)
    }

    /// The line whose whole value is below the list.
    fn chosen(&self) -> Option<&MetadataRow> {
        self.line(self.cursor?)
    }

    fn at_last(&self) -> bool {
        self.at + 1 >= self.photos.len()
    }

    pub(crate) fn arrived(&mut self, generation: u64, result: fasttagger_core::Result<Vec<MetadataRow>>) {
        if generation != self.generation {
            return;
        }
        self.problem = result.is_err();
        (self.rows, self.note) = match result {
            Ok(rows) => (rows, String::new()),
            Err(e) => (Vec::new(), e.message),
        };
        self.arrange();
        self.cursor = self.cursor.filter(|place| *place < self.shown.len());
    }

    /// Without a sort the lines are in the order of the file.
    fn arrange(&mut self) {
        self.shown = (0..self.rows.len()).collect();
        let Some((column, reversed)) = self.order else { return };
        let rows = &self.rows;
        let descriptive = self.descriptive;
        self.shown.sort_by_cached_key(|row| {
            rows.get(*row).map(|row| match column {
                Column::Group => row.group.to_lowercase(),
                Column::Tag => row.tag.to_lowercase(),
                Column::Value => shown(row, descriptive).to_lowercase(),
            })
        });
        if reversed {
            self.shown.reverse();
        }
    }

    /// Sorts by a column, and by the same one again turns the order round.
    fn sort(&mut self, column: Column) {
        self.order = Some((column, self.order == Some((column, false))));
        self.arrange_again();
    }

    /// The values are shown by what they mean, or as they are stored.
    fn describe(&mut self, descriptive: bool) {
        self.descriptive = descriptive;
        self.arrange_again();
    }

    /// Arranges the lines again. The line that was chosen stays so, at its new place.
    fn arrange_again(&mut self) {
        let chosen = self.cursor.and_then(|place| self.shown.get(place).copied());
        self.arrange();
        self.cursor = chosen.and_then(|row| self.shown.iter().position(|shown| *shown == row));
        self.reveal = self.cursor.is_some();
    }

    /// The keyboard goes to a line.
    fn go(&mut self, key: Key, page: usize) {
        let last = self.shown.len().saturating_sub(1);
        self.cursor = match (key, self.cursor) {
            _ if self.shown.is_empty() => None,
            (Key::End, _) => Some(last),
            (Key::Home, _) | (_, None) => Some(0),
            (Key::ArrowUp, Some(at)) => Some(at.saturating_sub(1)),
            (Key::PageUp, Some(at)) => Some(at.saturating_sub(page)),
            (Key::PageDown, Some(at)) => Some((at + page).min(last)),
            (_, Some(at)) => Some((at + 1).min(last)),
        };
        self.reveal = true;
    }
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Previous,
    Next,
    Sort(Column),
    Describe(bool),
    Choose(usize),
    Go(Key, usize),
}

const ROW: f32 = 26.0;
const SHARES: [f32; 3] = [0.20, 0.25, 0.55];

impl App {
    /// What View All Metadata shows.
    pub fn metadata(&self) -> &MetadataPage {
        &self.metadata
    }

    /// The page opens with the first of the selected photos.
    pub(crate) fn open_metadata(&mut self) {
        self.metadata = MetadataPage {
            photos: self.shown.clone(),
            generation: self.metadata.generation,
            focus: true,
            descriptive: self.look.descriptive,
            ..MetadataPage::default()
        };
        self.read_metadata();
    }

    /// The previous or the next of the selected photos.
    fn step_metadata(&mut self, at: usize) {
        if at >= self.metadata.photos.len() {
            return;
        }
        self.metadata.at = at;
        self.metadata.rows.clear();
        self.metadata.shown.clear();
        self.metadata.cursor = None;
        self.metadata.focus = true;
        self.read_metadata();
    }

    /// Reads the photo that is shown. The lines stay until the new ones arrive.
    pub(crate) fn read_metadata(&mut self) {
        let Some(photo) = self.metadata.photos.get(self.metadata.at).cloned() else {
            return;
        };
        self.metadata.generation += 1;
        let generation = self.metadata.generation;
        let sent = self.try_send(Cmd::AllMetadata { generation, photo });
        self.metadata.problem = sent.is_err();
        self.metadata.note = sent.err().unwrap_or_else(|| "Reading the file…".to_string());
    }

    pub(crate) fn metadata_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let page = &self.metadata;
        let mut acts = Vec::new();
        let title = format!("All metadata of {}", page.name());
        if head(ui, &title, |ui| {
            let next = theme::icon_button(ui, Icon::Right, "Metadata of the next photo", !page.at_last());
            if next.clicked() {
                acts.push(Act::Next);
            }
            let previous = theme::icon_button(ui, Icon::Left, "Metadata of the previous photo", page.at > 0);
            if previous.clicked() {
                acts.push(Act::Previous);
            }
            ui.label(egui::RichText::new(page.position()).color(c.quiet));
            ui.add_space(12.0);
            let mut descriptive = page.descriptive;
            if ui.checkbox(&mut descriptive, DESCRIPTIVE).changed() {
                acts.push(Act::Describe(descriptive));
            }
        }) {
            acts.push(Act::Back);
        }
        let (note, ink) = if page.note.is_empty() {
            ("What is in the file now. Pending changes are not shown here.", c.quiet)
        } else if page.problem {
            (page.note.as_str(), c.problem)
        } else {
            (page.note.as_str(), c.quiet)
        };
        ui.add(egui::Label::new(egui::RichText::new(note).color(ink)).wrap());
        ui.add_space(6.0);
        if let Some(row) = page.chosen() {
            chosen_line(ui, row, page.descriptive);
        }
        column_titles(ui, page.order, &mut acts);
        metadata_lines(ui, page, &mut acts);
        self.metadata.focus = false;
        self.metadata.reveal = false;
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Previous => {
                    if let Some(at) = self.metadata.at.checked_sub(1) {
                        self.step_metadata(at);
                    }
                }
                Act::Next => self.step_metadata(self.metadata.at + 1),
                Act::Sort(column) => self.metadata.sort(column),
                Act::Describe(descriptive) => {
                    self.look.descriptive = descriptive;
                    self.metadata.describe(descriptive);
                }
                Act::Choose(place) => self.metadata.cursor = Some(place),
                Act::Go(key, rows) => self.metadata.go(key, rows),
            }
        }
    }
}

/// The box of View All Metadata and Compare.
pub(crate) const DESCRIPTIVE: &str = "Descriptive values";

/// The whole value of the line that is chosen: the list has one line of it. A value that is shown by
/// what it means is shown as it is stored, too.
fn chosen_line(ui: &mut Ui, row: &MetadataRow, descriptive: bool) {
    let c = colors(ui);
    let frame = Frame::new().inner_margin(Margin {
        top: 10,
        ..Margin::ZERO
    });
    egui::Panel::bottom("metadata value").frame(frame).show(ui, |ui| {
        ui.label(theme::strong(format!("{} {}", row.group, row.tag), SMALL).color(c.quiet));
        ScrollArea::vertical()
            .id_salt("metadata value text")
            .max_height(150.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let value = egui::RichText::new(shown(row, descriptive)).color(c.text);
                ui.add(egui::Label::new(value).wrap().selectable(true))
                    .accessible_name("The whole value of the chosen line");
                if descriptive && row.meaning.is_some() {
                    let stored = egui::RichText::new(format!("Stored as {}", row.value)).color(c.quiet);
                    ui.add(egui::Label::new(stored).wrap().selectable(true))
                        .accessible_name("The stored value of the chosen line");
                }
            });
    });
}

fn column_titles(ui: &mut Ui, order: Option<(Column, bool)>, acts: &mut Vec<Act>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let titles = [("Group", Column::Group), ("Tag", Column::Tag), ("Value", Column::Value)];
    for (at, (title, column)) in columns(rect, &SHARES).into_iter().zip(titles) {
        let sorted = order.filter(|(by, _)| *by == column).map(|(_, reversed)| reversed);
        if crate::pages::column_title(ui, at, Id::unique("metadata column").with(title), title, sorted) {
            acts.push(Act::Sort(column));
        }
    }
    theme::rule(ui);
}

/// The lines. The list takes the keyboard as one, as the photos do.
fn metadata_lines(ui: &mut Ui, page: &MetadataPage, acts: &mut Vec<Act>) {
    let c = colors(ui);
    let id = Id::unique("metadata lines");
    let area = ui.available_rect_before_wrap();
    let ground = ui.interact(area, id, Sense::click());
    ground.widget_info(|| WidgetInfo::labeled(Role::List, true, "Metadata of the photo"));
    if ground.clicked() || page.focus {
        ground.request_focus();
    }
    let focused = ground.has_focus();
    if focused {
        let filter = EventFilter {
            vertical_arrows: true,
            ..EventFilter::default()
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        let rows = (area.height() / ROW).floor().clamp(1.0, 1000.0) as usize;
        for key in [
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
        ] {
            let times = ui.input_mut(|input| input.count_and_consume_key(Modifiers::NONE, key));
            acts.extend((0..times).map(|_| Act::Go(key, rows)));
        }
        ui.painter()
            .rect_stroke(area, 5.0, Stroke::new(1.0, c.accent), StrokeKind::Inside);
    }
    ScrollArea::vertical()
        // Each photo is shown from its first line.
        .id_salt(("metadata rows", page.at))
        .auto_shrink(false)
        .show_viewport(ui, |ui, viewport| {
            let count = page.shown.len();
            ui.set_height(count as f32 * ROW);
            let origin = ui.max_rect().min;
            let place = |index: usize| {
                let at = pos2(origin.x, origin.y + index as f32 * ROW);
                Rect::from_min_size(at, vec2(ui.max_rect().width(), ROW))
            };
            if let Some(cursor) = page.cursor.filter(|_| page.reveal) {
                ui.scroll_to_rect_animation(place(cursor), None, egui::style::ScrollAnimation::none());
            }
            let first = (viewport.top() / ROW).floor().max(0.0) as usize;
            let last = ((viewport.bottom() / ROW).ceil().max(0.0) as usize).min(count);
            for index in first..last {
                let Some(row) = page.line(index) else { continue };
                let rect = place(index);
                let response = ui.interact(rect, id.with(index), Sense::CLICK);
                let chosen = page.cursor == Some(index);
                let value = shown(row, page.descriptive);
                theme::say_option(&response, &format!("{} {}: {value}", row.group, row.tag), chosen);
                if chosen {
                    ui.painter().rect_filled(rect, 5.0, c.selected);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, 5.0, c.hover);
                }
                let at = columns(rect, &SHARES);
                cell(ui, at[0], &row.group, c.quiet, FontFamily::Proportional);
                cell(ui, at[1], &row.tag, c.text, theme::medium());
                cell(ui, at[2], value, c.text, FontFamily::Proportional);
                if response.clicked() {
                    ground.request_focus();
                    acts.push(Act::Choose(index));
                }
            }
        });
    if page.shown.is_empty() && page.is_read() && !page.problem {
        let font = FontId::new(theme::BODY, FontFamily::Proportional);
        let text = "There is nothing in this file.";
        ui.painter().text(
            area.center_top() + vec2(0.0, 40.0),
            egui::Align2::CENTER_CENTER,
            text,
            font,
            c.quiet,
        );
    }
}
