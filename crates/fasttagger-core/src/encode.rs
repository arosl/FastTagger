//! A baseline JPEG encoder for the pictures that FastTagger makes itself: the slides that the
//! slideshow exports (FPT's export of a slideshow as numbered JPEGs, SPEC.md §3.2). It is never used
//! on a photo: FastTagger does not encode a photo's picture again (SPEC.md §6.1), and an export
//! writes new files only.
//!
//! What it writes is the simplest JPEG that every reader takes: JFIF, YCbCr without subsampling,
//! one interleaved baseline scan, and Huffman tables made for the picture (ITU-T T.81 Annex K.2).

use crate::model::{Error, Result};

/// The quantization tables of ITU-T T.81 Annex K.1 for quality 50, row by row.
const LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, //
    12, 12, 14, 19, 26, 58, 60, 55, //
    14, 13, 16, 24, 40, 57, 69, 56, //
    14, 17, 22, 29, 51, 87, 80, 62, //
    18, 22, 37, 56, 68, 109, 103, 77, //
    24, 35, 55, 64, 81, 104, 113, 92, //
    49, 64, 78, 87, 103, 121, 120, 101, //
    72, 92, 95, 98, 112, 100, 103, 99,
];
const CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, //
    18, 21, 26, 66, 99, 99, 99, 99, //
    24, 26, 56, 99, 99, 99, 99, 99, //
    47, 66, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99,
];

/// The place in a block, row by row, of each coefficient in the order of the scan.
fn zigzag() -> [usize; 64] {
    let mut order = [0; 64];
    let mut next = 0;
    for sum in 0..15usize {
        let rows: Vec<usize> = (sum.saturating_sub(7)..=sum.min(7)).collect();
        // Odd diagonals go down, even ones up.
        let rows: Vec<usize> = if sum % 2 == 1 {
            rows
        } else {
            rows.into_iter().rev().collect()
        };
        for row in rows {
            order[next] = row * 8 + (sum - row);
            next += 1;
        }
    }
    order
}

/// A table of quality 50 scaled to `quality` (1 to 100), as libjpeg's quality scale does.
fn scaled(table: &[u16; 64], quality: u8) -> [u16; 64] {
    let quality = u32::from(quality.clamp(1, 100));
    let scale = if quality < 50 {
        5000 / quality
    } else {
        200 - quality * 2
    };
    table.map(|value| ((u32::from(value) * scale + 50) / 100).clamp(1, 255) as u16)
}

