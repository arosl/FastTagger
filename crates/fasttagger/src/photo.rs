//! The larger photo view (FPT: Ctrl-O, and a double click; SPEC.md §3.2, §3.8). It shows the photos
//! of the grid one after the other, to fit or zoomed.
//!
//! Ctrl-O shows it in the place of the photos, with the keyword panel beside it (an
//! INTENTIONAL_DIFFERENCE from FPT): the photo that is shown is the one selected, so what is ticked
//! is ticked for it, and a step moves the selection with it. A double click on it fills the whole
//! window; Esc goes back one step at a time. A double click on a photo of the grid fills the window at
//! once, and does nothing else: what is selected, ticked and staged stays as it is. The slideshow is
//! this view with a show ([`crate::slideshow`]).

use crate::app::{App, Page};
use crate::slideshow::Show;
use crate::text::sentence;
use crate::theme::{self, Icon, TITLE, colors};
pub(crate) use crate::zoom::Zoom;
use crate::zoom::{self, Change, Zooming};
use eframe::egui::{
    self, Align, CentralPanel, CursorIcon, Event, EventFilter, FontFamily, FontId, Frame, Id, Key, Layout, Margin,
    Modifiers, Panel, PointerButton, Pos2, Rect, Response, Role, Sense, TextureHandle, Ui, Vec2, WidgetInfo, pos2,
    vec2,
};
use fasttagger_core::thumbs::{FULL, Thumb, ThumbKey, ThumbStats, ThumbnailService};

/// The longer side of the picture that fits the window.
pub const PHOTO_EDGE: u32 = 2560;
/// How much memory the view keeps decoded pictures in: some six that fit the window. Next to it there
/// is what the window shows, and what is being decoded on its one thread.
pub const PHOTO_MEMORY: u64 = 96 * 1024 * 1024;

/// The view, while it is open.
pub(crate) struct Viewing {
    /// The photo that is shown, by its place in the grid.
    pub(crate) at: usize,
    /// The photo that the view was opened on.
    opened: usize,
    /// It was opened by a double click (and not by Ctrl-O).
    by_click: bool,
    /// It is in the place of the photos, beside the keyword panel (and not in the whole window).
    pub(crate) beside: bool,
    /// The photo shown is the one selected: it was opened by Ctrl-O beside the panel, and a step selects.
    follows: bool,
    /// The view had the keyboard in the last frame.
    focused: bool,
    /// The last step, 1 or -1: the photo after it is decoded ahead.
    step: isize,
    /// How large the picture is, and where; every pixel of it, when they are there and wanted.
    pub(crate) zooming: Zooming,
    /// The photo to fit, when its picture is there.
    pub(crate) picture: Option<TextureHandle>,
    /// Why there is no picture, or that it is being read.
    pub(crate) note: String,
    /// The view takes the keyboard.
    pub(crate) take_focus: bool,
    /// The slideshow, when the view is one.
    pub(crate) show: Option<Show>,
}

/// What the view says while it reads a photo.
pub(crate) const READING: &str = "Reading the photo…";

impl Viewing {
    fn set_fit(&mut self) {
        self.zooming.set_fit();
        self.note.clear();
    }
}

/// What the view shows, for the tests.
#[derive(Debug, Clone, PartialEq)]
pub struct LargerView {
    pub name: String,
    /// "3 of 12".
    pub position: String,
    pub note: String,
    /// The size of the picture that is shown; `None` while there is none.
    pub size: Option<(u32, u32)>,
    /// The level that is shown: "Fit", "100 %".
    pub zoom: String,
    /// It is beside the keyword panel, and not in the whole window.
    pub beside: bool,
    /// Zoomed: the pixel in the middle of the screen, and how many squares of the picture the
    /// graphics hardware holds.
    pub full: Option<(f32, f32, usize)>,
    /// Where the picture was drawn at the last frame, in points of the window. Zoomed in, most of it
    /// may be outside the screen.
    pub drawn: Rect,
}

