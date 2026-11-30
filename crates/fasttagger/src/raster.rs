//! A painter without graphics hardware: what egui would hand a graphics card becomes a picture in
//! memory. The window without a display draws with it (`crate::headless`), and the slideshow export
//! makes its slides with it (`crate::slideshow`).

use eframe::egui::{
    Color32, ColorImage, TextureId,
    epaint::{ClippedPrimitive, ImageData, Mesh, Primitive, Vertex, textures::TexturesDelta},
    vec2,
};
use std::collections::HashMap;

/// Draws what egui would give a graphics card: triangles with a colour and a texture, one over the
/// other, in premultiplied gamma space as `egui_glow` does. Nothing is fast about it.
#[derive(Default)]
pub(crate) struct Painter {
    textures: HashMap<TextureId, ColorImage>,
}

impl Painter {
    /// Takes in what egui changed of its textures.
    pub(crate) fn set(&mut self, changes: &TexturesDelta) {
        for (id, deltas) in &changes.set {
            for delta in deltas {
                let ImageData::Color(image) = &delta.image;
                let Some([left, top]) = delta.pos else {
                    self.textures.insert(*id, ColorImage::clone(image));
                    continue;
                };
                let Some(texture) = self.textures.get_mut(id) else {
                    continue;
                };
                let width = texture.size[0];
                for (row, line) in image.pixels.chunks_exact(image.size[0].max(1)).enumerate() {
                    let first = (top + row) * width + left;
                    if let Some(place) = texture.pixels.get_mut(first..first + line.len()) {
                        place.copy_from_slice(line);
                    }
                }
            }
        }
    }

    pub(crate) fn free(&mut self, changes: &TexturesDelta) {
        for id in &changes.free {
            self.textures.remove(id);
        }
    }

    /// The picture of these triangles, `size` pixels large, over `ground`.
    #[cfg(any(test, feature = "ui-test"))]
    pub(crate) fn paint(
        &self,
        shapes: &[ClippedPrimitive],
        pixels_per_point: f32,
        size: eframe::egui::Vec2,
        ground: Color32,
    ) -> ColorImage {
        let (width, height) = (size.x as usize, size.y as usize);
        let mut picture = ColorImage::filled([width, height], ground.to_opaque());
        self.paint_over(&mut picture, shapes, pixels_per_point);
        picture
    }

    /// Draws these triangles over what the picture holds.
    pub(crate) fn paint_over(&self, picture: &mut ColorImage, shapes: &[ClippedPrimitive], pixels_per_point: f32) {
        let [width, height] = picture.size;
        for shape in shapes {
            let Primitive::Mesh(mesh) = &shape.primitive else {
                // The window has no drawing of its own.
                continue;
            };
            let Some(texture) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            let edge = |at: f32, end: usize| ((at * pixels_per_point).round().max(0.0) as usize).min(end);
            let clip = [
                edge(shape.clip_rect.left(), width),
                edge(shape.clip_rect.top(), height),
                edge(shape.clip_rect.right(), width),
                edge(shape.clip_rect.bottom(), height),
            ];
            mesh_over(picture, mesh, texture, pixels_per_point, clip);
        }
    }
}

/// Draws the triangles of `mesh` inside `clip` (left, top, right, bottom) over the picture.
fn mesh_over(picture: &mut ColorImage, mesh: &Mesh, texture: &ColorImage, pixels_per_point: f32, clip: [usize; 4]) {
    for [a, b, c] in mesh.triangles() {
        let corner = |index: u32| mesh.vertices.get(index as usize).copied();
        if let (Some(a), Some(b), Some(c)) = (corner(a), corner(b), corner(c)) {
            triangle_over(picture, [a, b, c], texture, pixels_per_point, clip);
        }
    }
}

/// Whole numbers, so that two triangles with a common edge share no pixel and leave none out.
const PARTS: i64 = 256;

fn triangle_over(
    picture: &mut ColorImage,
    mut corners: [Vertex; 3],
    texture: &ColorImage,
    pixels_per_point: f32,
    clip: [usize; 4],
) {
    let place = |vertex: &Vertex| {
        let part = |at: f32| (f64::from(at * pixels_per_point) * PARTS as f64).round() as i64;
        (part(vertex.pos.x), part(vertex.pos.y))
    };
    let side = |a: (i64, i64), b: (i64, i64), p: (i64, i64)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    let mut at = corners.each_ref().map(place);
    let mut area = side(at[0], at[1], at[2]);
    if area == 0 {
        return;
    }
    if area < 0 {
        corners.swap(1, 2);
        at.swap(1, 2);
        area = -area;
    }
    // The pixels whose middle may be inside.
    let range = |values: [i64; 3], low: usize, high: usize| {
        let first = values.iter().min().map_or(0, |v| v.div_euclid(PARTS)).max(low as i64);
        let last = values
            .iter()
            .max()
            .map_or(0, |v| v.div_euclid(PARTS) + 1)
            .min(high as i64);
        first..last
    };
    let columns = range(at.map(|p| p.0), clip[0], clip[2]);
    let rows = range(at.map(|p| p.1), clip[1], clip[3]);
    // A pixel on an edge belongs to the triangle whose upper or left edge it is.
    let owns = |a: (i64, i64), b: (i64, i64)| b.1 < a.1 || (b.1 == a.1 && b.0 > a.0);
    let edges = [(1, 2), (2, 0), (0, 1)].map(|(a, b)| (at[a], at[b], owns(at[a], at[b])));
    let plain = corners[1..]
        .iter()
        .all(|corner| corner.uv == corners[0].uv && corner.color == corners[0].color);
    let one = plain.then(|| times(sample(texture, corners[0].uv.x, corners[0].uv.y), corners[0].color));
    let width = picture.size[0];
    for y in rows {
        for x in columns.clone() {
            let middle = (x * PARTS + PARTS / 2, y * PARTS + PARTS / 2);
            let weights = edges.map(|(a, b, own)| (side(a, b, middle), own));
            if weights
                .iter()
                .any(|(weight, own)| *weight < 0 || (*weight == 0 && !own))
            {
                continue;
            }
            let color = one.unwrap_or_else(|| {
                let share = weights.map(|(weight, _)| weight as f32 / area as f32);
                let mix = |value: &dyn Fn(&Vertex) -> f32| -> f32 {
                    corners
                        .iter()
                        .zip(share)
                        .map(|(corner, share)| value(corner) * share)
                        .sum()
                };
                let texel = sample(texture, mix(&|v| v.uv.x), mix(&|v| v.uv.y));
                let ink: [f32; 4] = std::array::from_fn(|i| mix(&|v| f32::from(v.color[i])) / 255.0);
                std::array::from_fn(|i| texel[i] * ink[i])
            });
            let pixel = &mut picture.pixels[y as usize * width + x as usize];
            let over = |i: usize| (color[i] + f32::from(pixel[i]) * (1.0 - color[3] / 255.0)).round() as u8;
            *pixel = Color32::from_rgb(over(0), over(1), over(2));
        }
    }
}

