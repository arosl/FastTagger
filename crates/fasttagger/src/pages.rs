//! The pages in the place of the photos: Pending Changes, the result of the last write, Recovery.
//!
//! A row of Pending Changes is named by its operation's ID, so sorting never changes what an edit
//! or a delete applies to (SPEC.md §11.4).

use crate::app::{App, Page};
use crate::text::{file_name, plan_lines, plan_status, sentence, staged_by};
use crate::theme::{self, Icon, SMALL, TITLE, colors};
use crate::worker::Cmd;
use eframe::egui::{
    self, Align, Color32, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Rect, Role, ScrollArea, Sense, Stroke,
    TextEdit, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::commit::{ApiBackup, Resolution};
use fasttagger_core::plan::{Plan, entry_text};
use fasttagger_core::store::StagedOperation;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// With this many photos or fewer, the Pending Changes page checks them when it opens.
pub const CHECK_UNASKED: usize = 200;

/// A column that the rows can be sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    File,
    Field,
    Change,
    /// Who staged it. Only where that was not the window alone.
    By,
    Check,
}

/// What the Pending Changes page shows: the staged operations, what the last check against the
/// photos found for each photo, the row whose details are open, and the order of the rows.
#[derive(Default)]
pub struct PendingPage {
    pub operations: Vec<StagedOperation>,
    /// The plan of each photo, by its path. Empty until a check; emptied by every change in this
    /// window, and for a photo whose operations another FastTagger changed.
    pub plans: HashMap<String, Plan>,
    /// The summary of the last check.
    pub summary: String,
    /// The ID of the operation whose details are shown.
    pub selected: Option<String>,
    /// The entry of that operation, to correct it.
    pub edit: String,
    /// The column the rows are sorted by, and whether the order is reversed.
    pub order: Option<(Column, bool)>,
    /// Whether a check was asked for and has not returned.
    pub checking: bool,
    /// What the last correction of a row answered.
    pub note: String,
}

/// A row of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRow {
    /// The operation's ID.
    pub id: String,
    pub file: String,
    pub folder: String,
    pub field: String,
    /// The change as it would be typed: a value, +++value or ---value.
    pub change: String,
    /// Who staged it; empty for what was staged in the window.
    pub by: String,
    /// What the check against the photo found; empty before a check.
    pub status: String,
    /// The photo will not be written as things are (a conflict, a refusal).
    pub problem: bool,
}

/// The operations of each photo, in their order.
fn by_photo(operations: &[StagedOperation]) -> HashMap<&str, Vec<&StagedOperation>> {
    let mut of: HashMap<&str, Vec<&StagedOperation>> = HashMap::new();
    for op in operations {
        of.entry(op.path.as_str()).or_default().push(op);
    }
    of
}

