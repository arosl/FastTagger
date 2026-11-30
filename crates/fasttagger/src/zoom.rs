//! Zoom and pan of a photo's picture (FPT's larger view, SPEC.md §3.2). The larger view
//! ([`crate::photo`]) and the Preview box of the right panel ([`crate::boxes`]) zoom with this, and
//! with nothing else.
//!
//! The picture to fit is shown first, and made larger as it is. Where the zoom needs more pixels than it has,
//! every pixel of the photo is decoded off the window's thread, and drawn in squares of [`TILE`], those on
//! screen only. The wheel and the touchpad's pinch zoom around the pointer: the point of the photo under it
//! stays there. A drag moves a zoomed picture, as Shift with an arrow key does, never past its edges.

use crate::app::App;
use eframe::egui::{
    self, Color32, ColorImage, Event, InputState, Key, Modifiers, Pos2, Rect, Response, TextureHandle, TextureOptions,
    Ui, Vec2, pos2, vec2,
};
use fasttagger_core::thumbs::{Picture, ThumbKey};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// A picture that is zoomed is handed to the graphics hardware in squares of this side, those on screen
/// only, reduced below 50 %: so it may have any size, and no more of it is there twice than is seen.
const TILE: usize = 1024;
/// How far a key moves a zoomed picture, in points.
const PAN: f32 = 120.0;
/// The largest zoom: so many pixels of the screen for one of the photo.
const LARGEST: f32 = 8.0;
/// How much larger a key makes the picture.
const ZOOM_STEP: f32 = 1.25;
/// How far the wheel is turned for a picture that is larger by the factor e, in points.
const WHEEL: f32 = 240.0;
/// The most that the picture to fit is made larger, while every pixel is not there.
const MOST_TIMES: f32 = 50.0;

/// How large the photo is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Zoom {
    /// The whole photo in its area.
    Fit,
    /// So many times that, until every pixel of the photo is there.
    Times(f32),
    /// So many pixels of the screen for one of the photo.
    Pixels(f32),
}

/// A zoom that the user asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Change {
    /// So many times larger, around this place of the window (else the middle of the area).
    By(f32, Option<Pos2>),
    /// The whole photo again.
    Fit,
}

/// How a picture is zoomed, and where it is.
pub(crate) struct Zooming {
    pub(crate) zoom: Zoom,
    /// The part of the picture that is in the middle of the area, from 0 to 1 of its sides.
    middle: Vec2,
    /// Where the picture was drawn last, and the pixels of a point.
    area: Rect,
    scale: f32,
    /// The place of the whole picture at the last frame: the area's, or a larger one around it.
    drawn: Rect,
    /// Every pixel of it, when they are there and wanted.
    whole: Option<Whole>,
}

impl Default for Zooming {
    fn default() -> Zooming {
        let unit = Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.0));
        Zooming {
            zoom: Zoom::Fit,
            middle: Vec2::splat(0.5),
            area: unit,
            scale: 1.0,
            drawn: unit,
            whole: None,
        }
    }
}

/// Every pixel of a photo.
struct Whole {
    picture: Arc<Picture>,
    /// The squares that are on screen, by how they are drawn (0: every pixel as it is), their column and
    /// their row.
    tiles: HashMap<(u32, usize, usize), TextureHandle>,
}

impl Whole {
    fn size(&self) -> Vec2 {
        vec2(self.picture.width as f32, self.picture.height as f32)
    }
}

impl Zooming {
    /// How many pixels of the screen one of a picture of this size has when the whole is shown.
    pub(crate) fn fit(&self, size: Vec2) -> f32 {
        let screen = self.area.size() * self.scale;
        (screen.x / size.x).min(screen.y / size.y)
    }

    /// How large a picture is drawn, in points; `size` is that of the picture to fit.
    pub(crate) fn points(&self, size: Vec2) -> Vec2 {
        match (self.zoom, &self.whole) {
            (Zoom::Pixels(zoom), Some(whole)) => whole.size() * zoom / self.scale,
            (Zoom::Times(times), _) => size * self.fit(size) * times / self.scale,
            _ => size * self.fit(size) / self.scale,
        }
    }

    /// Zooms to a size that the whole photo allows: between to fit, or 100 % of a small photo, and
    /// [`LARGEST`].
    fn set_pixels(&mut self, zoom: f32) {
        let Some(whole) = &self.whole else { return };
        let fit = self.fit(whole.size());
        let zoom = zoom.clamp(fit.min(1.0), LARGEST.max(fit));
        if zoom <= fit && fit <= 1.0 {
            self.set_fit();
        } else {
            self.zoom = Zoom::Pixels(zoom);
        }
    }

