//! How the window is drawn: the bar at the top, the notices, the photos, the line at the bottom. The
//! keyword panel is in [`crate::panel`], the pages in the place of the photos are in
//! [`crate::pages`]. Nothing here reads a file or waits.

use crate::app::{About, App, Page, folders_label};
use crate::arrange::{DATE_CHANGED, DATE_TAKEN, size_slider};
use crate::filing::PhotoClick;
use crate::grid::{Cell, Move};
use crate::keys::{self, Keys};
use crate::look::Brightness;
use crate::text::{file_name, photos};
use crate::theme::{self, BODY, Colors, Icon, SMALL, colors};
use eframe::egui::{
    self, Align, CentralPanel, Color32, EventFilter, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Modifiers,
    Panel, Rect, Role, ScrollArea, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::sort::SortBy;
use fasttagger_core::thumbs::NOT_SHOWN;
use std::path::PathBuf;

/// Where the grid is and what of it is seen, as it was drawn last.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// How far it is scrolled.
    pub top: f32,
    /// The height of what is on screen, and of a row.
    pub height: f32,
    pub row_height: f32,
    /// The width of the place of a picture.
    pub picture: f32,
}

impl Default for Geometry {
    fn default() -> Geometry {
        // As a window of the usual size has it, until it is drawn.
        Geometry {
            top: 0.0,
            height: 700.0,
            row_height: 210.0,
            picture: 220.0,
        }
    }
}

/// What the user asked for in the bars, once they are drawn, or in the menu bar of macOS.
pub(crate) enum Ask {
    Folder,
    Open(Vec<PathBuf>),
    Page(Page),
    Write,
    Cancel,
    LargerView,
    Slideshow,
    ExportSlideshow,
    StopExport,
    MultiTagger,
    AddList,
    ExportSettings,
    KeepSettingsBeside,
    PutAway(About),
    Brightness(Brightness),
    Grouped(bool),
    /// The button of the order: by what first, in which direction.
    Sort(Option<SortBy>, Option<bool>),
    RestoreLast,
    /// The list of the keys (F1).
    Keys,
    /// Whether the user has confirmed it; `None` asks.
    RestoreBatch(Option<bool>),
}

/// The height of a line under the name of a photo.
const LABEL_LINE: f32 = 17.0;

/// The grid takes the keyboard as one; its cells do not.
pub(crate) fn grid_id() -> Id {
    Id::unique("photos")
}

fn bar(ui: &Ui, margin: Margin) -> Frame {
    Frame::new().fill(colors(ui).panel).inner_margin(margin)
}

impl App {
    pub(crate) fn show_window(&mut self, ui: &mut Ui) {
        self.draw(ui);
        // Between two frames no place of a photo is in use.
        self.arrange_if_due();
        // After what this frame sent the worker, so that the window's MCP server waits for its answers.
        #[cfg(feature = "ui-test")]
        crate::window_mcp::waits_for_its_work(ui.ctx(), self.waits_for_the_worker());
    }

    fn draw(&mut self, ui: &mut Ui) {
        // Over everything, and first: while it is open, it has the keys.
        self.keys_list(ui);
        self.shortcuts(ui);
        self.lists_question(ui);
        self.boxes_due();
        if let Some(viewing) = &self.viewing {
            if viewing.beside {
                // In the place of the photos, beside the keyword panel.
                self.keywords_beside(ui);
            }
            return self.larger_view_window(ui);
        }
        let mut asks = Vec::new();
        Panel::top("bar")
            .frame(bar(ui, Margin::symmetric(12, 9)))
            .show(ui, |ui| self.top_bar(ui, &mut asks));
        if !self.notices.is_empty() {
            Panel::top("notices")
                .frame(bar(ui, Margin::symmetric(12, 6)))
                .show(ui, |ui| self.show_notices(ui, &mut asks));
        }
        Panel::bottom("status")
            .frame(bar(ui, Margin::symmetric(12, 4)))
            .show(ui, |ui| self.status_bar(ui, &mut asks));
        match self.page {
            Page::Browse => {
                if self.multi.is_open() {
                    self.multi_panel(ui);
                } else if !self.entries().is_empty() {
                    self.keywords_beside(ui);
                }
                let canvas = Frame::new().fill(colors(ui).canvas);
                CentralPanel::default().frame(canvas).show(ui, |ui| {
                    if self.entries().is_empty() {
                        self.empty(ui, &mut asks);
                    } else {
                        self.photo_grid(ui);
                    }
                });
            }
            Page::FastTagger => self.fast_tagger_page(ui),
            Page::Pending
            | Page::Results
            | Page::Recovery
            | Page::Settings
            | Page::Import
            | Page::Search
            | Page::Metadata
            | Page::Retained
            | Page::About
            | Page::Several
            | Page::Arrange
            | Page::Inspect
            | Page::Compare
            | Page::Commands => {
                CentralPanel::default()
                    .frame(bar(ui, Margin::symmetric(20, 14)))
                    .show(ui, |ui| match self.page {
                        Page::Pending => self.pending_page(ui),
                        Page::Import => self.import_page(ui),
                        Page::Recovery => self.recovery_page(ui),
                        Page::Settings => self.settings_page(ui),
                        Page::Search => self.search_page(ui),
                        Page::Metadata => self.metadata_page(ui),
                        Page::Retained => self.retained_page(ui),
                        Page::About => self.about_page(ui),
                        Page::Several => self.several_page(ui),
                        Page::Arrange => self.arrange_page(ui),
                        Page::Inspect | Page::Compare => self.table_window(ui),
                        Page::Commands => self.command_page(ui),
                        _ => self.results_page(ui),
                    });
            }
        }
        self.restore_question(ui, &mut asks);
        self.files_questions(ui);
        for ask in asks {
            self.asked(ask);
        }
    }