/// What the user asked for in the view.
#[derive(Clone, Copy)]
pub(crate) enum Ask {
    /// Esc, and a double click in the whole window: back one step.
    Close,
    /// "Back to the photos".
    Leave,
    /// A double click beside the panel: the whole window.
    Fill,
    Step(isize),
    Fit,
    Full,
    /// So many times larger, around this place of the window (else its middle).
    Zoom(f32, Option<Pos2>),
    /// The slideshow plays, waits, or does the other (`None`).
    Play(Option<bool>),
    /// The slideshow goes on by itself: after the last slide, the first comes.
    Advance,
    /// The Fast Tagger on the slide (Ctrl-F).
    Tag,
}

impl App {
    /// What the larger view shows, while it is open.
    pub fn larger_view(&self) -> Option<LargerView> {
        let viewing = self.viewing.as_ref()?;
        let name = self.entries().get(viewing.at)?.name.clone();
        let whole = viewing.zooming.whole_state();
        let size = match (whole, &viewing.picture) {
            (Some((size, _, _)), _) => Some(size),
            (None, Some(picture)) => {
                let [width, height] = picture.size();
                u32::try_from(width).ok().zip(u32::try_from(height).ok())
            }
            (None, None) => None,
        };
        let position = match &viewing.show {
            Some(show) => show.position(),
            None => self.photo_position(viewing.at),
        };
        Some(LargerView {
            name,
            position,
            note: viewing.note.clone(),
            size,
            zoom: viewing.zooming.level(),
            beside: viewing.beside,
            full: whole.map(|(_, middle, tiles)| (middle.x, middle.y, tiles)),
            drawn: viewing.zooming.drawn(),
        })
    }

    /// The counters of the larger view's pictures.
    pub fn larger_view_stats(&self) -> ThumbStats {
        self.photo_pictures
            .as_ref()
            .map(ThumbnailService::stats)
            .unwrap_or_default()
    }

    fn photo_position(&self, at: usize) -> String {
        format!("{} of {}", at + 1, self.entries().len())
    }

    /// Ctrl-O: opens the view beside the keyword panel on the photo that was selected last, or closes it
    /// from wherever it is. That photo alone is selected: what is ticked is ticked for the photo shown.
    /// What was ticked for the photos selected before is staged for them first, as by every click; while
    /// it cannot be staged, the view does not open. Beside the MultiTagger the view fills the window.
    pub(crate) fn toggle_larger_view(&mut self) {
        if self.viewing.is_some() {
            return self.close_larger_view();
        }
        let Some(cursor) = self.grid.selection().cursor() else {
            return;
        };
        if self.multi.is_open() {
            self.open_larger_view(cursor, false);
            return;
        }
        if !self.may_view(cursor) {
            return;
        }
        self.select(|selection, _| selection.click(cursor, false, false));
        if self.grid.selection().indices() != [cursor] {
            // What is ticked could not be staged: the panel says why.
            return;
        }
        if self.open_view(cursor, false, None)
            && let Some(viewing) = &mut self.viewing
        {
            viewing.beside = true;
            viewing.follows = true;
        }
    }

    pub(crate) fn open_larger_view(&mut self, at: usize, by_click: bool) {
        self.open_view(at, by_click, None);
    }

    /// The view can be opened on this photo now.
    fn may_view(&self, at: usize) -> bool {
        self.page == Page::Browse && !self.confirm_restore && at < self.entries().len() && self.viewing.is_none()
    }

    /// Opens the view on this photo in the whole window, as a slideshow or not. `false` when it cannot be
    /// opened now.
    pub(crate) fn open_view(&mut self, at: usize, by_click: bool, show: Option<Show>) -> bool {
        if !self.may_view(at) {
            return false;
        }
        self.viewing = Some(Viewing {
            at,
            opened: at,
            by_click,
            beside: false,
            follows: false,
            focused: false,
            step: 1,
            zooming: Zooming::default(),
            picture: None,
            note: String::new(),
            take_focus: true,
            show,
        });
        self.show_viewed(at);
        true
    }

