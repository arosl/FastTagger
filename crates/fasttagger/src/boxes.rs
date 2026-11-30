//! The boxes of the right panel: Preview and Information over
//! the keyword box ([`crate::panel`]). Each can be closed and opened, the two upper ones can be made higher
//! or lower by the line under them (with the pointer or the arrow keys), and the window remembers it
//! (`window.json`). Each open part has a least height, and no open box is ever squeezed below it
//! ([`heights`]): where the panel is lower than the parts need, the boxes above the keyword box give way
//! first, the preview before the information, down to their least heights; where even those do not fit, the
//! panel scrolls.
//!
//! Both are about the focused photo: the one that the keyboard is on, of the selected ones. The picture of
//! the preview comes from the decoder of the larger view, within its memory ([`crate::photo::PHOTO_MEMORY`]),
//! and the grid's small picture stands in until it is there. The facts come from the worker
//! ([`fasttagger_core::engine::Engine::facts`]), which reads them by the rules of the core; a request for a
//! photo that was left is given up. Nothing here reads a file or writes one.

use crate::app::{App, Page};
use crate::filing::Command;
use crate::keys;
use crate::text::{file_name, photos, size_text};
use crate::theme::{self, BODY, Icon, SMALL, TITLE, colors};
use crate::worker::Cmd;
use crate::zoom::{self, Change, Zoom, Zooming};
use eframe::egui::{
    self, Align, CursorIcon, Event, EventFilter, Frame, Id, Key, Layout, Margin, Modifiers, Panel, Rect, Role,
    ScrollArea, Sense, Stroke, TextureHandle, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use fasttagger_core::facts::{PhotoFacts, Pixels};
use fasttagger_core::thumbs::{FULL, LightweightRevision, Thumb, ThumbKey};
use std::path::PathBuf;

/// The generation of the requests for the preview's pictures; those of the larger view have 0.
pub(crate) const PREVIEW: u64 = 1;
/// The longer side of the preview's picture.
const PREVIEW_EDGE: u32 = 1024;
/// The line with the name of a box.
const HEADER: f32 = 30.0;
/// The line under a box that makes it higher or lower.
const HANDLE: f32 = 8.0;
/// What the keyword box needs besides its tree and the entry boxes of the other fields: its field and photos,
/// the keywords they hold, the search box, those used last, and the foot with Change.
const KEYWORDS_FIXED: f32 = 320.0;
/// The least room of the keyword tree (two rows, and egui's least of a scroll area), and the room that it
/// is given first when there is more.
const TREE_LEAST: f32 = 64.0;
const TREE_ROOM: f32 = 100.0;
/// The least room of the entry boxes of the other fields (one of them); the most is
/// [`crate::panel::OTHER_FIELDS`].
const FIELDS_LEAST: f32 = 90.0;
/// The least height of the preview's picture when the box is open: it is never squeezed to nothing.
const PICTURE_LEAST: f32 = 100.0;
/// The least heights of the preview and the information when they are open.
const PREVIEW_LEAST: f32 = PICTURE_LEAST + BUTTONS;
const INFORMATION_LEAST: f32 = 80.0;
/// The most that a box is made higher.
const HIGHEST: f32 = 900.0;
/// How much an arrow key moves the line under a box.
const STEP: f32 = 16.0;
/// The width of the names of the lines of the information.
const LABELS: f32 = 104.0;
/// The line of buttons under the picture and under the information.
const BUTTONS: f32 = 34.0;

/// What the boxes show now.
#[derive(Default)]
pub struct Boxes {
    /// The focused photo: its place in the grid and its path.
    focused: Option<(usize, PathBuf)>,
    /// The revision of its file that was asked for.
    revision: Option<LightweightRevision>,
    generation: u64,
    /// The facts are to be read again: something may have been staged or written.
    stale: bool,
    facts: Option<PhotoFacts>,
    /// That they are being read, or why they cannot be.
    note: String,
    picture: Option<TextureHandle>,
    /// The picture that was asked for.
    asked: Option<ThumbKey>,
    /// The picture is to be made again (it is shown turned otherwise now); it stays until then.
    renew: bool,
    /// Why there is no picture.
    picture_note: String,
    /// How large the picture is shown, and where. Another photo, a turn or the larger view shows it
    /// to fit again, and nothing of it is kept.
    zooming: Zooming,
    /// Every pixel of the photo was asked for: the zoom went past the pixels of the preview's picture.
    whole_asked: Option<ThumbKey>,
    /// The element that had the keyboard at the last frame, and the one that the panel's scroll area brings
    /// into view, with the frames that it still tries ([`App::follow_focus`]).
    focus_seen: Option<egui::Id>,
    bring: Option<(egui::Id, u8)>,
}

/// How many frames the panel tries to bring an element that got the keyboard into view.
const FOLLOW_FRAMES: u8 = 12;

impl Boxes {
    /// Something may have been staged, written or read again: the facts are read again.
    pub(crate) fn read_again(&mut self) {
        self.stale = true;
    }
}

/// How the preview is zoomed, for the tests.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewZoom {
    /// "Fit", "× 1.5" (the preview's picture made larger), "250 %" (every pixel of the photo is there).
    pub level: String,
    /// Where the whole picture was drawn, in the window: around the box, where it is larger than the box.
    pub drawn: Rect,
    /// The size of the photo, while every pixel of it is there.
    pub full: Option<(u32, u32)>,
}

/// Which box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Preview,
    Information,
    Keywords,
}