/// Encodes `rgb` (three bytes a pixel, row by row) of a picture `width` × `height` as a JPEG of this
/// quality (1 to 100).
pub fn jpeg(width: u32, height: u32, rgb: &[u8], quality: u8) -> Result<Vec<u8>> {
    let (Ok(w16), Ok(h16)) = (u16::try_from(width), u16::try_from(height)) else {
        return Err(Error::invalid("a JPEG is at most 65535 pixels wide and high"));
    };
    let (w, h) = (usize::from(w16), usize::from(h16));
    if w == 0 || h == 0 || w.checked_mul(h).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) {
        return Err(Error::invalid("the picture to encode has not the size that it says"));
    }
    let order = zigzag();
    let tables = [scaled(&LUMA, quality), scaled(&CHROMA, quality)];
    let (across, down) = (w.div_ceil(8), h.div_ceil(8));
    // The quantized coefficients in the order of the scan: block by block, Y, Cb and Cr each.
    let mut blocks: Vec<[i16; 64]> = Vec::with_capacity(across * down * 3);
    let basis = basis();
    for by in 0..down {
        for bx in 0..across {
            let mut planes = [[0f32; 64]; 3];
            for y in 0..8 {
                for x in 0..8 {
                    // Beyond the picture, its last pixel is repeated.
                    let (px, py) = ((bx * 8 + x).min(w - 1), (by * 8 + y).min(h - 1));
                    let at = (py * w + px) * 3;
                    let [r, g, b] = [rgb[at], rgb[at + 1], rgb[at + 2]].map(f32::from);
                    planes[0][y * 8 + x] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    planes[1][y * 8 + x] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                    planes[2][y * 8 + x] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                }
            }
            for (component, plane) in planes.iter().enumerate() {
                let table = &tables[usize::from(component > 0)];
                let coefficients = dct(plane, &basis);
                let mut block = [0i16; 64];
                for (place, at) in order.iter().enumerate() {
                    // Baseline codes at most 11 bits of a difference of DC values and 10 of an AC value.
                    let value = (coefficients[*at] / f32::from(table[*at])).round();
                    block[place] = value.clamp(-1023.0, 1023.0) as i16;
                }
                blocks.push(block);
            }
        }
    }
    // The tables are made from what is to be coded: luminance and chrominance, DC and AC each.
    let mut counts = [[0u32; 256]; 4];
    walk(&blocks, |table, symbol, _, _| counts[table][usize::from(symbol)] += 1);
    let huffman: Vec<Huffman> = counts.iter().map(Huffman::new).collect();

    let mut out = vec![0xff, 0xd8];
    segment(&mut out, 0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (id, table) in tables.iter().enumerate() {
        let mut payload = vec![id as u8];
        payload.extend(order.iter().map(|at| table[*at] as u8));
        segment(&mut out, 0xdb, &payload);
    }
    let mut frame = vec![8];
    frame.extend_from_slice(&h16.to_be_bytes());
    frame.extend_from_slice(&w16.to_be_bytes());
    frame.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    segment(&mut out, 0xc0, &frame);
    for (table, class_and_id) in [0x00, 0x10, 0x01, 0x11].into_iter().enumerate() {
        let mut payload = vec![class_and_id];
        payload.extend_from_slice(&huffman[table].bits);
        payload.extend_from_slice(&huffman[table].values);
        segment(&mut out, 0xc4, &payload);
    }
    segment(&mut out, 0xda, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    let mut bits = Bits {
        out,
        buffer: 0,
        filled: 0,
    };
    walk(&blocks, |table, symbol, extra, size| {
        let (code, length) = huffman[table].codes[usize::from(symbol)];
        bits.put(u32::from(code), length);
        bits.put(extra, size);
    });
    let mut out = bits.finish();
    out.extend_from_slice(&[0xff, 0xd9]);
    Ok(out)
}

fn segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

/// `basis[u][x]`: the weight of pixel `x` in frequency `u` of the forward DCT, with its factor.
fn basis() -> [[f32; 8]; 8] {
    std::array::from_fn(|u| {
        let factor = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 } / 2.0;
        std::array::from_fn(|x| factor * (((2 * x + 1) * u) as f32 * std::f32::consts::PI / 16.0).cos())
    })
}

/// The forward DCT of a block, row by row, in two passes.
fn dct(block: &[f32; 64], basis: &[[f32; 8]; 8]) -> [f32; 64] {
    let mut rows = [0f32; 64];
    for y in 0..8 {
        for (u, weights) in basis.iter().enumerate() {
            let mut sum = 0.0;
            for x in 0..8 {
                sum += weights[x] * block[y * 8 + x];
            }
            rows[y * 8 + u] = sum;
        }
    }
    let mut out = [0f32; 64];
    for (v, weights) in basis.iter().enumerate() {
        for u in 0..8 {
            let mut sum = 0.0;
            for y in 0..8 {
                sum += weights[y] * rows[y * 8 + u];
            }
            out[v * 8 + u] = sum;
        }
    }
    out
}

/// The bits that a value of this size has, and its size.
fn magnitude(value: i16) -> (u32, u8) {
    let size = (16 - value.unsigned_abs().leading_zeros()) as u8;
    let bits = if value < 0 {
        (i32::from(value) + (1 << size) - 1) as u32
    } else {
        value as u32
    };
    (bits, size)
}

/// Goes through what is coded: for each symbol its table (0 DC and 1 AC of the luminance, 2 and 3 of
/// the chrominance), the symbol, and the bits after it with their number.
fn walk(blocks: &[[i16; 64]], mut code: impl FnMut(usize, u8, u32, u8)) {
    let mut before = [0i16; 3];
    for (at, block) in blocks.iter().enumerate() {
        let component = at % 3;
        let tables = if component == 0 { 0 } else { 2 };
        let (bits, size) = magnitude(block[0].wrapping_sub(before[component]));
        before[component] = block[0];
        code(tables, size, bits, size);
        let mut run = 0u8;
        for value in &block[1..] {
            if *value == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                code(tables + 1, 0xf0, 0, 0);
                run -= 16;
            }
            let (bits, size) = magnitude(*value);
            code(tables + 1, (run << 4) | size, bits, size);
            run = 0;
        }
        if run > 0 {
            code(tables + 1, 0x00, 0, 0);
        }
    }
}

