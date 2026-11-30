//! Retained Originals (SPEC.md §8.8): what FastTagger keeps of the photos it wrote, and its removal.
//! Nothing is removed by itself. A removal is asked for, named in a question, and confirmed; what is
//! confirmed is exactly what the question named.

use crate::app::{App, Page};
use crate::pages::{cell, columns, head};
use crate::text::{
    REPLACED, RetainedLine, removable, removable_replaced, removal_question, removal_summary, replaced_question,
    retained_lines,
};
use crate::theme::{self, colors};
use crate::worker::{Cmd, RetainedView};
use eframe::egui::{
    self, Align, FontFamily, Id, Layout, Rect, Role, ScrollArea, Sense, Ui, UiBuilder, WidgetInfo, vec2,
};
use fasttagger_core::commit::Retained;
use fasttagger_core::engine::RemovalReport;
use fasttagger_core::model::now_ms;
use std::path::Path;

#[derive(Default)]
pub struct RetainedPage {
    /// What is retained next to the photos of the open folders, as the worker last reported it.
    here: Vec<Retained>,
    lines: Vec<RetainedLine>,
    /// What the last removal did, how far a running one is, or why there is no list.
    note: String,
    /// The question before a removal, and the removal.
    question: Option<(String, Cmd)>,
    /// A removal is running.
    removing: bool,
}

impl RetainedPage {
    pub fn lines(&self) -> &[RetainedLine] {
        &self.lines
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// The question that is being asked.
    pub fn question(&self) -> Option<&str> {
        self.question.as_ref().map(|(question, _)| question.as_str())
    }

    pub fn is_removing(&self) -> bool {
        self.removing
    }

    /// The question is answered with no, or what it was about is not shown any more.
    pub(crate) fn forget_question(&mut self) {
        self.question = None;
    }

    /// How far a removal is.
    pub(crate) fn progress(&mut self, status: &str) {
        if self.removing {
            self.note = status.to_string();
        }
    }

    pub(crate) fn arrived(&mut self, result: fasttagger_core::Result<RetainedView>) {
        self.forget_question();
        let view = result.unwrap_or_else(|e| {
            self.note = e.message;
            RetainedView::default()
        });
        let now = now_ms();
        self.lines.clear();
        for (place, here) in view.here.iter().enumerate() {
            for mut line in retained_lines(Some(here), &[], now) {
                // The place of the folder among those that are open, and what of it.
                if !line.key.is_empty() {
                    line.key = format!("{place}/{}", line.key);
                }
                self.lines.push(line);
            }
        }
        self.lines.extend(retained_lines(None, &view.others, now));
        self.here = view.here;
    }

    /// "Remove" of a line: asks first, and notes what it asks about.
    fn ask(&mut self, key: &str) {
        let Some((place, key)) = key.split_once('/') else {
            return;
        };
        let place = place.parse::<usize>().ok();
        let Some(here) = place.and_then(|place| self.here.get(place)) else {
            return;
        };
        let question = if key == REPLACED {
            let free = removable_replaced(here);
            let transaction_ids: Vec<String> = free.iter().map(|found| found.transaction_id.clone()).collect();
            (!free.is_empty()).then(|| (replaced_question(here, &free), Cmd::RemoveReplaced { transaction_ids }))
        } else {
            let (copies, free) = removable(here, key);
            let backup_ids: Vec<String> = free.iter().map(|copy| copy.backup_id.clone()).collect();
            (!free.is_empty()).then(|| (removal_question(&copies, &free), Cmd::RemoveRetained { backup_ids }))
        };
        if question.is_some() {
            self.note.clear();
            self.question = question;
        }
    }
}

/// What the user did on the page, once it is drawn.
enum Act {
    Back,
    Stop,
    Ask(String),
    Open(String),
    Confirmed,
    Declined,
}

const ROW: f32 = 36.0;
const SHARES: [f32; 4] = [0.30, 0.46, 0.10, 0.14];

impl App {
    /// What the page Retained Originals shows.
    pub fn retained(&self) -> &RetainedPage {
        &self.retained
    }

    pub(crate) fn open_retained(&mut self) {
        self.retained = RetainedPage {
            removing: self.retained.removing,
            ..RetainedPage::default()
        };
        self.list_retained();
    }

    /// Asks for the list, for the folders that are open.
    pub(crate) fn list_retained(&mut self) {
        if let Err(why) = self.try_send(Cmd::Retained) {
            self.retained.note = why;
        }
    }

    /// The page, if it is open, looks into the folders that are open now.
    pub(crate) fn list_retained_again(&mut self) {
        if self.page == Page::Retained {
            self.list_retained();
        }
    }

    /// The user has confirmed the removal of what the question named.
    fn remove_retained(&mut self) {
        let Some((_, cmd)) = self.retained.question.take() else {
            return;
        };
        let what = match cmd {
            Cmd::RemoveReplaced { .. } => "Removing replaced photos…",
            _ => "Removing retained originals…",
        };
        match self.try_send(cmd) {
            Ok(()) => {
                self.writing = true;
                self.retained.removing = true;
                self.retained.note = "Removing…".to_string();
                self.write_status = what.to_string();
            }
            Err(why) => self.retained.note = why,
        }
    }

