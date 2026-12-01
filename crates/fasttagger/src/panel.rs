//! How the keyword panel is drawn: what the selected photos hold and what is ticked, the search, the
//! keywords that were used last, the tree of the keyword lists, and "Change". What it does is in
//! [`crate::app`] and [`crate::choice`].
//!
//! The tree is a flat list of the rows that are not folded away, and only the rows on screen are
//! drawn (SPEC.md §11.4).

use crate::app::App;
use crate::choice;
use crate::grid::Move;
use crate::suggest_list;
use crate::text::file_name;
use crate::theme::{self, BODY, Colors, Icon, SMALL, TITLE, colors};
use crate::view::for_photos;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, Align, EventFilter, FontFamily, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Panel as Area, Rect,
    Response, Role, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, WidgetInfo, pos2, vec2,
};
use fasttagger_core::keywords::{Kind, Library, Options, Row, Tick};

/// What the user did in the panel, once it is drawn.
enum Act {
    Field(String),
    Untick(String),
    Toggle(usize),
    Fold(usize, bool),
    Search(String),
    Find,
    Extra(String),
    /// Something was typed into the keywords that are in no list: what fits is suggested.
    Typed,
    Options(Options),
    File(String, bool),
    AddList,
    Change,
    Cancel,
    OtherFields,
}

const ROW: f32 = 26.0;
const INDENT: f32 = 17.0;
/// The heights of the keywords that the photos hold, and of those that were used last.
const HELD: f32 = 62.0;
const USED: f32 = 56.0;
/// The most room of the fields under the keyword panel while they are shown; more scroll. Where the panel is
/// low, they get less, down to a least ([`crate::boxes`]).
pub(crate) const OTHER_FIELDS: f32 = 170.0;

fn tree_id() -> Id {
    Id::unique("keyword tree")
}

/// The box "Search the keyword lists".
pub(crate) fn search_id() -> Id {
    Id::unique("keyword search")
}

/// The box of the keywords that are in no list.
fn extra_id() -> Id {
    Id::unique("keywords in no list")
}

impl App {
    /// The keyword panel; `fields` is the room of the entry boxes of the other fields while they are shown.
    pub(crate) fn keyword_panel(&mut self, ui: &mut Ui, fields: f32) {
        let mut acts = Vec::new();
        // The suggestion that Enter took is in the box before it is drawn.
        if let Some(keyword) = self.suggest.taken(extra_id()) {
            self.take_suggestion(ui.ctx(), &keyword);
        }
        let sides = Margin::symmetric(14, 0);
        let mut extra_box = Rect::NOTHING;
        Area::bottom("keyword panel foot")
            .frame(Frame::new().inner_margin(Margin {
                top: 8,
                bottom: 10,
                ..sides
            }))
            .show_separator_line(true)
            .show(ui, |ui| extra_box = self.panel_foot(ui, &mut acts, fields));
        Frame::new().inner_margin(Margin { top: 10, ..sides }).show(ui, |ui| {
            self.panel_head(ui, &mut acts);
            ui.add_space(4.0);
            self.held_keywords(ui, &mut acts);
            ui.add_space(6.0);
            self.search_box(ui, &mut acts);
            self.used_last(ui, &mut acts);
        });
        self.tree(ui, &mut acts);
        for act in acts {
            match act {
                Act::Field(id) => self.choose_field(&id),
                Act::Untick(value) => self.untick(&value),
                Act::Toggle(node) => self.toggle(node),
                Act::Fold(node, open) => self.fold(node, open),
                Act::Search(text) => {
                    self.panel.search = text;
                    self.panel.cursor = None;
                    self.panel.rows_changed();
                }
                Act::Find => self.find_next(),
                Act::Extra(text) => self.set_extra(text),
                Act::Typed => {
                    let choice = self.panel.choice.as_ref();
                    let paths = suggest_list::takes_paths(choice.map(|choice| &choice.field));
                    let text = self.extra_text();
                    self.suggest.typed(ui.ctx(), extra_id(), &text, paths);
                }
                Act::Options(options) => self.set_options(options),
                Act::File(path, active) => self.read_lists(Some((path, active))),
                Act::AddList => self.ask_keyword_list(),
                // It presses every Change button of the panel, as FPT's Change in the chooser does.
                Act::Change => {
                    self.change_panel();
                }
                Act::Cancel => self.reset_choice(),
                Act::OtherFields => self.look.other_fields = !self.look.other_fields,
            }
        }
        let text = self.extra_text();
        if let Some(keyword) = self.suggest.show(ui, extra_id(), &text, extra_box) {
            self.take_suggestion(ui.ctx(), &keyword);
        }
    }