impl Which {
    fn title(self) -> &'static str {
        match self {
            Which::Preview => "Preview",
            Which::Information => "Information",
            Which::Keywords => "Keywords",
        }
    }

    /// What a screen reader says of the button that opens and closes it.
    fn name(self) -> &'static str {
        match self {
            Which::Preview => "Preview box",
            Which::Information => "Information box",
            Which::Keywords => "Keyword box",
        }
    }
}

/// What the user did in the boxes, once they are drawn.
enum Act {
    Fold(Which),
    Higher(Which, f32),
    OpenLarge,
    AllMetadata,
    Hand(Command),
    /// The text for the clipboard, and what it is, for the status line.
    Copy(String, String),
    /// The preview is zoomed, or fitted again.
    Zoom(Change),
    /// The zoom needs every pixel of the photo.
    Whole,
    /// A key that the preview does not use: the photos take the keyboard, and the key does there what it does.
    ToPhotos,
}

/// A line of the information: what it is, its value, and what is staged for it.
struct Line {
    label: String,
    value: String,
    staged: Option<String>,
}

/// The lines of the information, in their order.
fn lines(facts: &PhotoFacts) -> Vec<Line> {
    let line = |label: &str, value: String| Line {
        label: label.to_string(),
        value,
        staged: None,
    };
    let path = std::path::Path::new(&facts.path);
    let about = &facts.about;
    let mut lines = vec![
        line("File name", file_name(&facts.path)),
        line(
            "Folder",
            path.parent()
                .map(|folder| folder.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        line(
            "Date taken",
            match &about.taken {
                Some(taken) => match &taken.zone {
                    Some(zone) => format!("{} {zone}", taken.moment),
                    None => taken.moment.to_string(),
                },
                // The date of the file never stands in for it.
                None => "not in the file".to_string(),
            },
        ),
        line("File date", facts.changed.clone()),
        line(
            "File size",
            match facts.size {
                size if size < 1000 => size_text(size),
                size => format!("{} ({} bytes)", size_text(size), grouped(size)),
            },
        ),
        line("Pixels", pixels_text(about.pixels)),
        line("Format", about.format.to_string()),
    ];
    lines.extend(about.camera.iter().map(|fact| line(fact.label, fact.value.clone())));
    for field in &facts.fields {
        lines.push(Line {
            label: field.label.clone(),
            value: field.text.clone(),
            staged: field.staged_text.clone(),
        });
    }
    lines
}

/// The pixels as the photo is shown, with the stored size beside them where the orientation turns the picture
/// and the two differ: `3000 × 4000 (stored 4000 × 3000)`.
fn pixels_text(pixels: Option<Pixels>) -> String {
    let Some(Pixels { stored, shown }) = pixels else {
        return "not known".to_string();
    };
    let size = |(width, height): (u32, u32)| format!("{width} × {height}");
    match stored == shown {
        true => size(shown),
        false => format!("{} (stored {})", size(shown), size(stored)),
    }
}

/// A number with a separator between each three digits: 2,512,345.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The information as text, a line each, for the clipboard.
fn as_text(lines: &[Line]) -> String {
    let one = |line: &Line| match &line.staged {
        Some(staged) => format!("{}: {staged} (pending; in the file: {})", line.label, line.value),
        None => format!("{}: {}", line.label, line.value),
    };
    lines.iter().map(one).collect::<Vec<_>>().join("\n")
}

impl App {
    /// The photo that the boxes are about: the one of the selected photos that the keyboard is on, or the
    /// first of them.
    fn focused_photo_here(&self) -> Option<(usize, PathBuf)> {
        let selection = self.grid.selection();
        let at = selection
            .cursor()
            .filter(|at| selection.is_selected(*at))
            .or_else(|| selection.indices().first().copied())?;
        Some((at, self.entries.get(at)?.path.clone()))
    }

    /// What the boxes are about now. Each frame, before they are drawn: what they need is asked for.
    pub(crate) fn boxes_due(&mut self) {
        if self.page != Page::Browse || self.multi.is_open() {
            self.boxes.asked = None;
            return;
        }
        let focused = self.focused_photo_here();
        let revision = focused.as_ref().and_then(|(at, _)| self.entries.get(*at)?.revision);
        let left = focused.as_ref().map(|(_, path)| path) != self.boxes.focused.as_ref().map(|(_, path)| path);
        if left || revision != self.boxes.revision {
            if left {
                self.boxes.facts = None;
            }
            self.boxes.picture = None;
            self.boxes.asked = None;
            self.boxes.picture_note.clear();
            self.boxes.stale = true;
            // Another photo, or another file of it: it is shown to fit.
            self.fit_preview();
        }
        self.boxes.focused = focused.clone();
        self.boxes.revision = revision;
        let Some((at, photo)) = focused else {
            self.boxes.facts = None;
            return;
        };
        if self.look.boxes.information.open && self.boxes.stale {
            self.boxes.stale = false;
            self.boxes.generation += 1;
            let generation = self.boxes.generation;
            let photo = photo.clone();
            self.boxes.note = match self.try_send(Cmd::Facts { generation, photo }) {
                Ok(()) => "Reading the photo…".to_string(),
                Err(why) => why,
            };
        }
        if self.viewing.is_some() {
            // The larger view has the decoder: a request of the preview would take the place of its own. The
            // grid's picture stands in, and the preview asks again when the view is closed. It is not zoomed
            // there: the view shows the photo larger.
            self.boxes.asked = None;
            self.fit_preview();
            return;
        }
        let wanted = self.boxes.picture.is_none() || self.boxes.renew;
        if self.look.boxes.preview.open && wanted && self.boxes.asked.is_none() {
            let Some(revision) = revision else {
                // Its revision comes with the indexer's look at the photo.
                self.indexer.on_screen(at);
                return;
            };
            let key = ThumbKey {
                path: photo,
                revision,
                edge: self.preview_edge(),
            };
            match &self.photo_pictures {
                Some(service) => {
                    service.request(PREVIEW, vec![(at, key.clone())]);
                    self.boxes.asked = Some(key);
                    self.boxes.renew = false;
                }
                None => {
                    self.boxes.picture_note =
                        "Photos cannot be shown: no thread for decoding them could be started.".to_string();
                }
            }
        }
    }

    /// The facts of a photo are there.
    pub(crate) fn facts_arrived(
        &mut self,
        generation: u64,
        photo: &std::path::Path,
        result: fasttagger_core::Result<PhotoFacts>,
    ) {
        let wanted = self.boxes.focused.as_ref().is_some_and(|(_, path)| path == photo);
        if generation != self.boxes.generation || !wanted {
            return;
        }
        match result {
            Ok(facts) => {
                self.boxes.facts = Some(facts);
                self.boxes.note.clear();
            }
            Err(e) => {
                self.boxes.facts = None;
                // The worker's message already says what cannot be done, once.
                self.boxes.note = e.message;
            }
        }
    }

    /// The preview of one of these photos is asked for again: they are shown turned otherwise now. The old
    /// picture stays until the new one is there.
    pub(crate) fn renew_preview(&mut self, photos: &std::collections::HashSet<PathBuf>) {
        if self
            .boxes
            .focused
            .as_ref()
            .is_some_and(|(_, path)| photos.contains(path))
        {
            self.boxes.asked = None;
            self.boxes.renew = true;
            self.fit_preview();
        }
    }

    /// The longer side of the preview's picture: no renderer takes a longer one than it says.
    fn preview_edge(&self) -> u32 {
        let longest = u32::try_from(self.ctx.input(|input| input.max_texture_side)).unwrap_or(PREVIEW_EDGE);
        PREVIEW_EDGE.min(longest)
    }

    /// The preview shows the whole photo again, and lets its pixels go.
    fn fit_preview(&mut self) {
        self.boxes.zooming.set_fit();
        self.boxes.whole_asked = None;
    }

    /// The wheel, the pinch, a key, a double click or "Fit" zooms the preview.
    fn zoom_preview(&mut self, change: Change) {
        let edge = self.preview_edge();
        let Some(size) = self.boxes.picture.as_ref().map(TextureHandle::size_vec2) else {
            return;
        };
        match change {
            Change::By(factor, place) => self.boxes.zooming.zoom_by(factor, place, size, edge),
            Change::Fit => self.boxes.zooming.set_fit(),
        }
        if self.boxes.zooming.zoom == Zoom::Fit {
            self.fit_preview();
        }
    }

    /// The zoom went past the pixels of the preview's picture: every pixel of the photo is decoded, by the
    /// larger view's decoder, off the window's thread. The preview's picture is shown larger until they are
    /// there, and stays where they cannot be read.
    fn preview_whole(&mut self) {
        let (Some((at, path)), Some(revision)) = (self.boxes.focused.clone(), self.boxes.revision) else {
            return;
        };
        let key = ThumbKey {
            path,
            revision,
            edge: FULL,
        };
        if self.boxes.whole_asked.is_some() || self.viewing.is_some() {
            return;
        }
        if let Some(service) = &self.photo_pictures {
            service.request(PREVIEW, vec![(at, key.clone())]);
            self.boxes.whole_asked = Some(key);
        }
    }

    /// A picture for the preview is there. It is shown if it is the one that was asked for last.
    pub(crate) fn preview_arrived(&mut self, thumb: &Thumb) {
        if self.boxes.whole_asked.as_ref() == Some(&thumb.key) {
            if let Ok(picture) = &thumb.picture
                && self.boxes.zooming.wants_whole()
            {
                let whole = self.turned_whole(&thumb.key, picture);
                self.boxes.zooming.whole_arrived(whole);
            }
            return;
        }
        if self.boxes.asked.as_ref() != Some(&thumb.key) {
            return;
        }
        match &thumb.picture {
            Ok(picture) => {
                self.boxes.picture = Some(self.texture(&thumb.key, picture));
                self.boxes.picture_note.clear();
            }
            Err(why) => self.boxes.picture_note = crate::text::sentence(why),
        }
    }

    /// The facts that the Information box shows now, and the photo of its preview.
    pub fn information(&self) -> Option<&PhotoFacts> {
        self.boxes.facts.as_ref()
    }

    /// Whether the preview shows the picture of this place of the grid, in its larger size.
    pub fn preview_shows(&self, at: usize) -> bool {
        self.boxes.picture.is_some() && self.boxes.focused.as_ref().is_some_and(|(focused, _)| *focused == at)
    }

    /// How the preview is zoomed, as it was drawn last.
    pub fn preview_zoom(&self) -> PreviewZoom {
        let zooming = &self.boxes.zooming;
        PreviewZoom {
            level: zooming.level(),
            drawn: zooming.drawn(),
            full: zooming.whole_state().map(|(size, _, _)| size),
        }
    }

    // ---------------------------------------------------------------------------------------------
    // How they are drawn

    /// The right panel: the boxes, and the keyword box under them.
    pub(crate) fn right_panel(&mut self, ui: &mut Ui) {
        let look = self.look.boxes;
        let given = heights(ui.available_height(), &look, self.look.other_fields);
        // Where the parts do not fit, the panel scrolls; it is always in the scroll area, so that what is in
        // it keeps its place in egui's memory when the window is made higher or lower.
        ScrollArea::vertical()
            .id_salt("right panel")
            .auto_shrink(false)
            .show(ui, |ui| {
                let rect = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), given.total));
                ui.allocate_rect(rect, Sense::hover());
                let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                self.right_panel_parts(&mut inside, &given);
                self.follow_focus(ui, rect);
            });
    }

    /// egui brings an element that gets the keyboard into view only in the innermost scroll area (the
    /// fields' own): an element of the panel that gets it while the panel's view does not show it all is
    /// brought into that view here, over a few frames, while the inner area moves too.
    fn follow_focus(&mut self, ui: &Ui, panel: Rect) {
        let focused = ui.memory(|memory| memory.focused());
        if focused != self.boxes.focus_seen {
            self.boxes.focus_seen = focused;
            self.boxes.bring = focused.map(|id| (id, FOLLOW_FRAMES));
        }
        let Some((id, frames)) = self.boxes.bring else { return };
        let rect = ui.ctx().read_response(id).map(|response| response.rect);
        // An element in an inner scroll area may lie under the panel's end until that area has moved.
        let ours = rect.filter(|rect| panel.x_range().contains(rect.center().x));
        match ours {
            Some(rect) if frames > 0 && !ui.clip_rect().contains_rect(rect) => {
                ui.scroll_to_rect_animation(rect, None, egui::style::ScrollAnimation::none());
                self.boxes.bring = Some((id, frames - 1));
                ui.ctx().request_repaint();
            }
            _ => self.boxes.bring = None,
        }
    }

    fn right_panel_parts(&mut self, ui: &mut Ui, given: &Heights) {
        let mut acts = Vec::new();
        let look = self.look.boxes;
        let (preview, information) = (given.preview, given.information);
        let frame = Frame::new().inner_margin(Margin::symmetric(10, 0));
        let size = |inside: f32, open: bool| HEADER + inside + if open { HANDLE } else { 0.0 };
        Panel::top("preview box")
            .frame(frame)
            .resizable(false)
            .show_separator_line(false)
            .exact_size(size(preview, look.preview.open))
            .show(ui, |ui| self.preview_box(ui, preview, &mut acts));
        Panel::top("information box")
            .frame(frame)
            .resizable(false)
            .show_separator_line(false)
            .exact_size(size(information, look.information.open))
            .show(ui, |ui| self.information_box(ui, information, &mut acts));
        if look.keywords {
            self.keyword_panel(ui, given.fields);
        } else {
            Panel::top("keyword box")
                .frame(frame)
                .resizable(false)
                .show_separator_line(false)
                .exact_size(HEADER + 6.0)
                .show(ui, |ui| {
                    ui.add_space(3.0);
                    if fold_line(ui, Which::Keywords, false) {
                        acts.push(Act::Fold(Which::Keywords));
                    }
                });
        }
        for act in acts {
            match act {
                Act::Fold(which) => {
                    let boxes = &mut self.look.boxes;
                    match which {
                        Which::Preview => boxes.preview.open = !boxes.preview.open,
                        Which::Information => boxes.information.open = !boxes.information.open,
                        Which::Keywords => boxes.keywords = !boxes.keywords,
                    }
                }
                Act::Higher(which, by) => {
                    let fold = match which {
                        Which::Preview => &mut self.look.boxes.preview,
                        _ => &mut self.look.boxes.information,
                    };
                    // From the height that it has on screen: a box that gave way grows from there.
                    let shown = if which == Which::Preview { preview } else { information };
                    fold.height = (shown.min(fold.height) + by).clamp(
                        if which == Which::Preview {
                            PREVIEW_LEAST
                        } else {
                            INFORMATION_LEAST
                        },
                        HIGHEST,
                    );
                }
                Act::OpenLarge => self.toggle_larger_view(),
                Act::AllMetadata => self.open_page(Page::Metadata),
                Act::Hand(command) => {
                    self.filing.photos = self.shown.clone();
                    self.filing.focused = self.boxes.focused.as_ref().map(|(_, path)| path.clone());
                    self.files_chosen(command);
                }
                Act::Copy(text, what) => {
                    self.copy_text(text);
                    self.write_status = format!("{what} was copied.");
                }
                Act::Zoom(change) => self.zoom_preview(change),
                Act::Whole => self.preview_whole(),
                // The photos are drawn after the panel: they take the key in this frame.
                Act::ToPhotos => self.focus_photos = true,
            }
        }
    }

    /// The button of the keyword box in the line of its field ([`crate::panel`]).
    pub(crate) fn keyword_box_button(&mut self, ui: &mut Ui) {
        if theme::icon_button(ui, Icon::Down, Which::Keywords.name(), true)
            .on_hover_text("Close the keyword box")
            .clicked()
        {
            self.look.boxes.keywords = false;
        }
    }

    fn preview_box(&mut self, ui: &mut Ui, height: f32, acts: &mut Vec<Act>) {
        // The parts have exactly the heights that the box was given.
        ui.spacing_mut().item_spacing.y = 0.0;
        let open = self.look.boxes.preview.open;
        let c = colors(ui);
        let selected = self.grid.selection().indices().len();
        let name = self
            .boxes
            .focused
            .as_ref()
            .map(|(_, path)| file_name(&path.to_string_lossy()));
        ui.horizontal(|ui| {
            ui.set_height(HEADER);
            if fold_line(ui, Which::Preview, open) {
                acts.push(Act::Fold(Which::Preview));
            }
            if let (true, Some(name)) = (selected > 1, &name) {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let says = format!("{} selected; this is {name}", photos(selected));
                    ui.add(egui::Label::new(theme::strong(says, SMALL).color(c.quiet)).truncate());
                });
            }
        });
        if !open {
            return;
        }
        let picture_height = (height - BUTTONS).max(0.0);
        // Zoomed only with its own picture, and not beside the larger view, which shows the photo larger.
        let zoomable = self.boxes.picture.is_some() && self.viewing.is_none();
        let zoomed = self.boxes.zooming.zoom != Zoom::Fit;
        if picture_height >= 40.0 {
            // Its own ID: the line above it holds a label only while several photos are selected.
            let rect = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), picture_height));
            ui.advance_cursor_after_rect(rect);
            let response = ui.interact(rect, Id::unique("preview picture"), Sense::click_and_drag());
            let named = name
                .as_deref()
                .map_or("No photo is selected".to_string(), |name| format!("Preview of {name}"));
            response.widget_info(|| WidgetInfo::labeled(Role::Image, true, named.as_str()));
            ui.painter().rect_filled(rect, 6.0, c.canvas);
            let small = self.boxes.focused.as_ref().and_then(|(at, _)| self.grid.picture(*at));
            let texture = self
                .boxes
                .picture
                .as_ref()
                .or(small.map(|shown| &shown.texture))
                .cloned();
            match (texture, &name) {
                (Some(texture), Some(_)) => {
                    let pan = if zoomable {
                        self.preview_gestures(ui, &response, acts)
                    } else {
                        Vec2::ZERO
                    };
                    let zooming = &mut self.boxes.zooming;
                    zooming.set_area(ui, rect);
                    let moved = if zoomed {
                        response.drag_delta() + pan
                    } else {
                        Vec2::ZERO
                    };
                    zooming.paint(ui, &texture, moved, &named);
                    if zoomed {
                        response.clone().on_hover_cursor(CursorIcon::Grab);
                    }
                    // Past the pixels of the preview's picture, every pixel of the photo is read.
                    let size = texture.size_vec2();
                    let pixels = zooming.points(size).x * ui.ctx().pixels_per_point();
                    if zoomable && zooming.wants_whole() && pixels > size.x + 0.5 && self.boxes.whole_asked.is_none() {
                        acts.push(Act::Whole);
                    }
                }
                (_, None) => theme::centered(ui, rect, "No photo is selected.", BODY, c.quiet),
                (None, Some(_)) => {
                    let note = match self.boxes.picture_note.as_str() {
                        "" => "Reading the photo…",
                        note => note,
                    };
                    theme::centered(ui, rect.shrink(12.0), note, SMALL, c.quiet);
                }
            }
            if response.double_clicked() {
                acts.push(Act::OpenLarge);
            }
        } else if height > 0.0 {
            ui.add_space((height - BUTTONS).max(0.0));
        }
        if height >= BUTTONS {
            ui.horizontal(|ui| {
                ui.set_height(BUTTONS);
                let there = name.is_some();
                let large = theme::button(ui, "Open large", there)
                    .on_hover_text(format!("The photo in the larger view ({})", keys::LARGER_VIEW.name()));
                if large.clicked() {
                    acts.push(Act::OpenLarge);
                }
                let all = theme::button(ui, "All metadata", there)
                    .on_hover_text(format!("View All Metadata ({})", keys::ALL_METADATA.name()));
                if all.clicked() {
                    acts.push(Act::AllMetadata);
                }
                // The larger view's button: there always, and to be used while the preview is zoomed. Its
                // name for a screen reader is its own, beside the larger view's.
                let fit = theme::button(ui, "Zoom to fit", there && zoomed);
                fit.widget_info(|| WidgetInfo::labeled(Role::Button, there && zoomed, "Zoom the preview to fit"));
                if fit.on_hover_text(keys::text("The whole photo (Ctrl-0)")).clicked() {
                    acts.push(Act::Zoom(Change::Fit));
                }
            });
        }
        if let Some(by) = handle(ui, Which::Preview) {
            acts.push(Act::Higher(Which::Preview, by));
        }
    }

    /// The wheel and the pinch over the preview's picture, a click that gives it the keyboard, and its keys
    /// while it has it ([`zoom::keys`]). How far the keys move a zoomed picture is returned.
    fn preview_gestures(&self, ui: &Ui, response: &egui::Response, acts: &mut Vec<Act>) -> Vec2 {
        if let Some(change) = zoom::wheel(ui, response) {
            acts.push(Act::Zoom(change));
        }
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        // Where the keyboard is, as the window keeps it: also while the system gives the keys to another
        // window, which a test or an agent may send them to all the same.
        if ui.memory(|memory| memory.focused() != Some(response.id)) {
            return Vec2::ZERO;
        }
        let filter = EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
            ..EventFilter::default()
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
        let zoomed = self.boxes.zooming.zoom != Zoom::Fit;
        let (changes, pan, others) = ui.input_mut(|input| {
            let mut changes = Vec::new();
            let pan = zoom::keys(input, false, &mut changes);
            let others = input.events.iter().any(|event| match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => !preview_key(*key, *modifiers, zoomed),
                Event::Copy | Event::Cut | Event::Paste(_) => true,
                _ => false,
            });
            (changes, pan, others)
        });
        acts.extend(changes.into_iter().map(Act::Zoom));
        if others {
            acts.push(Act::ToPhotos);
        }
        if zoomed { pan } else { Vec2::ZERO }
    }

    fn information_box(&mut self, ui: &mut Ui, height: f32, acts: &mut Vec<Act>) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let open = self.look.boxes.information.open;
        let c = colors(ui);
        let lines = self.boxes.facts.as_ref().map(lines);
        ui.horizontal(|ui| {
            ui.set_height(HEADER);
            if fold_line(ui, Which::Information, open) {
                acts.push(Act::Fold(Which::Information));
            }
            if let (true, Some(lines)) = (open, &lines) {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let copy = theme::button(ui, "Copy all", true).on_hover_text("Copy every line of the information");
                    if copy.clicked() {
                        acts.push(Act::Copy(as_text(lines), "The information".to_string()));
                    }
                    if let Some(facts) = &self.boxes.facts
                        && facts.staged > 0
                    {
                        theme::pill(ui, "pending", c.staged, c.staged_ground);
                    }
                });
            }
        });
        if !open {
            return;
        }
        let focused = self.boxes.focused.clone();
        let list = (height - BUTTONS).max(0.0);
        ui.allocate_ui(vec2(ui.available_width(), list), |ui| {
            ui.set_min_height(list);
            match (&lines, &focused) {
                (_, None) => {
                    ui.label(theme::strong("No photo is selected.", SMALL).color(c.quiet));
                }
                (None, Some(_)) => {
                    ui.label(theme::strong(self.boxes.note.as_str(), SMALL).color(c.quiet));
                }
                (Some(lines), Some(_)) => {
                    ScrollArea::vertical()
                        .id_salt("information")
                        .max_height(list)
                        // egui's own least (64) would make a low box higher than it was given.
                        .min_scrolled_height(list)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for line in lines {
                                information_line(ui, line, acts);
                            }
                        });
                }
            }
        });
        if height >= BUTTONS {
            let name = focused.as_ref().map(|(_, path)| file_name(&path.to_string_lossy()));
            let many = self.shown.len();
            ui.horizontal(|ui| {
                ui.set_height(BUTTONS);
                let there = name.is_some();
                let of = name.unwrap_or_default();
                let paths_of = if many > 1 { photos(many) } else { of.clone() };
                for (text, command, about) in [
                    ("Show in folder", Command::ShowInFolder, &of),
                    ("Open", Command::OpenDefault, &of),
                    ("Copy path", Command::CopyPath, &paths_of),
                ] {
                    let shortcut = match command {
                        Command::ShowInFolder => keys::SHOW_IN_FOLDER,
                        Command::OpenDefault => keys::OPEN_DEFAULT,
                        _ => keys::COPY_PATH,
                    };
                    let named = match command {
                        Command::OpenDefault => format!("Open with the default program: {about}"),
                        _ => format!("{text}: {about}"),
                    };
                    let button = theme::button(ui, text, there);
                    button.widget_info(|| WidgetInfo::labeled(Role::Button, there, named.as_str()));
                    let hint = match command {
                        Command::OpenDefault => "Open with the default program",
                        _ => text,
                    };
                    if button.on_hover_text(format!("{hint} ({})", shortcut.name())).clicked() {
                        acts.push(Act::Hand(command));
                    }
                }
            });
        }
        if let Some(by) = handle(ui, Which::Information) {
            acts.push(Act::Higher(Which::Information, by));
        }
    }
}