    /// The view shows this photo: to fit, when its picture is there.
    pub(crate) fn show_viewed(&mut self, at: usize) {
        let Some(viewing) = &mut self.viewing else { return };
        viewing.at = at;
        viewing.set_fit();
        viewing.picture = None;
        viewing.note = READING.to_string();
        self.request_viewed();
    }

    /// The photos that the view waits for: the one that is shown, and the one that comes next.
    pub(crate) fn viewed(&self) -> Option<(usize, Option<usize>)> {
        let viewing = self.viewing.as_ref()?;
        let next = match &viewing.show {
            Some(show) => show.next(),
            None => viewing.at.checked_add_signed(viewing.step),
        };
        Some((viewing.at, next.filter(|next| *next < self.entries().len())))
    }

    /// The longer side of the picture to fit: no renderer takes a longer one than it says.
    fn fit_edge(&self) -> u32 {
        let longest = u32::try_from(self.ctx.input(|input| input.max_texture_side)).unwrap_or(PHOTO_EDGE);
        PHOTO_EDGE.min(longest)
    }

    /// Asks for the picture of the photo that is shown and, to fit, for the one that comes next.
    /// Where a revision is not known yet, it is asked for again when that arrives.
    pub(crate) fn request_viewed(&mut self) {
        let Some((at, next)) = self.viewed() else { return };
        let full = self
            .viewing
            .as_ref()
            .is_some_and(|viewing| viewing.zooming.zoom != Zoom::Fit);
        if self.viewing.as_ref().is_some_and(|viewing| viewing.zooming.has_whole()) {
            // Every pixel is there.
            return;
        }
        let key = |index: usize, edge: u32| {
            let entry = self.entries().get(index)?;
            let key = ThumbKey {
                path: entry.path.clone(),
                revision: entry.revision?,
                edge,
            };
            Some((index, key))
        };
        let fit = self.fit_edge();
        let this = key(at, if full { FULL } else { fit });
        let ahead = next.filter(|_| !full).and_then(|next| key(next, fit));
        let mut note = None;
        if this.is_none() {
            self.indexer.on_screen(at);
            if self.grid.has_failed(at) {
                note = Some("The photo cannot be read.");
            }
        }
        match &self.photo_pictures {
            Some(service) => service.request(0, this.into_iter().chain(ahead).collect()),
            None => note = Some("Photos cannot be shown: no thread for decoding them could be started."),
        }
        if let (Some(note), Some(viewing)) = (note, &mut self.viewing) {
            viewing.note = note.to_string();
        }
    }

    /// The picture of the view is asked for again where it is of one of these photos: they are shown turned
    /// otherwise now. The picture to fit stays until the new one is there.
    pub(crate) fn renew_viewed(&mut self, photos: &std::collections::HashSet<std::path::PathBuf>) {
        let at = self.viewing.as_ref().map(|viewing| viewing.at);
        let path = at.and_then(|at| self.entries().get(at)).map(|entry| entry.path.clone());
        if !path.is_some_and(|path| photos.contains(&path)) {
            return;
        }
        if let Some(viewing) = &mut self.viewing {
            viewing.zooming.forget_whole();
        }
        self.request_viewed();
    }

    /// A picture is ready. It is shown if it is the one that the view is waiting for.
    pub(crate) fn show_viewed_picture(&mut self, thumb: &Thumb) {
        let same = self
            .entries()
            .get(thumb.index)
            .is_some_and(|entry| entry.path == thumb.key.path && entry.revision == Some(thumb.key.revision));
        let full = thumb.key.edge == FULL;
        let wanted = |viewing: &&Viewing| {
            viewing.at == thumb.index && (viewing.zooming.zoom != Zoom::Fit) == full && !viewing.zooming.has_whole()
        };
        if !same || self.viewing.as_ref().filter(wanted).is_none() {
            return;
        }
        let texture = match &thumb.picture {
            Ok(picture) if !full => Some(self.texture(&thumb.key, picture)),
            _ => None,
        };
        let whole = match &thumb.picture {
            Ok(picture) if full => Some(self.turned_whole(&thumb.key, picture)),
            _ => None,
        };
        let Some(viewing) = &mut self.viewing else { return };
        match &thumb.picture {
            Ok(_) => {
                viewing.note.clear();
                if let Some(whole) = whole {
                    viewing.zooming.whole_arrived(whole);
                } else {
                    viewing.picture = texture;
                }
            }
            Err(why) if full => {
                // The picture to fit stays.
                viewing.set_fit();
                viewing.note = format!("Not at 100 %: {}", sentence(why));
            }
            Err(why) => viewing.note = sentence(why),
        }
    }