    /// What is typed into the keywords that are in no list.
    fn extra_text(&self) -> String {
        let choice = self.panel.choice.as_ref();
        choice.map(|choice| choice.chooser.extra.clone()).unwrap_or_default()
    }

    /// A suggestion is put into the keywords that are in no list, as if it was typed.
    fn take_suggestion(&mut self, ctx: &egui::Context, keyword: &str) {
        if self.panel.choice.is_none() {
            return self.suggest.close();
        }
        let mut text = self.extra_text();
        self.suggest.put(ctx, extra_id(), &mut text, keyword);
        self.set_extra(text);
    }

    /// The field, the photos, and whether something of it is staged.
    fn panel_head(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        ui.horizontal(|ui| {
            self.keyword_box_button(ui);
            let field = self.panel.choice.as_ref().map(|choice| &choice.field);
            let label = field.map_or("Keywords", |field| field.label.as_str());
            let fields = self.list_fields();
            if fields.len() > 1 {
                let name = theme::strong(label, TITLE);
                let button = egui::Button::new(name)
                    .fill(egui::Color32::TRANSPARENT)
                    .stroke(Stroke::NONE);
                ui.spacing_mut().button_padding.x = 0.0;
                let button = ui.add(button);
                // The arrow is drawn: the font has no sign for it.
                let (arrow, _) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
                theme::paint_icon(ui.painter(), Icon::Down, arrow, c.quiet);
                let button = button.on_hover_text("The field that the keywords are chosen for");
                egui::Popup::menu(&button).show(|ui| {
                    for field in &fields {
                        let chosen = label == field.label;
                        if ui.selectable_label(chosen, field.label.as_str()).clicked() {
                            acts.push(Act::Field(field.field_id.clone()));
                        }
                    }
                });
            } else {
                ui.label(theme::strong(label, TITLE));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.options_menu(ui, acts);
                if field.is_some_and(|field| field.staged_text.is_some()) {
                    theme::pill(ui, "staged, not written", c.staged, c.staged_ground);
                }
            });
        });
        let mut about = for_photos(&self.shown);
        // What a search found may be in any folder: the folder is said with the photo.
        let folder = match self.shown.as_slice() {
            [one] if self.found.is_some() => one.parent().map(|folder| folder.to_string_lossy()),
            _ => None,
        };
        if let Some(folder) = &folder {
            about.push_str(&format!(" in {}", file_name(folder)));
        }
        // That they are being read is said in this line, which is always there: it comes and goes with every
        // selection, and the search box and the lists below do not move under the pointer.
        let reading = self.reading && !self.photo_note.is_empty();
        if reading {
            about.push_str(&format!(" · {}", self.photo_note));
        }
        let text = theme::elided(ui, egui::RichText::new(about).color(c.quiet));
        if let Some(folder) = folder {
            text.on_hover_text(folder);
        }
        if !reading && !self.photo_note.is_empty() {
            ui.label(egui::RichText::new(&self.photo_note).color(c.problem));
        }
        let why = self.read_only().filter(|why| *why != self.photo_note);
        for why in why.into_iter().chain(self.lists_problem()) {
            ui.label(egui::RichText::new(why).color(c.problem));
        }
        // What the folder check found of the photos' folders and is no refusal: once
        // for each folder, while its photos are shown.
        for note in self.view.iter().flat_map(|view| &view.folder_notes) {
            ui.label(egui::RichText::new(note).color(c.quiet));
        }
    }

    /// The boxes "Include …", and which list files are used.
    fn options_menu(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let button = theme::icon_button(ui, Icon::Sliders, "Options of the keyword lists", true);
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(260.0);
                let mut options = self.panel.options.unwrap_or_default();
                let before = options;
                ui.checkbox(&mut options.categories, "Include Parent [Categories]");
                ui.checkbox(&mut options.parents, "Include Parent Keywords");
                ui.checkbox(&mut options.synonyms, "Include {Synonyms}");
                if options != before {
                    acts.push(Act::Options(options));
                }
                let Some(lists) = &self.panel.lists else { return };
                if !lists.files.is_empty() {
                    ui.separator();
                    ui.label(theme::strong("Keyword lists in use", SMALL).color(colors(ui).quiet));
                }
                for file in &lists.files {
                    let mut active = file.active;
                    let row = ui.checkbox(&mut active, file_name(&file.path));
                    if row.on_hover_text(file.path.as_str()).changed() {
                        acts.push(Act::File(file.path.clone(), active));
                    }
                }
                ui.separator();
                if ui.button("Add a Keyword List…").clicked() {
                    acts.push(Act::AddList);
                    ui.close();
                }
            });
    }

    /// The keywords of the photos: those that they hold, with what is ticked in addition and what
    /// is unticked.
    fn held_keywords(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        // Of one height, whatever the photos hold: the tree below does not move under the pointer.
        let size = vec2(ui.available_width(), HELD);
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| {
            ui.set_min_size(size);
            ScrollArea::vertical()
                .id_salt("held keywords")
                .max_height(HELD)
                .auto_shrink(false)
                .show(ui, |ui| self.held_chips(ui, acts));
        });
    }

    fn held_chips(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let Some(choice) = &self.panel.choice else { return };
        let (added, removed) = choice.difference();
        let editable = self.read_only().is_none();
        let hierarchical = choice.field.hierarchical;
        let mut note = String::new();
        if choice.field.mixed {
            note.push_str("The photos differ. What only some of them hold is outlined.");
        }
        if choice.held().is_empty() && added.is_empty() && !choice.field.mixed {
            note.push_str("No keywords");
        }
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(SMALL).color(c.quiet));
        }
        let all: Vec<&str> = choice
            .held()
            .iter()
            .map(String::as_str)
            .chain(added.iter().copied())
            .collect();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            for value in &all {
                let gone = removed.contains(value);
                let new = added.contains(value);
                // Of a path that is written with its parts, the whole path stands for them.
                if !gone && hierarchical && is_part(value, &all, &removed) {
                    continue;
                }
                let chip = Chip {
                    text: if hierarchical {
                        value.rsplit('|').next().unwrap_or(value)
                    } else {
                        value
                    },
                    ink: match (gone, new) {
                        (true, _) => c.problem,
                        (_, true) => c.accent,
                        _ => c.text,
                    },
                    ground: match (gone, new) {
                        (true, _) => c.problem_ground,
                        (_, true) => c.panel,
                        _ => c.hover,
                    },
                    edge: new.then_some(c.accent),
                    struck: gone,
                    icon: (editable && !gone).then_some(Icon::Close),
                };
                let name = match (gone, new) {
                    (true, _) => format!("{value}, removed"),
                    (_, true) => format!("Do not add {value}"),
                    _ => format!("Remove {value}"),
                };
                let shown = chip.show(ui, &name, editable && !gone);
                let shown = if chip.text == *value {
                    shown
                } else {
                    shown.on_hover_text(value.replace('|', " / "))
                };
                if shown.clicked() && !gone {
                    acts.push(Act::Untick((*value).to_string()));
                }
            }
            // What only some of the photos hold is read second. It stays, unless it is taken out.
            let some: Vec<&str> = choice
                .held_by_some()
                .map(String::as_str)
                .filter(|value| !added.contains(value))
                .collect();
            for value in &some {
                let gone = choice.is_taken(value);
                if !gone && hierarchical && is_part(value, &some, &removed) {
                    continue;
                }
                let chip = Chip {
                    text: if hierarchical {
                        value.rsplit('|').next().unwrap_or(value)
                    } else {
                        value
                    },
                    ink: if gone { c.problem } else { c.quiet },
                    ground: if gone { c.problem_ground } else { c.panel },
                    edge: (!gone).then_some(c.line),
                    struck: gone,
                    icon: (editable && !gone).then_some(Icon::Close),
                };
                let name = if gone {
                    format!("Keep {value} in some of the photos")
                } else {
                    format!("Remove {value} from some of the photos")
                };
                let shown = chip.show(ui, &name, editable);
                let note = format!("{}: some of the photos hold it.", value.replace('|', " / "));
                if shown.on_hover_text(note).clicked() {
                    acts.push(Act::Untick((*value).to_string()));
                }
            }
        });
    }

    fn search_box(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let c = colors(ui);
        let mut text = self.panel.search.clone();
        let edit = TextEdit::singleline(&mut text)
            .id(search_id())
            .hint_text("Search the lists")
            .margin(Margin {
                left: 30,
                right: 8,
                top: 6,
                bottom: 6,
            })
            .desired_width(f32::INFINITY);
        let box_ = ui.add(edit).accessible_name("Search the keyword lists");
        let icon = Rect::from_center_size(pos2(box_.rect.left() + 16.0, box_.rect.center().y), vec2(13.0, 13.0));
        theme::paint_icon(ui.painter(), Icon::Search, icon, c.quiet);
        if std::mem::take(&mut self.panel.focus_search) {
            box_.request_focus();
        }
        if text != self.panel.search {
            acts.push(Act::Search(text));
        }
        // Enter goes to the next match, as in FPT, and stays in the box; Down goes into the list.
        if box_.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
            acts.push(Act::Find);
            box_.request_focus();
        }
        if box_.has_focus() && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown)) {
            ui.memory_mut(|memory| memory.request_focus(tree_id()));
        }
    }

    /// The keywords that were used last, to tick them again without a search.
    fn used_last(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let (Some(lists), Some(choice)) = (&self.panel.lists, &self.panel.choice) else {
            return;
        };
        let used: Vec<(usize, &Vec<String>)> = self
            .look
            .used
            .iter()
            .filter_map(|path| Some((*lists.paths.get(path)?, path)))
            .collect();
        // While the search shows its matches, they get the room.
        if used.is_empty() || !self.panel.search.is_empty() {
            return;
        }
        let c = colors(ui);
        let editable = self.read_only().is_none() && self.lists_problem().is_none();
        ui.add_space(6.0);
        ui.label(theme::strong("Used last", SMALL).color(c.quiet));
        ui.add_space(-2.0);
        ScrollArea::vertical()
            .id_salt("used last")
            .max_height(USED)
            // Wide as the panel, but only as high as the chips: a short list leaves no gap.
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                    for (node, path) in used {
                        let Some(name) = path.last() else { continue };
                        let ticked = choice.chooser.checked.get(node) == Some(&true);
                        let chip = Chip {
                            text: name,
                            ink: if ticked { c.on_accent } else { c.text },
                            ground: if ticked { c.accent } else { c.field },
                            edge: Some(if ticked { c.accent } else { c.outline }),
                            struck: false,
                            icon: None,
                        };
                        let shown = chip.show(ui, name, editable);
                        shown.widget_info(|| WidgetInfo::selected(Role::CheckBox, editable, ticked, name.as_str()));
                        if shown.on_hover_text(path.join(" / ")).clicked() && editable {
                            acts.push(Act::Toggle(node));
                        }
                    }
                });
            });
    }

    // ---------------------------------------------------------------------------------------------
    // The tree

    fn tree(&mut self, ui: &mut Ui, acts: &mut Vec<Act>) {
        ui.add_space(6.0);
        let Some(lists) = &self.panel.lists else { return };
        if self.panel.rows.is_none() {
            // Until the photos are read, the tree is there without a tick.
            let chooser = self.panel.choice.as_ref().map(|choice| &choice.chooser);
            self.panel.rows = Some(match chooser.or(self.panel.idle.as_ref()) {
                Some(chooser) => choice::rows(&lists.library, chooser, &self.panel.search),
                None => Vec::new(),
            });
        }
        let c = colors(ui);
        let rows = self.panel.rows.as_deref().unwrap_or_default();
        if lists.library.nodes.is_empty() {
            let has_files = lists.files.iter().any(|file| file.active);
            Frame::new().inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
                let text = if has_files {
                    "The active keyword lists are empty."
                } else {
                    "There is no keyword list yet. Keywords can be typed below; with a list they are ticked here."
                };
                ui.label(egui::RichText::new(text).color(c.quiet));
                ui.add_space(4.0);
                if !has_files && theme::button(ui, "Add a Keyword List…", true).clicked() {
                    acts.push(Act::AddList);
                }
            });
            return;
        }
        let area = ui.available_rect_before_wrap();
        let ground = ui.interact(area, tree_id(), Sense::click());
        ground.widget_info(|| WidgetInfo::labeled(Role::Tree, true, "Keyword lists"));
        let focused = ground.has_focus();
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    tree_id(),
                    EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..EventFilter::default()
                    },
                );
            });
            tree_keys(ui, rows, &mut self.panel.cursor, &mut self.panel.reveal, acts);
        }
        if rows.is_empty() && !self.panel.search.is_empty() {
            Frame::new().inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
                let text = format!("Nothing in the lists contains “{}”.", self.panel.search.trim());
                ui.label(egui::RichText::new(text).color(c.quiet));
            });
        }
        let wanted = self.panel.search.trim().to_lowercase();
        let reveal = self
            .panel
            .reveal
            .take()
            .and_then(|node| rows.iter().position(|row| row.node == node));
        let choice = self.panel.choice.as_ref();
        // While the photos are read, a tick would go nowhere: the rows are off until they are.
        let reading = choice.is_none() && !self.shown.is_empty();
        let usable = self.read_only().is_none() && self.lists_problem().is_none() && !reading;
        let cursor = self.panel.cursor;
        ScrollArea::vertical()
            .id_salt("keyword rows")
            .auto_shrink(false)
            .show_viewport(ui, |ui, viewport| {
                ui.set_height(rows.len() as f32 * ROW + 8.0);
                let origin = ui.max_rect().min;
                let width = ui.max_rect().width();
                let row_rect = |at: usize| {
                    Rect::from_min_size(
                        pos2(origin.x + 8.0, origin.y + at as f32 * ROW),
                        vec2(width - 16.0, ROW),
                    )
                };
                if let Some(at) = reveal {
                    let rect = row_rect(at).expand2(vec2(0.0, 2.0 * ROW));
                    ui.scroll_to_rect_animation(rect, None, egui::style::ScrollAnimation::none());
                }
                let first = (viewport.top() / ROW).floor().max(0.0) as usize;
                let last = ((viewport.bottom() / ROW).ceil().max(0.0) as usize).min(rows.len());
                for (at, row) in rows.iter().enumerate().take(last).skip(first) {
                    let touched = choice.map_or((false, false), |choice| {
                        let now = choice.chooser.checked.get(row.node) == Some(&true);
                        (choice.was_ticked(row.node), now)
                    });
                    let drawn = TreeRow {
                        row,
                        library: &lists.library,
                        wanted: &wanted,
                        usable,
                        current: focused && cursor == Some(row.node) || reveal == Some(at),
                        marked: cursor == Some(row.node),
                        touched,
                        some_hold: choice.is_some_and(|choice| choice.some_hold(row.node)),
                        goes: choice.is_some_and(|choice| choice.goes_from_some(row.node)),
                    };
                    let clicked = drawn.show(ui, row_rect(at), acts);
                    if clicked {
                        ui.memory_mut(|memory| memory.request_focus(tree_id()));
                        self.panel.cursor = Some(row.node);
                    }
                }
            });
    }

    /// A branch is folded or unfolded by the user.
    fn fold(&mut self, node: usize, open: bool) {
        if open {
            self.panel.unfolded.insert(node);
        } else {
            self.panel.unfolded.remove(&node);
        }
        let chooser = self.panel.choice.as_mut().map(|choice| &mut choice.chooser);
        for chooser in chooser.into_iter().chain(&mut self.panel.idle) {
            chooser.set_expanded(node, open);
        }
        self.panel.rows_changed();
    }

    fn set_extra(&mut self, text: String) {
        if let (Some(choice), Some(lists)) = (&mut self.panel.choice, &self.panel.lists) {
            choice.chooser.extra = text;
            choice.update(&lists.library);
            self.panel.note.clear();
        }
    }

    // ---------------------------------------------------------------------------------------------
    // The foot

    /// Returns where the box of the keywords that are in no list is, for the suggestions under it.
    fn panel_foot(&mut self, ui: &mut Ui, acts: &mut Vec<Act>, fields: f32) -> Rect {
        let c = colors(ui);
        let editable = self.read_only().is_none() && self.lists_problem().is_none();
        let choice = self.panel.choice.as_ref();
        let mut extra = choice.map(|choice| choice.chooser.extra.clone()).unwrap_or_default();
        let extra_box = ui.horizontal(|ui| {
            ui.label(theme::strong("+", TITLE).color(c.quiet));
            let edit = TextEdit::singleline(&mut extra)
                .id(extra_id())
                .event_filter(self.suggest.filter(extra_id()))
                .hint_text("keywords that are in no list; each ends with a semicolon")
                .margin(Margin::symmetric(8, 6))
                .desired_width(f32::INFINITY);
            let box_ = ui
                .add_enabled(choice.is_some() && editable, edit)
                .accessible_name("Keywords that are in no list");
            if box_.changed() {
                acts.push(Act::Extra(extra));
                acts.push(Act::Typed);
            }
            // With a list of suggestions, Enter takes one of them (`Suggest::keys`).
            if box_.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                acts.push(Act::Change);
            }
            box_.rect
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let changed = self.is_changed();
            let change = theme::primary(ui, "Change", changed && editable);
            let change = change.on_hover_text(crate::keys::text(
                "Stage what is ticked or typed for the selected photos (Ctrl-S). Nothing is written.",
            ));
            if change.clicked() {
                acts.push(Act::Change);
            }
            if self.is_ticked() && theme::button(ui, "Cancel", true).clicked() {
                acts.push(Act::Cancel);
            }
            let (added, removed) = choice.map(|choice| choice.difference()).unwrap_or_default();
            let mut parts = Vec::new();
            if !added.is_empty() {
                parts.push(format!("+{}", added.len()));
            }
            if !removed.is_empty() {
                parts.push(format!("−{}", removed.len()));
            }
            if !parts.is_empty() {
                let text = format!("{} · {}", parts.join("  "), for_photos(&self.shown));
                theme::elided(ui, egui::RichText::new(text).color(c.accent));
            } else if !self.panel.note_problem {
                ui.add(egui::Label::new(egui::RichText::new(&self.panel.note).color(c.quiet)).wrap());
            }
        });
        if self.panel.note_problem && !self.panel.note.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(&self.panel.note).color(c.problem)).wrap());
        }
        ui.add_space(2.0);
        self.other_fields(ui, acts, fields);
        extra_box.inner
    }

    /// The fields that are not chosen here, each with its entry box (`crate::fields`), out of the way.
    fn other_fields(&mut self, ui: &mut Ui, acts: &mut Vec<Act>, room: f32) {
        let c = colors(ui);
        let Some(view) = &self.view else { return };
        let shown = self.panel_field().map(|field| field.field_id.as_str());
        let others = view
            .fields
            .iter()
            .filter(|field| Some(field.field_id.as_str()) != shown)
            .count();
        if others == 0 {
            return;
        }
        let open = self.look.other_fields;
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        let name = if open {
            "Hide the other fields"
        } else {
            "Show the other fields"
        };
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect, 5.0, c.hover);
        }
        let icon = Rect::from_center_size(pos2(rect.left() + 8.0, rect.center().y), vec2(9.0, 9.0));
        theme::paint_icon(ui.painter(), if open { Icon::Down } else { Icon::Right }, icon, c.quiet);
        ui.painter().text(
            pos2(rect.left() + 22.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "Other fields",
            FontId::new(SMALL, theme::medium()),
            c.quiet,
        );
        if response.clicked() {
            acts.push(Act::OtherFields);
        }
        if !open {
            return;
        }
        // The foot is as high as it was drawn last: without a least height, the fields would only get what
        // was left of it, and it would never grow.
        ScrollArea::vertical()
            .id_salt("other fields")
            .max_height(room)
            .min_scrolled_height(room)
            .auto_shrink([false, true])
            .show(ui, |ui| self.field_rows(ui));
    }
}