/// The keys that the preview keeps while it has the keyboard: those of the larger view's zoom (Ctrl with +, -
/// and 0; Shift with an arrow key while it is zoomed), and Tab, which goes on to the next element. Every other
/// key goes to the photos.
fn preview_key(key: Key, modifiers: Modifiers, zoomed: bool) -> bool {
    let arrow = matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown);
    match key {
        Key::Tab => true,
        Key::Plus | Key::Minus | Key::Equals | Key::Num0 => modifiers.command,
        _ => arrow && zoomed && modifiers.matches_exact(Modifiers::SHIFT),
    }
}

/// The heights that the parts of the right panel are given, inside their lines (without the name of a box
/// and the line under it).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Heights {
    preview: f32,
    information: f32,
    /// The entry boxes of the other fields, under the keyword tree.
    fields: f32,
    /// The height of all of it: more than the panel's when the panel scrolls.
    total: f32,
}

/// How the panel's height is shared. Each open part gets its least height first; if even that does
/// not fit, the panel is as high as the least heights together and scrolls. What is left goes to the keyword
/// tree up to its first room, to the other fields up to theirs, then to the information and last to the
/// preview, each up to the height the user gave it with its line: so the preview gives way first and the
/// information next, but never below their least heights, and a box made small stays as small. The rest goes
/// to the keyword box, or, when that is closed, to the box above it.
fn heights(panel: f32, look: &crate::look::Boxes, other_fields: bool) -> Heights {
    let open = |fold: &crate::look::Fold, least: f32| match fold.open {
        true => (least, fold.height.clamp(least, HIGHEST)),
        false => (0.0, 0.0),
    };
    let preview = open(&look.preview, PREVIEW_LEAST);
    let information = open(&look.information, INFORMATION_LEAST);
    let handles = [look.preview.open, look.information.open]
        .iter()
        .filter(|open| **open)
        .count() as f32;
    let (keywords, tree, fields) = match (look.keywords, other_fields) {
        (false, _) => (HEADER + 6.0, (0.0, 0.0), (0.0, 0.0)),
        (true, false) => (KEYWORDS_FIXED, (TREE_LEAST, TREE_ROOM), (0.0, 0.0)),
        (true, true) => (
            KEYWORDS_FIXED,
            (TREE_LEAST, TREE_ROOM),
            (FIELDS_LEAST, crate::panel::OTHER_FIELDS),
        ),
    };
    let least = 2.0 * HEADER + handles * HANDLE + keywords + tree.0 + fields.0 + preview.0 + information.0;
    let total = panel.max(least);
    let mut room = total - least;
    let mut take = |(least, wanted): (f32, f32)| {
        let more = (wanted - least).min(room);
        room -= more;
        least + more
    };
    take(tree);
    let fields = take(fields);
    let mut information = take(information);
    let mut preview = take(preview);
    if !look.keywords {
        if look.information.open {
            information += room;
        } else if look.preview.open {
            preview += room;
        }
    }
    Heights {
        preview,
        information,
        fields,
        total,
    }
}