    fn step_viewed(&mut self, step: isize) {
        let Some(viewing) = &mut self.viewing else { return };
        if viewing.show.is_some() {
            return self.step_slide(step, false);
        }
        let follows = viewing.follows;
        let target = viewing.at.checked_add_signed(step);
        let Some(target) = target.filter(|target| *target < self.entries().len()) else {
            return;
        };
        if follows {
            // The selection goes with the photo, and what was ticked is staged for the photo before, as
            // by every click. While it cannot be staged, the photo stays.
            self.select(|selection, _| selection.click(target, false, false));
            if self.grid.selection().indices() != [target] {
                return;
            }
            self.reveal_cursor = true;
        }
        if let Some(viewing) = &mut self.viewing {
            viewing.step = step;
        }
        self.show_viewed(target);
    }

    /// Esc, or a double click in the whole window: back one step. From the whole window to the panel,
    /// where it came from there, and else to the photos.
    fn larger_view_back(&mut self) {
        if let Some(viewing) = &mut self.viewing
            && viewing.follows
            && !viewing.beside
        {
            viewing.beside = true;
            viewing.take_focus = true;
            return;
        }
        self.close_larger_view();
    }

    /// A double click beside the panel: the photo fills the whole window.
    fn fill_larger_view(&mut self) {
        if let Some(viewing) = &mut self.viewing
            && viewing.show.is_none()
        {
            viewing.beside = false;
            viewing.take_focus = true;
        }
    }

    /// Esc beside the panel while the keyboard is elsewhere, in the panel: the photo takes it (FPT's Esc
    /// from the Metadata Panel to the image panel). `false` when it had it already: then Esc is the view's.
    pub(crate) fn larger_view_takes_keyboard(&mut self) -> bool {
        match &mut self.viewing {
            Some(viewing) if viewing.beside && !viewing.focused => {
                viewing.take_focus = true;
                true
            }
            _ => false,
        }
    }

    /// The whole photo to fit, or one pixel of it for one of the screen.
    fn zoom_viewed(&mut self, zoom: Zoom) {
        let Some(viewing) = &mut self.viewing else { return };
        if viewing.zooming.zoom == zoom || viewing.picture.is_none() {
            return;
        }
        if zoom == Zoom::Fit {
            viewing.set_fit();
        } else {
            viewing.zooming.set(zoom);
        }
        self.read_viewed();
    }

    /// Zooms in or out, so that what is at `place` of the window stays there.
    fn zoom_viewed_by(&mut self, factor: f32, place: Option<Pos2>) {
        let edge = self.fit_edge();
        let Some(viewing) = &mut self.viewing else { return };
        let Some(size) = viewing.picture.as_ref().map(TextureHandle::size_vec2) else {
            return;
        };
        viewing.zooming.zoom_by(factor, place, size, edge);
        if viewing.zooming.zoom == Zoom::Fit {
            viewing.note.clear();
        }
        self.read_viewed();
    }

    /// Asks for what the zoom needs, and says that it is being read.
    fn read_viewed(&mut self) {
        if let Some(viewing) = &mut self.viewing
            && viewing.zooming.wants_whole()
        {
            viewing.note = "Reading every pixel of the photo…".to_string();
        }
        self.request_viewed();
    }