    /// The whole photo in its area, in the middle; its pixels are let go.
    pub(crate) fn set_fit(&mut self) {
        self.zoom = Zoom::Fit;
        self.middle = Vec2::splat(0.5);
        self.whole = None;
    }

    /// To fit, or a level from the middle of the photo.
    pub(crate) fn set(&mut self, zoom: Zoom) {
        if zoom == Zoom::Fit {
            self.set_fit();
        } else {
            self.zoom = zoom;
            self.middle = Vec2::splat(0.5);
        }
    }

    /// The level that is shown: "Fit", "× 1.5", "250 %".
    pub(crate) fn level(&self) -> String {
        match (self.zoom, &self.whole) {
            (Zoom::Pixels(zoom), Some(_)) => format!("{:.0} %", zoom * 100.0),
            (Zoom::Times(times), _) => format!("× {times:.1}"),
            _ => "Fit".to_string(),
        }
    }

    /// Nothing but the ground is beside a picture that is larger than its area.
    fn keep_in_view(&mut self, points: Vec2) {
        for axis in 0..2 {
            let half = self.area.size()[axis] / points[axis] / 2.0;
            self.middle[axis] = if half >= 0.5 {
                0.5
            } else {
                self.middle[axis].clamp(half, 1.0 - half)
            };
        }
    }

    /// It is zoomed, and every pixel of the photo is not there yet.
    pub(crate) fn wants_whole(&self) -> bool {
        self.zoom != Zoom::Fit && self.whole.is_none()
    }

    pub(crate) fn has_whole(&self) -> bool {
        self.whole.is_some()
    }

    /// The pixels are read again (the photo is shown turned otherwise now); the zoom stays.
    pub(crate) fn forget_whole(&mut self) {
        self.whole = None;
    }

    /// With every pixel of the photo there: its size, the pixel in the middle of the area, and how many
    /// squares of it the graphics hardware holds.
    pub(crate) fn whole_state(&self) -> Option<((u32, u32), Vec2, usize)> {
        let whole = self.whole.as_ref()?;
        let size = (whole.picture.width, whole.picture.height);
        Some((size, self.middle * whole.size(), whole.tiles.len()))
    }

    /// Where the whole picture was at the last frame, in the window; most of it may be outside the area.
    pub(crate) fn drawn(&self) -> Rect {
        self.drawn
    }

    /// The area of the picture in this frame, before what was asked in it is done.
    pub(crate) fn set_area(&mut self, ui: &Ui, area: Rect) {
        self.area = area;
        self.scale = ui.ctx().pixels_per_point();
    }

    /// Every pixel of the photo is there: a picture that was made larger stays as large.
    pub(crate) fn whole_arrived(&mut self, picture: Arc<Picture>) {
        let size = vec2(picture.width as f32, picture.height as f32);
        self.whole = Some(Whole {
            picture,
            tiles: HashMap::new(),
        });
        if let Zoom::Times(times) = self.zoom {
            self.set_pixels(times * self.fit(size));
        }
    }

    /// Zooms in or out by `factor`, so that what is at `place` of the window stays there (else what is in
    /// the middle). `size` is that of the picture to fit, which was decoded with the longer side `edge` at
    /// most. A key (no place) does not go past 100 %.
    pub(crate) fn zoom_by(&mut self, factor: f32, place: Option<Pos2>, size: Vec2, edge: u32) {
        let before = self.points(size);
        match (self.zoom, &self.whole) {
            (Zoom::Pixels(zoom), Some(_)) => {
                let wanted = zoom * factor;
                let past = place.is_none() && (zoom < 1.0 && wanted > 1.0 || zoom > 1.0 && wanted < 1.0);
                self.set_pixels(if past { 1.0 } else { wanted });
            }
            // It is on its way to 100 %.
            (Zoom::Pixels(_), None) => {}
            (Zoom::Fit | Zoom::Times(_), _) => {
                let times = match self.zoom {
                    Zoom::Times(times) => times * factor,
                    _ => factor,
                };
                // Not smaller than to fit, or than 100 % of a small photo, whose picture is all of it.
                let small = size.max_elem() < edge as f32 && self.fit(size) > 1.0;
                let least = if small { 1.0 / self.fit(size) } else { 1.0 };
                if times <= 1.0 && !small {
                    self.set_fit();
                } else {
                    self.zoom = Zoom::Times(times.clamp(least, MOST_TIMES));
                }
            }
        }
        let after = self.points(size);
        let from = place.map_or(Vec2::ZERO, |place| place - self.area.center());
        self.middle += from / before - from / after;
        self.keep_in_view(after);
    }