/// The name of a box with the sign of whether it is open, as one button. Whether it was clicked.
fn fold_line(ui: &mut Ui, which: Which, open: bool) -> bool {
    let c = colors(ui);
    let font = egui::FontId::new(TITLE, theme::medium());
    let galley = ui.painter().layout_no_wrap(which.title().to_string(), font, c.text);
    let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 26.0, HEADER - 4.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, which.name()));
    let node = |node: &mut egui::accesskit::Node| node.set_expanded(open);
    response.ctx.accesskit_node_builder(response.id, node);
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 5.0, c.hover);
    }
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect, 5.0, Stroke::new(1.5, c.accent), egui::StrokeKind::Inside);
    }
    let icon = Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), vec2(9.0, 9.0));
    theme::paint_icon(ui.painter(), if open { Icon::Down } else { Icon::Right }, icon, c.quiet);
    ui.painter().galley(
        pos2(rect.left() + 22.0, rect.center().y - galley.size().y / 2.0),
        galley,
        c.text,
    );
    let response = response.on_hover_text(if open { "Close the box" } else { "Open the box" });
    response.clicked()
}

/// The line under a box: dragged, or moved with the arrow keys while it has the keyboard. By how much.
fn handle(ui: &mut Ui, which: Which) -> Option<f32> {
    let c = colors(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HANDLE), Sense::click_and_drag());
    let name = format!("Height of the {} box", which.title().to_lowercase());
    response.widget_info(|| WidgetInfo::labeled(Role::Splitter, true, name.as_str()));
    let lit = response.hovered() || response.dragged() || response.has_focus();
    let line = Rect::from_center_size(rect.center(), vec2(rect.width(), if lit { 3.0 } else { 1.0 }));
    ui.painter().rect_filled(line, 1.0, if lit { c.accent } else { c.line });
    let response = response.on_hover_cursor(egui::CursorIcon::ResizeVertical);
    // Once it was used with the pointer, the arrow keys go on from there.
    if response.clicked() || response.drag_started() {
        response.request_focus();
    }
    let mut by = response.drag_delta().y;
    if response.has_focus() {
        // The arrow keys are its own, and do not move the keyboard to another element.
        let filter = egui::EventFilter {
            vertical_arrows: true,
            ..egui::EventFilter::default()
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
        ui.input_mut(|input| {
            if input.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                by += STEP;
            }
            if input.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                by -= STEP;
            }
        });
    }
    (by != 0.0).then_some(by)
}