    /// Back to the photos. What FPT documents of its view by double click is done too: the photo that
    /// was looked at last is selected, unless something is ticked for the selected ones, which a move
    /// of the selection would stage.
    fn close_larger_view(&mut self) {
        let Some(viewing) = self.viewing.take() else { return };
        if let Some(service) = &self.photo_pictures {
            // Nothing is decoded any more.
            service.request(0, Vec::new());
        }
        if let Some(show) = &viewing.show {
            self.slideshow_ended(show);
        }
        if viewing.by_click && viewing.at != viewing.opened && !self.is_changed() {
            self.select(|selection, _| selection.click(viewing.at, false, false));
            self.reveal_cursor = true;
        }
        // Beside the panel the selection went with the photos: the grid shows where it is now.
        self.reveal_cursor |= viewing.follows;
        self.focus_photos = true;
        self.photos_free();
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn larger_view_window(&mut self, ui: &mut Ui) {
        let Some(mut viewing) = self.viewing.take() else { return };
        let mut asks = Vec::new();
        // The Back button of the mouse (on Windows XButton1) is Esc, wherever the pointer is.
        let back = ui.input(|input| input.pointer.button_pressed(PointerButton::Extra1));
        if back && !egui::Popup::is_any_open(ui.ctx()) {
            asks.push(Ask::Close);
        }
        if viewing.show.is_some() {
            self.slideshow_window(ui, &mut viewing, &mut asks);
        } else {
            let head = Frame::new()
                .fill(colors(ui).panel)
                .inner_margin(Margin::symmetric(12, 9));
            let buttons = Panel::top("larger view bar")
                .frame(head)
                .show(ui, |ui| self.larger_view_bar(ui, &viewing, &mut asks))
                .inner;
            let canvas = Frame::new().fill(colors(ui).canvas);
            CentralPanel::default().frame(canvas).show(ui, |ui| {
                self.larger_view_picture(ui, &mut viewing, &buttons, &mut asks);
            });
        }
        self.viewing = Some(viewing);
        for ask in asks {
            match ask {
                Ask::Close => self.larger_view_back(),
                Ask::Leave => self.close_larger_view(),
                Ask::Fill => self.fill_larger_view(),
                Ask::Step(step) => self.step_viewed(step),
                Ask::Fit => self.zoom_viewed(Zoom::Fit),
                Ask::Full => self.zoom_viewed(Zoom::Pixels(1.0)),
                Ask::Zoom(factor, place) => self.zoom_viewed_by(factor, place),
                Ask::Play(play) => self.play_slides(play),
                Ask::Advance => self.step_slide(1, true),
                Ask::Tag => self.slideshow_fast_tagger(),
            }
            if self.viewing.is_none() {
                // The rest was asked of a view that is gone.
                break;
            }
        }
    }

    fn larger_view_bar(&self, ui: &mut Ui, viewing: &Viewing, asks: &mut Vec<Ask>) -> Vec<Response> {
        let mut buttons = Vec::new();
        let mut button = |response: Response, ask: Ask| {
            if response.clicked() {
                asks.push(ask);
            }
            buttons.push(response);
        };
        let name = self.entries().get(viewing.at).map(|entry| entry.name.as_str());
        let title = format!("{}   {}", name.unwrap_or_default(), self.photo_position(viewing.at));
        // How wide the buttons at the right were in the last frame. Where they do not fit beside the way
        // back and a part of the title (the smallest window, beside the panel), they get a row below.
        let id = Id::unique("larger view tools");
        let tools = ui.data(|data| data.get_temp::<f32>(id)).unwrap_or_default();
        let tools_at = |ui: &mut Ui, button: &mut dyn FnMut(Response, Ask), with_title: bool| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.larger_view_tools(ui, viewing, button);
                let width = ui.min_rect().width();
                if (width - tools).abs() > 0.5 {
                    ui.data_mut(|data| data.insert_temp(id, width));
                    ui.ctx()
                        .request_discard("the buttons of the larger view changed their width");
                }
                if with_title {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        theme::elided(ui, theme::strong(title.clone(), TITLE));
                    });
                }
            });
        };
        let mut one_row = true;
        ui.horizontal(|ui| {
            // The way back is the first thing of the bar, also in the smallest window: a user of the mouse
            // must not take the close button of the window for it.
            button(back_to_the_photos(ui), Ask::Leave);
            ui.add_space(6.0);
            one_row = ui.available_width() >= tools + 120.0;
            if one_row {
                tools_at(ui, &mut button, true);
            } else {
                theme::elided(ui, theme::strong(title.clone(), TITLE));
            }
        });
        if !one_row {
            ui.horizontal(|ui| tools_at(ui, &mut button, false));
        }
        buttons
    }

    /// The buttons of the view that step and zoom, from the right.
    fn larger_view_tools(&self, ui: &mut Ui, viewing: &Viewing, button: &mut dyn FnMut(Response, Ask)) {
        let there = viewing.picture.is_some();
        let zoom = viewing.zooming.zoom;
        let full = theme::button(ui, "Zoom to 100 %", there && zoom != Zoom::Pixels(1.0));
        button(full, Ask::Full);
        let fit = theme::button(ui, "Zoom to fit", there && zoom != Zoom::Fit);
        button(fit, Ask::Fit);
        // As wide whatever it says: nothing beside it moves.
        let level = egui::RichText::new(viewing.zooming.level()).color(colors(ui).quiet);
        ui.add_sized(vec2(52.0, 20.0), egui::Label::new(level));
        let last = viewing.at + 1 >= self.entries().len();
        button(theme::icon_button(ui, Icon::Right, "Next photo", !last), Ask::Step(1));
        let first = viewing.at == 0;
        button(
            theme::icon_button(ui, Icon::Left, "Previous photo", !first),
            Ask::Step(-1),
        );
    }

    pub(crate) fn larger_view_picture(
        &self,
        ui: &mut Ui,
        viewing: &mut Viewing,
        buttons: &[Response],
        asks: &mut Vec<Ask>,
    ) {
        let area = ui.max_rect();
        let ground = ui.interact(area, Id::unique("the larger photo"), Sense::click_and_drag());
        let name = self.entries().get(viewing.at).map(|entry| entry.name.as_str());
        let label = format!("The photo {}", name.unwrap_or_default());
        ground.widget_info(|| WidgetInfo::labeled(Role::Image, true, &label));
        // The photo has the keyboard, unless a button of the view that can be used has it. Beside the panel,
        // the panel keeps it where it has it, until the photo is clicked or Esc is pressed there.
        // Where the keyboard is, as the window keeps it: also while the system gives the keys to another
        // window (`has_focus` is false then), which a test or an agent may send them to all the same.
        let at = |id| ui.memory(|memory| memory.focused() == Some(id));
        let on_button = buttons
            .iter()
            .any(|button| at(button.id) && button.sense.is_focusable());
        let elsewhere = viewing.beside && ui.memory(|memory| memory.focused().is_some());
        let clicked = ground.clicked() || ground.drag_started();
        if std::mem::take(&mut viewing.take_focus) || clicked || !(on_button || at(ground.id) || elsewhere) {
            ground.request_focus();
        }
        viewing.focused = on_button || at(ground.id);
        // The arrow keys and Esc are the view's, also while a button has the keyboard. Tab goes on.
        let filter = EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
            ..EventFilter::default()
        };
        ui.memory_mut(|memory| {
            for id in buttons.iter().map(|button| button.id).chain([ground.id]) {
                memory.set_focus_lock_filter(id, filter);
            }
        });
        let show = viewing.show.is_some();
        // The keys of the panel stay the panel's.
        let pan = if viewing.focused {
            larger_view_keys(ui, asks, show)
        } else {
            Vec2::ZERO
        };
        if ground.double_clicked() {
            // FPT's slideshow zooms by a double click; its view by a double click closes. Beside the panel
            // it fills the window.
            asks.push(match (show, viewing.zooming.zoom) {
                (false, _) if viewing.beside => Ask::Fill,
                (false, _) => Ask::Close,
                (true, Zoom::Fit) => Ask::Zoom(2.0, ground.interact_pointer_pos()),
                (true, _) => Ask::Fit,
            });
        }
        let c = colors(ui);
        let painter = ui.painter().with_clip_rect(area);
        let mut drawn = true;
        viewing.zooming.set_area(ui, area);
        // The wheel and the touchpad's pinch zoom, around the pointer.
        if let Some(Change::By(factor, place)) = zoom::wheel(ui, &ground) {
            asks.push(Ask::Zoom(factor, place));
        }
        // Until the picture is there, the small one of the grid.
        let small = self.grid.picture(viewing.at).map(|shown| &shown.texture);
        if let Some(texture) = viewing.picture.as_ref().or(small).cloned() {
            viewing.zooming.paint(ui, &texture, ground.drag_delta() + pan, &label);
            if viewing.zooming.zoom != Zoom::Fit {
                ground.on_hover_cursor(CursorIcon::Grab);
            }
        } else {
            drawn = false;
        }
        if !viewing.note.is_empty() {
            let font = FontId::new(theme::BODY, FontFamily::Proportional);
            let width = (area.width() - 80.0).max(80.0);
            let galley = painter.layout(viewing.note.clone(), font, c.text, width);
            let middle = if drawn {
                pos2(area.center().x, area.bottom() - 22.0 - galley.size().y / 2.0)
            } else {
                area.center()
            };
            let place = Rect::from_center_size(middle, galley.size());
            painter.rect_filled(place.expand2(vec2(14.0, 8.0)), 8.0, c.panel);
            let note = ui.interact(place, Id::unique("the larger photo").with("note"), Sense::hover());
            note.widget_info(|| WidgetInfo::labeled(Role::Label, true, &viewing.note));
            painter.galley(place.min, galley, c.text);
        }
    }
}