    /// The answer to a removal, of retained originals or of replaced photos.
    pub(crate) fn retained_removed(&mut self, result: fasttagger_core::Result<RemovalReport>, of: fn(usize) -> String) {
        self.writing = false;
        self.retained.removing = false;
        let summary = match &result {
            Ok(report) => removal_summary(report, of),
            Err(e) => format!("Nothing was removed: {}", e.message),
        };
        self.retained.note.clone_from(&summary);
        self.write_status = summary;
        // The selected photo may have no original left to restore.
        self.refresh_view();
    }

    /// "Open" of another folder. The page stays, and is filled again when the folder has been listed.
    fn open_retained_folder(&mut self, key: &str) {
        if let Some(folder) = key.strip_prefix("folder:") {
            self.retained.note.clear();
            self.open_folder(Path::new(folder));
            self.page = Page::Retained;
        }
    }

    pub(crate) fn retained_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let page = &self.retained;
        let mut acts = Vec::new();
        if head(ui, "Retained Originals", |ui| {
            if page.removing && theme::button(ui, "Stop removing", true).clicked() {
                acts.push(Act::Stop);
            }
        }) {
            acts.push(Act::Back);
        }
        let about = "Before FastTagger replaces a photo, it keeps the photo as it was, in the folder .fasttagger next \
                     to it. \"Restore last write\" and \"Restore batch\" need these originals. They stay until you \
                     remove them here.";
        ui.add(egui::Label::new(egui::RichText::new(about).color(c.quiet)).wrap());
        if !page.note.is_empty() {
            ui.add(egui::Label::new(theme::strong(&page.note, theme::BODY)).wrap());
        }
        ui.add_space(6.0);
        theme::rule(ui);
        let free = !page.removing && !self.writing && page.question.is_none();
        ScrollArea::vertical()
            .id_salt("retained rows")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for line in &page.lines {
                    if let Some(act) = retained_row(ui, line, free) {
                        acts.push(act);
                    }
                }
            });
        if let Some(question) = page.question() {
            let frame = egui::Frame::popup(ui.style()).inner_margin(18.0);
            let window = egui::Modal::new(Id::unique("remove originals")).frame(frame);
            let answer = window.show(ui.ctx(), |ui| {
                ui.set_width(460.0);
                ui.label(question);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if theme::primary(ui, "Remove them", !self.writing).clicked() {
                        acts.push(Act::Confirmed);
                    }
                    if theme::button(ui, "Keep them", true).clicked() {
                        acts.push(Act::Declined);
                    }
                });
            });
            if answer.should_close() {
                acts.push(Act::Declined);
            }
        }
        for act in acts {
            match act {
                Act::Back => self.open_page(Page::Browse),
                Act::Stop => self.worker.cancel(),
                Act::Ask(key) => self.retained.ask(&key),
                Act::Open(key) => self.open_retained_folder(&key),
                Act::Confirmed => self.remove_retained(),
                Act::Declined => self.retained.forget_question(),
            }
        }
    }
}

fn retained_row(ui: &mut Ui, line: &RetainedLine, free: bool) -> Option<Act> {
    let c = colors(ui);
    let mut act = None;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
    let at = columns(rect, &SHARES);
    if ui.is_rect_visible(rect) {
        let label = format!("{}: {} {}", line.name, line.detail, line.size);
        response.widget_info(|| WidgetInfo::labeled(Role::ListItem, true, label.trim()));
        let family = if line.heading {
            theme::medium()
        } else {
            FontFamily::Proportional
        };
        let name = if line.heading {
            at[0]
        } else {
            at[0].with_min_x(at[0].left() + 14.0)
        };
        // A copy without a record is named whole: it is looked for in a file manager.
        let name = if line.detail.is_empty() {
            name.with_max_x(at[1].right())
        } else {
            name
        };
        cell(ui, name, &line.name, c.text, family);
        cell(ui, at[1], &line.detail, c.quiet, FontFamily::Proportional);
        cell(ui, at[2], &line.size, c.text, FontFamily::Proportional);
        response.on_hover_text(format!("{}\n{}", line.name, line.detail).trim_end());
    }
    if line.can_remove || line.can_open {
        let place: Rect = at[3].shrink2(vec2(6.0, 3.0));
        let builder = UiBuilder::new()
            .max_rect(place)
            .id_salt(("retained", &line.key))
            .layout(Layout::right_to_left(Align::Center));
        // It lies over the row and takes no place of its own.
        let mut over = ui.new_child(builder);
        let (text, name) = match (line.can_remove, line.heading) {
            (true, true) => ("Remove all…", format!("Remove: {}", line.name)),
            (true, false) => ("Remove…", format!("Remove: {}", line.name)),
            (false, _) => ("Open", format!("Open: {}", line.name)),
        };
        let button = theme::button(&mut over, text, free).accessible_name(name);
        if button.gained_focus() {
            button.scroll_to_me(None);
        }
        if button.clicked() {
            let key = line.key.clone();
            act = Some(if line.can_remove { Act::Ask(key) } else { Act::Open(key) });
        }
    }
    act
}