/// One line of the information: its label over its value, which can be selected and copied. What is staged
/// for it is its value, marked as pending, with what the file holds under it.
fn information_line(ui: &mut Ui, line: &Line, acts: &mut Vec<Act>) {
    let c = colors(ui);
    let shown = line.staged.as_deref().unwrap_or(&line.value);
    let (text, ink) = match shown.is_empty() {
        true => ("–", c.quiet),
        false => (shown, c.text),
    };
    // The name in a column of its own, the value beside it.
    let (label, value) = ui
        .horizontal_top(|ui| {
            let column = vec2(LABELS, 0.0);
            let label = ui
                .allocate_ui_with_layout(column, Layout::top_down(Align::Min), |ui| {
                    ui.set_width(LABELS);
                    let label = ui.add(egui::Label::new(theme::strong(&line.label, SMALL).color(c.quiet)).wrap());
                    if line.staged.is_some() {
                        theme::pill(ui, "pending", c.staged, c.staged_ground);
                    }
                    label.id
                })
                .inner;
            let value = ui.add(
                egui::Label::new(egui::RichText::new(text).color(ink).size(BODY))
                    .wrap()
                    .selectable(true),
            );
            (label, value)
        })
        .inner;
    let value = value.labelled_by(label);
    value.context_menu(|ui| {
        if ui.button(format!("Copy {}", line.label)).clicked() {
            acts.push(Act::Copy(
                shown.to_string(),
                format!("The {}", line.label.to_lowercase()),
            ));
            ui.close();
        }
    });
    if line.staged.is_some() {
        let was = if line.value.is_empty() {
            "–"
        } else {
            line.value.as_str()
        };
        ui.horizontal_top(|ui| {
            ui.add_space(LABELS + ui.spacing().item_spacing.x);
            ui.add(egui::Label::new(theme::strong(format!("In the file: {was}"), SMALL).color(c.quiet)).wrap());
        });
    }
    ui.add_space(5.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_grouped_by_three_digits() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(2_512_345), "2,512,345");
    }

    fn boxes(preview: Option<f32>, information: Option<f32>, keywords: bool) -> crate::look::Boxes {
        let fold = |height: Option<f32>| crate::look::Fold {
            open: height.is_some(),
            height: height.unwrap_or(180.0),
        };
        crate::look::Boxes {
            preview: fold(preview),
            information: fold(information),
            keywords,
        }
    }

    /// The parts as high as they are drawn, together.
    fn drawn(given: &Heights, look: &crate::look::Boxes, other_fields: bool) -> f32 {
        let mut sum = 2.0 * HEADER + given.preview + given.information;
        sum += [look.preview.open, look.information.open]
            .iter()
            .filter(|open| **open)
            .count() as f32
            * HANDLE;
        if look.keywords {
            sum += KEYWORDS_FIXED + TREE_LEAST + if other_fields { given.fields } else { 0.0 };
        } else {
            sum += HEADER + 6.0;
        }
        sum
    }

    #[test]
    fn an_open_box_never_gets_less_than_its_least_and_a_panel_that_is_too_low_scrolls() {
        // The default window (1380 × 900) has 810 points for the panel; its smallest (900 × 560) has 470.
        for panel in [0.0, 200.0, 470.0, 600.0, 700.0, 760.0, 810.0, 900.0, 1200.0, 2000.0] {
            for preview in [
                None,
                Some(0.0),
                Some(PREVIEW_LEAST),
                Some(180.0),
                Some(600.0),
                Some(5000.0),
            ] {
                for information in [None, Some(INFORMATION_LEAST), Some(180.0), Some(5000.0)] {
                    for keywords in [true, false] {
                        for other_fields in [true, false] {
                            let look = boxes(preview, information, keywords);
                            let given = heights(panel, &look, other_fields);
                            let case = format!("{panel} {look:?} {other_fields}: {given:?}");
                            if look.preview.open {
                                assert!(given.preview >= PREVIEW_LEAST, "{case}");
                            } else {
                                assert_eq!(given.preview, 0.0, "{case}");
                            }
                            if look.information.open {
                                assert!(given.information >= INFORMATION_LEAST, "{case}");
                            } else {
                                assert_eq!(given.information, 0.0, "{case}");
                            }
                            if keywords && other_fields {
                                assert!(
                                    (FIELDS_LEAST..=crate::panel::OTHER_FIELDS).contains(&given.fields),
                                    "{case}"
                                );
                            }
                            // The panel scrolls only when the parts do not fit, and then by what they need.
                            assert!(given.total >= panel, "{case}");
                            assert!(drawn(&given, &look, other_fields) <= given.total + 0.01, "{case}");
                            if given.total > panel {
                                assert!(
                                    (drawn(&given, &look, other_fields) - given.total).abs() < 0.01,
                                    "{case}"
                                );
                            }
                            // A box is never higher than the user made it, unless the keyword box is closed.
                            if keywords {
                                assert!(given.preview <= look.preview.height.max(PREVIEW_LEAST), "{case}");
                                assert!(
                                    given.information <= look.information.height.max(INFORMATION_LEAST),
                                    "{case}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_preview_gives_way_first_then_the_information_and_a_small_box_stays_small() {
        let look = boxes(Some(180.0), Some(180.0), true);
        // The default window: both boxes at their least, the keyword tree and the fields between.
        let given = heights(810.0, &look, true);
        assert_eq!(
            (given.preview, given.information, given.total),
            (PREVIEW_LEAST, INFORMATION_LEAST, 810.0)
        );
        assert!(given.fields > FIELDS_LEAST, "{given:?}");
        // Higher: the tree and the fields get their room first, then the information grows to what the user
        // gave it, and only then the preview.
        let least = heights(0.0, &look, true).total;
        let keywords = (TREE_ROOM - TREE_LEAST) + (crate::panel::OTHER_FIELDS - FIELDS_LEAST);
        let given = heights(least + keywords + 50.0, &look, true);
        assert_eq!(given.fields, crate::panel::OTHER_FIELDS, "{given:?}");
        assert_eq!(
            (given.preview, given.information),
            (PREVIEW_LEAST, INFORMATION_LEAST + 50.0)
        );
        let given = heights(least + keywords + (180.0 - INFORMATION_LEAST) + 20.0, &look, true);
        assert_eq!((given.preview, given.information), (PREVIEW_LEAST + 20.0, 180.0));
        // Much higher: each box as the user left it, and the keyword box takes the rest.
        let given = heights(2000.0, &look, true);
        assert_eq!((given.preview, given.information), (180.0, 180.0));
        assert_eq!(given.fields, crate::panel::OTHER_FIELDS);
        // A box that the user made small stays small, also with room.
        let small = boxes(Some(PREVIEW_LEAST), Some(INFORMATION_LEAST), true);
        let given = heights(2000.0, &small, true);
        assert_eq!((given.preview, given.information), (PREVIEW_LEAST, INFORMATION_LEAST));
        // The smallest window: the least heights, and the panel scrolls.
        let given = heights(470.0, &look, true);
        assert_eq!(
            (given.preview, given.information, given.fields),
            (PREVIEW_LEAST, INFORMATION_LEAST, FIELDS_LEAST)
        );
        assert!(given.total > 470.0, "{given:?}");
        // With the keyword box closed, the box above it takes the rest.
        let given = heights(2000.0, &boxes(Some(180.0), Some(180.0), false), true);
        assert_eq!(given.preview, 180.0);
        assert!(given.information > 1000.0, "{given:?}");
        let given = heights(2000.0, &boxes(Some(180.0), None, false), true);
        assert!(given.preview > 1000.0, "{given:?}");
    }
}
