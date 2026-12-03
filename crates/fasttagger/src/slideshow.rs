//! The slideshow (FPT: Space and "View Slideshow for Selected Photos"; SPEC.md §3.2, §3.8). It is the
//! larger view ([`crate::photo`]) over the selected photos, with a caption from their metadata,
//! playing one after the other or waiting. Ctrl-F opens the Fast Tagger on the slide and the
//! slideshow goes on when it closes. "Export Slideshow" writes the slides, with
//! their captions, as numbered JPEGs into a new folder.
//!
//! Nothing here changes a photo. The captions are read by the worker, with what is staged; the Fast
//! Tagger stages as it always does; an export writes new files only, into a folder that it makes.

use crate::app::{About, App, Arrived, Page, Post};
use crate::photo::{Ask, READING, Viewing, Zoom, back_to_the_photos};
use crate::raster;
use crate::text::{file_name, sentence};
use crate::theme::{self, Icon, TITLE, colors};
use crate::worker::Cmd;
use eframe::egui::{
    Align, CentralPanel, Color32, ColorImage, Context, FontDefinitions, FontId, Frame, Id, Key, Layout, Margin,
    Modifiers, Painter, Panel, Pos2, RawInput, Rect, Response, Role, Sense, Ui, UiBuilder, ViewportCommand, ViewportId,
    WidgetInfo, pos2, text::LayoutJob, vec2,
};
use fasttagger_core::encode;
use fasttagger_core::engine::{CaptionPlace, SlideshowSettings};
use fasttagger_core::thumbs::{self, Picture};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

/// How long the note that the slideshow starts again stays, in seconds.
const ALERT: f64 = 2.0;
/// The ground of a slide.
const GROUND: Color32 = Color32::BLACK;
/// How many slides of an export are asked their captions at once.
const BATCH: usize = 16;
/// The quality of an exported slide's JPEG.
const QUALITY: u8 = 90;
/// The largest side of an exported slide, in pixels.
const LARGEST_SLIDE: u32 = 8192;

/// A slideshow, while it is open or waits behind the Fast Tagger.
pub(crate) struct Show {
    /// The photos it shows, by their places in the grid, in the order of the grid.
    slides: Vec<usize>,
    /// The slide that is shown, by its place among them.
    at: usize,
    playing: bool,
    /// When the slide that is shown makes room for the next one, while playing. It is set when the
    /// slide is there to be seen.
    due: Option<f64>,
    /// The settings, once the worker has said them with the first captions.
    settings: Option<SlideshowSettings>,
    /// The captions that have arrived, and the slides that they were asked for, by place in the grid.
    captions: HashMap<usize, String>,
    asked: HashSet<usize>,
    generation: u64,
    /// A note for a moment, and until when.
    alert: Option<(String, f64)>,
    /// The window was in full screen before.
    was_full_screen: bool,
}

impl Show {
    /// "3 of 12".
    pub(crate) fn position(&self) -> String {
        format!("{} of {}", self.at + 1, self.slides.len())
    }

    /// The slide that comes after the one that is shown: after the last, the first while it plays.
    pub(crate) fn next(&self) -> Option<usize> {
        match self.slides.get(self.at + 1) {
            Some(next) => Some(*next),
            None if self.playing && self.slides.len() > 1 => self.slides.first().copied(),
            None => None,
        }
    }

    fn renew(&mut self, generation: u64) {
        self.generation = generation;
        self.captions.clear();
        self.asked.clear();
        self.due = None;
    }
}

/// What the slideshow shows, for the tests.
#[derive(Debug, Clone, PartialEq)]
pub struct SlideshowView {
    pub name: String,
    /// "3 of 12".
    pub position: String,
    pub playing: bool,
    /// The caption of the slide: `None` until it has arrived.
    pub caption: Option<String>,
    /// A note for a moment ("From the first photo again").
    pub alert: String,
    /// The settings of the slideshow, once they have arrived.
    pub settings: Option<SlideshowSettings>,
}

/// What an export is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportView {
    pub folder: PathBuf,
    pub slides: usize,
    pub written: usize,
    /// The photos that could not be read, and why.
    pub left_out: Vec<(PathBuf, String)>,
    /// Why it stopped before the end; empty while it runs or after it ended well.
    pub stopped: String,
    pub running: bool,
}

/// What the export's thread reports.
pub(crate) enum Exported {
    Written,
    LeftOut(PathBuf, String),
    /// It cannot go on: a slide could not be written.
    Failed(String),
}

/// One slide for the export's thread: the photo and its caption.
struct Slide {
    path: PathBuf,
    caption: String,
}