/// A value is the beginning of another path that stays: "USA" of "USA|Wyoming".
fn is_part(value: &str, all: &[&str], removed: &[&str]) -> bool {
    all.iter()
        .any(|other| !removed.contains(other) && other.strip_prefix(value).is_some_and(|rest| rest.starts_with('|')))
}

/// A keyword on a rounded ground.
struct Chip<'a> {
    text: &'a str,
    ink: egui::Color32,
    ground: egui::Color32,
    edge: Option<egui::Color32>,
    struck: bool,
    icon: Option<Icon>,
}

impl Chip<'_> {
    fn show(&self, ui: &mut Ui, name: &str, enabled: bool) -> Response {
        let font = FontId::new(13.0, FontFamily::Proportional);
        let mut format = TextFormat::simple(font, self.ink);
        if self.struck {
            format.strikethrough = Stroke::new(1.0, self.ink);
        }
        let mut job = LayoutJob::single_section(self.text.to_string(), format);
        let icon = if self.icon.is_some() { 14.0 } else { 0.0 };
        job.wrap = egui::text::TextWrapping::truncate_at_width((ui.max_rect().width() - 30.0 - icon).max(40.0));
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let size = galley.size() + vec2(18.0 + icon, 7.0);
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
        if ui.is_rect_visible(rect) {
            let c = colors(ui);
            let lit = enabled && (response.hovered() || response.has_focus());
            let edge = if lit { Some(c.accent) } else { self.edge };
            let stroke = edge.map_or(Stroke::NONE, |edge| Stroke::new(1.0, edge));
            let round = rect.height() / 2.0;
            ui.painter().rect(rect, round, self.ground, stroke, StrokeKind::Inside);
            ui.painter().galley(rect.min + vec2(9.0, 3.5), galley, self.ink);
            if let Some(icon) = self.icon {
                let at = Rect::from_center_size(pos2(rect.right() - 13.0, rect.center().y), vec2(8.0, 8.0));
                theme::paint_icon(ui.painter(), icon, at, self.ink);
            }
        }
        response
    }
}