    /// Does what was asked for in the bars or in the menu bar.
    pub(crate) fn asked(&mut self, ask: Ask) {
        match ask {
            Ask::Folder => self.ask_folder(),
            Ask::Open(folders) => self.open_folders(folders),
            Ask::Page(page) => self.open_page(page),
            Ask::Write => self.write(),
            Ask::Cancel => self.worker.cancel(),
            Ask::LargerView => self.toggle_larger_view(),
            Ask::Slideshow => self.start_slideshow(),
            Ask::ExportSlideshow => self.ask_export_folder(),
            Ask::StopExport => self.stop_export(),
            Ask::MultiTagger => self.open_multi_tagger(),
            Ask::AddList => self.ask_keyword_list(),
            Ask::ExportSettings => self.ask_settings_file(),
            Ask::KeepSettingsBeside => self.keep_settings_beside(),
            Ask::PutAway(about) => self.put_away(about),
            Ask::Grouped(grouped) => self.set_grouped(grouped),
            Ask::Sort(by, ascending) => self.sort_by(by, ascending),
            Ask::RestoreLast => self.restore_last(),
            Ask::Keys => self.open_keys(),
            Ask::RestoreBatch(confirmed) => match confirmed {
                None => self.confirm_restore = true,
                Some(false) => self.confirm_restore = false,
                Some(true) => self.restore_batch(),
            },
            Ask::Brightness(brightness) => {
                self.look.brightness = brightness;
                self.apply_brightness();
            }
        }
    }

    /// The lines of the folder button's list of recent folders: their names, and the folders.
    pub(crate) fn recent_lines(&self) -> Vec<(String, Vec<PathBuf>)> {
        let line = |folders: &Vec<PathBuf>| {
            let label = match folders.as_slice() {
                [one] => file_name(&one.to_string_lossy()),
                many => folders_label(many),
            };
            (label, folders.clone())
        };
        self.recent.iter().map(line).collect()
    }

    /// The lines of the folder button's list of subfolders; none while no folder is open.
    pub(crate) fn subfolder_lines(&self) -> Option<Vec<(String, Vec<PathBuf>)>> {
        if self.folders.is_empty() {
            return None;
        }
        let line = |folder: &PathBuf| (file_name(&folder.to_string_lossy()), vec![folder.clone()]);
        Some(self.around.down.iter().map(line).collect())
    }

    /// What the photos can be sorted by in the menu of the order: the name, the date taken, the date of the
    /// file, and a field that was chosen on the page, as long as it is in use.
    pub(crate) fn sort_lines(&self) -> Vec<(SortBy, String)> {
        let first = &self.arrangement().first.by;
        let mut lines = vec![
            (SortBy::FileName, "Name".to_string()),
            (SortBy::DateTaken, DATE_TAKEN.to_string()),
            (SortBy::FileDate, DATE_CHANGED.to_string()),
        ];
        if let SortBy::Field(_) = first {
            lines.push((first.clone(), self.sorted_by().to_string()));
        }
        lines
    }

    /// The keyword panel at the right, beside the photos or the larger view; one panel, as wide in both.
    fn keywords_beside(&mut self, ui: &mut Ui) {
        Panel::right("keywords")
            .frame(bar(ui, Margin::ZERO))
            .default_size(390.0)
            .size_range(320.0..=620.0)
            .show(ui, |ui| self.right_panel(ui));
    }