/// A Huffman table made from the counts of its symbols (T.81 Annex K.2).
struct Huffman {
    /// How many codes there are of each length from 1 to 16, and the symbols in the order of their
    /// codes: what the DHT segment holds.
    bits: [u8; 16],
    values: Vec<u8>,
    /// Code and length of each symbol.
    codes: [(u16, u8); 256],
}

impl Huffman {
    fn new(counts: &[u32; 256]) -> Huffman {
        let mut frequency: Vec<u64> = counts.iter().map(|count| u64::from(*count)).collect();
        if frequency.iter().all(|count| *count == 0) {
            // A table that nothing uses still has a code.
            frequency[0] = 1;
        }
        // A symbol of its own, so that no code is all ones; it gets one of the longest codes.
        frequency.push(1);
        let mut size = [0usize; 257];
        let mut others = [usize::MAX; 257];
        loop {
            // The two least frequencies above 0; of equal ones the larger symbol.
            let least = |without: Option<usize>| {
                (0..257)
                    .filter(|v| frequency[*v] > 0 && Some(*v) != without)
                    .min_by(|a, b| frequency[*a].cmp(&frequency[*b]).then(b.cmp(a)))
            };
            let Some(mut v1) = least(None) else { break };
            let Some(mut v2) = least(Some(v1)) else { break };
            frequency[v1] += frequency[v2];
            frequency[v2] = 0;
            size[v1] += 1;
            while others[v1] != usize::MAX {
                v1 = others[v1];
                size[v1] += 1;
            }
            others[v1] = v2;
            size[v2] += 1;
            while others[v2] != usize::MAX {
                v2 = others[v2];
                size[v2] += 1;
            }
        }
        let mut lengths = [0u32; 258];
        for s in size.iter().filter(|s| **s > 0) {
            lengths[*s] += 1;
        }
        // No code longer than 16 bits.
        let mut i = lengths.len() - 1;
        while i > 16 {
            while lengths[i] > 0 {
                let mut j = i - 2;
                while lengths[j] == 0 {
                    j -= 1;
                }
                lengths[i] -= 2;
                lengths[i - 1] += 1;
                lengths[j + 1] += 2;
                lengths[j] -= 1;
            }
            i -= 1;
        }
        // The own symbol goes again.
        while lengths[i] == 0 {
            i -= 1;
        }
        lengths[i] -= 1;
        let mut sorted: Vec<usize> = (0..256).filter(|v| size[*v] > 0).collect();
        sorted.sort_by_key(|v| (size[*v], *v));
        let bits: [u8; 16] = std::array::from_fn(|l| lengths[l + 1] as u8);
        let values: Vec<u8> = sorted.iter().map(|v| *v as u8).collect();
        let mut codes = [(0u16, 0u8); 256];
        let (mut code, mut next) = (0u32, values.iter());
        for (length, count) in bits.iter().enumerate() {
            for _ in 0..*count {
                if let Some(value) = next.next() {
                    codes[usize::from(*value)] = (code as u16, length as u8 + 1);
                }
                code += 1;
            }
            code <<= 1;
        }
        Huffman { bits, values, codes }
    }
}

/// The coded data, with a 0 after each byte 0xFF.
struct Bits {
    out: Vec<u8>,
    buffer: u32,
    filled: u8,
}

impl Bits {
    fn put(&mut self, value: u32, size: u8) {
        for at in (0..size).rev() {
            self.buffer = (self.buffer << 1) | ((value >> at) & 1);
            self.filled += 1;
            if self.filled == 8 {
                let byte = self.buffer as u8;
                self.out.push(byte);
                if byte == 0xff {
                    self.out.push(0);
                }
                self.buffer = 0;
                self.filled = 0;
            }
        }
    }