/// A row of the tree.
struct TreeRow<'a> {
    row: &'a Row,
    library: &'a Library,
    /// The search, in lower case.
    wanted: &'a str,
    /// Something can be chosen now.
    usable: bool,
    /// The keyboard is on it.
    current: bool,
    /// The search found it last.
    marked: bool,
    /// It was ticked when the photos were read, and it is ticked now.
    touched: (bool, bool),
    /// Some of the photos hold it, and not all.
    some_hold: bool,
    /// It is to be taken out of those that hold it.
    goes: bool,
}

impl TreeRow<'_> {
    /// Draws the row and says whether it was clicked.
    fn show(&self, ui: &mut Ui, rect: Rect, acts: &mut Vec<Act>) -> bool {
        let c: &Colors = colors(ui);
        let row = self.row;
        let category = row.kind == Kind::Category;
        let enabled = row.enabled && self.usable;
        let left = rect.left() + 4.0 + row.depth as f32 * INDENT;
        let id = tree_id().with(row.node);
        let response = ui.interact(rect, id, Sense::CLICK);
        response.widget_info(|| {
            if category {
                WidgetInfo::labeled(Role::TreeItem, true, row.label.as_str())
            } else {
                WidgetInfo::selected(Role::CheckBox, enabled, row.tick == Tick::Checked, row.label.as_str())
            }
        });
        let painter = ui.painter();
        if self.marked && !self.wanted.is_empty() {
            painter.rect_filled(rect, 5.0, c.selected);
        } else if response.hovered() {
            painter.rect_filled(rect, 5.0, c.hover);
        }
        if self.current {
            painter.rect_stroke(rect, 5.0, Stroke::new(1.5, c.accent), StrokeKind::Inside);
        }
        let mut folds = false;
        if row.has_children {
            let at = Rect::from_center_size(pos2(left + 8.0, rect.center().y), vec2(18.0, ROW));
            let fold = ui.interact(at, id.with("fold"), Sense::CLICK);
            let name = format!("{} {}", if row.expanded { "Fold" } else { "Unfold" }, row.label);
            fold.widget_info(|| WidgetInfo::labeled(Role::Button, true, name.as_str()));
            let icon = if row.expanded { Icon::Down } else { Icon::Right };
            let ink = if fold.hovered() { c.accent } else { c.quiet };
            theme::paint_icon(painter, icon, Rect::from_center_size(at.center(), vec2(9.0, 9.0)), ink);
            folds = fold.clicked();
        }
        let mut text_left = left + 20.0;
        if !category {
            let at = Rect::from_center_size(pos2(left + 28.0, rect.center().y), vec2(16.0, 16.0));
            theme::paint_tick(
                painter,
                at,
                row.tick == Tick::Checked,
                row.tick == Tick::Partial || self.some_hold,
                enabled,
                c,
            );
            text_left += 24.0;
        }
        // What is ticked or unticked and not staged.
        let mark = match self.touched {
            _ if self.goes => Some(("out", c.problem)),
            (false, true) => Some(("new", c.accent)),
            (true, false) => Some(("out", c.problem)),
            _ => None,
        };
        let mut right = rect.right() - 6.0;
        if let Some((word, ink)) = mark {
            let at = painter.text(
                pos2(right, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                word,
                FontId::new(SMALL, theme::medium()),
                ink,
            );
            right = at.left() - 6.0;
        }
        let ink = if category {
            c.quiet
        } else if enabled {
            c.text
        } else {
            c.disabled
        };
        let mut job = label_of(row, self.library, self.wanted, ink, c);
        job.wrap = egui::text::TextWrapping::truncate_at_width((right - text_left).max(20.0));
        let galley = painter.layout_job(job);
        let top = rect.center().y - galley.size().y / 2.0;
        painter.galley(pos2(text_left, top), galley, ink);
        let problem = self
            .library
            .nodes
            .get(row.node)
            .and_then(|node| node.problem.as_deref());
        if let Some(problem) = problem {
            response.clone().on_hover_text(problem);
        }
        if folds {
            acts.push(Act::Fold(row.node, !row.expanded));
        } else if response.clicked() {
            if category {
                acts.push(Act::Fold(row.node, !row.expanded));
            } else if enabled {
                acts.push(Act::Toggle(row.node));
            }
        }
        folds || response.clicked()
    }
}