fn folder_of(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|folder| folder.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl PendingPage {
    /// The staged operations arrived. How many photos they are about.
    ///
    /// What the last check found belongs to the operations as they were: it stays only for the photos
    /// whose operations are the same, and the summary only when all of them are. The caller forgets
    /// the rest ([`PendingPage::forget_check`]) unless a check follows.
    pub fn arrived(&mut self, result: fasttagger_core::Result<Vec<StagedOperation>>) -> usize {
        match result {
            Ok(operations) => {
                let before = std::mem::replace(&mut self.operations, operations);
                let (was, is) = (by_photo(&before), by_photo(&self.operations));
                self.plans.retain(|path, _| {
                    was.get(path.as_str())
                        .is_some_and(|ops| is.get(path.as_str()) == Some(ops))
                });
                if before != self.operations {
                    self.summary.clear();
                }
            }
            Err(e) => {
                self.note = e.message;
                self.forget_check();
            }
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|id| self.operations.iter().all(|op| op.id != *id))
        {
            self.selected = None;
        }
        let photos: HashSet<&str> = self.operations.iter().map(|op| op.path.as_str()).collect();
        photos.len()
    }

    /// What the last check found is not shown any more.
    pub fn forget_check(&mut self) {
        self.plans.clear();
        self.summary.clear();
    }

    /// The rows in the order of staging; a sort is stable on top of it.
    pub fn rows(&self) -> Vec<PendingRow> {
        let mut rows: Vec<PendingRow> = self
            .operations
            .iter()
            .map(|op| {
                let (status, problem) = self.plans.get(&op.path).map(plan_status).unwrap_or_default();
                PendingRow {
                    id: op.id.clone(),
                    file: file_name(&op.path),
                    folder: folder_of(&op.path),
                    field: op.field_label.clone(),
                    change: entry_text(&op.action),
                    by: staged_by(&op.staged_by),
                    status,
                    problem,
                }
            })
            .collect();
        if let Some((column, reversed)) = self.order {
            rows.sort_by_key(|row| match column {
                Column::File => row.file.to_lowercase(),
                Column::Field => row.field.to_lowercase(),
                Column::Change => row.change.to_lowercase(),
                Column::By => row.by.to_lowercase(),
                Column::Check => row.status.to_lowercase(),
            });
            if reversed {
                rows.reverse();
            }
        }
        rows
    }

    pub fn sort(&mut self, column: Column) {
        let reversed = self.order == Some((column, false));
        self.order = Some((column, reversed));
    }

    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.to_string());
        self.note.clear();
        self.edit = self
            .operations
            .iter()
            .find(|op| op.id == id)
            .map(|op| entry_text(&op.action))
            .unwrap_or_default();
    }

    /// What the selected row's photo holds and will hold.
    fn detail(&self) -> Vec<String> {
        let selected = self.selected.as_ref();
        let Some(op) = selected.and_then(|id| self.operations.iter().find(|op| op.id == *id)) else {
            return Vec::new();
        };
        let mut lines = vec![format!("{} in {}", file_name(&op.path), folder_of(&op.path))];
        let by = staged_by(&op.staged_by);
        if !by.is_empty() {
            lines.push(format!("Staged by {by}."));
        }
        match self.plans.get(&op.path) {
            Some(plan) => {
                lines.push(sentence(&plan_status(plan).0));
                lines.extend(plan_lines(plan));
            }
            None => lines.push("Not checked against the photo yet.".to_string()),
        }
        lines
    }
}

/// What the user did on a page, once it is drawn.
enum Act {
    Back,
    Check,
    DeleteAll,
    Sort(Column),
    Select(String),
    Save,
    Delete,
}

/// The line at the top of a page: the way back, its title, and what is on the right of it.
pub(crate) fn head(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) -> bool {
    let mut back = false;
    ui.horizontal(|ui| {
        back = theme::button(ui, "Back to the photos", true).clicked();
        ui.add_space(6.0);
        ui.label(theme::strong(title, TITLE));
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    ui.add_space(6.0);
    back
}

/// A cell of a table: one line, cut where there is no more room.
pub(crate) fn cell(ui: &Ui, rect: Rect, text: &str, ink: Color32, family: FontFamily) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), FontId::new(theme::BODY, family), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 14.0).max(10.0));
    let galley = ui.painter().layout_job(job);
    let top = rect.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(rect.left() + 8.0, top), galley, ink);
}

/// The columns of a table across `rect`, by their shares of its width.
pub(crate) fn columns(rect: Rect, shares: &[f32]) -> Vec<Rect> {
    let mut left = rect.left();
    shares
        .iter()
        .map(|share| {
            let width = rect.width() * share;
            let column = Rect::from_min_size(pos2(left, rect.top()), vec2(width, rect.height()));
            left += width;
            column
        })
        .collect()
}

const ROW: f32 = 30.0;

/// The columns of Pending Changes with their shares of the width. Who staged a change has a column only
/// where that was not the window alone.
fn pending_columns(with_by: bool) -> Vec<(&'static str, Column, f32)> {
    if with_by {
        vec![
            ("File", Column::File, 0.20),
            ("Field", Column::Field, 0.14),
            ("Change", Column::Change, 0.26),
            ("Staged by", Column::By, 0.18),
            ("Check", Column::Check, 0.22),
        ]
    } else {
        vec![
            ("File", Column::File, 0.22),
            ("Field", Column::Field, 0.16),
            ("Change", Column::Change, 0.32),
            ("Check", Column::Check, 0.30),
        ]
    }
}

/// What the Pending Changes page says above its rows when not all of them were staged in the window.
fn not_of_the_window(rows: &[PendingRow]) -> Option<String> {
    let others = rows.iter().filter(|row| !row.by.is_empty()).count();
    let (staged, them) = match others {
        0 => return None,
        1 => ("1 change was not staged in the window".to_string(), "it"),
        n => (format!("{n} changes were not staged in the window"), "them"),
    };
    Some(format!(
        "{staged}: \"Staged by\" says who did. \"Write Changed Metadata\" writes {them} too."
    ))
}

