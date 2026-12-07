//! The page "Several Folders": the choice of folders that are shown together, merged or in groups
//! (SPEC.md §3.2). The folders are ticked in a tree that begins at the places that the system lists,
//! as in FPT, or added with the system's dialog. Nothing is opened before it is asked for.

use crate::app::{App, Arrived, Page};
use crate::pages::head;
use crate::theme::{self, BODY, Icon, SMALL, TITLE, colors};
use eframe::egui::{
    self, Align, FontId, Layout, Rect, Role, ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo, pos2,
    vec2,
};
use fasttagger_core::thumbs::{Place, in_group_order, places, subfolders};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The height of a row of the tree.
const ROW: f32 = 26.0;
/// How far a folder is set in from the folder that it is in.
const INDENT: f32 = 18.0;

/// The tree of folders on the page: the places, and in each folder that is unfolded the folders in it.
/// A folder is read when it is unfolded, on a thread of its own (SPEC.md §11.4): a share that does
/// not answer holds its own row and nothing else.
#[derive(Default)]
pub(crate) struct FolderTree {
    /// The places that the tree begins at, once they are read.
    places: Option<Vec<Place>>,
    /// Places in the place of the system's: a test's, or the photo root of a `ui-test` build.
    fixed: Option<Vec<Place>>,
    /// The places are being read.
    reading_places: bool,
    /// What each folder that was read holds, or why it could not be read.
    read: HashMap<PathBuf, Result<Vec<PathBuf>, String>>,
    /// The folders that are being read. A folder is read once at a time.
    reading: HashSet<PathBuf>,
    unfolded: HashSet<PathBuf>,
    /// The folders that the tree is unfolded down to once the places are there.
    reveal: Vec<PathBuf>,
    /// The folder to bring into view once its row is there.
    scroll_to: Option<PathBuf>,
}

/// A line of the tree.
struct Line<'a> {
    depth: usize,
    what: LineKind<'a>,
}

enum LineKind<'a> {
    Folder {
        path: &'a Path,
        /// The name of a place; a folder's own name otherwise.
        name: Option<&'a str>,
        unfolded: bool,
        /// It was read, and there is no folder in it.
        empty: bool,
    },
    /// A word in the place of the folders in a folder: that they are read, or why they cannot be.
    Note(String),
}

/// What the user did in the tree.
enum TreeAct {
    Fold(PathBuf, bool),
    Tick(PathBuf),
}

impl FolderTree {
    /// The lines that are shown: each place, and below each unfolded folder what is in it.
    fn lines(&self) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let Some(places) = &self.places else {
            lines.push(Line {
                depth: 0,
                what: LineKind::Note("Reading the places of this computer…".to_string()),
            });
            return lines;
        };
        for place in places {
            self.add(&mut lines, &place.path, Some(place.name.as_str()), 0);
        }
        lines
    }

    fn add<'a>(&'a self, lines: &mut Vec<Line<'a>>, path: &'a Path, name: Option<&'a str>, depth: usize) {
        let unfolded = self.unfolded.contains(path);
        let read = self.read.get(path);
        let empty = matches!(read, Some(Ok(inside)) if inside.is_empty());
        lines.push(Line {
            depth,
            what: LineKind::Folder {
                path,
                name,
                unfolded,
                empty,
            },
        });
        if !unfolded {
            return;
        }
        match read {
            Some(Ok(inside)) => {
                for folder in inside {
                    self.add(lines, folder, None, depth + 1);
                }
            }
            Some(Err(why)) => lines.push(Line {
                depth: depth + 1,
                what: LineKind::Note(format!("Cannot be read: {why}")),
            }),
            None => lines.push(Line {
                depth: depth + 1,
                what: LineKind::Note("Reading…".to_string()),
            }),
        }
    }
}

impl App {
    /// The folders that are chosen on the page, in the order of their groups.
    pub fn several(&self) -> &[PathBuf] {
        &self.several
    }

    /// What was opened recently, the latest first: each entry is the folders opened together.
    pub fn recent(&self) -> &[Vec<PathBuf>] {
        &self.recent
    }