/// The name of a row: what the search found in it stands out, and the synonyms are read second.
fn label_of(row: &Row, library: &Library, wanted: &str, ink: egui::Color32, c: &Colors) -> LayoutJob {
    let plain = FontId::new(BODY, FontFamily::Proportional);
    let heavy = FontId::new(BODY, theme::medium());
    let category = row.kind == Kind::Category;
    let name = library
        .nodes
        .get(row.node)
        .map_or(row.label.as_str(), |node| node.text.as_str());
    let (name, synonyms) = if category {
        (row.label.as_str(), "")
    } else {
        (name, row.label.strip_prefix(name).unwrap_or_default())
    };
    let mut job = LayoutJob::default();
    let mut add = |text: &str, ink: egui::Color32, base: &FontId| {
        for (part, found) in found_parts(text, wanted) {
            let format = if found {
                TextFormat::simple(heavy.clone(), c.accent)
            } else {
                TextFormat::simple(base.clone(), ink)
            };
            job.append(part, 0.0, format);
        }
    };
    add(name, ink, if category { &heavy } else { &plain });
    add(synonyms, c.quiet, &plain);
    job
}

/// The text in parts: those that a search (in lower case) finds, and those between them.
fn found_parts<'a>(text: &'a str, wanted: &str) -> Vec<(&'a str, bool)> {
    let mut parts = Vec::new();
    if wanted.is_empty() {
        return vec![(text, false)];
    }
    // The places in the text as it is and in lower case are the same only where lowering a letter
    // changes no length; elsewhere nothing is marked.
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        return vec![(text, false)];
    }
    let mut from = 0;
    while let Some(found) = lower.get(from..).and_then(|rest| rest.find(wanted)) {
        let (start, end) = (from + found, from + found + wanted.len());
        let (Some(before), Some(hit)) = (text.get(from..start), text.get(start..end)) else {
            return vec![(text, false)];
        };
        parts.push((before, false));
        parts.push((hit, true));
        from = end;
    }
    parts.push((text.get(from..).unwrap_or_default(), false));
    parts.retain(|(part, _)| !part.is_empty());
    parts
}