    /// The last byte is filled with ones.
    fn finish(mut self) -> Vec<u8> {
        if self.filled > 0 {
            let rest = 8 - self.filled;
            self.put((1 << rest) - 1, rest);
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> (u16, u16, Vec<u8>) {
        let mut decoder = jpeg_decoder::Decoder::new(bytes);
        let pixels = decoder.decode().expect("the encoded picture decodes");
        let info = decoder.info().expect("it has a frame");
        assert_eq!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24);
        (info.width, info.height, pixels)
    }

    fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
        assert_eq!(a.len(), b.len());
        let sum: u64 = a.iter().zip(b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        sum as f64 / a.len() as f64
    }

    #[test]
    fn the_scan_order_is_the_zigzag_of_t81() {
        let order = zigzag();
        assert_eq!(order[..10], [0, 1, 8, 16, 9, 2, 3, 10, 17, 24]);
        assert_eq!(order[58..], [61, 54, 47, 55, 62, 63]);
        let mut seen = order.to_vec();
        seen.sort_unstable();
        assert_eq!(seen, (0..64).collect::<Vec<_>>());
    }

    #[test]
    fn a_smooth_picture_comes_back_close_and_of_its_size() {
        // A size that is no multiple of 8, so that blocks are cut at the right and the bottom.
        let (width, height) = (61u32, 37u32);
        let rgb: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [(x * 4) as u8, (y * 6) as u8, ((x + y) * 2) as u8]))
            .collect();
        let bytes = jpeg(width, height, &rgb, 92).unwrap();
        assert_eq!(&bytes[..4], &[0xff, 0xd8, 0xff, 0xe0]);
        assert_eq!(&bytes[bytes.len() - 2..], &[0xff, 0xd9]);
        let (w, h, pixels) = decode(&bytes);
        assert_eq!((u32::from(w), u32::from(h)), (width, height));
        let difference = mean_difference(&rgb, &pixels);
        assert!(difference < 2.0, "{difference}");
    }

    #[test]
    fn sharp_edges_and_noise_use_long_codes_and_still_decode() {
        // Letters are sharp: high frequencies everywhere, so many symbols and long codes.
        let (width, height) = (160u32, 96u32);
        let mut seed = 0x1234_5678u32;
        let rgb: Vec<u8> = (0..width * height)
            .flat_map(|at| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let (x, y) = (at % width, at / width);
                let edge = if (x / 3 + y / 5) % 2 == 0 { 255 } else { 0 };
                [edge, (seed & 0xff) as u8, if x > width / 2 { 250 } else { 5 }]
            })
            .collect();
        for quality in [10, 75, 100] {
            let bytes = jpeg(width, height, &rgb, quality).unwrap();
            let (_, _, pixels) = decode(&bytes);
            let difference = mean_difference(&rgb, &pixels);
            assert!(
                difference < if quality == 100 { 4.0 } else { 60.0 },
                "{quality}: {difference}"
            );
        }
    }

    #[test]
    fn a_table_of_one_symbol_and_one_of_all_symbols_are_whole() {
        let mut one = [0u32; 256];
        one[3] = 40;
        let table = Huffman::new(&one);
        assert_eq!(table.values, [3]);
        assert_eq!(table.codes[3], (0, 1));
        // Frequencies of a Fibonacci-like spread give codes longer than 16 before they are limited.
        let mut all = [0u32; 256];
        let (mut a, mut b) = (1u32, 1u32);
        for count in all.iter_mut() {
            *count = a;
            (a, b) = (b, a.saturating_add(b).min(1 << 30));
        }
        let table = Huffman::new(&all);
        assert_eq!(table.values.len(), 256);
        assert!(table.codes.iter().all(|(_, length)| (1..=16).contains(length)));
        // Kraft: the codes fit, and the code of all ones is not among them.
        let room: u64 = table.codes.iter().map(|(_, length)| 1u64 << (16 - length)).sum();
        assert!(room < 1 << 16, "{room}");
    }

    #[test]
    fn a_picture_of_the_wrong_size_is_refused() {
        assert!(jpeg(2, 2, &[0; 11], 90).is_err());
        assert!(jpeg(0, 2, &[], 90).is_err());
        assert!(jpeg(70_000, 1, &[0; 210_000], 90).is_err());
    }
}