/// An export, from the choice of the folder to its end.
pub(crate) struct Exporting {
    view: ExportView,
    generation: u64,
    /// The slides by place and path, in order.
    slides: Vec<(usize, PathBuf)>,
    /// How many were asked their captions, and whether an answer is awaited.
    asked: usize,
    waiting: bool,
    /// How many were handed to the thread.
    handed: usize,
    /// The size of a slide in pixels, and the pixels of a point.
    size: [u32; 2],
    pixels_per_point: f32,
    fonts: FontDefinitions,
    /// The thread, once the settings are known; dropped, it ends after what it has.
    jobs: Option<Sender<(SlideshowSettings, Vec<Slide>)>>,
    stop: Arc<AtomicBool>,
}

/// The picture of the slide and the band of its caption inside `area`: the band is a share of the
/// area at the chosen side, and the picture has the rest, or all of it when the caption is drawn over
/// it. Without caption fields, and for a slide whose caption has no line (none of its fields has a
/// value, or it is not read yet), there is no band: the photo has the whole screen, and no empty
/// band is left beside it.
pub(crate) fn slide_layout(area: Rect, settings: &SlideshowSettings, caption: &str) -> (Rect, Option<Rect>) {
    if settings.caption_fields.is_empty() || caption.trim().is_empty() {
        return (area, None);
    }
    let share = f32::from(settings.caption_share) / 100.0;
    let (high, wide) = (area.height() * share, area.width() * share);
    let (band, rest) = match settings.caption_place {
        CaptionPlace::Below => (
            Rect::from_min_max(pos2(area.left(), area.bottom() - high), area.max),
            Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - high)),
        ),
        CaptionPlace::Above => (
            Rect::from_min_max(area.min, pos2(area.right(), area.top() + high)),
            Rect::from_min_max(pos2(area.left(), area.top() + high), area.max),
        ),
        CaptionPlace::Left => (
            Rect::from_min_max(area.min, pos2(area.left() + wide, area.bottom())),
            Rect::from_min_max(pos2(area.left() + wide, area.top()), area.max),
        ),
        CaptionPlace::Right => (
            Rect::from_min_max(pos2(area.right() - wide, area.top()), area.max),
            Rect::from_min_max(area.min, pos2(area.right() - wide, area.bottom())),
        ),
    };
    (if settings.overlay { area } else { rest }, Some(band))
}

/// Draws a caption in its band: white letters in the middle, over a dark band when it is over the
/// photo. What does not fit is cut off at the band's edge.
pub(crate) fn paint_caption(painter: &Painter, band: Rect, caption: &str, settings: &SlideshowSettings) {
    if caption.trim().is_empty() {
        return;
    }
    if settings.overlay {
        painter.rect_filled(band, 0.0, Color32::from_black_alpha(160));
    }
    let size = f32::from(settings.font_size);
    let margin = (size / 2.0).min(band.width() / 4.0);
    let mut job = LayoutJob::simple(
        caption.to_string(),
        FontId::proportional(size),
        Color32::WHITE,
        (band.width() - 2.0 * margin).max(size),
    );
    job.halign = Align::Center;
    let galley = painter.layout_job(job);
    // In the middle of the band; a caption higher than it begins at its top.
    let top = (band.center().y - galley.size().y / 2.0).max(band.top() + margin.min(band.height() / 4.0));
    painter
        .with_clip_rect(band)
        .galley(pos2(band.center().x, top), galley, Color32::WHITE);
}

/// Draws a picture into `at` (in pixels) of the image, mixed from the four pixels around each place,
/// as a graphics card draws a texture.
fn scale_into(image: &mut ColorImage, picture: &Picture, at: Rect) {
    let [width, height] = image.size;
    let (pw, ph) = (picture.width as usize, picture.height as usize);
    if pw == 0 || ph == 0 || picture.rgb.len() < pw * ph * 3 {
        return;
    }
    let (sx, sy) = (pw as f32 / at.width().max(1.0), ph as f32 / at.height().max(1.0));
    let columns = (at.left().round().max(0.0) as usize)..(at.right().round().max(0.0) as usize).min(width);
    let rows = (at.top().round().max(0.0) as usize)..(at.bottom().round().max(0.0) as usize).min(height);
    // Where each column of the image takes its pixels from: the two columns and the share of the
    // second.
    let across: Vec<(usize, usize, f32)> = columns
        .clone()
        .map(|x| {
            let u = ((x as f32 + 0.5 - at.left()) * sx - 0.5).clamp(0.0, (pw - 1) as f32);
            let left = u as usize;
            (left, (left + 1).min(pw - 1), u - left as f32)
        })
        .collect();
    for y in rows {
        let v = ((y as f32 + 0.5 - at.top()) * sy - 0.5).clamp(0.0, (ph - 1) as f32);
        let (top, share) = (v as usize, v - (v as usize) as f32);
        let lower = (top + 1).min(ph - 1);
        let line = |row: usize| &picture.rgb[row * pw * 3..(row + 1) * pw * 3];
        let (upper, under) = (line(top), line(lower));
        let out = &mut image.pixels[y * width..(y + 1) * width];
        for (x, (left, right, part)) in columns.clone().zip(&across) {
            let mix = |row: &[u8], channel: usize| {
                f32::from(row[left * 3 + channel]) * (1.0 - part) + f32::from(row[right * 3 + channel]) * part
            };
            let value =
                |channel: usize| (mix(upper, channel) * (1.0 - share) + mix(under, channel) * share).round() as u8;
            out[x] = Color32::from_rgb(value(0), value(1), value(2));
        }
    }
}