    /// The tree of the page "Several Folders" begins at these folders and not at the places of the
    /// system (tests).
    pub fn begin_tree_at(&mut self, folders: &[PathBuf]) {
        let places = folders.iter().map(|folder| place_of(folder)).collect();
        self.tree.fixed = Some(places);
    }

    /// The folders that are unfolded in the tree, and the folders that are read now.
    pub fn tree_state(&self) -> (Vec<PathBuf>, usize) {
        let mut unfolded: Vec<PathBuf> = self.tree.unfolded.iter().cloned().collect();
        unfolded.sort();
        (unfolded, self.tree.reading.len())
    }

    /// The page begins with what is open, and the tree is unfolded down to it, as FPT's tree is.
    pub(crate) fn open_several(&mut self) {
        self.several.clone_from(&self.folders);
        let tree = &mut self.tree;
        tree.read.clear();
        tree.unfolded.clear();
        tree.places = None;
        tree.reveal.clone_from(&self.several);
        tree.scroll_to = self.several.first().cloned();
        self.read_places();
    }

    /// The dialog answered.
    pub(crate) fn more_folders(&mut self, more: Vec<PathBuf>) {
        self.several.extend(more);
        self.several = in_group_order(std::mem::take(&mut self.several));
    }

    /// The places of the tree arrived.
    pub(crate) fn places_read(&mut self, places: Vec<Place>) {
        self.tree.reading_places = false;
        if self.tree.fixed.is_none() {
            self.tree.places = Some(places);
            self.reveal_chosen();
        }
    }

    /// The folders in a folder of the tree arrived.
    pub(crate) fn folder_read(&mut self, folder: PathBuf, found: Result<Vec<PathBuf>, String>) {
        self.tree.reading.remove(&folder);
        self.tree.read.insert(folder, found);
    }

    /// Shows the open folders in groups, or merged. The same photos stay selected, and what is ticked
    /// for them stays ticked.
    pub(crate) fn set_grouped(&mut self, grouped: bool) {
        if self.grouped != grouped {
            self.grouped = grouped;
            self.indexer.arrange(grouped);
        }
    }

    /// The places of the system are read on a thread, for a drive or a share may be slow to list.
    fn read_places(&mut self) {
        let fixed = self.tree.fixed.clone();
        // A test build opens only folders inside its photo root: the tree begins there.
        #[cfg(feature = "ui-test")]
        let fixed = fixed.or_else(|| self.photo_root.as_deref().map(|root| vec![place_of(root)]));
        if let Some(places) = fixed {
            self.tree.places = Some(places);
            self.reveal_chosen();
            return;
        }
        if self.tree.reading_places {
            return;
        }
        let post = self.post.clone();
        let started = std::thread::Builder::new()
            .name("ft-places".to_string())
            .spawn(move || post.send(Arrived::Places(places())));
        self.tree.reading_places = started.is_ok();
        if started.is_err() {
            self.tree.places = Some(Vec::new());
        }
    }

    /// Unfolds the tree down to each folder that was chosen when the page opened: from the place
    /// that holds it most closely, each folder above it.
    fn reveal_chosen(&mut self) {
        let Some(places) = &self.tree.places else { return };
        let mut unfold = Vec::new();
        for folder in std::mem::take(&mut self.tree.reveal) {
            let place = places
                .iter()
                .filter(|place| folder.starts_with(&place.path))
                .max_by_key(|place| place.path.components().count());
            let Some(place) = place else { continue };
            let mut above: Vec<PathBuf> = folder
                .ancestors()
                .skip(1)
                .take_while(|above| above.starts_with(&place.path))
                .map(Path::to_path_buf)
                .collect();
            above.reverse();
            unfold.extend(above);
        }
        for folder in unfold {
            self.unfold(folder);
        }
    }

