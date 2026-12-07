//! The page "Several Folders": the choice of folders that are shown together, merged or in groups
//! (SPEC.md §3.2; FPT chooses them in a tree of folders, not on a page). Nothing is opened before it
//! is asked for.

use crate::app::{App, Page};
use crate::pages::head;
use crate::theme::{self, BODY, TITLE, colors};
use eframe::egui::{self, Align, Layout, ScrollArea, Ui, vec2};
use fasttagger_core::thumbs::in_group_order;
use std::path::PathBuf;

impl App {
    /// The folders that are chosen on the page, in the order of their groups.
    pub fn several(&self) -> &[PathBuf] {
        &self.several
    }

    /// What was opened recently, the latest first: each entry is the folders opened together.
    pub fn recent(&self) -> &[Vec<PathBuf>] {
        &self.recent
    }

    /// The page begins with what is open.
    pub(crate) fn open_several(&mut self) {
        self.several.clone_from(&self.folders);
    }

    /// The dialog answered.
    pub(crate) fn more_folders(&mut self, more: Vec<PathBuf>) {
        self.several.extend(more);
        self.several = in_group_order(std::mem::take(&mut self.several));
    }

    /// Shows the open folders in groups, or merged. The same photos stay selected, and what is ticked
    /// for them stays ticked.
    pub(crate) fn set_grouped(&mut self, grouped: bool) {
        if self.grouped != grouped {
            self.grouped = grouped;
            self.indexer.arrange(grouped);
        }
    }

    pub(crate) fn several_page(&mut self, ui: &mut Ui) {
        let c = colors(ui);
        let (mut add, mut clear, mut open) = (false, false, false);
        let any = !self.several.is_empty();
        let name = match self.several.len() {
            1 => "Open this folder",
            _ => "Open these folders",
        };
        let back = head(ui, "Several Folders", |ui| {
            open = theme::primary(ui, name, any).clicked() && any;
            clear = theme::button(ui, "Clear", any).clicked() && any;
            add = theme::button(ui, "Add Folders…", true).clicked();
        });
        let about = "These folders are shown together, merged or in groups. The folders in them are not: add them \
                     too, if you want them.";
        ui.add(egui::Label::new(egui::RichText::new(about).color(c.quiet)).wrap());
        ui.add_space(6.0);
        theme::rule(ui);
        if !any {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(theme::strong("No folder is chosen.", TITLE).color(c.quiet)));
        }
        let mut removed = None;
        ScrollArea::vertical()
            .id_salt("chosen folders")
            .auto_shrink(false)
            .show(ui, |ui| {
                for (row, folder) in self.several.iter().enumerate() {
                    let path = folder.to_string_lossy();
                    let size = vec2(ui.available_width(), 36.0);
                    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, "Remove", true)
                            .accessible_name(format!("Remove {path}"))
                            .clicked()
                        {
                            removed = Some(row);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let text = egui::RichText::new(path.as_ref()).size(BODY);
                            theme::elided(ui, text).on_hover_text(path.as_ref());
                        });
                    });
                    theme::rule(ui);
                }
            });
        if let Some(row) = removed {
            self.several.remove(row);
        }
        if clear {
            self.several.clear();
        }
        if add {
            self.ask_more_folders();
        }
        if open {
            self.open_folders(self.several.clone());
        } else if back {
            self.open_page(Page::Browse);
        }
    }
}