/// Where a picture of this size is drawn to fit `area`, in its middle.
fn fit(area: Rect, size: [usize; 2]) -> Rect {
    let size = vec2(size[0].max(1) as f32, size[1].max(1) as f32);
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * scale)
}

impl App {
    /// What the slideshow shows, while it is open.
    pub fn slideshow(&self) -> Option<SlideshowView> {
        let viewing = self.viewing.as_ref()?;
        let show = viewing.show.as_ref()?;
        Some(SlideshowView {
            name: self.entries().get(viewing.at)?.name.clone(),
            position: show.position(),
            playing: show.playing,
            caption: show.captions.get(&viewing.at).cloned(),
            alert: show.alert.as_ref().map(|(text, _)| text.clone()).unwrap_or_default(),
            settings: show.settings.clone(),
        })
    }

    /// The slideshow waits behind the Fast Tagger.
    pub fn slideshow_waits(&self) -> bool {
        self.suspended.is_some()
    }

    /// What the last export did, or is doing.
    pub fn export(&self) -> Option<&ExportView> {
        self.exporting.as_ref().map(|export| &export.view)
    }

    /// Photos are selected, and nothing is in front of them.
    pub(crate) fn can_show_slides(&self) -> bool {
        self.page == Page::Browse
            && self.viewing.is_none()
            && !self.confirm_restore
            && self.grid.selection().count() > 0
    }

    /// Space: the slideshow of the selected photos, from the first of them.
    pub(crate) fn start_slideshow(&mut self) {
        if !self.can_show_slides() {
            return;
        }
        let slides = self.grid.selection().indices();
        let Some(first) = slides.first().copied() else { return };
        self.caption_generation += 1;
        let was_full_screen = self.ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
        let show = Show {
            slides,
            at: 0,
            playing: false,
            due: None,
            settings: None,
            captions: HashMap::new(),
            asked: HashSet::new(),
            generation: self.caption_generation,
            alert: None,
            was_full_screen,
        };
        if self.open_view(first, false, Some(show)) {
            // A slideshow has the whole screen, as FPT's does.
            self.ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
            self.ask_captions();
        }
    }