/// "Back to the photos" of the larger view and of the slideshow: on the accent, with its keys.
pub(crate) fn back_to_the_photos(ui: &mut Ui) -> Response {
    theme::back_button(ui, "Back to the photos")
        .on_hover_text("Back to all the photos. Esc or the Back button of the mouse goes back too.")
}

/// The keys of the view: FPT's, the zoom's ([`zoom::keys`]: Shift with an arrow key moves a zoomed
/// picture; how far it moves is returned). In a slideshow Up plays, Down waits, Space does the other and
/// Ctrl-F opens the Fast Tagger (FPT's slideshow keys).
fn larger_view_keys(ui: &Ui, asks: &mut Vec<Ask>, show: bool) -> Vec2 {
    ui.input_mut(|input| {
        if show && input.consume_key(Modifiers::COMMAND, Key::F) {
            asks.push(Ask::Tag);
        }
        let mut changes = Vec::new();
        let pan = zoom::keys(input, true, &mut changes);
        asks.extend(changes.into_iter().map(|change| match change {
            Change::By(factor, place) => Ask::Zoom(factor, place),
            Change::Fit => Ask::Fit,
        }));
        for event in &input.events {
            match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if show && *key == Key::Space && !modifiers.alt && !modifiers.shift => asks.push(Ask::Play(None)),
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if !(modifiers.command || modifiers.ctrl || modifiers.alt) => match (key, modifiers.shift) {
                    (Key::Escape, _) => asks.push(Ask::Close),
                    (Key::ArrowUp, false) if show => asks.push(Ask::Play(Some(true))),
                    (Key::ArrowDown, false) if show => asks.push(Ask::Play(Some(false))),
                    (Key::ArrowRight | Key::ArrowDown, false) => asks.push(Ask::Step(1)),
                    (Key::ArrowLeft | Key::ArrowUp, false) => asks.push(Ask::Step(-1)),
                    _ => {}
                },
                _ => {}
            }
        }
        pan
    })
}