    /// The keys that work wherever the keyboard is.
    fn shortcuts(&mut self, ui: &Ui) {
        if self.is_filing() {
            // The menu or the question of a file command has the keys: nothing under it is begun.
            return;
        }
        // The list of suggestions under an entry box takes its keys first: Esc closes only the list.
        self.suggest.keys(ui.ctx());
        let pressed = |keys: Keys| ui.input_mut(|input| keys.take(input));
        if pressed(keys::LARGER_VIEW) {
            self.toggle_larger_view();
        }
        if let Some(viewing) = &self.viewing {
            if viewing.beside {
                // Beside the keyword panel, what is ticked or typed there is staged, the panel is searched,
                // and Esc in the panel gives the keyboard to the photo.
                if pressed(keys::STAGE) {
                    self.suggest.close();
                    self.stage_asked();
                }
                if pressed(keys::FIND_KEYWORD) {
                    self.panel.focus_search = true;
                }
                let taken = egui::Popup::is_any_open(ui.ctx());
                if !taken && ui.input(|input| input.key_pressed(Key::Escape)) && self.larger_view_takes_keyboard() {
                    ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
                }
            }
            // The view has its own keys; nothing else is begun from it.
            return;
        }
        if pressed(keys::STAGE) {
            // What was typed is staged as it is.
            self.suggest.close();
            if self.page == Page::Settings {
                self.save_settings();
            } else if self.tables.is_open() {
                self.stage_table();
            } else {
                self.stage_asked();
            }
        }
        if pressed(keys::FAST_TAGGER) {
            self.open_page(Page::FastTagger);
        }
        // FPT: Ctrl-E opens the ExifTool Command Builder.
        if pressed(keys::COMMANDS) && self.page != Page::Commands {
            self.open_page(Page::Commands);
        }
        if self.page != Page::Settings && pressed(keys::SETTINGS) {
            self.open_page(Page::Settings);
        }
        if pressed(keys::SEARCH) && self.page != Page::Search {
            self.open_page(Page::Search);
        }
        if self.page == Page::Browse && !self.multi.is_open() && pressed(keys::FIND_KEYWORD) {
            self.panel.focus_search = true;
        }
        if self.page == Page::Browse && !self.shown.is_empty() && pressed(keys::ALL_METADATA) {
            self.open_page(Page::Metadata);
        }
        // FPT: Esc leaves the current viewer, or moves the focus from the Metadata Panel to the
        // image panel. An open menu or question takes the key itself.
        let taken = egui::Popup::is_any_open(ui.ctx()) || self.multi.is_asking();
        if !taken && ui.input(|input| input.key_pressed(Key::Escape)) {
            if self.page == Page::Browse {
                let at_photos = ui.memory(|memory| memory.has_focus(grid_id()));
                if self.multi.is_open() && !self.multi.close_line() && at_photos {
                    self.close_multi_tagger();
                }
                self.focus_photos = true;
            } else if self.page == Page::Import && self.importing.is_reviewing() {
                self.importing.cancel_review();
            } else if self.page == Page::Retained && self.retained.question().is_some() {
                self.retained.forget_question();
            } else if self.tables.give_up_entry() {
                // The table goes on.
            } else {
                self.open_page(Page::Browse);
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // The bars

    fn top_bar(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        ui.horizontal(|ui| {
            self.folder_menu(ui, asks);
            // One click to the tree of folders, as FPT's folder button is, where several are ticked.
            let several = theme::icon_button(ui, Icon::Folders, "Several Folders", self.page != Page::Several);
            if several.clicked() {
                asks.push(Ask::Page(Page::Several));
            }
            let around = &self.around;
            let mut go = |ui: &mut Ui, icon, name: &str, folder: &Option<PathBuf>| {
                if theme::icon_button(ui, icon, name, folder.is_some()).clicked()
                    && let Some(folder) = folder
                {
                    asks.push(Ask::Open(vec![folder.clone()]));
                }
            };
            // There is nothing around several folders.
            if self.folders.len() > 1 {
                let mut grouped = self.grouped;
                let box_ = ui.checkbox(&mut grouped, "Grouped by folder");
                if box_.changed() {
                    asks.push(Ask::Grouped(grouped));
                }
            } else {
                ui.spacing_mut().item_spacing.x = 2.0;
                go(ui, Icon::Left, "Previous folder", &around.previous);
                go(ui, Icon::Right, "Next folder", &around.next);
                go(ui, Icon::Up, "Up one folder", &around.up);
                ui.spacing_mut().item_spacing.x = 8.0;
            }
            let search = theme::icon_button(ui, Icon::Search, "Search Metadata", true);
            if search.on_hover_text(keys::SEARCH.name()).clicked() {
                asks.push(Ask::Page(Page::Search));
            }
            self.sort_menu(ui, asks);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // On a Mac the menu bar holds the same commands (crate::menu_bar).
                if !self.has_menu_bar() {
                    self.more_menu(ui, asks);
                }
                if self.writing {
                    if theme::button(ui, "Cancel", true)
                        .on_hover_text("No further photo is started. What was not started stays staged.")
                        .clicked()
                    {
                        asks.push(Ask::Cancel);
                    }
                    ui.spinner();
                }
                let changed = self.is_changed() || self.is_entry_changed();
                let ready = (self.pending_count > 0 || changed) && !self.writing;
                let write = theme::primary(ui, "Write Changed Metadata", ready);
                let write = if self.space_note.is_empty() {
                    write
                } else {
                    write.on_hover_text(self.space_note.as_str())
                };
                if write.clicked() {
                    asks.push(Ask::Write);
                }
                let label = match self.pending_count {
                    0 => "No pending changes".to_string(),
                    1 => "1 pending change".to_string(),
                    n => format!("{n} pending changes"),
                };
                let (ink, ground) = if self.pending_count == 0 {
                    (c.quiet, c.panel)
                } else {
                    (c.staged, c.staged_ground)
                };
                let shown = egui::Button::new(theme::strong(label, BODY).color(ink))
                    .fill(ground)
                    .stroke(Stroke::new(1.0, if self.pending_count == 0 { c.line } else { ground }))
                    .min_size(vec2(0.0, 32.0))
                    .corner_radius(16.0);
                let shown = ui
                    .add(shown)
                    .on_hover_text("Pending Changes: what is staged and not written");
                if shown.clicked() && !self.writing {
                    asks.push(Ask::Page(Page::Pending));
                }
            });
        });
    }

    fn folder_menu(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        let name = match self.folders.as_slice() {
            [] if self.found.is_some() => "Search results".to_string(),
            [] => "Open Image Folder…".to_string(),
            [one] => file_name(&one.to_string_lossy()),
            [first, ..] => format!("{} +{}", file_name(&first.to_string_lossy()), self.folders.len() - 1),
        };
        let font = FontId::new(BODY, theme::medium());
        let galley = egui::WidgetText::from(egui::RichText::new(&name).font(font)).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            260.0,
            egui::TextStyle::Button,
        );
        let size = vec2(galley.size().x + 66.0, 32.0);
        let (rect, button) = ui.allocate_exact_size(size, Sense::click());
        button.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Folder: {name}")));
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&button));
        let ground = if open || button.hovered() { c.hover } else { c.field };
        let edge = if button.has_focus() { c.accent } else { c.line };
        ui.painter()
            .rect(rect, 6.0, ground, Stroke::new(1.0, edge), StrokeKind::Inside);
        let icon = Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(17.0, 17.0));
        theme::paint_icon(ui.painter(), Icon::Folder, icon, c.accent);
        let text = pos2(rect.left() + 36.0, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(text, galley, c.text);
        let arrow = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(9.0, 9.0));
        theme::paint_icon(ui.painter(), Icon::Down, arrow, c.quiet);
        let button = if self.folders.is_empty() {
            button
        } else {
            button.on_hover_text(folders_label(&self.folders))
        };
        egui::Popup::menu(&button).width(340.0).show(|ui| {
            ui.set_min_width(330.0);
            if ui.button("Open Image Folder…").clicked() {
                asks.push(Ask::Folder);
            }
            if ui.button("Several Folders…").clicked() {
                asks.push(Ask::Page(Page::Several));
            }
            let mut list = |ui: &mut Ui, title: &str, none: &str, rows: Vec<(String, Vec<PathBuf>)>| {
                ui.separator();
                ui.label(theme::strong(title, SMALL).color(c.quiet));
                if rows.is_empty() {
                    ui.label(egui::RichText::new(none).color(c.quiet));
                }
                ScrollArea::vertical()
                    .id_salt(title)
                    .max_height(210.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (label, folders) in rows {
                            let row = ui.add(egui::Button::new(label.as_str()).truncate());
                            if row.on_hover_text(folders_label(&folders)).clicked() {
                                asks.push(Ask::Open(folders));
                            }
                        }
                    });
            };
            list(ui, "Recent folders", "No folder was opened yet.", self.recent_lines());
            if let Some(down) = self.subfolder_lines() {
                list(ui, "Subfolders", "There is no subfolder.", down);
            }
        });
    }

    /// The button of the order, "Sort: Name" with an arrow for the direction, and its menu: by the
    /// name, the date taken or the date of the file, the direction, and the page for everything else.
    fn sort_menu(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        let arrangement = self.arrangement();
        let enabled = self.arranging.known && self.page == Page::Browse;
        let text = format!("Sort: {}", self.sorted_by());
        let font = FontId::new(BODY, theme::medium());
        let galley = egui::WidgetText::from(egui::RichText::new(&text).font(font)).into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            200.0,
            egui::TextStyle::Button,
        );
        let size = vec2(galley.size().x + 44.0, 32.0);
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (rect, button) = ui.allocate_exact_size(size, sense);
        let direction = if arrangement.ascending {
            "ascending"
        } else {
            "descending"
        };
        button.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, format!("{text}, {direction}")));
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&button));
        let ground = if enabled && (open || button.hovered()) {
            c.hover
        } else {
            c.field
        };
        let edge = if button.has_focus() { c.accent } else { c.line };
        ui.painter()
            .rect(rect, 6.0, ground, Stroke::new(1.0, edge), StrokeKind::Inside);
        let ink = if enabled { c.text } else { c.disabled };
        let at = pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, ink);
        let arrow = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(13.0, 13.0));
        let icon = if arrangement.ascending {
            Icon::Up
        } else {
            Icon::ArrowDown
        };
        theme::paint_icon(ui.painter(), icon, arrow, if enabled { c.accent } else { c.disabled });
        let button = button.on_hover_text(match arrangement.ascending {
            true => "The order of the photos, ascending",
            false => "The order of the photos, descending",
        });
        egui::Popup::menu(&button).width(230.0).show(|ui| {
            ui.set_min_width(220.0);
            ui.label(theme::strong("Sort by", SMALL).color(c.quiet));
            let first = &arrangement.first.by;
            // A choice by the keyboard closes the menu too.
            for (by, name) in self.sort_lines() {
                if ui.radio(*first == by, name).clicked() {
                    asks.push(Ask::Sort(Some(by), None));
                    ui.close();
                }
            }
            ui.separator();
            for (ascending, name) in [(true, "Ascending"), (false, "Descending")] {
                if ui.radio(arrangement.ascending == ascending, name).clicked() {
                    asks.push(Ask::Sort(None, Some(ascending)));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("More…").on_hover_text("Sort and Thumbnails").clicked() {
                asks.push(Ask::Page(Page::Arrange));
            }
        });
    }

    fn more_menu(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let button = theme::icon_button(ui, Icon::More, "Menu", true);
        let mut brightness = self.look.brightness;
        egui::Popup::menu(&button).show(|ui| {
            ui.set_min_width(220.0);
            let there = self.page == Page::Browse && self.grid.selection().cursor().is_some();
            if theme::button(ui, "Larger view", there)
                .on_hover_text(format!(
                    "The photo that was selected last in the whole window: {}, or a double click.",
                    keys::LARGER_VIEW.name()
                ))
                .clicked()
            {
                asks.push(Ask::LargerView);
            }
            if theme::button(ui, "Slideshow", self.can_show_slides())
                .on_hover_text("The selected photos one after the other, with their captions (Space).")
                .clicked()
            {
                asks.push(Ask::Slideshow);
            }
            if theme::button(ui, "Export Slideshow…", self.can_export_slides())
                .on_hover_text("The selected photos as slides with their captions, as numbered JPEGs in a new folder.")
                .clicked()
            {
                asks.push(Ask::ExportSlideshow);
            }
            if theme::button(ui, "Fast Tagger", self.can_fast_tag())
                .on_hover_text(format!(
                    "One photo after the other, with an entry for its keywords ({}).",
                    keys::FAST_TAGGER.name()
                ))
                .clicked()
            {
                asks.push(Ask::Page(Page::FastTagger));
            }
            if theme::button(ui, "Sort and Thumbnails…", self.arranging.known).clicked() {
                asks.push(Ask::Page(Page::Arrange));
            }
            if theme::button(ui, "Inspect Metadata", self.can_inspect())
                .on_hover_text("One field of the selected photos as a table")
                .clicked()
            {
                asks.push(Ask::Page(Page::Inspect));
            }
            if theme::button(ui, "Compare Metadata", self.can_compare())
                .on_hover_text("Everything of 2 to 8 selected photos side by side")
                .clicked()
            {
                asks.push(Ask::Page(Page::Compare));
            }
            if theme::button(ui, "Command Builder", self.can_command())
                .on_hover_text(format!(
                    "{}: copy keywords from a photo, CSV export and import, rename by date, validate",
                    keys::COMMANDS.name()
                ))
                .clicked()
            {
                asks.push(Ask::Page(Page::Commands));
            }
            let multi = if self.multi.is_changed() {
                "MultiTagger (lists not saved)"
            } else {
                "MultiTagger"
            };
            let open = self.multi.is_open() && self.page == Page::Browse;
            if theme::button(ui, multi, !open && !self.entries().is_empty())
                .on_hover_text("Boxes of your lists beside the photos, one column for each list")
                .clicked()
            {
                asks.push(Ask::MultiTagger);
            }
            if ui.button("Add a Keyword List…").clicked() {
                asks.push(Ask::AddList);
            }
            let settings = if self.settings.is_changed() {
                "Settings (not saved)…"
            } else {
                "Settings…"
            };
            if ui.button(settings).on_hover_text(keys::SETTINGS.name()).clicked() {
                asks.push(Ask::Page(Page::Settings));
            }
            if ui
                .button("Import Settings…")
                .on_hover_text(
                    "Imports a settings file of FastPhotoTagger or of FastTagger, after it shows what will change",
                )
                .clicked()
            {
                asks.push(Ask::Page(Page::Import));
            }
            if ui
                .button("Export Settings…")
                .on_hover_text("Saves the fields, keyword lists and abbreviations in a file, to share with colleagues")
                .clicked()
            {
                asks.push(Ask::ExportSettings);
            }
            // Portable use: offered until the settings are kept next to the program.
            if self.settings_file.as_ref().is_some_and(|state| !state.kept)
                && ui
                    .button("Keep Settings Next to the Program")
                    .on_hover_text(
                        "Keeps the fields, keyword lists and settings in a file next to FastTagger too. They then move \
                         with the program, for example on a USB stick. Pending changes and retained originals stay on \
                         this computer.",
                    )
                    .clicked()
            {
                asks.push(Ask::KeepSettingsBeside);
            }
            ui.separator();
            if theme::button(ui, "View All Metadata", !self.shown.is_empty())
                .on_hover_text(format!(
                    "{}: what the files of the selected photos hold",
                    keys::ALL_METADATA.name()
                ))
                .clicked()
            {
                asks.push(Ask::Page(Page::Metadata));
            }
            let free = !self.writing;
            // Where the last write kept no copy of the original, the button says so.
            let restore_last = if self.no_copy_kept {
                "Restore last write (no copy kept)"
            } else {
                "Restore last write"
            };
            if theme::button(ui, restore_last, self.can_restore && free)
                .on_hover_text("Restores the selected photo as it was before its last write.")
                .on_disabled_hover_text(if self.no_copy_kept {
                    fasttagger_core::engine::NO_COPY_OF_LAST_WRITE
                } else {
                    "Restores the selected photo as it was before its last write."
                })
                .clicked()
            {
                asks.push(Ask::RestoreLast);
            }
            let batch = self.restorable.as_ref().map_or_else(
                || "Restore batch…".to_string(),
                |batch| format!("Restore batch ({})…", photos(batch.files)),
            );
            if theme::button(ui, &batch, self.restorable.is_some() && free).clicked() {
                asks.push(Ask::RestoreBatch(None));
            }
            if theme::button(ui, "Result per photo", !self.results.is_empty()).clicked() {
                asks.push(Ask::Page(Page::Results));
            }
            if theme::button(ui, "Recovery", self.needs_recovery()).clicked() {
                asks.push(Ask::Page(Page::Recovery));
            }
            if ui.button("Retained Originals").clicked() {
                asks.push(Ask::Page(Page::Retained));
            }
            ui.separator();
            ui.label(theme::strong("Appearance", SMALL).color(colors(ui).quiet));
            for (value, name) in [
                (Brightness::System, "As the system"),
                (Brightness::Light, "Light"),
                (Brightness::Dark, "Dark"),
            ] {
                ui.radio_value(&mut brightness, value, name);
            }
            ui.separator();
            // One line for both: the menu is as high as a small window already.
            ui.horizontal(|ui| {
                if ui.button("About FastTagger").clicked() {
                    asks.push(Ask::Page(Page::About));
                }
                if ui
                    .button("Keyboard shortcuts")
                    .on_hover_text(keys::HELP.name())
                    .clicked()
                {
                    asks.push(Ask::Keys);
                }
            });
            if let Some(engine) = &self.engine {
                ui.label(egui::RichText::new(engine).size(SMALL).color(colors(ui).quiet));
            }
        });
        if brightness != self.look.brightness {
            asks.push(Ask::Brightness(brightness));
        }
    }

    /// The question before a batch is restored.
    fn restore_question(&self, ui: &Ui, asks: &mut Vec<Ask>) {
        let Some(batch) = self.restorable.as_ref().filter(|_| self.confirm_restore) else {
            return;
        };
        let question = format!(
            "Restore {} as {} before the last write? Every photo is restored on its own. A photo that was changed \
             since then is left as it is.",
            photos(batch.files),
            if batch.files == 1 { "it was" } else { "they were" }
        );
        let frame = egui::Frame::popup(ui.style()).inner_margin(18.0);
        let question_window = egui::Modal::new(Id::unique("restore batch")).frame(frame);
        let answer = question_window.show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            ui.label(question);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if theme::primary(ui, "Restore them", !self.writing).clicked() {
                    asks.push(Ask::RestoreBatch(Some(true)));
                }
                if theme::button(ui, "Leave them as they are", true).clicked() {
                    asks.push(Ask::RestoreBatch(Some(false)));
                }
            });
        });
        if answer.should_close() {
            asks.push(Ask::RestoreBatch(Some(false)));
        }
    }

    fn show_notices(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        for notice in &self.notices {
            let (ink, ground) = if notice.problem {
                (c.problem, c.problem_ground)
            } else {
                (c.text, c.hover)
            };
            Frame::new()
                .fill(ground)
                .corner_radius(6.0)
                .inner_margin(Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (icon, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                        theme::paint_icon(ui.painter(), Icon::Alert, icon, ink);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::icon_button(ui, Icon::Close, "Close this notice", true).clicked() {
                                asks.push(Ask::PutAway(notice.about));
                            }
                            let decide = notice.about == About::Recovery && self.needs_recovery();
                            if decide && theme::button(ui, "Recovery", true).clicked() {
                                asks.push(Ask::Page(Page::Recovery));
                            }
                            let exporting = notice.about == About::Slideshow && self.is_exporting();
                            if exporting && theme::button(ui, "Stop the export", true).clicked() {
                                asks.push(Ask::StopExport);
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(egui::RichText::new(&notice.text).color(ink)).wrap());
                            });
                        });
                    });
                });
        }
    }

    fn status_bar(&mut self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            let selected = self.shown.len();
            let mut left = self.folder_status.clone();
            if selected > 1 {
                left.push_str(&format!(" · {selected} selected"));
            }
            if !self.arranging.status.is_empty() {
                left.push_str(" · ");
                left.push_str(&self.arranging.status);
            }
            ui.label(egui::RichText::new(left).color(c.quiet));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.page == Page::Browse && !self.entries().is_empty() {
                    // Until what was kept of the last start has arrived, it is not the user's.
                    if self.arranging.known {
                        let mut size = self.arranging.arrangement.thumbnail_size;
                        size_slider(ui, &mut size, 110.0, "The size of the photos");
                        self.set_photo_size(size);
                    }
                    ui.add_space(4.0);
                }
                if !self.results.is_empty() && self.page == Page::Browse {
                    let results = egui::Button::new(egui::RichText::new("Result per photo").color(c.accent))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE);
                    if ui.add(results).clicked() {
                        asks.push(Ask::Page(Page::Results));
                    }
                }
                let failed = self.results.iter().any(|entry| !entry.ok);
                let ink = if failed {
                    c.problem
                } else if self.results.is_empty() {
                    c.quiet
                } else {
                    c.written
                };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(12.0);
                    let text = egui::RichText::new(&self.write_status).color(ink);
                    theme::elided(ui, text).on_hover_text(self.write_status.as_str());
                });
            });
        });
    }

    /// No photos: where to begin, or that the folder has none.
    fn empty(&self, ui: &mut Ui, asks: &mut Vec<Ask>) {
        let c = colors(ui);
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.24).max(20.0));
            let (icon, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
            theme::paint_icon(ui.painter(), Icon::Folder, icon, c.accent);
            ui.add_space(10.0);
            let nothing_open = self.folders.is_empty() && self.found.is_none();
            if nothing_open {
                ui.label(theme::strong("Choose the folder with your photos", 20.0));
                ui.add_space(2.0);
                ui.label(egui::RichText::new("Nothing is written until you say so.").color(c.quiet));
            } else {
                ui.label(theme::strong(&self.folder_status, 18.0));
            }
            ui.add_space(12.0);
            if theme::primary(ui, "Open Image Folder…", true).clicked() {
                asks.push(Ask::Folder);
            }
            if nothing_open && !self.recent.is_empty() {
                ui.add_space(22.0);
                ui.label(theme::strong("Recent folders", SMALL).color(c.quiet));
                for folders in self.recent.iter().take(6) {
                    let label = folders_label(folders);
                    let row = egui::Button::new(label.as_str())
                        .truncate()
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE);
                    if ui.add_sized(vec2(420.0, 28.0), row).clicked() {
                        asks.push(Ask::Open(folders.clone()));
                    }
                }
            }
        });
    }

    // ---------------------------------------------------------------------------------------------
    // The photos

    fn photo_grid(&mut self, ui: &mut Ui) {
        let id = grid_id();
        let area = ui.max_rect();
        // Behind the cells: what is clicked beside them, and the keyboard.
        let ground = ui.interact(area, id, Sense::click());
        ground.widget_info(|| WidgetInfo::labeled(Role::List, true, "Photos"));
        if ground.clicked() || std::mem::take(&mut self.focus_photos) {
            ground.request_focus();
        }
        let focused = ground.has_focus() && !self.is_filing() && !self.keys_open();
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    id,
                    EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                        ..EventFilter::default()
                    },
                );
            });
            self.grid_keys(ui);
        }

        const PAD: f32 = 12.0;
        const BAR: f32 = 10.0;
        let width = (area.width() - 2.0 * PAD - BAR).max(80.0);
        let arrangement = &self.arranging.arrangement;
        // A small photo leaves a readable part of the name.
        let least = (arrangement.thumbnail_size as f32 + 20.0).max(96.0);
        let columns = (width / least).floor().max(1.0);
        let cell = width / columns;
        let picture = cell - 20.0;
        // Three by four is the shape of most photos; the others fit into it.
        let picture_height = (picture * 0.75).round();
        let row_height = picture_height + 42.0 + arrangement.labels.len() as f32 * LABEL_LINE;
        if self.geometry.row_height != row_height && self.geometry.top > 0.0 {
            // Photos of another size, or another number of them in a row: the same one stays at the top.
            let row = (self.geometry.top / self.geometry.row_height).floor().max(0.0) as usize;
            let first = self.grid.first_in_row(row);
            self.grid.set_columns(columns as usize);
            if !self.reveal_cursor {
                self.scroll_to = Some(self.grid.row_of(first) as f32 * row_height);
            }
        }
        self.grid.set_columns(columns as usize);
        let rows = self.grid.row_count();
        let mut scroll = ScrollArea::vertical().id_salt("photo rows").auto_shrink(false);
        if let Some(top) = self.scroll_to.take() {
            scroll = scroll.vertical_scroll_offset(top);
        }
        let mut clicked = None;
        // Where the menu of the keyboard opens: at the photo that the keyboard is on.
        let mut cursor_at = None;
        let cursor = self.grid.selection().cursor();
        let reveal = std::mem::take(&mut self.reveal_cursor);
        let output = scroll.show_viewport(ui, |ui, viewport| {
            let total = rows as f32 * row_height + 2.0 * PAD;
            ui.set_height(total);
            let origin = ui.max_rect().min + vec2(PAD, PAD);
            if reveal && let Some(cursor) = self.grid.selection().cursor() {
                let top = origin.y + self.grid.row_of(cursor) as f32 * row_height;
                let row = Rect::from_min_size(pos2(origin.x, top), vec2(width, row_height));
                ui.scroll_to_rect_animation(row, None, egui::style::ScrollAnimation::none());
            }
            let first = ((viewport.top() - PAD) / row_height).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - PAD) / row_height).ceil().max(0.0) as usize).min(rows);
            for row in first..last {
                for (column, what) in self.grid.cells_of(row).into_iter().enumerate() {
                    let at = origin + vec2(column as f32 * cell, row as f32 * row_height);
                    let rect = Rect::from_min_size(at, vec2(cell, row_height));
                    match what {
                        Cell::Heading(name) => heading(ui, rect, picture_height, name, (row, column)),
                        Cell::Photo(index) => {
                            if cursor == Some(index) {
                                cursor_at = Some(rect.center());
                            }
                            if let Some(click) = self.photo_cell(ui, rect, picture_height, index, focused) {
                                clicked = Some((index, click));
                            }
                        }
                    }
                }
            }
        });
        if let Some((index, click)) = clicked
            && !self.is_filing()
        {
            ground.request_focus();
            self.photo_clicked(index, &click.photo, click.twice);
        }
        self.may_drag(ui);
        if focused {
            self.files_keys(ui, cursor_at);
        }
        self.geometry = Geometry {
            top: output.state.clamped_offset().y,
            height: output.inner_rect.height(),
            row_height,
            picture,
        };
        self.grid_moved();
    }

    fn grid_keys(&mut self, ui: &Ui) {
        let rows = (self.geometry.height / self.geometry.row_height.max(1.0))
            .floor()
            .clamp(1.0, 1000.0) as usize;
        let keys = [
            (Key::ArrowLeft, Move::Left),
            (Key::ArrowRight, Move::Right),
            (Key::ArrowUp, Move::Up),
            (Key::ArrowDown, Move::Down),
            (Key::Home, Move::Home),
            (Key::End, Move::End),
            (Key::PageUp, Move::PageUp(rows)),
            (Key::PageDown, Move::PageDown(rows)),
        ];
        for (key, movement) in keys {
            for (modifiers, shift) in [(Modifiers::SHIFT, true), (Modifiers::NONE, false)] {
                let times = ui.input_mut(|input| input.count_and_consume_key(modifiers, key));
                for _ in 0..times {
                    self.grid_key(Some(movement), shift);
                }
            }
        }
        if ui.input_mut(|input| keys::SELECT_ALL.take(input)) {
            self.grid_key(None, false);
        }
        // FPT: Space shows the selected photos as a slideshow; Ctrl-Space does too (and plays media,
        // which FastTagger does not show).
        let space = |modifiers| ui.input_mut(|input| input.consume_key(modifiers, Key::Space));
        if space(Modifiers::NONE) || space(Modifiers::COMMAND) {
            self.start_slideshow();
        }
    }

    /// Draws a photo. What was clicked, if it was.
    fn photo_cell(&self, ui: &mut Ui, rect: Rect, picture_height: f32, index: usize, focused: bool) -> Option<Click> {
        let c = colors(ui);
        let photo = self.grid.photo(index)?;
        let selected = self.grid.selection().is_selected(index);
        let current = self.grid.selection().cursor() == Some(index);
        let pending = self.grid.is_pending(index);
        let written = self.written(index);
        let cell = rect.shrink(3.0);
        let response = ui.interact(cell, grid_id().with(index), Sense::CLICK);
        let state = match (pending, written) {
            (true, Some(false)) => ", not written",
            (true, _) => ", staged, not written",
            (false, Some(true)) => ", written",
            _ => "",
        };
        let label = self.grid.label(index).unwrap_or_default();
        let labels = label.lines().filter(|line| !line.is_empty());
        let spoken: String = labels.clone().map(|line| format!(", {line}")).collect();
        let failure = self.grid.failure(index);
        // The cell has room for one line of why, under what it means.
        let why = failure.filter(|line| *line != NOT_SHOWN);
        let unshown = match (failure, why) {
            (None, _) => String::new(),
            (Some(_), None) => format!(", {NOT_SHOWN}"),
            (Some(_), Some(why)) => format!(", {NOT_SHOWN}: {why}"),
        };
        theme::say_option(&response, &format!("{}{state}{unshown}{spoken}", photo.name), selected);
        let painter = ui.painter();
        if selected {
            painter.rect_filled(cell, 8.0, c.selected);
        } else if response.hovered() {
            painter.rect_filled(cell, 8.0, c.hover);
        }
        if current && focused {
            painter.rect_stroke(cell, 8.0, Stroke::new(1.0, c.accent), StrokeKind::Inside);
        }
        let place = Rect::from_min_size(cell.min + vec2(7.0, 7.0), vec2(cell.width() - 14.0, picture_height));
        let shown = match self.grid.picture(index) {
            Some(shown) => {
                let size = shown.texture.size_vec2();
                let scale = (place.width() / size.x).min(place.height() / size.y);
                let at = Rect::from_center_size(place.center(), size * scale);
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter
                    .add(egui::epaint::RectShape::filled(at, 3.0, Color32::WHITE).with_texture(shown.texture.id(), uv));
                at
            }
            None => {
                painter.rect_filled(place, 4.0, c.line.gamma_multiply(0.6));
                match why {
                    Some(why) => theme::centered(ui, place, format!("{NOT_SHOWN}\n{why}"), SMALL, c.quiet),
                    None if failure.is_some() => theme::centered(ui, place, NOT_SHOWN, SMALL, c.quiet),
                    None => {}
                }
                place
            }
        };
        if selected {
            painter.rect_stroke(shown.expand(1.0), 4.0, Stroke::new(2.5, c.accent), StrokeKind::Outside);
        }
        let badge = |corner: egui::Pos2, icon: Icon, ink: Color32, ground: Color32| {
            let rect = Rect::from_min_size(corner, vec2(20.0, 20.0));
            painter.rect(rect, 6.0, ground, Stroke::new(1.0, c.panel), StrokeKind::Outside);
            theme::paint_icon(painter, icon, rect.shrink(5.0), ink);
        };
        // What is staged and what is written is said on the photo: amber with a pencil, green with a
        // check, red where a write did not happen.
        let corner = shown.left_bottom() + vec2(6.0, -26.0);
        match (pending, written) {
            (_, Some(false)) => badge(corner, Icon::Alert, c.problem, c.problem_ground),
            (true, _) => badge(corner, Icon::Pencil, c.staged, c.staged_ground),
            (false, Some(true)) => badge(corner, Icon::Check, c.written, c.written_ground),
            (false, None) => {}
        }
        let line = Rect::from_min_max(pos2(cell.left() + 6.0, place.bottom() + 5.0), cell.max);
        let mut left = line.left();
        for (there, icon) in [(photo.sidecar, Icon::Attached), (photo.browse_only, Icon::Lock)] {
            if there {
                let at = Rect::from_min_size(pos2(left, line.top() + 1.0), vec2(12.0, 12.0));
                theme::paint_icon(painter, icon, at, c.quiet);
                left += 18.0;
            }
        }
        let ink = if selected { c.text } else { c.quiet };
        let font = FontId::new(SMALL, FontFamily::Proportional);
        let mut job = egui::text::LayoutJob::simple_singleline(photo.name.clone(), font, ink);
        job.wrap = egui::text::TextWrapping::truncate_at_width(line.right() - left - 6.0);
        let galley = painter.layout_job(job);
        // In the middle, unless there is something in front of it.
        let x = if left == line.left() {
            line.center().x - galley.size().x / 2.0
        } else {
            left
        };
        painter.galley(pos2(x, line.top()), galley, ink);
        // A line for each field, empty where the photo has no value.
        for (text, row) in label.lines().zip(1u8..) {
            let font = FontId::new(SMALL, FontFamily::Proportional);
            let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, ink);
            job.wrap = egui::text::TextWrapping::truncate_at_width(line.width() - 6.0);
            let galley = painter.layout_job(job);
            let at = pos2(
                line.center().x - galley.size().x / 2.0,
                line.top() + f32::from(row) * LABEL_LINE,
            );
            painter.galley(at, galley, ink);
        }
        if response.hovered() {
            let mut notes: Vec<&str> = labels.collect();
            if photo.browse_only {
                notes.push("This photo can only be viewed.");
            }
            if photo.sidecar {
                notes.push("A file next to this photo looks like its XMP sidecar.");
            }
            if !notes.is_empty() {
                response.show_tooltip_text(notes.join("\n"));
            }
        }
        // On the press, as in a file manager.
        let pressed = response.contains_pointer() && ui.input(|input| input.pointer.primary_pressed());
        // A screen reader or a test clicks without a pointer.
        let released = ui.input(|input| input.pointer.primary_released());
        if response.clicked() || response.secondary_clicked() {
            // The release of the pointer takes the keyboard from the grid, which is not what it is over.
            ui.memory_mut(|memory| memory.request_focus(grid_id()));
        }
        let click = Click {
            photo: PhotoClick {
                pressed,
                clicked: response.clicked(),
                without_pointer: response.clicked() && !released,
                secondary: response.secondary_clicked(),
                at: ui.input(|input| input.pointer.interact_pos()),
                modifiers: ui.input(|input| input.modifiers),
            },
            twice: response.double_clicked(),
        };
        let photo = &click.photo;
        (photo.pressed || photo.clicked || photo.secondary || click.twice).then_some(click)
    }
}

/// A click on a photo.
struct Click {
    photo: PhotoClick,
    /// It was the second one of a double click.
    twice: bool,
}

/// A group of photos begins: an open folder, with its name.
fn heading(ui: &Ui, rect: Rect, picture_height: f32, name: &str, at: (usize, usize)) {
    let c: &Colors = colors(ui);
    let response = ui.interact(rect, grid_id().with(("heading", name, at)), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("Folder: {name}")));
    let place = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(rect.width() - 20.0, picture_height));
    let side = place.height().min(place.width()) * 0.5;
    let icon = Rect::from_center_size(place.center(), vec2(side, side));
    theme::paint_icon(ui.painter(), Icon::Folder, icon, c.quiet);
    let line = Rect::from_min_size(pos2(rect.left(), place.bottom()), vec2(rect.width(), 32.0));
    theme::centered(ui, line, name, BODY, c.text);
}

/// "for IMG_0001.jpg" or "for 12 photos".
pub(crate) fn for_photos(shown: &[PathBuf]) -> String {
    match shown {
        [] => String::new(),
        [one] => file_name(&one.to_string_lossy()),
        many => photos(many.len()),
    }
}