    /// The slideshow is over: the window is as large as before.
    pub(crate) fn slideshow_ended(&mut self, show: &Show) {
        if !show.was_full_screen {
            self.ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
    }

    /// Asks for the captions of the slide that is shown and of those beside it that are not there.
    fn ask_captions(&mut self) {
        let Some(show) = self.viewing.as_mut().and_then(|viewing| viewing.show.as_mut()) else {
            return;
        };
        let around = [Some(show.at), show.at.checked_sub(1), Some(show.at + 1)];
        let wanted: Vec<usize> = around
            .into_iter()
            .flatten()
            .filter_map(|at| show.slides.get(at).copied())
            .filter(|place| !show.captions.contains_key(place) && show.asked.insert(*place))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let generation = show.generation;
        let photos: Vec<(usize, PathBuf)> = wanted
            .into_iter()
            .filter_map(|place| Some((place, self.entries().get(place)?.path.clone())))
            .collect();
        if let Err(why) = self.try_send(Cmd::Captions { generation, photos }) {
            if let Some(show) = self.viewing.as_mut().and_then(|viewing| viewing.show.as_mut()) {
                // Asked again at the next slide.
                show.asked.clear();
            }
            self.write_status = format!("No caption: {why}");
        }
    }

    /// Captions have arrived: for the slideshow or for an export.
    pub(crate) fn captions_arrived(
        &mut self,
        generation: u64,
        settings: SlideshowSettings,
        captions: Vec<(usize, PathBuf, String)>,
    ) {
        if self
            .exporting
            .as_ref()
            .is_some_and(|export| export.generation == generation)
        {
            return self.export_captions(settings, captions);
        }
        let entries = &self.entries;
        let Some(show) = self.viewing.as_mut().and_then(|viewing| viewing.show.as_mut()) else {
            return;
        };
        if show.generation != generation {
            return;
        }
        if show.settings.is_none() {
            show.playing = settings.auto_start;
        }
        show.settings = Some(settings);
        for (place, path, caption) in captions {
            // A photo that is not at its place any more has no caption here.
            if entries.get(place).is_some_and(|entry| entry.path == path) {
                show.captions.insert(place, caption);
            }
        }
    }

    /// Goes from slide to slide. By itself after the last slide comes the first, with a note; by a key
    /// the last slide stays (FPT 4.1).
    pub(crate) fn step_slide(&mut self, step: isize, by_itself: bool) {
        let now = self.ctx.input(|input| input.time);
        let Some(show) = self.viewing.as_mut().and_then(|viewing| viewing.show.as_mut()) else {
            return;
        };
        let count = show.slides.len();
        let target = match show.at.checked_add_signed(step) {
            Some(target) if target < count => target,
            Some(_) if by_itself && count > 1 => {
                show.alert = Some(("From the first photo again".to_string(), now + ALERT));
                0
            }
            _ => {
                // Nothing to go to: it waits on this one for its time again.
                show.due = None;
                return;
            }
        };
        show.at = target;
        show.due = None;
        let place = show.slides[target];
        self.show_viewed(place);
        self.ask_captions();
    }

    /// Plays, waits, or does the other.
    pub(crate) fn play_slides(&mut self, play: Option<bool>) {
        if let Some(show) = self.viewing.as_mut().and_then(|viewing| viewing.show.as_mut()) {
            show.playing = play.unwrap_or(!show.playing);
            // A slide that plays again is shown for its whole time.
            show.due = None;
        }
    }

    /// Ctrl-F: the slideshow waits, and the Fast Tagger edits its photos from the slide that is shown
    /// (FPT 4.1). When the Fast Tagger closes, the slideshow goes on.
    pub(crate) fn slideshow_fast_tagger(&mut self) {
        let Some(viewing) = self.viewing.take() else { return };
        let Some(show) = &viewing.show else {
            self.viewing = Some(viewing);
            return;
        };
        self.fast_preset = Some((show.slides.clone(), show.at));
        self.open_page(Page::FastTagger);
        self.fast_preset = None;
        if self.page == Page::FastTagger {
            self.suspended = Some(viewing);
        } else {
            self.viewing = Some(viewing);
        }
    }

    /// Another page is open now: after the Fast Tagger, the slideshow that waited goes on at the photo
    /// that the Fast Tagger was at; elsewhere it is over.
    pub(crate) fn slideshow_after_page(&mut self, page: Page) {
        if page == Page::FastTagger {
            return;
        }
        let Some(mut viewing) = self.suspended.take() else {
            return;
        };
        let closed_at = self.fast.closed_at.take();
        let Some(show) = viewing.show.as_mut() else { return };
        if page != Page::Browse {
            let show = viewing.show.take();
            if let Some(show) = show {
                self.slideshow_ended(&show);
            }
            return;
        }
        if let Some(at) = closed_at.and_then(|place| show.slides.iter().position(|slide| *slide == place)) {
            show.at = at;
        }
        self.caption_generation += 1;
        // What was typed may be in the captions now.
        show.renew(self.caption_generation);
        let place = show.slides[show.at];
        viewing.take_focus = true;
        // The Esc that closed the Fast Tagger does not end the slideshow too.
        self.ctx
            .input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        self.viewing = Some(viewing);
        self.show_viewed(place);
        self.ask_captions();
    }

    // ---------------------------------------------------------------------------------------------
    // How it is drawn

    pub(crate) fn slideshow_window(&mut self, ui: &mut Ui, viewing: &mut Viewing, asks: &mut Vec<Ask>) {
        let now = ui.input(|input| input.time);
        let Some(show) = viewing.show.as_mut() else { return };
        if show.alert.as_ref().is_some_and(|(_, until)| *until <= now) {
            show.alert = None;
        }
        let settings = show.settings.clone().unwrap_or_default();
        let mut buttons = Vec::new();
        if settings.controls {
            let bar = Frame::new()
                .fill(colors(ui).panel)
                .inner_margin(Margin::symmetric(12, 6));
            buttons = Panel::bottom("slideshow controls")
                .frame(bar)
                .show(ui, |ui| self.slideshow_bar(ui, viewing, asks))
                .inner;
        }
        CentralPanel::default().frame(Frame::new().fill(GROUND)).show(ui, |ui| {
            let area = ui.max_rect();
            let caption = viewing
                .show
                .as_ref()
                .and_then(|show| show.captions.get(&viewing.at))
                .cloned()
                .unwrap_or_default();
            let (picture, band) = slide_layout(area, &settings, &caption);
            let builder = UiBuilder::new().max_rect(picture).id_salt("slide");
            ui.scope_builder(builder, |ui| self.larger_view_picture(ui, viewing, &buttons, asks));
            let Some(show) = viewing.show.as_ref() else { return };
            if let Some(band) = band {
                paint_caption(ui.painter(), band, &caption, &settings);
                let said = ui.interact(band, Id::unique("slide caption"), Sense::hover());
                said.widget_info(|| WidgetInfo::labeled(Role::Label, true, &caption));
            }
            if let Some((alert, _)) = &show.alert {
                let place = Rect::from_center_size(area.center(), vec2(area.width().min(420.0), 44.0));
                ui.painter().rect_filled(place, 8.0, Color32::from_black_alpha(190));
                theme::centered(ui, place, alert.clone(), TITLE, Color32::WHITE);
                let said = ui.interact(place, Id::unique("slideshow note"), Sense::hover());
                said.widget_info(|| WidgetInfo::labeled(Role::Label, true, alert));
            }
        });
        let Some(show) = viewing.show.as_mut() else { return };
        if let Some((_, until)) = show.alert {
            ui.ctx().request_repaint_after_secs((until - now).max(0.0) as f32);
        }
        // It plays: the slide is there, it is seen for its time, and then the next one comes.
        let there = viewing.picture.is_some() || viewing.note != READING;
        if !show.playing || !there || show.slides.len() < 2 {
            return;
        }
        let due = *show.due.get_or_insert(now + f64::from(settings.seconds));
        if due <= now {
            asks.push(Ask::Advance);
        } else {
            ui.ctx().request_repaint_after_secs((due - now) as f32);
        }
    }

    fn slideshow_bar(&self, ui: &mut Ui, viewing: &Viewing, asks: &mut Vec<Ask>) -> Vec<Response> {
        let Some(show) = viewing.show.as_ref() else {
            return Vec::new();
        };
        let mut buttons = Vec::new();
        let mut button = |response: Response, ask: Ask| {
            if response.clicked() {
                asks.push(ask);
            }
            buttons.push(response);
        };
        ui.horizontal(|ui| {
            button(back_to_the_photos(ui), Ask::Close);
            ui.add_space(6.0);
            let first = show.at == 0;
            button(
                theme::icon_button(ui, Icon::Left, "Previous photo", !first),
                Ask::Step(-1),
            );
            let (play, ask) = if show.playing {
                ("Pause", Ask::Play(Some(false)))
            } else {
                ("Play", Ask::Play(Some(true)))
            };
            button(theme::button(ui, play, show.slides.len() > 1), ask);
            let last = show.at + 1 >= show.slides.len();
            button(theme::icon_button(ui, Icon::Right, "Next photo", !last), Ask::Step(1));
            ui.add_space(6.0);
            let name = self.entries().get(viewing.at).map(|entry| entry.name.as_str());
            let title = format!("{}   {}", name.unwrap_or_default(), show.position());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fit = viewing.picture.is_some() && viewing.zooming.zoom != Zoom::Fit;
                button(theme::button(ui, "Zoom to fit", fit), Ask::Fit);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    theme::elided(ui, theme::strong(title, TITLE));
                });
            });
        });
        buttons
    }

    // ---------------------------------------------------------------------------------------------
    // The export

    /// "Export Slideshow…": the selected photos as slides, into a new folder in the one that is chosen.
    pub(crate) fn can_export_slides(&self) -> bool {
        self.page == Page::Browse
            && self.grid.selection().count() > 0
            && !self.exporting.as_ref().is_some_and(|export| export.view.running)
    }

    /// The folder for the export has been chosen: a new folder is made in it, and the slides are
    /// written there one after the other.
    pub(crate) fn export_into(&mut self, chosen: PathBuf) {
        if !self.can_export_slides() {
            return;
        }
        #[cfg(feature = "ui-test")]
        if let Some(root) = &self.photo_root
            && !crate::agent::is_inside(root, &chosen)
        {
            let text = "Not exported: this test build writes only inside --photo-root.";
            return self.notice(About::Slideshow, text, true);
        }
        let folder = match new_folder(&chosen) {
            Ok(folder) => folder,
            Err(why) => {
                let text = format!(
                    "The slideshow was not exported: no new folder could be made in {}: {why}",
                    chosen.display()
                );
                return self.notice(About::Slideshow, text, true);
            }
        };
        let slides: Vec<(usize, PathBuf)> = self
            .grid
            .selection()
            .indices()
            .into_iter()
            .filter_map(|place| Some((place, self.entries().get(place)?.path.clone())))
            .collect();
        // As large as the screen, like a screenshot (FPT).
        let (size, pixels_per_point) = self.ctx.input(|input| {
            let points = input.viewport().monitor_size.unwrap_or(input.content_rect().size());
            (points * input.pixels_per_point(), input.pixels_per_point())
        });
        let side = |value: f32| (value.round() as u32).clamp(16, LARGEST_SLIDE);
        self.caption_generation += 1;
        self.exporting = Some(Exporting {
            view: ExportView {
                folder,
                slides: slides.len(),
                written: 0,
                left_out: Vec::new(),
                stopped: String::new(),
                running: true,
            },
            generation: self.caption_generation,
            slides,
            asked: 0,
            waiting: false,
            handed: 0,
            size: [side(size.x), side(size.y)],
            pixels_per_point,
            fonts: self.ctx.fonts(|fonts| fonts.definitions().clone()),
            jobs: None,
            stop: Arc::new(AtomicBool::new(false)),
        });
        self.export_go_on();
        self.say_export();
    }

    /// Stops the export after the slide that is being written.
    pub(crate) fn stop_export(&mut self) {
        if let Some(export) = &mut self.exporting
            && export.view.running
        {
            export.stop.store(true, Ordering::Relaxed);
            export.jobs = None;
            export.view.running = false;
            export.view.stopped = "Stopped.".to_string();
            self.say_export();
        }
    }

    /// Asks for the captions of the next slides, while the thread has little to do.
    fn export_go_on(&mut self) {
        let Some(export) = &mut self.exporting else { return };
        let done = export.view.written + export.view.left_out.len();
        if !export.view.running || export.waiting || export.asked >= export.slides.len() || export.handed > done + BATCH
        {
            return;
        }
        let end = (export.asked + BATCH).min(export.slides.len());
        let photos = export.slides[export.asked..end].to_vec();
        let generation = export.generation;
        match self.try_send(Cmd::Captions { generation, photos }) {
            Ok(()) => {
                if let Some(export) = &mut self.exporting {
                    export.asked = end;
                    export.waiting = true;
                }
            }
            Err(why) => self.export_failed(format!("the captions cannot be read: {why}")),
        }
    }

    fn export_captions(&mut self, settings: SlideshowSettings, captions: Vec<(usize, PathBuf, String)>) {
        let Some(export) = &mut self.exporting else { return };
        export.waiting = false;
        if !export.view.running {
            return;
        }
        if export.jobs.is_none() {
            let (jobs, taken) = channel();
            let work = Work {
                folder: export.view.folder.clone(),
                size: export.size,
                pixels_per_point: export.pixels_per_point,
                fonts: export.fonts.clone(),
                stop: export.stop.clone(),
                post: self.post.clone(),
            };
            let started = std::thread::Builder::new()
                .name("ft-slideshow-export".to_string())
                .spawn(move || work.run(&taken));
            if let Err(e) = started {
                return self.export_failed(format!("no thread for it could be started: {e}"));
            }
            export.jobs = Some(jobs);
        }
        let slides: Vec<Slide> = captions
            .into_iter()
            .map(|(_, path, caption)| Slide { path, caption })
            .collect();
        export.handed += slides.len();
        let sent = export
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send((settings, slides)).is_ok());
        if !sent {
            return self.export_failed("its thread has ended".to_string());
        }
        if export.asked >= export.slides.len() {
            // Nothing more comes: the thread ends after what it has.
            export.jobs = None;
        }
        self.export_go_on();
    }

    /// The export's thread has written a slide, or could not.
    pub(crate) fn exported(&mut self, what: Exported) {
        let Some(export) = &mut self.exporting else { return };
        if !export.view.running {
            return;
        }
        match what {
            Exported::Written => export.view.written += 1,
            Exported::LeftOut(path, why) => export.view.left_out.push((path, why)),
            Exported::Failed(why) => return self.export_failed(why),
        }
        if export.view.written + export.view.left_out.len() >= export.slides.len() {
            export.view.running = false;
            export.jobs = None;
        }
        self.export_go_on();
        self.say_export();
    }

    fn export_failed(&mut self, why: String) {
        if let Some(export) = &mut self.exporting {
            export.stop.store(true, Ordering::Relaxed);
            export.jobs = None;
            export.view.running = false;
            export.view.stopped = sentence(&why);
        }
        self.say_export();
    }

    /// The notice of the export: how far it is, how it ended.
    fn say_export(&mut self) {
        let Some(export) = &self.exporting else { return };
        let view = &export.view;
        let folder = view.folder.display();
        let slides = |count: usize| {
            if count == 1 {
                "1 slide".to_string()
            } else {
                format!("{count} slides")
            }
        };
        let mut text = if view.running {
            format!(
                "Exporting the slideshow into {folder}: {} of {} written…",
                view.written, view.slides
            )
        } else if view.stopped.is_empty() {
            format!("The slideshow was exported: {} in {folder}.", slides(view.written))
        } else {
            format!(
                "The slideshow export ended after {} in {folder}: {}",
                slides(view.written),
                view.stopped
            )
        };
        if let Some((path, why)) = view.left_out.first() {
            let more = match view.left_out.len() {
                1 => String::new(),
                n => format!(" ({} more)", n - 1),
            };
            text.push_str(&format!(
                " Left out because it cannot be read: {}{more}: {why}",
                file_name(&path.to_string_lossy())
            ));
        }
        let problem = !view.stopped.is_empty() || !view.left_out.is_empty();
        self.notice(About::Slideshow, text, problem);
    }

    pub(crate) fn is_exporting(&self) -> bool {
        self.exporting.as_ref().is_some_and(|export| export.view.running)
    }
}