impl App {
    pub(crate) fn pending_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let mut acts = Vec::new();
        let rows = self.pending.rows();
        let title = match rows.len() {
            1 => "Pending Changes: 1 change".to_string(),
            n => format!("Pending Changes: {n} changes"),
        };
        let checking = self.pending.checking;
        let any = !rows.is_empty();
        if head(ui, &title, |ui| {
            if theme::button(ui, "Delete all changes", any && !self.writing).clicked() {
                acts.push(Act::DeleteAll);
            }
            let check = if checking {
                "Checking…"
            } else {
                "Check against the photos"
            };
            if theme::button(ui, check, any && !checking).clicked() {
                acts.push(Act::Check);
            }
        }) {
            acts.push(Act::Back);
        }
        let summary = if self.pending.summary.is_empty() {
            "Nothing is written until \"Write Changed Metadata\". Check the changes against the photos to see what a \
             write would do."
        } else {
            self.pending.summary.as_str()
        };
        ui.add(egui::Label::new(egui::RichText::new(summary).color(c.quiet)).wrap());
        if !self.space_note.is_empty() {
            ui.label(egui::RichText::new(&self.space_note).color(c.quiet));
        }
        if !self.pending.note.is_empty() {
            ui.label(egui::RichText::new(&self.pending.note).color(c.problem));
        }
        let others = not_of_the_window(&rows);
        if let Some(others) = &others {
            ui.add(egui::Label::new(egui::RichText::new(others).color(c.staged)).wrap());
        }
        ui.add_space(6.0);
        if any {
            let columns = pending_columns(others.is_some());
            self.pending_detail(ui, &mut acts);
            pending_head(ui, &columns, self.pending.order, &mut acts);
            pending_rows(ui, &columns, &rows, self.pending.selected.as_deref(), &mut acts);
        } else {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(theme::strong("Nothing is staged.", TITLE).color(c.quiet)));
        }
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Check => self.check_pending(),
                Act::DeleteAll => {
                    let all: Vec<String> = self.pending.operations.iter().map(|op| op.id.clone()).collect();
                    self.change_pending(Cmd::Discard { operation_ids: all });
                }
                Act::Sort(column) => self.pending.sort(column),
                Act::Select(id) => self.pending.select(&id),
                Act::Save => {
                    if let Some(operation_id) = self.pending.selected.clone() {
                        let text = self.pending.edit.clone();
                        self.change_pending(Cmd::EditPending { operation_id, text });
                    }
                }
                Act::Delete => {
                    if let Some(id) = self.pending.selected.clone() {
                        self.change_pending(Cmd::Discard {
                            operation_ids: vec![id],
                        });
                    }
                }
            }
        }
    }

    /// What the selected row does, and the entry to correct it.
    fn pending_detail(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let detail = self.pending.detail();
        if detail.is_empty() {
            return;
        }
        // The entry and its buttons are at the bottom, in a panel of their own: a panel takes the height
        // that it had in the frame before, so the lines that a check adds above them would move them
        // down for a frame, and a click in that frame would be lost.
        egui::Panel::bottom("pending entry")
            .frame(Frame::new().inner_margin(Margin { top: 6, ..Margin::ZERO }))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, "Delete this change", !self.writing).clicked() {
                            acts.push(Act::Delete);
                        }
                        if theme::button(ui, "Save this change", !self.writing).clicked() {
                            acts.push(Act::Save);
                        }
                        let edit = TextEdit::singleline(&mut self.pending.edit)
                            .id(Id::unique("the selected change"))
                            .margin(Margin::symmetric(8, 6))
                            .desired_width(f32::INFINITY);
                        let box_ = ui.add(edit).accessible_name("The change of the selected row");
                        if box_.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                            acts.push(Act::Save);
                        }
                    });
                });
            });
        egui::Panel::bottom("pending detail")
            .frame(Frame::new().inner_margin(Margin {
                top: 10,
                ..Margin::ZERO
            }))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("pending detail lines")
                    .max_height(150.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in &detail {
                            ui.add(
                                egui::Label::new(egui::RichText::new(line).color(c.text))
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    });
            });
    }

    /// Every photo of the last write with its outcome.
    pub(crate) fn results_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let title = format!(
            "Result of the {} ({})",
            self.results_of,
            crate::text::photos(self.results.len())
        );
        if head(ui, &title, |_| {}) {
            self.open_page(Page::Browse);
        }
        ui.add(egui::Label::new(egui::RichText::new(&self.write_status).color(c.quiet)).wrap());
        ui.add_space(6.0);
        theme::rule(ui);
        ScrollArea::vertical()
            .id_salt("result rows")
            .auto_shrink(false)
            .show_rows(ui, ROW, self.results.len(), |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for entry in self.results.get(range).unwrap_or_default() {
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
                    let label = format!("{}: {} {}", file_name(&entry.path), entry.outcome, entry.reason);
                    response.widget_info(|| WidgetInfo::labeled(Role::ListItem, true, label.trim()));
                    let at = columns(rect, &[0.24, 0.16, 0.60]);
                    let (ink, icon) = if entry.ok {
                        (c.written, Icon::Check)
                    } else {
                        (c.problem, Icon::Alert)
                    };
                    cell(ui, at[0], &file_name(&entry.path), c.text, FontFamily::Proportional);
                    let icon_at = Rect::from_center_size(pos2(at[1].left() + 14.0, rect.center().y), vec2(11.0, 11.0));
                    theme::paint_icon(ui.painter(), icon, icon_at, ink);
                    let text = at[1].with_min_x(at[1].left() + 18.0);
                    cell(ui, text, entry.outcome, ink, theme::medium());
                    cell(ui, at[2], &entry.reason, c.quiet, FontFamily::Proportional);
                    let response = response.on_hover_text(entry.path.as_str());
                    if !entry.reason.is_empty() {
                        response.on_hover_text(entry.reason.as_str());
                    }
                }
            });
    }

    /// The Recovery view: the transactions that wait for the user's decision, the photos that are
    /// missing and have a copy left by an interrupted replace, and the leftover working folders.
    pub(crate) fn recovery_page(&mut self, ui: &mut Ui) {
        enum Act {
            Resolve(String, Resolution),
            Recover(ApiBackup),
            CleanUp,
        }
        let c = colors(ui);
        let mut acts = Vec::new();
        let leftovers = !self.review.inventory.orphan_staging.is_empty();
        if head(ui, "Recovery", |ui| {
            if leftovers && theme::button(ui, "Remove leftover working files", !self.writing).clicked() {
                acts.push(Act::CleanUp);
            }
        }) {
            return self.open_page(Page::Browse);
        }
        for note in [&self.recovery_notes.0, &self.recovery_notes.1] {
            if !note.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(note).color(c.quiet)).wrap());
            }
        }
        if !self.needs_recovery() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(theme::strong("Nothing waits for a decision.", TITLE).color(c.quiet)));
        }
        // What can be done about a photo: put its copy back, or keep it as it is.
        let row = |ui: &mut Ui, name: &str, detail: &str, put_back: bool, keep: bool| -> Option<Resolution> {
            let mut chosen = None;
            theme::rule(ui);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let free = !self.writing;
                    if keep
                        && theme::button(ui, "Keep as it is", free)
                            .accessible_name(format!("Keep as it is: {name}"))
                            .clicked()
                    {
                        chosen = Some(Resolution::AcceptCurrent);
                    }
                    if put_back
                        && theme::button(ui, "Restore from the copy", free)
                            .accessible_name(format!("Restore from the copy: {name}"))
                            .clicked()
                    {
                        chosen = Some(Resolution::PutBack);
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.label(theme::strong(name, theme::BODY));
                        ui.add(egui::Label::new(egui::RichText::new(detail).color(c.quiet)).wrap());
                    });
                });
            });
            ui.add_space(4.0);
            chosen
        };
        ScrollArea::vertical()
            .id_salt("recovery")
            .auto_shrink(false)
            .show(ui, |ui| {
                for item in &self.review.items {
                    let name = file_name(&item.path);
                    if let Some(resolution) = row(ui, &name, &sentence(&item.detail), item.can_put_back, true) {
                        acts.push(Act::Resolve(item.transaction_id.clone(), resolution));
                    }
                }
                for backup in self.missing_photos() {
                    let detail = "This photo is missing. An interrupted replace left a copy of it. FastTagger can \
                                  restore the photo from this copy.";
                    if row(ui, &file_name(&backup.original_path), detail, true, false).is_some() {
                        acts.push(Act::Recover(backup.clone()));
                    }
                }
            });
        for act in acts {
            match act {
                Act::Resolve(id, resolution) => self.resolve(id, resolution),
                Act::Recover(backup) => self.recover_api_backup(backup),
                Act::CleanUp => self.clean_up(),
            }
        }
    }
}