    /// Draws the picture into the area of [`Self::set_area`]: `texture`, the picture to fit, or every pixel
    /// of the photo where they are there and wanted. It is moved by `moved` points first (a drag, the keys),
    /// as far as it may go. `name` names the squares for the graphics hardware.
    pub(crate) fn paint(&mut self, ui: &Ui, texture: &TextureHandle, moved: Vec2, name: &str) {
        let area = self.area;
        let painter = ui.painter().with_clip_rect(area);
        let points = self.points(texture.size_vec2());
        self.middle -= moved / points;
        self.keep_in_view(points);
        let at = Rect::from_min_size(area.center() - self.middle * points, points);
        self.drawn = at;
        match (self.zoom, &mut self.whole) {
            (Zoom::Pixels(zoom), Some(whole)) => whole.paint(&painter, area, at.min, zoom, self.scale, name),
            _ => {
                let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(texture.id(), at, all, Color32::WHITE);
            }
        }
    }
}

/// The wheel and the touchpad's pinch over `ground`: larger or smaller, around the pointer. The turn of the
/// wheel is taken from the frame, so that no scroll area around the picture moves by it.
pub(crate) fn wheel(ui: &Ui, ground: &Response) -> Option<Change> {
    let place = ground.hover_pos()?;
    let (pinch, wheel) = ui.input_mut(|input| {
        let wheel = input.smooth_scroll_delta.y;
        input.smooth_scroll_delta = Vec2::ZERO;
        (input.zoom_delta(), wheel)
    });
    let factor = pinch * (wheel / WHEEL).exp();
    (factor != 1.0).then_some(Change::By(factor, Some(place)))
}

/// The keys of a zoom: Ctrl with +, =, - and 0, taken from the toolkit, which would make the whole window
/// larger; Shift with an arrow key, which moves a zoomed picture; and with `typed`, FPT's + and - of its larger
/// view, by what they write on any keyboard (the Preview box takes only those with Ctrl). How far the
/// picture moves is returned, in points.
pub(crate) fn keys(input: &mut InputState, typed: bool, changes: &mut Vec<Change>) -> Vec2 {
    for (key, change) in [
        (Key::Plus, Change::By(ZOOM_STEP, None)),
        (Key::Equals, Change::By(ZOOM_STEP, None)),
        (Key::Minus, Change::By(1.0 / ZOOM_STEP, None)),
        (Key::Num0, Change::Fit),
    ] {
        for _ in 0..input.count_and_consume_key(Modifiers::COMMAND, key) {
            changes.push(change);
        }
    }
    let mut pan = Vec2::ZERO;
    for event in &input.events {
        match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if modifiers.shift && !(modifiers.command || modifiers.ctrl || modifiers.alt) => match key {
                Key::ArrowRight => pan.x -= PAN,
                Key::ArrowLeft => pan.x += PAN,
                Key::ArrowDown => pan.y -= PAN,
                Key::ArrowUp => pan.y += PAN,
                _ => {}
            },
            Event::Text(text) if typed => match text.as_str() {
                "+" | "=" => changes.push(Change::By(ZOOM_STEP, None)),
                "-" | "_" => changes.push(Change::By(1.0 / ZOOM_STEP, None)),
                _ => {}
            },
            _ => {}
        }
    }
    pan
}

impl App {
    /// Every pixel of a photo, turned as the turns staged for it show it.
    pub(crate) fn turned_whole(&self, key: &ThumbKey, picture: &Arc<Picture>) -> Arc<Picture> {
        match self.quarters(key) {
            0 => picture.clone(),
            quarters => Arc::new(fasttagger_core::thumbs::turned(picture, quarters)),
        }
    }
}

impl Whole {
    /// Draws what of the picture is in `area`: `zoom` pixels of the screen for one of it, its first one
    /// at `corner`.
    fn paint(&mut self, painter: &egui::Painter, area: Rect, corner: Pos2, zoom: f32, scale: f32, name: &str) {
        let size = self.size();
        // Where the first pixel of the picture is, in pixels of the screen.
        let origin = (corner.to_vec2() * scale).round();
        // Below 50 % the squares are reduced: there is never much more of the picture than is seen.
        let halved = if zoom < 1.0 { (1.0 / zoom).log2() as u32 } else { 0 };
        let covers = TILE << halved;
        // At 100 % a pixel is a pixel, and above it a square; below, they run into each other.
        let (detail, options) = if zoom < 1.0 {
            (halved + 1, TextureOptions::LINEAR)
        } else {
            (0, TextureOptions::NEAREST)
        };
        let seen = |axis: usize| {
            let first = ((area.min.to_vec2()[axis] * scale - origin[axis]) / zoom).max(0.0);
            let last = (area.max.to_vec2()[axis] * scale - origin[axis]) / zoom;
            let last = last.clamp(first, size[axis].max(first));
            first as usize / covers..(last.ceil() as usize).div_ceil(covers)
        };
        let (columns, rows): (Range<usize>, Range<usize>) = (seen(0), seen(1));
        self.tiles
            .retain(|(of, column, row), _| *of == detail && columns.contains(column) && rows.contains(row));
        for row in rows {
            for column in columns.clone() {
                let tile = (detail, column, row);
                if !self.tiles.contains_key(&tile) {
                    let Some(image) = tile_of(&self.picture, halved, column, row) else {
                        continue;
                    };
                    let texture = painter.ctx().load_texture(name, image, options);
                    self.tiles.insert(tile, texture);
                }
                let Some(texture) = self.tiles.get(&tile) else { continue };
                // Where squares meet, they meet at a pixel of the screen.
                let place = |column: usize, row: usize| {
                    let pixel = vec2((column * covers) as f32, (row * covers) as f32).min(size);
                    ((origin + pixel * zoom).round() / scale).to_pos2()
                };
                let at = Rect::from_min_max(place(column, row), place(column + 1, row + 1));
                let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                painter.image(texture.id(), at, all, Color32::WHITE);
            }
        }
    }
}