/// A new folder in `parent` for an export: "Slideshow", or "Slideshow 2" and so on when that is there.
fn new_folder(parent: &Path) -> std::io::Result<PathBuf> {
    for number in 1..1000 {
        let name = match number {
            1 => "Slideshow".to_string(),
            _ => format!("Slideshow {number}"),
        };
        let folder = parent.join(name);
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "every name from \"Slideshow\" to \"Slideshow 999\" is taken",
    ))
}

/// The export's thread: it draws each slide as the screen would, encodes it and writes it as the next
/// numbered file, 0000.jpg first (FPT). A file is never replaced.
struct Work {
    folder: PathBuf,
    size: [u32; 2],
    pixels_per_point: f32,
    fonts: FontDefinitions,
    stop: Arc<AtomicBool>,
    post: Post,
}

impl Work {
    fn run(self, jobs: &Receiver<(SlideshowSettings, Vec<Slide>)>) {
        /// Says so when the thread ends by a panic, so that the window does not wait for it.
        struct Ends(Post);
        impl Drop for Ends {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let why = "the export stopped because of an error in FastTagger".to_string();
                    self.0.send(Arrived::Exported(Exported::Failed(why)));
                }
            }
        }
        let _ends = Ends(self.post.clone());
        let ctx = Context::default();
        ctx.set_fonts(self.fonts.clone());
        let mut painter = raster::Painter::default();
        let mut number = 0usize;
        while let Ok((settings, slides)) = jobs.recv() {
            for slide in slides {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                let edge = self.size[0].max(self.size[1]);
                let picture = match thumbs::picture(&slide.path, edge) {
                    Ok(picture) => picture,
                    Err(e) => {
                        self.post
                            .send(Arrived::Exported(Exported::LeftOut(slide.path, e.message)));
                        continue;
                    }
                };
                let image = self.render(&ctx, &mut painter, &picture, &slide.caption, &settings);
                let rgb: Vec<u8> = image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
                let written = encode::jpeg(self.size[0], self.size[1], &rgb, QUALITY)
                    .map_err(|e| e.message)
                    .and_then(|bytes| self.write(number, &bytes));
                match written {
                    Ok(()) => {
                        number += 1;
                        self.post.send(Arrived::Exported(Exported::Written));
                    }
                    Err(why) => {
                        self.post.send(Arrived::Exported(Exported::Failed(why)));
                        return;
                    }
                }
            }
        }
    }

    /// The slide as the slideshow draws it to fit, on a screen of the export's size.
    fn render(
        &self,
        ctx: &Context,
        painter: &mut raster::Painter,
        picture: &Picture,
        caption: &str,
        settings: &SlideshowSettings,
    ) -> ColorImage {
        let pixels = vec2(self.size[0] as f32, self.size[1] as f32);
        let area = Rect::from_min_size(Pos2::ZERO, pixels / self.pixels_per_point);
        let mut input = RawInput {
            screen_rect: Some(area),
            max_texture_side: Some(LARGEST_SLIDE as usize * 2),
            ..RawInput::default()
        };
        if let Some(viewport) = input.viewports.get_mut(&ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(self.pixels_per_point);
        }
        let (place, band) = slide_layout(area, settings, caption);
        let mut image = ColorImage::filled([self.size[0] as usize, self.size[1] as usize], GROUND);
        // The photo is scaled into its place directly; the caption is drawn over it by egui's painter.
        let at = fit(place, [picture.width as usize, picture.height as usize]);
        scale_into(&mut image, picture, at * self.pixels_per_point);
        let mut output = ctx.run_ui(input, |ui| {
            if let Some(band) = band {
                paint_caption(ui.painter(), band, caption, settings);
            }
        });
        painter.set(&output.textures_delta);
        let shapes = ctx.tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        painter.paint_over(&mut image, &shapes, output.pixels_per_point);
        painter.free(&output.textures_delta);
        output.textures_delta.clear();
        image
    }

    fn write(&self, number: usize, bytes: &[u8]) -> Result<(), String> {
        let path = self.folder.join(format!("{number:04}.jpg"));
        let failed = |e: std::io::Error| format!("{} could not be written: {e}", path.display());
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(failed)?;
        file.write_all(bytes).map_err(failed)?;
        file.sync_all().map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(place: CaptionPlace, overlay: bool) -> SlideshowSettings {
        SlideshowSettings {
            caption_place: place,
            overlay,
            caption_share: 20,
            ..SlideshowSettings::default()
        }
    }

    #[test]
    fn the_caption_has_its_share_at_its_side_and_the_photo_the_rest() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 500.0));
        let said = "A caption";
        let (photo, band) = slide_layout(area, &settings(CaptionPlace::Below, false), said);
        assert_eq!(band, Some(Rect::from_min_max(pos2(10.0, 420.0), pos2(1010.0, 520.0))));
        assert_eq!(photo, Rect::from_min_max(pos2(10.0, 20.0), pos2(1010.0, 420.0)));
        let (photo, band) = slide_layout(area, &settings(CaptionPlace::Above, false), said);
        assert_eq!(band, Some(Rect::from_min_max(pos2(10.0, 20.0), pos2(1010.0, 120.0))));
        assert_eq!(photo, Rect::from_min_max(pos2(10.0, 120.0), pos2(1010.0, 520.0)));
        let (photo, band) = slide_layout(area, &settings(CaptionPlace::Left, false), said);
        assert_eq!(band, Some(Rect::from_min_max(pos2(10.0, 20.0), pos2(210.0, 520.0))));
        assert_eq!(photo, Rect::from_min_max(pos2(210.0, 20.0), pos2(1010.0, 520.0)));
        let (photo, band) = slide_layout(area, &settings(CaptionPlace::Right, false), said);
        assert_eq!(band, Some(Rect::from_min_max(pos2(810.0, 20.0), pos2(1010.0, 520.0))));
        assert_eq!(photo, Rect::from_min_max(pos2(10.0, 20.0), pos2(810.0, 520.0)));
        // Over the photo, the photo has all of it.
        let (photo, band) = slide_layout(area, &settings(CaptionPlace::Right, true), said);
        assert_eq!((photo, band.map(|band| band.left())), (area, Some(810.0)));
        // Without a field there is no caption.
        let none = SlideshowSettings {
            caption_fields: Vec::new(),
            ..settings(CaptionPlace::Below, false)
        };
        assert_eq!(slide_layout(area, &none, said), (area, None));
        // A caption without a line leaves no empty band: the photo has the whole screen, at every side.
        for place in [
            CaptionPlace::Below,
            CaptionPlace::Above,
            CaptionPlace::Left,
            CaptionPlace::Right,
        ] {
            for nothing in ["", " ", "\n"] {
                assert_eq!(slide_layout(area, &settings(place, false), nothing), (area, None));
            }
        }
    }

    #[test]
    fn a_picture_fits_in_the_middle() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        assert_eq!(
            fit(area, [400, 100]),
            Rect::from_min_max(pos2(0.0, 25.0), pos2(200.0, 75.0))
        );
        assert_eq!(
            fit(area, [10, 10]),
            Rect::from_min_max(pos2(50.0, 0.0), pos2(150.0, 100.0))
        );
    }

    #[test]
    fn a_new_folder_never_takes_one_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let first = new_folder(dir.path()).unwrap();
        std::fs::write(first.join("0000.jpg"), b"kept").unwrap();
        let second = new_folder(dir.path()).unwrap();
        assert_eq!(
            (first.file_name().unwrap(), second.file_name().unwrap()),
            ("Slideshow".as_ref(), "Slideshow 2".as_ref())
        );
        assert_eq!(std::fs::read(first.join("0000.jpg")).unwrap(), b"kept");
        assert!(new_folder(&dir.path().join("missing")).is_err());
    }
}