/// The keys of the tree: Up and Down, Left and Right to fold and unfold, Space to tick.
fn tree_keys(ui: &Ui, rows: &[Row], cursor: &mut Option<usize>, reveal: &mut Option<usize>, acts: &mut Vec<Act>) {
    let pressed = |key| ui.input_mut(|input| input.consume_key(Modifiers::NONE, key));
    let at = cursor.and_then(|node| rows.iter().position(|row| row.node == node));
    let moves = [
        (Key::ArrowUp, Move::Up),
        (Key::ArrowDown, Move::Down),
        (Key::Home, Move::Home),
        (Key::End, Move::End),
    ];
    for (key, movement) in moves {
        if !pressed(key) || rows.is_empty() {
            continue;
        }
        let to = match (movement, at) {
            (Move::Home, _) | (_, None) => 0,
            (Move::End, _) => rows.len() - 1,
            (Move::Up, Some(at)) => at.saturating_sub(1),
            (_, Some(at)) => (at + 1).min(rows.len() - 1),
        };
        *cursor = rows.get(to).map(|row| row.node);
        *reveal = *cursor;
        return;
    }
    let Some(row) = at.and_then(|at| rows.get(at)) else {
        return;
    };
    if pressed(Key::Space) {
        acts.push(if row.kind == Kind::Category {
            Act::Fold(row.node, !row.expanded)
        } else {
            Act::Toggle(row.node)
        });
    }
    if pressed(Key::ArrowRight) && row.has_children {
        acts.push(Act::Fold(row.node, true));
    }
    if pressed(Key::ArrowLeft) && row.expanded {
        acts.push(Act::Fold(row.node, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_stands_for_its_parts_unless_it_goes() {
        let all = ["USA", "USA|Wyoming", "USAF"];
        assert!(is_part("USA", &all, &[]));
        assert!(!is_part("USA|Wyoming", &all, &[]));
        assert!(!is_part("USAF", &all, &[]));
        assert!(!is_part("USA", &all, &["USA|Wyoming"]));
    }

    #[test]
    fn what_a_search_finds_is_marked_in_the_name() {
        assert_eq!(found_parts("La Jolla", ""), [("La Jolla", false)]);
        assert_eq!(
            found_parts("La Jolla", "jo"),
            [("La ", false), ("Jo", true), ("lla", false)]
        );
        assert_eq!(
            found_parts("banana", "an"),
            [("b", false), ("an", true), ("an", true), ("a", false)]
        );
        assert_eq!(found_parts("geyser", "x"), [("geyser", false)]);
        assert_eq!(found_parts("ÅÄÖ", "ä"), [("Å", false), ("Ä", true), ("Ö", false)]);
        // İ is longer in lower case: nothing is marked at a wrong place.
        assert_eq!(found_parts("İstanbul", "stan"), [("İstanbul", false)]);
    }
}