/// A square of a picture, halved so often; those at its right and lower side are smaller.
fn tile_of(picture: &Picture, halved: u32, column: usize, row: usize) -> Option<ColorImage> {
    let (width, height) = (picture.width as usize, picture.height as usize);
    let (covers, step) = (TILE << halved, 1 << halved);
    let (left, top) = (column * covers, row * covers);
    let side = |from: usize, whole: usize| {
        whole
            .checked_sub(from)
            .filter(|rest| *rest > 0)
            .map(|rest| rest.min(covers))
    };
    let (across, down) = (side(left, width)?, side(top, height)?);
    let size = [across.div_ceil(step), down.div_ceil(step)];
    let mut rgb = Vec::with_capacity(size[0] * size[1] * 3);
    for line in (top..top + down).step_by(step) {
        if halved == 0 {
            let start = (line * width + left) * 3;
            rgb.extend_from_slice(picture.rgb.get(start..start + across * 3)?);
            continue;
        }
        for pixel in (left..left + across).step_by(step) {
            // The mean of the pixels that become one.
            let (mut sum, mut count) = ([0u32; 3], 0);
            for y in line..(line + step).min(height) {
                let start = (y * width + pixel) * 3;
                let end = (y * width + (pixel + step).min(width)) * 3;
                for colour in picture.rgb.get(start..end)?.as_chunks::<3>().0 {
                    for (sum, value) in sum.iter_mut().zip(colour) {
                        *sum += u32::from(*value);
                    }
                    count += 1;
                }
            }
            rgb.extend(sum.map(|sum| (sum / count) as u8));
        }
    }
    Some(ColorImage::from_rgb(size, &rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_squares_of_a_picture_are_the_whole_picture() {
        let (width, height) = (TILE + 3, 2 * TILE);
        let rgb: Vec<u8> = (0..width * height)
            .flat_map(|at| [(at % 251) as u8, (at / width % 241) as u8, (at % width % 239) as u8])
            .collect();
        let picture = Picture {
            width: u32::try_from(width).unwrap(),
            height: u32::try_from(height).unwrap(),
            rgb,
            embedded: false,
        };
        for (column, row) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let tile = tile_of(&picture, 0, column, row).unwrap();
            assert_eq!(tile.size, [if column == 0 { TILE } else { 3 }, TILE]);
            for (x, y) in [
                (0, 0),
                (tile.size[0] - 1, 0),
                (0, TILE - 1),
                (tile.size[0] - 1, TILE - 1),
            ] {
                let at = (row * TILE + y) * width + column * TILE + x;
                let pixel = &picture.rgb[at * 3..at * 3 + 3];
                let expected = Color32::from_rgb(pixel[0], pixel[1], pixel[2]);
                assert_eq!(tile.pixels[y * tile.size[0] + x], expected, "{column} {row} {x} {y}");
            }
        }
        assert!(tile_of(&picture, 0, 2, 0).is_none() && tile_of(&picture, 0, 0, 2).is_none());
        // Halved twice, one square has all of it, and a pixel is the mean of sixteen.
        let tile = tile_of(&picture, 2, 0, 0).unwrap();
        assert_eq!(tile.size, [(TILE + 3).div_ceil(4), TILE / 2]);
        let mean = |channel: usize| {
            let values = (0..4).flat_map(|y| (4..8).map(move |x| y * width + x));
            let sum: u32 = values.map(|at| u32::from(picture.rgb[at * 3 + channel])).sum();
            (sum / 16) as u8
        };
        assert_eq!(tile.pixels[1], Color32::from_rgb(mean(0), mean(1), mean(2)));
        assert!(tile_of(&picture, 2, 1, 0).is_none() && tile_of(&picture, 2, 0, 1).is_none());
    }
}