fn times(texel: [f32; 4], ink: Color32) -> [f32; 4] {
    std::array::from_fn(|i| texel[i] * f32::from(ink[i]) / 255.0)
}

/// The colour of the texture at this place, from 0 to 255 in each part, mixed from the four texels
/// around it.
fn sample(texture: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [width, height] = texture.size;
    if width == 0 || height == 0 {
        return [0.0; 4];
    }
    let place = vec2(u * width as f32 - 0.5, v * height as f32 - 0.5);
    let texel = |x: f32, y: f32| {
        let column = (x.max(0.0) as usize).min(width - 1);
        let row = (y.max(0.0) as usize).min(height - 1);
        texture.pixels[row * width + column]
    };
    let (left, top) = (place.x.floor(), place.y.floor());
    let (right_share, lower_share) = (place.x - left, place.y - top);
    let four = [
        (texel(left, top), (1.0 - right_share) * (1.0 - lower_share)),
        (texel(left + 1.0, top), right_share * (1.0 - lower_share)),
        (texel(left, top + 1.0), (1.0 - right_share) * lower_share),
        (texel(left + 1.0, top + 1.0), right_share * lower_share),
    ];
    std::array::from_fn(|i| four.iter().map(|(color, share)| f32::from(color[i]) * share).sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::TextureOptions;
    use eframe::egui::epaint::ImageDelta;
    use eframe::egui::{Pos2, Rect, pos2};

    fn painter(texture: ColorImage) -> Painter {
        let mut painter = Painter::default();
        let mut changes = TexturesDelta::default();
        changes.push(TextureId::default(), ImageDelta::full(texture, TextureOptions::LINEAR));
        painter.set(&changes);
        changes.clear();
        painter
    }

    fn rectangle(mesh: &mut Mesh, rect: Rect, color: Color32) {
        mesh.add_rect_with_uv(rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), color);
    }

    fn picture(painter: &Painter, mesh: Mesh, clip: Rect) -> ColorImage {
        let shape = ClippedPrimitive {
            clip_rect: clip,
            primitive: Primitive::Mesh(mesh),
        };
        painter.paint(&[shape], 1.0, vec2(8.0, 8.0), Color32::WHITE)
    }

    #[test]
    fn a_rectangle_covers_each_of_its_pixels_once() {
        let white = painter(ColorImage::filled([1, 1], Color32::WHITE));
        let mut mesh = Mesh::default();
        // Half transparent: a pixel that both triangles drew would be darker.
        rectangle(
            &mut mesh,
            Rect::from_min_max(pos2(1.0, 2.0), pos2(6.0, 7.0)),
            Color32::from_black_alpha(128),
        );
        let picture = picture(&white, mesh, Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 6.0)));
        for y in 0..8 {
            for x in 0..8 {
                let inside = (1..6).contains(&x) && (2..6).contains(&y);
                let wanted = if inside {
                    Color32::from_rgb(127, 127, 127)
                } else {
                    Color32::WHITE
                };
                assert_eq!(picture[(x, y)], wanted, "{x} {y}");
            }
        }
    }

    #[test]
    fn a_texture_is_drawn_as_it_is_and_a_part_of_it_is_replaced() {
        let texels: Vec<Color32> = (0..16).map(|i| Color32::from_rgb(i * 10, 255 - i, i)).collect();
        let mut painter = painter(ColorImage::new([4, 4], texels.clone()));
        let mut mesh = Mesh::default();
        rectangle(
            &mut mesh,
            Rect::from_min_max(pos2(2.0, 3.0), pos2(6.0, 7.0)),
            Color32::WHITE,
        );
        let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(8.0, 8.0));
        let drawn = picture(&painter, mesh.clone(), all);
        for (i, texel) in texels.iter().enumerate() {
            assert_eq!(drawn[(2 + i % 4, 3 + i / 4)], *texel, "{i}");
        }
        let mut changes = TexturesDelta::default();
        let part = ColorImage::filled([2, 1], Color32::RED);
        changes.push(
            TextureId::default(),
            ImageDelta::partial([1, 2], part, TextureOptions::LINEAR),
        );
        painter.set(&changes);
        let drawn = picture(&painter, mesh, all);
        assert_eq!((drawn[(2, 5)], drawn[(5, 5)]), (texels[8], texels[11]));
        assert_eq!((drawn[(3, 5)], drawn[(4, 5)]), (Color32::RED, Color32::RED));
        changes.clear();
    }
}