    /// Unfolds a folder of the tree; what is in it is read, unless it was read since the page opened.
    fn unfold(&mut self, folder: PathBuf) {
        self.tree.unfolded.insert(folder.clone());
        if self.tree.read.contains_key(&folder) || self.tree.reading.contains(&folder) {
            return;
        }
        let post = self.post.clone();
        let asked = folder.clone();
        let started = std::thread::Builder::new()
            .name("ft-folder-tree".to_string())
            .spawn(move || {
                let found = subfolders(&asked).map_err(|e| e.to_string());
                post.send(Arrived::Subfolders { folder: asked, found });
            });
        match started {
            Ok(_) => {
                self.tree.reading.insert(folder);
            }
            Err(why) => {
                self.tree.read.insert(folder, Err(why.to_string()));
            }
        }
    }

    /// A folder is ticked, or its tick is taken away. The folders in it stay as they are.
    fn tick_folder(&mut self, folder: PathBuf) {
        if self.several.contains(&folder) {
            self.several.retain(|chosen| *chosen != folder);
        } else {
            self.several.push(folder);
            self.several = in_group_order(std::mem::take(&mut self.several));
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
        let about = "Tick the folders that are shown together, merged or in groups. The folders in a ticked folder \
                     are not ticked with it. Add Folders… opens the dialog of the system.";
        ui.add(egui::Label::new(egui::RichText::new(about).color(c.quiet)).wrap());
        ui.add_space(6.0);
        theme::rule(ui);
        let full = ui.available_rect_before_wrap();
        let side = (full.width() * 0.4).clamp(240.0, 460.0);
        let tree_rect = Rect::from_min_max(full.min, pos2(full.right() - side - 16.0, full.bottom()));
        let chosen_rect = Rect::from_min_max(pos2(full.right() - side, full.top()), full.max);
        let mut acts = Vec::new();
        let mut removed = None;
        let mut tree_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(tree_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        if self.folder_tree(&mut tree_ui, &mut acts) {
            self.tree.scroll_to = None;
        }
        let mut chosen_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(chosen_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        self.chosen_list(&mut chosen_ui, &mut removed);
        ui.advance_cursor_after_rect(full);
        for act in acts {
            match act {
                TreeAct::Fold(folder, true) => self.unfold(folder),
                TreeAct::Fold(folder, false) => {
                    self.tree.unfolded.remove(&folder);
                }
                TreeAct::Tick(folder) => self.tick_folder(folder),
            }
        }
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

    /// The tree of folders, with a box at each folder. Says whether the row that was to be brought into
    /// view is there now.
    fn folder_tree(&self, ui: &mut Ui, acts: &mut Vec<TreeAct>) -> bool {
        let c = colors(ui);
        ui.add_space(4.0);
        ui.label(theme::strong("Folders", SMALL).color(c.quiet));
        let lines = self.tree.lines();
        let scroll_to = self.tree.scroll_to.as_deref().and_then(|wanted| {
            lines
                .iter()
                .position(|line| matches!(line.what, LineKind::Folder { path, .. } if path == wanted))
        });
        ScrollArea::both()
            .id_salt("folder tree")
            .auto_shrink(false)
            .show_viewport(ui, |ui, viewport| {
                ui.set_height(lines.len() as f32 * ROW + 8.0);
                let origin = ui.max_rect().min;
                let width = ui.max_rect().width();
                let row_rect =
                    |at: usize| Rect::from_min_size(pos2(origin.x, origin.y + at as f32 * ROW), vec2(width, ROW));
                if let Some(at) = scroll_to {
                    let rect = row_rect(at).expand2(vec2(0.0, 2.0 * ROW));
                    ui.scroll_to_rect_animation(rect, Some(Align::Center), egui::style::ScrollAnimation::none());
                }
                let first = (viewport.top() / ROW).floor().max(0.0) as usize;
                let last = ((viewport.bottom() / ROW).ceil().max(0.0) as usize).min(lines.len());
                for (at, line) in lines.iter().enumerate().take(last).skip(first) {
                    self.tree_line(ui, row_rect(at), line, acts);
                }
            });
        scroll_to.is_some()
    }

    fn tree_line(&self, ui: &mut Ui, rect: Rect, line: &Line, acts: &mut Vec<TreeAct>) {
        let c = colors(ui);
        let left = rect.left() + 4.0 + line.depth as f32 * INDENT;
        let (path, name, unfolded, empty) = match &line.what {
            LineKind::Note(text) => {
                let at = pos2(left + 22.0, rect.center().y);
                let font = FontId::new(BODY, egui::FontFamily::Proportional);
                let note = ui.painter().text(at, egui::Align2::LEFT_CENTER, text, font, c.quiet);
                let shown = ui.interact(note, tree_id().with(("note", rect.top() as i64)), Sense::hover());
                shown.widget_info(|| WidgetInfo::labeled(Role::Label, true, text.as_str()));
                return;
            }
            LineKind::Folder {
                path,
                name,
                unfolded,
                empty,
            } => (*path, *name, *unfolded, *empty),
        };
        let own;
        let name = match name {
            Some(name) => name,
            None => {
                own = path
                    .file_name()
                    .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy());
                own.as_ref()
            }
        };
        let ticked = self.several.iter().any(|chosen| chosen == path);
        let id = tree_id().with(path);
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, ticked, name));
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, 5.0, c.hover);
        }
        if response.has_focus() {
            painter.rect_stroke(rect, 5.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
        }
        let mut folds = false;
        if !empty {
            let at = Rect::from_center_size(pos2(left + 8.0, rect.center().y), vec2(18.0, ROW));
            let fold = ui.interact(at, id.with("fold"), Sense::click());
            let word = if unfolded { "Fold" } else { "Unfold" };
            fold.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{word} {name}")));
            let icon = if unfolded { Icon::Down } else { Icon::Right };
            let ink = if fold.hovered() { c.accent } else { c.quiet };
            theme::paint_icon(painter, icon, Rect::from_center_size(at.center(), vec2(9.0, 9.0)), ink);
            folds = fold.clicked();
        }
        let tick = Rect::from_center_size(pos2(left + 28.0, rect.center().y), vec2(16.0, 16.0));
        theme::paint_tick(painter, tick, ticked, false, true, c);
        let icon = Rect::from_center_size(pos2(left + 50.0, rect.center().y), vec2(15.0, 15.0));
        theme::paint_icon(painter, Icon::Folder, icon, c.accent);
        let text_left = left + 64.0;
        let mut job = egui::text::LayoutJob::simple_singleline(
            name.to_string(),
            FontId::new(BODY, egui::FontFamily::Proportional),
            c.text,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((rect.right() - text_left - 6.0).max(20.0));
        let galley = painter.layout_job(job);
        painter.galley(pos2(text_left, rect.center().y - galley.size().y / 2.0), galley, c.text);
        let response = response.on_hover_text(path.to_string_lossy());
        if folds {
            acts.push(TreeAct::Fold(path.to_path_buf(), !unfolded));
        } else if response.clicked() {
            acts.push(TreeAct::Tick(path.to_path_buf()));
        }
    }

    /// The folders that are chosen, with a way to take each away.
    fn chosen_list(&self, ui: &mut Ui, removed: &mut Option<usize>) {
        let c = colors(ui);
        ui.add_space(4.0);
        let title = match self.several.len() {
            0 => "Chosen".to_string(),
            n => format!("Chosen ({n})"),
        };
        ui.label(theme::strong(title, SMALL).color(c.quiet));
        if self.several.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| ui.label(theme::strong("No folder is chosen.", TITLE).color(c.quiet)));
            return;
        }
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
                            *removed = Some(row);
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let text = egui::RichText::new(path.as_ref()).size(BODY);
                            theme::elided(ui, text).on_hover_text(path.as_ref());
                        });
                    });
                    theme::rule(ui);
                }
            });
    }
}

/// What the rows of the tree are known by.
fn tree_id() -> egui::Id {
    egui::Id::unique("folder tree")
}

/// A folder as a place of the tree, by its name, or by its path where it has none (a root).
fn place_of(folder: &Path) -> Place {
    let name = folder
        .file_name()
        .map_or_else(|| folder.to_string_lossy(), |name| name.to_string_lossy());
    Place {
        name: name.into_owned(),
        path: folder.to_path_buf(),
    }
}