type Columns = [(&'static str, Column, f32)];

fn shares(of: &Columns) -> Vec<f32> {
    of.iter().map(|(_, _, share)| *share).collect()
}

fn pending_head(ui: &mut Ui, shown: &Columns, order: Option<(Column, bool)>, acts: &mut Vec<Act>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    for (at, (title, column, _)) in columns(rect, &shares(shown)).into_iter().zip(shown) {
        let sorted = order.filter(|(by, _)| by == column).map(|(_, reversed)| reversed);
        if column_title(ui, at, Id::unique("pending column").with(title), title, sorted) {
            acts.push(Act::Sort(*column));
        }
    }
    theme::rule(ui);
}

/// The title of a column that rows are sorted by: whether it was clicked. `sorted` says that they are,
/// and whether the order is reversed.
pub(crate) fn column_title(ui: &Ui, at: Rect, id: Id, title: &str, sorted: Option<bool>) -> bool {
    let c = colors(ui);
    let response = ui.interact(at, id, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Sort by {title}")));
    let ink = if response.hovered() || response.has_focus() {
        c.accent
    } else {
        c.quiet
    };
    let galley = ui
        .painter()
        .layout_no_wrap(title.to_string(), FontId::new(SMALL, theme::medium()), ink);
    let width = galley.size().x;
    let top = at.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(at.left() + 8.0, top), galley, ink);
    if let Some(reversed) = sorted {
        let mark = Rect::from_center_size(pos2(at.left() + width + 18.0, at.center().y), vec2(8.0, 8.0));
        let icon = if reversed { Icon::Up } else { Icon::Down };
        theme::paint_icon(ui.painter(), icon, mark, ink);
    }
    response.clicked()
}

fn pending_rows(ui: &mut Ui, shown: &Columns, rows: &[PendingRow], selected: Option<&str>, acts: &mut Vec<Act>) {
    let c = colors(ui);
    let shares = shares(shown);
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical()
        .id_salt("pending rows")
        .auto_shrink(false)
        .show_rows(ui, ROW, rows.len(), |ui, range| {
            for row in rows.get(range).unwrap_or_default() {
                let rect = ui
                    .allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover())
                    .0;
                let response = ui.interact(rect, Id::unique("pending").with(&row.id), Sense::click());
                let chosen = selected == Some(row.id.as_str());
                let mut label = format!("{}: {}: {}", row.file, row.field, row.change);
                if !row.by.is_empty() {
                    label.push_str(&format!(", staged by {}", row.by));
                }
                theme::say_option(&response, &label, chosen);
                if chosen {
                    ui.painter().rect_filled(rect, 5.0, c.selected);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, 5.0, c.hover);
                }
                if response.has_focus() {
                    let edge = Stroke::new(1.5, c.accent);
                    ui.painter().rect_stroke(rect, 5.0, edge, egui::StrokeKind::Inside);
                }
                let change = if row.change.is_empty() {
                    "(clear the field)"
                } else {
                    &row.change
                };
                let plain = FontFamily::Proportional;
                for (at, (_, column, _)) in columns(rect, &shares).into_iter().zip(shown) {
                    let (text, ink, family) = match column {
                        Column::File => (row.file.as_str(), c.text, plain.clone()),
                        Column::Field => (row.field.as_str(), c.text, plain.clone()),
                        Column::Change => (change, c.text, plain.clone()),
                        Column::By => (row.by.as_str(), c.staged, plain.clone()),
                        Column::Check if row.problem => (row.status.as_str(), c.problem, theme::medium()),
                        Column::Check => (row.status.as_str(), c.quiet, plain.clone()),
                    };
                    cell(ui, at, text, ink, family);
                }
                let response = response.on_hover_text(format!("{}\n{}", row.folder, row.change));
                if response.clicked() {
                    acts.push(Act::Select(row.id.clone()));
                }
            }
        });
}
