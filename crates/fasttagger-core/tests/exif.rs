//! The native EXIF reader (SPEC.md §10.9): its values and names in detail, its
//! bounds, and its shadow comparison with the ExifTool oracle on every synthetic profile and on
//! EXIF blocks that these tests assemble (every value type, both byte orders, text that is not
//! ASCII, zero denominators, a thumbnail, a loop, an offset outside the block, a doubled tag).
//!
//! The comparison is `NOT_RUN` without the oracle runtime, and so are the tests that need it. The
//! same comparison on the photos of the corpus is in `tests/shadow.rs`, with the whole native
//! backend.

mod common;

use common::oracle::ExifToolBackend;
use common::report;
use common::shadow::{self, Case, RULES, ReadOnly, Report, Scope, Shadow};
use fasttagger_core::commit::Reading;
use fasttagger_core::model::{MetadataValue, Snapshot, TagOccurrence};
use fasttagger_core::native;
use fasttagger_core::synth::{self, JpegSpec};
use std::collections::BTreeSet;
use std::path::Path;

// ---------------------------------------------------------------------------------------------
// A small assembler for EXIF blocks

#[derive(Clone)]
enum Data {
    /// Type, count and the bytes of the value (in the byte order of the block).
    Raw(u16, u32, Vec<u8>),
    /// A pointer to the directory with this index (type LONG, count 1).
    Pointer(usize),
}

#[derive(Clone)]
struct Entry {
    tag: u16,
    data: Data,
}

struct Directory {
    entries: Vec<Entry>,
    /// Index of the next directory.
    next: Option<usize>,
}

/// The encoders of one byte order.
struct Order(bool);

impl Order {
    fn u16(&self, v: u16) -> [u8; 2] {
        if self.0 { v.to_le_bytes() } else { v.to_be_bytes() }
    }

    fn u32(&self, v: u32) -> [u8; 4] {
        if self.0 { v.to_le_bytes() } else { v.to_be_bytes() }
    }

    fn u64(&self, v: u64) -> [u8; 8] {
        if self.0 { v.to_le_bytes() } else { v.to_be_bytes() }
    }

    fn raw(&self, tag: u16, kind: u16, count: u32, bytes: Vec<u8>) -> Entry {
        Entry {
            tag,
            data: Data::Raw(kind, count, bytes),
        }
    }

    fn ascii(&self, tag: u16, text: &[u8]) -> Entry {
        self.raw(tag, 2, text.len() as u32, text.to_vec())
    }

    fn byte(&self, tag: u16, v: &[u8]) -> Entry {
        self.raw(tag, 1, v.len() as u32, v.to_vec())
    }

    fn sbyte(&self, tag: u16, v: &[i8]) -> Entry {
        self.raw(tag, 6, v.len() as u32, v.iter().map(|b| *b as u8).collect())
    }

    fn undef(&self, tag: u16, v: &[u8]) -> Entry {
        self.raw(tag, 7, v.len() as u32, v.to_vec())
    }

    fn short(&self, tag: u16, v: &[u16]) -> Entry {
        self.raw(tag, 3, v.len() as u32, v.iter().flat_map(|x| self.u16(*x)).collect())
    }

    fn sshort(&self, tag: u16, v: &[i16]) -> Entry {
        let bytes = v.iter().flat_map(|x| self.u16(*x as u16)).collect();
        self.raw(tag, 8, v.len() as u32, bytes)
    }

    fn long(&self, tag: u16, v: &[u32]) -> Entry {
        self.raw(tag, 4, v.len() as u32, v.iter().flat_map(|x| self.u32(*x)).collect())
    }

    fn slong(&self, tag: u16, v: &[i32]) -> Entry {
        let bytes = v.iter().flat_map(|x| self.u32(*x as u32)).collect();
        self.raw(tag, 9, v.len() as u32, bytes)
    }

    fn rational(&self, tag: u16, v: &[(u32, u32)]) -> Entry {
        let bytes = v.iter().flat_map(|(n, d)| [self.u32(*n), self.u32(*d)]).flatten();
        self.raw(tag, 5, v.len() as u32, bytes.collect())
    }

    fn srational(&self, tag: u16, v: &[(i32, i32)]) -> Entry {
        let bytes = v
            .iter()
            .flat_map(|(n, d)| [self.u32(*n as u32), self.u32(*d as u32)])
            .flatten();
        self.raw(tag, 10, v.len() as u32, bytes.collect())
    }

    fn float(&self, tag: u16, v: &[f32]) -> Entry {
        self.raw(
            tag,
            11,
            v.len() as u32,
            v.iter().flat_map(|x| self.u32(x.to_bits())).collect(),
        )
    }

    fn double(&self, tag: u16, v: &[f64]) -> Entry {
        self.raw(
            tag,
            12,
            v.len() as u32,
            v.iter().flat_map(|x| self.u64(x.to_bits())).collect(),
        )
    }

    fn pointer(&self, tag: u16, to: usize) -> Entry {
        Entry {
            tag,
            data: Data::Pointer(to),
        }
    }
}

/// The TIFF data of an EXIF block: the directories one behind the other, the first at 8.
fn assemble(little: bool, directories: &[Directory]) -> Vec<u8> {
    let o = Order(little);
    let size_of = |d: &Directory| -> usize {
        let values: usize = d
            .entries
            .iter()
            .map(|e| match &e.data {
                Data::Raw(_, _, bytes) if bytes.len() > 4 => bytes.len().next_multiple_of(2),
                _ => 0,
            })
            .sum();
        2 + 12 * d.entries.len() + 4 + values
    };
    let mut offsets = Vec::new();
    let mut at = 8usize;
    for d in directories {
        offsets.push(at);
        at += size_of(d);
    }
    let mut out = if little {
        b"II\x2a\0".to_vec()
    } else {
        b"MM\0\x2a".to_vec()
    };
    out.extend(o.u32(8));
    for (i, d) in directories.iter().enumerate() {
        let mut table = o.u16(d.entries.len() as u16).to_vec();
        let mut values = Vec::new();
        let values_at = offsets[i] + 2 + 12 * d.entries.len() + 4;
        for e in &d.entries {
            table.extend(o.u16(e.tag));
            match &e.data {
                Data::Pointer(target) => {
                    table.extend(o.u16(4));
                    table.extend(o.u32(1));
                    table.extend(o.u32(offsets[*target] as u32));
                }
                Data::Raw(kind, count, bytes) => {
                    table.extend(o.u16(*kind));
                    table.extend(o.u32(*count));
                    if bytes.len() <= 4 {
                        let mut inline = bytes.clone();
                        inline.resize(4, 0);
                        table.extend(inline);
                    } else {
                        table.extend(o.u32((values_at + values.len()) as u32));
                        values.extend_from_slice(bytes);
                        values.resize(values.len().next_multiple_of(2), 0);
                    }
                }
            }
        }
        table.extend(o.u32(d.next.map_or(0, |n| offsets[n] as u32)));
        table.extend(values);
        out.extend(table);
    }
    out
}

fn exif_segment(tiff: &[u8]) -> Vec<u8> {
    synth::segment(0xe1, &[b"Exif\0\0", tiff].concat()).unwrap()
}

/// A photo whose only metadata segment is this EXIF block.
fn photo(tiff: &[u8]) -> Vec<u8> {
    synth::jpeg(&JpegSpec {
        segments: vec![exif_segment(tiff)],
        ..JpegSpec::default()
    })
    .unwrap()
}

// ---------------------------------------------------------------------------------------------
// The blocks

/// Every value type, in all four directories of the chain, with the odd cases of each.
fn value_types(little: bool) -> Vec<u8> {
    let t = Order(little);
    let ifd0 = Directory {
        entries: vec![
            t.ascii(0x010e, b"Ren\xc3\xa9\0"),
            t.ascii(0x010f, b"Ren\xe9\0"),
            t.ascii(0x0110, b"a\0b\0"),
            t.ascii(0x0131, b"NoNul"),
            t.ascii(0x013b, b"  padded  \0"),
            t.ascii(0x8298, b"photographer\0editor\0"),
            t.short(0x0100, &[7]),
            t.long(0x0101, &[70000]),
            t.short(0x0102, &[8, 8, 8]),
            t.sbyte(0xf001, &[-1, 2]),
            t.sshort(0xf002, &[-5]),
            t.slong(0xf003, &[-70000]),
            t.float(0xf004, &[0.1]),
            t.double(0xf005, &[1.5e300]),
            t.srational(0xf006, &[(-1, 3)]),
            t.rational(0xf007, &[(1, 0)]),
            t.rational(0xf008, &[(0, 0)]),
            t.undef(0xf009, b"abc"),
            t.undef(0xf00a, b"\x00\x01\x02"),
            t.byte(0xf00b, &[1, 2, 3]),
            // Types that are not one of the twelve.
            t.raw(0xf00c, 13, 1, vec![0, 0, 0, 0]),
            t.raw(0xf00d, 99, 4, vec![1, 2, 3, 4]),
            t.raw(0xf00e, 0, 1, vec![1, 2, 3, 4]),
            t.short(0xf00f, &[]),
            t.ascii(0xf010, b""),
            t.rational(0x011a, &[(300, 1)]),
            t.rational(0x011b, &[(72, 1)]),
            t.rational(0xf011, &[(1, 3), (22, 7)]),
            t.ascii(0xf012, b"abc\0def"),
            t.undef(0xf013, b"hello world"),
            t.undef(0xf014, b"tab\there\n"),
            t.pointer(0x8769, 1),
            t.pointer(0x8825, 2),
        ],
        next: Some(4),
    };
    let exif = Directory {
        entries: vec![
            t.rational(0x829a, &[(1, 250)]),
            t.rational(0x829d, &[(28, 10)]),
            t.short(0x8827, &[400]),
            t.undef(0x9000, b"0230"),
            t.ascii(0x9003, b"2026:11:24 10:20:30\0"),
            t.undef(0x9101, &[1, 2, 3, 0]),
            t.rational(0x9202, &[(5, 1)]),
            t.srational(0x9201, &[(8, 1)]),
            t.srational(0x9204, &[(-1, 3)]),
            t.short(0x9209, &[16]),
            t.undef(0x9286, b"ASCII\0\0\0hello"),
            t.undef(0xa000, b"0100"),
            t.short(0xa001, &[1]),
            t.undef(0xa300, &[3]),
            t.undef(0xa301, &[1]),
            t.undef(0xa302, &[0, 2, 0, 2, 0, 1, 2, 0]),
            t.rational(0xa432, &[(24, 1), (70, 1), (28, 10), (28, 10)]),
            t.ascii(0xa434, b"A lens\0"),
            t.short(0x9214, &[1, 2, 3, 4]),
            t.undef(0x927c, b"a camera's private notes"),
            t.long(0xa002, &[96]),
            t.ascii(0x9291, b"123\0"),
            t.ascii(0x9011, b"+01:00\0"),
            t.long(0xf101, &[9]),
            t.pointer(0xa005, 3),
        ],
        next: None,
    };
    let gps = Directory {
        entries: vec![
            t.byte(0x0000, &[2, 3, 0, 0]),
            t.ascii(0x0001, b"N\0"),
            t.rational(0x0002, &[(59, 1), (54, 1), (5043, 100)]),
            t.byte(0x0005, &[0]),
            t.rational(0x0006, &[(123, 10)]),
            t.rational(0x0007, &[(10, 1), (45, 1), (30, 1)]),
            t.ascii(0x001d, b"2026:11:24\0"),
        ],
        next: None,
    };
    let interop = Directory {
        entries: vec![t.ascii(0x0001, b"R98\0"), t.undef(0x0002, b"0100")],
        next: None,
    };
    let ifd1 = Directory {
        entries: vec![t.short(0x0103, &[6]), t.long(0x0201, &[0]), t.long(0x0202, &[0])],
        next: None,
    };
    assemble(little, &[ifd0, exif, gps, interop, ifd1])
}

/// Rationals that are no short decimal number, in the tags that the oracle converts (it converts
/// the ten digits that it shows of them), and values of no type of their own in several lengths.
fn odd_numbers(little: bool) -> Vec<u8> {
    let t = Order(little);
    let ifd0 = Directory {
        entries: vec![t.pointer(0x8769, 1), t.pointer(0x8825, 2)],
        next: None,
    };
    let mut entries = vec![
        t.rational(0x829a, &[(1, 3)]),
        t.srational(0x9201, &[(22_007, 7_919)]),
        t.rational(0x9202, &[(17, 11)]),
        t.srational(0x9203, &[(-1, 3)]),
        t.srational(0x9204, &[(22, 7)]),
        t.rational(0x9205, &[(123_457, 65_537)]),
    ];
    for length in [1, 2, 3, 4, 8] {
        let value = &[1, 0, 65, 0, 2, 0, 66, 0][..length];
        entries.extend([0x9000, 0x9101, 0xa300, 0xa301].map(|tag| t.undef(tag, value)));
    }
    let exif = Directory { entries, next: None };
    let gps = Directory {
        entries: vec![
            t.rational(0x0002, &[(59, 1), (355, 113), (98_765, 4_321)]),
            t.rational(0x0004, &[(1, 3), (1, 7), (1, 9)]),
            t.rational(0x0006, &[(98_765, 4_321)]),
            t.rational(0x0007, &[(10, 1), (59, 1), (355, 113)]),
        ],
        next: None,
    };
    assemble(little, &[ifd0, exif, gps])
}

/// Text in the many ways that cameras and programs write it, and the tags that hold another
/// structure.
fn text_and_structures(little: bool) -> Vec<u8> {
    let t = Order(little);
    let utf16le = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let utf16 = |s: &str| s.encode_utf16().flat_map(|u| t.u16(u)).collect::<Vec<u8>>();
    let mut unicode = b"UNICODE\0".to_vec();
    unicode.extend(utf16("Gr\u{fc}n"));
    let mut xp = utf16le("Titel \u{e9}");
    xp.extend([0, 0]);
    let ifd0 = Directory {
        entries: vec![
            t.ascii(0x010f, b"  both  \0"),
            t.ascii(0x0110, b"trail  "),
            t.ascii(0xf020, b"  x  \0"),
            t.ascii(0xf021, b"\0"),
            t.ascii(0xf022, b"   \0"),
            t.ascii(0xf023, b"line\n\0"),
            t.ascii(0xf024, b"\xff\xfe\x80\0"),
            t.undef(0xf030, &[0xff, 0xfe, 0x00, 0x01]),
            t.undef(0xf031, &[1, 2, 3, 4, 5]),
            t.undef(0xf032, &(0..100u8).collect::<Vec<_>>()),
            t.undef(0xf033, &[0x80, 0x81]),
            t.undef(0xf034, "\u{e9}".as_bytes()),
            t.undef(0xf035, b"\0A\0B"),
            t.undef(0xf036, b"abc\0"),
            t.undef(0xf037, b"abc\0\0\0"),
            t.undef(0xf038, b"\0\0\0"),
            t.srational(0xf039, &[(-1, 0)]),
            t.srational(0xf03a, &[(1, 0)]),
            t.rational(0xf03b, &[(0, 1)]),
            t.rational(0xf03c, &[(1, 3)]),
            t.rational(0xf03d, &[(123_456_789, 1)]),
            t.rational(0xf03e, &[(1, 100_000)]),
            t.rational(0xf03f, &[(4_294_967_295, 1)]),
            t.double(0xf040, &[0.5, 1e20]),
            t.float(0xf041, &[f32::NAN, f32::INFINITY]),
            t.byte(0x9c9b, &xp),
            t.byte(0x9c9e, &utf16le("one;two")),
            t.undef(0x02bc, b"<x/>"),
            t.undef(0x83bb, &[1, 2, 3, 4]),
            t.undef(0x8773, &[1, 2, 3, 4]),
            t.undef(0xc4a5, b"PrintIM\x000300\0\0\0\0"),
            t.long(0x014a, &[0]),
            t.undef(0x8649, &[1, 2, 3, 4]),
            t.pointer(0x8769, 1),
            t.pointer(0x8825, 2),
        ],
        next: Some(4),
    };
    let exif = Directory {
        entries: vec![
            t.undef(0x9286, &unicode),
            t.undef(0x9286, b"JIS\0\0\0\0\0text"),
            t.undef(0x9286, b"\0\0\0\0\0\0\0\0plain"),
            t.undef(0x9286, b"ASCII\0\0\0trail   "),
            t.undef(0x9286, b"short"),
            t.undef(0x9286, b"ASCII\0\0\0"),
            t.rational(0x9201, &[(8, 1)]),
            t.srational(0x9201, &[(-3, 1)]),
            t.rational(0x9205, &[(3, 1)]),
            t.rational(0x9203, &[(7, 3)]),
            t.rational(0x920a, &[(85, 10)]),
            t.rational(0xa404, &[(0, 0)]),
            t.long(0xa430, &[3]),
            t.ascii(0xa431, b"1234\0"),
            t.undef(0x927c, b"Nikon\0\x02\x10\0\0"),
            t.ascii(0xf200, b"x\0"),
        ],
        next: None,
    };
    let gps = Directory {
        entries: vec![
            t.rational(0x0007, &[(10, 1), (45, 1), (305, 10)]),
            t.rational(0x0004, &[(0, 1), (0, 1), (0, 1)]),
            t.rational(0x0002, &[(59, 1), (30, 1)]),
            t.rational(0x0014, &[(59, 1), (54, 1), (5043, 100)]),
            t.undef(0x001b, b"ASCII\0\0\0GPS"),
            t.ascii(0x00ff, b"u\0"),
            t.ascii(0x0008, b"sat1,sat2\0"),
        ],
        next: None,
    };
    let interop = Directory {
        entries: vec![t.ascii(0x0001, b"R98\0")],
        next: None,
    };
    let ifd1 = Directory {
        entries: vec![t.short(0x0103, &[6]), t.long(0x0201, &[0]), t.long(0x0202, &[3])],
        next: Some(5),
    };
    let ifd2 = Directory {
        entries: vec![t.ascii(0x010f, b"third\0")],
        next: None,
    };
    assemble(little, &[ifd0, exif, gps, interop, ifd1, ifd2])
}

/// Which text tags lose their trailing spaces, in every directory, with GPS and Interoperability
/// tags and a thumbnail that is announced and not there.
fn trailing_spaces(little: bool) -> Vec<u8> {
    let t = Order(little);
    let names: [u16; 12] = [
        0x010d, 0x010e, 0x0131, 0x013c, 0x8298, 0x8824, 0x9003, 0x9290, 0xa420, 0xa433, 0xa434, 0x013b,
    ];
    let mut entries: Vec<Entry> = names.iter().map(|n| t.ascii(*n, b"x y  \0")).collect();
    entries.push(t.pointer(0x8769, 1));
    entries.push(t.pointer(0x8825, 2));
    let ifd0 = Directory { entries, next: Some(4) };
    let exif = Directory {
        entries: vec![
            t.ascii(0x9003, b"x y  \0"),
            t.ascii(0x9291, b"1 \0"),
            t.ascii(0xa434, b"lens  \0"),
            t.pointer(0xa005, 3),
        ],
        next: None,
    };
    let gps = Directory {
        entries: vec![
            t.rational(0x0007, &[(1, 1), (2, 1), (5, 1)]),
            t.rational(0x0004, &[(10, 1), (30, 1), (0, 1)]),
            t.srational(0x0002, &[(-10, 1), (30, 1), (0, 1)]),
            t.rational(0x0014, &[(0, 1), (30, 1), (15, 1)]),
            t.rational(0x0016, &[(5, 1)]),
            t.ascii(0x0001, b"S  \0"),
        ],
        next: None,
    };
    let interop = Directory {
        entries: vec![t.long(0x1001, &[100]), t.ascii(0x0001, b"R98  \0")],
        next: None,
    };
    let ifd1 = Directory {
        entries: vec![t.long(0x0201, &[10]), t.long(0x0202, &[100_000])],
        next: None,
    };
    assemble(little, &[ifd0, exif, gps, interop, ifd1])
}

/// The tags whose value is a place in the block, with the names that they have in IFD0.
const PLACES: [(u16, &str); 11] = [
    (0x0111, "StripOffsets"),
    (0x0120, "FreeOffsets"),
    (0x0144, "TileOffsets"),
    (0x0201, "OtherImageStart"),
    (0x0207, "JPEGQTables"),
    (0x0208, "JPEGDCTables"),
    (0x0209, "JPEGACTables"),
    (0x8781, "SharedData"),
    (0xa010, "SamsungRawPointersOffset"),
    (0xbcc0, "ImageOffset"),
    (0xbcc2, "AlphaOffset"),
];

/// Those tags in IFD0, the Exif directory, the Interoperability directory and IFD1, as `entry` makes
/// each of them, and one such number in the GPS directory, where it is no place.
fn places(little: bool, entry: &dyn Fn(&Order, u16, usize) -> Entry) -> Vec<u8> {
    let t = Order(little);
    let all = |directory: usize| -> Vec<Entry> { PLACES.iter().map(|(tag, _)| entry(&t, *tag, directory)).collect() };
    let with = |directory: usize, more: Vec<Entry>| {
        let mut entries = all(directory);
        entries.extend(more);
        entries
    };
    assemble(
        little,
        &[
            Directory {
                entries: with(0, vec![t.pointer(0x8769, 1), t.pointer(0x8825, 3)]),
                next: Some(4),
            },
            Directory {
                entries: with(1, vec![t.pointer(0xa005, 2)]),
                next: None,
            },
            Directory {
                entries: all(2),
                next: None,
            },
            Directory {
                entries: vec![t.long(0x0201, &[10]), t.long(0x0202, &[20])],
                next: None,
            },
            Directory {
                entries: all(3),
                next: None,
            },
        ],
    )
}

/// The places as every type of integer: the types that a camera uses, and the others, with 0, a
/// number below it, the largest one, several and none.
fn integer_places(little: bool) -> Vec<u8> {
    places(little, &|t, tag, directory| match (directory, tag) {
        (0, 0x0120) => t.long(tag, &[0]),
        (0, 0x0144) => t.long(tag, &[u32::MAX]),
        (0, 0x0207) => t.long(tag, &[10, 20]),
        (0, 0x0208) => t.long(tag, &[]),
        (0, _) => t.long(tag, &[30]),
        (1, 0x0111) => t.short(tag, &[1, 2, 3]),
        (1, 0x0201) => t.short(tag, &[0]),
        (1, _) => t.short(tag, &[40]),
        (2, 0x0111) => t.slong(tag, &[-30]),
        (2, 0x0120) => t.sshort(tag, &[-3, 5]),
        (2, 0x0144) => t.sbyte(tag, &[-3]),
        (2, _) => t.slong(tag, &[50]),
        (_, 0x0111) => t.undef(tag, &[60]),
        (_, 0x0120) => t.byte(tag, &[1, 2, 3, 4, 5]),
        _ => t.byte(tag, &[60]),
    })
}

/// The places as what is no integer: a text, a fraction, several bytes of no type of their own.
fn other_places(little: bool) -> Vec<u8> {
    places(little, &|t, tag, directory| match directory {
        0 => t.ascii(tag, b"30\0"),
        1 => t.rational(tag, &[(30, 1)]),
        2 => t.float(tag, &[30.0]),
        _ => t.undef(tag, b"30"),
    })
}

/// Every tag that the reader names, once, as a SHORT: for the names alone.
fn every_name(little: bool) -> Vec<u8> {
    let t = Order(little);
    let named = |gps: bool| -> Vec<u16> {
        let unnamed = |n: &u16| native::exif_tag_name(gps, *n).contains("_0x");
        (0..=if gps { 0xff } else { 0xffff }).filter(|n| !unnamed(n)).collect()
    };
    // The pointers lead to directories, and the thumbnail pair means something only in IFD1.
    let skipped = [0x8769, 0x8825, 0xa005, 0x0201, 0x0202];
    let mut main: Vec<Entry> = named(false)
        .iter()
        .filter(|n| !skipped.contains(*n))
        .map(|n| t.short(*n, &[1]))
        .collect();
    main.push(t.pointer(0x8825, 1));
    let gps: Vec<Entry> = named(true).iter().map(|n| t.short(*n, &[1])).collect();
    assemble(
        little,
        &[
            Directory {
                entries: main,
                next: None,
            },
            Directory {
                entries: gps,
                next: None,
            },
        ],
    )
}

/// The next-directory link of the first directory leads back to it, and the Exif pointer too.
fn a_loop() -> Vec<u8> {
    let t = Order(true);
    let ifd0 = Directory {
        entries: vec![t.ascii(0x010f, b"Looping\0"), t.pointer(0x8769, 1)],
        next: Some(0),
    };
    let exif = Directory {
        entries: vec![t.ascii(0x9003, b"2026:11:24 10:20:30\0"), t.pointer(0xa005, 1)],
        next: Some(1),
    };
    assemble(true, &[ifd0, exif])
}

/// An entry whose value lies behind the end of the block, between entries that are fine.
fn an_offset_outside_the_block() -> Vec<u8> {
    let t = Order(true);
    let ifd0 = Directory {
        entries: vec![
            t.ascii(0x010e, b"before\0"),
            // The bytes of the value are in the block, but the count says there are far more.
            t.raw(0x010f, 2, 100_000, b"far too long\0".to_vec()),
            t.ascii(0x0110, b"after\0"),
        ],
        next: None,
    };
    assemble(true, &[ifd0])
}

/// A directory of pointers to directories that overlap one another: a few thousand directories in
/// 64 KiB, each with three entries.
fn many_overlapping_directories() -> Vec<u8> {
    let pointers = 2500usize;
    let table = 8 + 2 + 12 * pointers + 4;
    let region = table.next_multiple_of(2) + 16;
    let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
    tiff.extend((pointers as u16).to_le_bytes());
    for index in 0..pointers {
        tiff.extend(0x8769u16.to_le_bytes());
        tiff.extend(4u16.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
        tiff.extend(((region + 2 * index) as u32).to_le_bytes());
    }
    tiff.extend(0u32.to_le_bytes());
    tiff.resize(region, 0);
    // Every even place reads as a directory with three entries.
    tiff.extend((0..pointers * 2 + 64).flat_map(|_| [3u8, 0]));
    tiff
}

/// Pointers that the parser follows and that are not one LONG: a SHORT (inline, in both byte
/// orders), several SHORTs elsewhere in the block, several LONGs, a BYTE. The directory that they
/// lead to announces more bytes than are read.
fn pointers_of_every_type() -> Vec<Vec<u8>> {
    let place = 200u16;
    let mut blocks = Vec::new();
    for little in [true, false] {
        let order = Order(little);
        let four = |bytes: [u8; 2]| [bytes[0], bytes[1], 0, 0];
        // The type, the count, the value in the entry, and what is at 40 in the block.
        let cases: [(u16, u32, [u8; 4], Vec<u8>); 5] = [
            (3, 1, four(order.u16(place)), vec![]),
            (3, 2, four(order.u16(place)), vec![]),
            (3, 5, order.u32(40), order.u16(place).to_vec()),
            (4, 2, order.u32(40), order.u32(u32::from(place)).to_vec()),
            (1, 1, [place as u8, 0, 0, 0], vec![]),
        ];
        for (kind, items, value, there) in cases {
            let mut tiff = if little { b"II\x2a\0" } else { b"MM\0\x2a" }.to_vec();
            tiff.extend(order.u32(8));
            tiff.extend(order.u16(1));
            tiff.extend(order.u16(0x8769));
            tiff.extend(order.u16(kind));
            tiff.extend(order.u32(items));
            tiff.extend(value);
            tiff.extend(order.u32(0));
            tiff.resize(usize::from(place), 0);
            tiff[40..40 + there.len()].copy_from_slice(&there);
            tiff.extend(order.u16(100));
            for index in 0..100 {
                tiff.extend(order.u16(0x9000 + index));
                tiff.extend(order.u16(1));
                tiff.extend(order.u32(4000));
                tiff.extend(order.u32(1500));
            }
            tiff.extend(order.u32(0));
            tiff.resize(8000, 7);
            blocks.push(tiff);
        }
    }
    // The header itself as a directory: `II*\0` says 18,761 entries. The second one is at 14.
    let mut header = b"II\x2a\0\x08\0\0\0\x01\0\x69\x87\x04\0\x01\0\0\0\0\0\0\0\0\0".to_vec();
    while header.len() + 12 < 60_000 {
        // From 2 on, every twelve bytes are an entry: 2 + 12 * n is where the tag is.
        let at = header.len();
        header.push(match (at - 2) % 12 {
            2 => 1,
            4 => 0xa0,
            5 => 0x0f,
            8 => 0xd0,
            9 => 0x07,
            _ => 0,
        });
    }
    blocks.push(header);
    blocks
}

/// Entries whose values announce more bytes than the block can hold, all of them the same bytes.
fn overlapping_values() -> Vec<u8> {
    let entries = 100usize;
    let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
    tiff.extend((entries as u16).to_le_bytes());
    for index in 0..entries {
        tiff.extend((0x9000 + index as u16).to_le_bytes());
        tiff.extend(1u16.to_le_bytes());
        tiff.extend(4000u32.to_le_bytes());
        tiff.extend(2000u32.to_le_bytes());
    }
    tiff.extend(0u32.to_le_bytes());
    tiff.resize(8000, 7);
    tiff
}

// ---------------------------------------------------------------------------------------------
// What the reader gives

fn read(tiff: &[u8]) -> Vec<TagOccurrence> {
    native::read_exif(&photo(tiff))
}

fn profile(name: &str) -> Vec<u8> {
    common::profiles::named(name)
}

/// The values of one tag, as text, in their order.
fn values(all: &[TagOccurrence], group: &str, name: &str) -> Vec<String> {
    let shown = |v: &MetadataValue| match v {
        MetadataValue::Scalar(text) => text.clone(),
        MetadataValue::Unsupported(text) => format!("<{text}>"),
        other => panic!("an EXIF value is a scalar or not decoded: {other:?}"),
    };
    all.iter()
        .filter(|o| o.tag.group == group && o.tag.name == name)
        .map(|o| shown(&o.value))
        .collect()
}

fn one(all: &[TagOccurrence], group: &str, name: &str) -> String {
    let found = values(all, group, name);
    assert_eq!(found.len(), 1, "{group}:{name} is there once: {found:?}");
    found.into_iter().next().unwrap()
}

fn notes(all: &[TagOccurrence]) -> Vec<String> {
    values(all, "ExifTool", "Warning")
}

fn exif_tags(all: &[TagOccurrence]) -> usize {
    all.iter().filter(|o| o.family0 == "EXIF").count()
}

#[test]
fn both_byte_orders_give_the_same_tags_and_values() {
    let (little, big) = (read(&value_types(true)), read(&value_types(false)));
    assert!(little.len() > 60, "{} tags", little.len());
    // The same bytes in the other order are the same numbers: the reader does not read a value in
    // the wrong order.
    assert_eq!(one(&little, "ExifIFD", "Exif_0xf101"), "9");
    assert_eq!(little, big);
    assert!(notes(&little).is_empty());
    // The same for a block with text, structures and a thumbnail.
    let (little, big) = (read(&text_and_structures(true)), read(&text_and_structures(false)));
    assert_eq!(little, big);
}

#[test]
fn every_value_type_is_read_exactly() {
    let all = read(&value_types(true));
    let ifd0 = |name: &str| one(&all, "IFD0", name);
    // BYTE, SBYTE, SHORT, SSHORT, LONG, SLONG as the numbers they are, lists as numbers apart.
    assert_eq!(ifd0("Exif_0xf00b"), "1 2 3");
    assert_eq!(ifd0("Exif_0xf001"), "-1 2");
    assert_eq!(ifd0("ImageWidth"), "7");
    assert_eq!(ifd0("Exif_0xf002"), "-5");
    assert_eq!(ifd0("ImageHeight"), "70000");
    assert_eq!(ifd0("Exif_0xf003"), "-70000");
    assert_eq!(ifd0("BitsPerSample"), "8 8 8");
    // RATIONAL and SRATIONAL to ten significant digits.
    assert_eq!(ifd0("XResolution"), "300");
    assert_eq!(ifd0("Exif_0xf006"), "-0.3333333333");
    assert_eq!(ifd0("Exif_0xf011"), "0.3333333333 3.142857143");
    // FLOAT and DOUBLE to fifteen.
    assert_eq!(ifd0("Exif_0xf004"), "0.100000001490116");
    assert_eq!(ifd0("Exif_0xf005"), "1.5e+300");
    // UNDEFINED as text, and the tags that are numbers in the standard.
    assert_eq!(ifd0("Exif_0xf013"), "hello world");
    assert_eq!(one(&all, "ExifIFD", "ExifVersion"), "0230");
    assert_eq!(one(&all, "ExifIFD", "ComponentsConfiguration"), "1 2 3 0");
    assert_eq!(one(&all, "ExifIFD", "CFAPattern"), "2 2 0 1 2 0");
    assert_eq!(one(&all, "ExifIFD", "ExposureTime"), "0.004");
    assert_eq!(one(&all, "ExifIFD", "LensInfo"), "24 70 2.8 2.8");
    // The values that ExifTool converts: logarithms, degrees, the time of the fix.
    assert_eq!(one(&all, "ExifIFD", "ApertureValue"), "5.65685424949238");
    assert_eq!(one(&all, "ExifIFD", "ShutterSpeedValue"), "0.00390625");
    assert_eq!(one(&all, "GPS", "GPSLatitude"), "59.9140083333333");
    assert_eq!(one(&all, "GPS", "GPSTimeStamp"), "10:45:30");
    assert_eq!(one(&all, "GPS", "GPSVersionID"), "2 3 0 0");
    // A type that is not one of the twelve is there, and not decoded.
    assert_eq!(ifd0("Exif_0xf00d"), "<unknown format 99, 4 values, not decoded>");
    assert_eq!(ifd0("Exif_0xf00c"), "<unknown format 13, 1 values, not decoded>");
    // No values: an empty text, which is not a missing tag.
    assert_eq!(ifd0("Exif_0xf00f"), "");
    assert_eq!(ifd0("Exif_0xf010"), "");
    // Where each tag is.
    let places: BTreeSet<(&str, &str)> = all
        .iter()
        .filter(|o| o.family0 == "EXIF")
        .map(|o| (o.tag.group.as_str(), o.path.as_str()))
        .collect();
    let expected = [
        ("ExifIFD", "JPEG-APP1-IFD0-ExifIFD"),
        ("GPS", "JPEG-APP1-IFD0-GPS"),
        ("IFD0", "JPEG-APP1-IFD0"),
        ("IFD1", "JPEG-APP1-IFD1"),
        ("InteropIFD", "JPEG-APP1-IFD0-ExifIFD-InteropIFD"),
    ];
    assert_eq!(places, BTreeSet::from(expected));
}

#[test]
fn zero_denominators_are_inf_and_undef() {
    let all = read(&value_types(true));
    assert_eq!(one(&all, "IFD0", "Exif_0xf007"), "inf");
    assert_eq!(one(&all, "IFD0", "Exif_0xf008"), "undef");
    let more = read(&text_and_structures(true));
    assert_eq!(values(&more, "IFD0", "Exif_0xf039"), ["inf"]);
    assert_eq!(values(&more, "IFD0", "Exif_0xf03a"), ["inf"]);
    assert_eq!(values(&more, "ExifIFD", "DigitalZoomRatio"), ["undef"]);
    // A coordinate or a time with a zero denominator is not computed: it stays as it is stored.
    let t = Order(true);
    let gps = Directory {
        entries: vec![t.rational(0x0002, &[(59, 0), (54, 1), (5, 1)])],
        next: None,
    };
    let block = assemble(
        true,
        &[
            Directory {
                entries: vec![t.pointer(0x8825, 1)],
                next: None,
            },
            gps,
        ],
    );
    assert_eq!(values(&read(&block), "GPS", "GPSLatitude"), ["inf 54 5"]);
}

#[test]
fn converted_numbers_are_made_of_the_ten_digits_that_are_shown() {
    for little in [true, false] {
        let all = read(&odd_numbers(little));
        for (group, name, shown) in [
            ("ExifIFD", "ShutterSpeedValue", "0.1456913872397"),
            ("ExifIFD", "ApertureValue", "1.7084964765674"),
            ("ExifIFD", "MaxApertureValue", "1.92104030533914"),
            ("GPS", "GPSLatitude", "59.0587090424306"),
            ("GPS", "GPSLongitude", "0.335745149879194"),
            ("GPS", "GPSTimeStamp", "10:59:03.14159292"),
            ("GPS", "GPSAltitude", "22.85697755"),
        ] {
            assert_eq!(one(&all, group, name), shown, "{name}");
        }
        // One byte of no type is a number, and more are a text; the components are numbers.
        let texts = ["1", "\u{1}", "\u{1}A", "\u{1}A", "\u{1}A\u{2}B"];
        for name in ["SceneType", "FileSource", "ExifVersion"] {
            assert_eq!(values(&all, "ExifIFD", name), texts, "{name}");
        }
        let components = values(&all, "ExifIFD", "ComponentsConfiguration");
        assert_eq!(components, ["1", "1 0", "1 0 65", "1 0 65 0", "1 0 65 0 2 0 66 0"]);
    }
}

#[test]
fn text_that_is_not_ascii_is_kept_and_what_is_not_text_is_marked() {
    let all = read(&value_types(true));
    // UTF-8 as it is, a byte of Latin 1 as a question mark.
    assert_eq!(one(&all, "IFD0", "ImageDescription"), "Ren\u{e9}");
    assert_eq!(one(&all, "IFD0", "Make"), "Ren?");
    // The first string of several, and the copyright holders on two lines.
    assert_eq!(one(&all, "IFD0", "Model"), "a");
    assert_eq!(one(&all, "IFD0", "Copyright"), "photographer\neditor");
    let more = read(&text_and_structures(true));
    assert_eq!(values(&more, "IFD0", "XPTitle"), ["Titel \u{e9}"]);
    assert_eq!(values(&more, "IFD0", "XPKeywords"), ["one;two"]);
    // The character sets of a comment.
    assert_eq!(
        values(&more, "ExifIFD", "UserComment"),
        [
            "Gr\u{fc}n",
            "<text in the JIS character set, not decoded, 4 bytes>",
            "plain",
            "trail",
            "short",
            ""
        ]
    );
    assert_eq!(values(&more, "GPS", "GPSProcessingMethod"), ["GPS"]);
    // Which text loses its trailing spaces is a matter of the tag.
    assert_eq!(values(&more, "IFD0", "Make"), ["  both"]);
    assert_eq!(values(&more, "IFD0", "Exif_0xf020"), ["  x  "]);
}

#[test]
fn a_tag_that_is_there_twice_gives_both_in_the_order_of_the_file() {
    let all = native::read_exif(&profile("exif-little-endian"));
    assert_eq!(values(&all, "IFD0", "Make"), ["First maker", "Second maker"]);
    // The numbering is the reader's own: the order of the tag in its place, from 0.
    let copies: Vec<u32> = all
        .iter()
        .filter(|o| o.tag.group == "IFD0" && o.tag.name == "Make")
        .map(|o| o.copy)
        .collect();
    assert_eq!(copies, [0, 1]);
    // IFD1 is a place of its own.
    assert_eq!(values(&all, "IFD1", "Make"), ["Maker of the preview"]);
    assert_eq!(all, native::read_exif(&profile("exif-big-endian")));
}

#[test]
fn a_thumbnail_directory_gives_the_position_in_the_file_and_the_thumbnail_as_a_tag() {
    let source = profile("exif-thumbnail");
    let all = native::read_exif(&source);
    let length: usize = one(&all, "IFD1", "ThumbnailLength").parse().unwrap();
    let offset: usize = one(&all, "IFD1", "ThumbnailOffset").parse().unwrap();
    // ThumbnailOffset is where the thumbnail is in the file: a whole JPEG.
    assert!(length > 100);
    assert_eq!(source[offset..offset + 2], [0xff, 0xd8]);
    assert_eq!(source[offset + length - 2..offset + length], [0xff, 0xd9]);
    assert_eq!(
        values(&all, "IFD1", "ThumbnailImage"),
        [format!("<binary data, {length} bytes>")]
    );
    // Its own place, as the oracle has it.
    let place = all.iter().find(|o| o.tag.name == "ThumbnailImage").unwrap();
    assert_eq!((place.family0.as_str(), place.path.as_str()), ("EXIF", "IFD1"));
    // A thumbnail of no bytes is not a tag.
    assert!(values(&read(&value_types(true)), "IFD1", "ThumbnailImage").is_empty());
    // The pair in another directory than IFD1 is not a thumbnail.
    let t = Order(true);
    let block = assemble(
        true,
        &[Directory {
            entries: vec![t.long(0x0201, &[10]), t.long(0x0202, &[20])],
            next: None,
        }],
    );
    let other = read(&block);
    assert_eq!(values(&other, "IFD0", "OtherImageStart").len(), 1);
    assert_eq!(values(&other, "IFD0", "OtherImageLength"), ["20"]);
    assert_eq!(values(&other, "IFD0", "OtherImage"), ["<binary data, 20 bytes>"]);
    assert!(values(&other, "IFD0", "ThumbnailImage").is_empty());
    // A length without a place is no picture, and neither is the pair in the GPS directory.
    for entries in [vec![t.long(0x0202, &[20])], vec![t.pointer(0x8825, 1)]] {
        let gps = Directory {
            entries: vec![t.long(0x0201, &[10]), t.long(0x0202, &[20])],
            next: None,
        };
        let block = assemble(true, &[Directory { entries, next: None }, gps]);
        assert!(!read(&block).iter().any(|o| o.tag.name.ends_with("Image")));
    }
}

#[test]
fn places_in_the_block_are_given_as_positions_in_the_file() {
    // The segment is behind the start of the file and the JFIF segment.
    let base = 2 + 18 + 4 + 6;
    for little in [true, false] {
        let all = read(&integer_places(little));
        let is = |group: &str, name: &str, expected: &[i64]| {
            let expected: Vec<String> = expected.iter().map(|place| (place + base).to_string()).collect();
            assert_eq!(
                values(&all, group, name),
                [expected.join(" ")],
                "{little} {group} {name}"
            );
        };
        is("IFD0", "StripOffsets", &[30]);
        is("IFD0", "FreeOffsets", &[0]);
        is("IFD0", "TileOffsets", &[i64::from(u32::MAX)]);
        is("IFD0", "JPEGQTables", &[10, 20]);
        is("IFD0", "JPEGDCTables", &[]);
        is("ExifIFD", "StripOffsets", &[1, 2, 3]);
        is("ExifIFD", "OtherImageStart", &[0]);
        is("InteropIFD", "StripOffsets", &[-30]);
        is("InteropIFD", "FreeOffsets", &[-3, 5]);
        is("InteropIFD", "TileOffsets", &[-3]);
        is("IFD1", "StripOffsets", &[60]);
        is("IFD1", "FreeOffsets", &[1, 2, 3, 4, 5]);
        is("IFD1", "ThumbnailOffset", &[60]);
        for (tag, name) in PLACES {
            let first = all
                .iter()
                .find(|o| (o.tag.group.as_str(), o.tag.name.as_str()) == ("IFD0", name));
            assert!(first.is_some(), "{tag:#x}");
        }
        // Of the GPS directory no number is one.
        assert_eq!(values(&all, "GPS", "GPS_0x0201"), ["10"]);
        assert_eq!(values(&all, "GPS", "GPS_0x0202"), ["20"]);
        // What is no integer is none, and never reads as one.
        let all = read(&other_places(little));
        for group in ["IFD0", "ExifIFD", "InteropIFD", "IFD1"] {
            for (tag, name) in PLACES {
                let name = match (tag, group) {
                    (0x0201, "IFD1") => "ThumbnailOffset",
                    _ => name,
                };
                let found = values(&all, group, name);
                assert!(
                    matches!(found.as_slice(), [one] if one.starts_with("<no position, ")),
                    "{little} {group} {name}: {found:?}"
                );
            }
        }
        assert!(!all.iter().any(|o| o.tag.name.ends_with("Image")));
    }
    // The positions are the block's, wherever it is: each moves as far as the block.
    let comment = |length: usize| synth::segment(0xfe, &vec![b'c'; length]).unwrap();
    let behind = |length: usize| {
        let photo = synth::jpeg(&JpegSpec {
            segments: vec![comment(length), exif_segment(&integer_places(true))],
            ..JpegSpec::default()
        });
        native::read_exif(&photo.unwrap())
    };
    let (near, far) = (behind(5), behind(105));
    assert_eq!(near.len(), far.len());
    let mut moved = 0;
    for (near, far) in near.iter().zip(&far) {
        let numbers = |o: &TagOccurrence| -> Vec<i64> {
            match &o.value {
                MetadataValue::Scalar(text) => text.split(' ').filter_map(|n| n.parse().ok()).collect(),
                _ => Vec::new(),
            }
        };
        if near.value == far.value {
            continue;
        }
        let places: Vec<i64> = numbers(near).iter().map(|place| place + 100).collect();
        assert_eq!(places, numbers(far), "{}", near.tag);
        moved += 1;
    }
    // All of them but the one that gives no place, in four directories.
    assert_eq!(moved, 4 * PLACES.len() - 1);
}

#[test]
fn the_maker_note_is_one_entry_that_says_it_is_present_and_not_decoded() {
    let all = native::read_exif(&profile("exif-maker-note"));
    let note = values(&all, "ExifIFD", "MakerNote");
    assert_eq!(note, ["<maker note, not decoded, 24 bytes>"]);
    // Nothing of what it holds is shown, and nothing is left out for it.
    assert_eq!(exif_tags(&all), 1);
    // A maker note of a known maker is as opaque.
    let more = read(&text_and_structures(true));
    assert_eq!(
        values(&more, "ExifIFD", "MakerNote"),
        ["<maker note, not decoded, 10 bytes>"]
    );
    // Even an empty one is there.
    let t = Order(true);
    let empty = assemble(
        true,
        &[
            Directory {
                entries: vec![t.pointer(0x8769, 1)],
                next: None,
            },
            Directory {
                entries: vec![t.undef(0x927c, b"")],
                next: None,
            },
        ],
    );
    assert_eq!(
        values(&read(&empty), "ExifIFD", "MakerNote"),
        ["<maker note, not decoded, 0 bytes>"]
    );
}

#[test]
fn tags_that_hold_another_structure_are_listed_and_not_decoded() {
    let all = read(&text_and_structures(true));
    for (name, size) in [
        ("ApplicationNotes", 4),
        ("IPTC-NAA", 4),
        ("ICC_Profile", 4),
        ("PhotoshopSettings", 4),
        ("PrintIM", 16),
        ("SubIFD", 4),
    ] {
        assert_eq!(
            values(&all, "IFD0", name),
            [format!("<not decoded, {size} bytes>")],
            "{name}"
        );
    }
}

#[test]
fn a_photo_without_exif_or_without_a_photo_gives_nothing() {
    let plain = synth::jpeg(&JpegSpec::default()).unwrap();
    assert!(native::read_exif(&plain).is_empty());
    for bytes in [
        &b""[..],
        b"\xff",
        b"\xff\xd8",
        b"not a photo",
        b"\x89PNG\r\n\x1a\n",
        b"II*\0\x08\0\0\0",
    ] {
        assert!(native::read_exif(bytes).is_empty());
    }
    // An EXIF segment of another kind (Exif without the two zero bytes, XMP) is not EXIF.
    let other = synth::segment(0xe1, b"Exif\0\x01II*\0\x08\0\0\0\0\0\0\0\0\0").unwrap();
    let source = synth::jpeg(&JpegSpec {
        segments: vec![other],
        ..JpegSpec::default()
    })
    .unwrap();
    assert!(native::read_exif(&source).is_empty());
}

#[test]
fn what_cannot_be_read_gives_what_comes_before_and_a_note() {
    // The directory says 255 entries and ends after a few bytes.
    let all = native::read_exif(&profile("exif-damaged"));
    assert_eq!(exif_tags(&all), 0);
    let found = notes(&all);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("could not be read to its end"), "{}", found[0]);
    // A note is a tag of the snapshot with the identity of the oracle's warning.
    let note = &all[0];
    assert_eq!(
        (note.family0.as_str(), note.tag.group.as_str()),
        ("ExifTool", "ExifTool")
    );
    // What lies before the damage is there: cut the block in the middle of the Exif directory.
    let whole = value_types(true);
    let cut = whole.len() - 100;
    let partial = read(&whole[..cut]);
    assert!(exif_tags(&partial) > 20, "{}", exif_tags(&partial));
    assert!(!notes(&partial).is_empty());
    assert_eq!(one(&partial, "IFD0", "Make").len(), 4);
    // No header at all: the segment is EXIF, and it says what is wrong.
    let junk = read(b"II*\0\x08");
    assert_eq!(exif_tags(&junk), 0);
    assert_eq!(notes(&junk).len(), 1);
    let bad_order = read(b"XX*\0\x08\0\0\0\0\0\0\0");
    assert_eq!(notes(&bad_order).len(), 1);
}

#[test]
fn a_loop_of_directories_is_read_once_and_noted() {
    let all = read(&a_loop());
    assert_eq!(values(&all, "IFD0", "Make"), ["Looping"]);
    assert_eq!(values(&all, "ExifIFD", "DateTimeOriginal"), ["2026:11:24 10:20:30"]);
    assert_eq!(exif_tags(&all), 2);
    assert!(!notes(&all).is_empty());
}

#[test]
fn an_offset_outside_the_block_costs_that_tag_and_leaves_the_others() {
    let all = read(&an_offset_outside_the_block());
    assert_eq!(values(&all, "IFD0", "ImageDescription"), ["before"]);
    assert_eq!(values(&all, "IFD0", "Model"), ["after"]);
    assert!(values(&all, "IFD0", "Make").is_empty());
    assert_eq!(notes(&all).len(), 1);
}

#[test]
fn a_block_over_the_limits_is_not_read_and_says_so() {
    for (block, words) in [
        (many_overlapping_directories(), "more than 8192 entries"),
        (overlapping_values(), "more than 256 KiB of values"),
    ] {
        assert!(block.len() < 65_000, "{}", block.len());
        let all = read(&block);
        assert_eq!(exif_tags(&all), 0);
        let found = notes(&all);
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("so it is not read"), "{}", found[0]);
        assert!(found[0].contains(words.split(' ').next_back().unwrap()), "{}", found[0]);
    }
    // A directory is counted whatever the pointer to it is that the parser follows.
    for block in pointers_of_every_type() {
        let all = read(&block);
        assert_eq!(exif_tags(&all), 0);
        assert_eq!(notes(&all).len(), 1);
        assert!(notes(&all)[0].contains("more than 256 KiB of values"));
    }
    // More EXIF segments than are read.
    let segment = exif_segment(&value_types(true));
    let many = synth::jpeg(&JpegSpec {
        segments: vec![segment; 9],
        ..JpegSpec::default()
    })
    .unwrap();
    let all = native::read_exif(&many);
    let one_block = exif_tags(&read(&value_types(true)));
    assert_eq!(exif_tags(&all), 8 * one_block);
    assert_eq!(notes(&all).len(), 1);
    // Two segments are both read, and the tags of the second come behind the first.
    let two = synth::jpeg(&JpegSpec {
        segments: vec![exif_segment(&value_types(true)); 2],
        ..JpegSpec::default()
    })
    .unwrap();
    assert_eq!(values(&native::read_exif(&two), "IFD0", "Model"), ["a", "a"]);
}

#[test]
fn damaged_and_hostile_blocks_are_answered_and_never_crashed_on() {
    let blocks = [
        value_types(true),
        value_types(false),
        text_and_structures(true),
        text_and_structures(false),
        a_loop(),
        an_offset_outside_the_block(),
    ];
    for block in &blocks {
        let source = photo(block);
        // Every cut of the file.
        for length in 0..source.len().min(2000) {
            let _ = native::read_exif(&source[..length]);
        }
        // Every byte of the block changed in three ways.
        for at in 0..block.len().min(900) {
            for change in [0x00u8, 0xff, 0x80] {
                let mut hostile = block.clone();
                hostile[at] ^= change.max(1);
                if change == 0xff {
                    hostile[at] = 0xff;
                }
                let _ = native::read_exif(&photo(&hostile));
            }
        }
    }
    // A block of every possible first and second byte.
    for first in 0..=255u8 {
        for second in [0u8, 1, 0x2a, 0x49, 0x4d, 0xff] {
            let _ = read(&[first, second, 0x2a, 0, 8, 0, 0, 0, 1, 0]);
        }
    }
}

#[test]
fn the_names_are_exiftools_and_a_tag_that_is_not_in_the_table_is_shown_by_its_number() {
    assert_eq!(native::exif_tag_name(false, 0x010f), "Make");
    assert_eq!(native::exif_tag_name(false, 0xa434), "LensModel");
    assert_eq!(native::exif_tag_name(false, 0x9999), "Exif_0x9999");
    assert_eq!(native::exif_tag_name(true, 0x0002), "GPSLatitude");
    assert_eq!(native::exif_tag_name(true, 0x00ff), "GPS_0x00ff");
}

// ---------------------------------------------------------------------------------------------
// The shadow comparison with the oracle

fn oracle_or_report(what: &str) -> Option<ExifToolBackend> {
    common::oracle_for(&format!("the shadow comparison of EXIF: {what}"))
}

/// The native EXIF reader as the subject of the comparison.
fn native_reader() -> ReadOnly<impl Fn(&Reading) -> fasttagger_core::Result<Snapshot> + Send + Sync> {
    ReadOnly {
        name: "native EXIF reader",
        read: |reading: &Reading| {
            Ok(Snapshot {
                occurrences: native::read_exif(&reading.bytes),
            })
        },
    }
}

/// The cases of the comparison: every synthetic profile, and the blocks of these tests, each with
/// the label that a rule names as its fixture.
fn cases(dir: &Path) -> Vec<Case> {
    let mut cases = shadow::synthetic_cases(dir);
    let blocks: Vec<(&'static str, Vec<u8>)> = vec![
        ("exif-value-types-le", value_types(true)),
        ("exif-value-types-be", value_types(false)),
        ("exif-odd-numbers-le", odd_numbers(true)),
        ("exif-odd-numbers-be", odd_numbers(false)),
        ("exif-text-and-structures-le", text_and_structures(true)),
        ("exif-text-and-structures-be", text_and_structures(false)),
        ("exif-trailing-spaces-le", trailing_spaces(true)),
        ("exif-trailing-spaces-be", trailing_spaces(false)),
        ("exif-places-le", integer_places(true)),
        ("exif-places-be", integer_places(false)),
        ("exif-other-places-le", other_places(true)),
        ("exif-other-places-be", other_places(false)),
        ("exif-a-loop", a_loop()),
        ("exif-offset-outside-the-block", an_offset_outside_the_block()),
    ];
    for (label, block) in blocks {
        let path = dir.join(format!("{label}.jpg"));
        std::fs::write(&path, photo(&block)).unwrap();
        cases.push(Case { label, path });
    }
    cases
}

fn compare_with(oracle: &ExifToolBackend, cases: &[Case]) -> Report {
    Shadow {
        oracle,
        subject: &native_reader(),
        subject_numbers_copies: false,
        scope: Scope::Only(&["EXIF"]),
        rules: RULES,
    }
    .reads(cases)
}

#[test]
fn the_native_reader_agrees_with_the_oracle_on_every_profile_with_exif() {
    let Some(oracle) = oracle_or_report("the profiles") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = cases(dir.path());
    let reads = compare_with(&oracle, &cases);
    report(&format!("SHADOW READS native EXIF {reads}"));
    assert!(reads.passes(), "{reads}");
    assert_eq!(reads.files, cases.len(), "{reads}");
    assert!(
        reads.refused_by_both.is_empty() && reads.one_sided.is_empty(),
        "{reads}"
    );
    // A lot was compared, and the rules each explained something on their own fixture.
    assert!(reads.compared["EXIF"] > 350, "{reads}");
    // (The rules of another family belong to the run of its code.)
    // (And that of the entry for a damaged block to the run of the backend, which makes it.)
    let mut idle = shadow::idle_rules(RULES, &[&reads]);
    idle.retain(|name| name.starts_with("exif-") && *name != "exif-damaged-block");
    assert_eq!(idle, Vec::<&str>::new(), "{reads}");
    // What the rules allow is what the matrix says: the three kinds, nothing else.
    let allowed: Vec<&str> = reads.allowed.keys().copied().collect();
    assert_eq!(
        allowed,
        ["exif-embedded-structure", "exif-maker-note", "exif-not-decoded"],
        "{reads}"
    );
}

#[test]
fn the_rules_allow_only_what_they_name() {
    let Some(oracle) = oracle_or_report("the rules") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let cases = cases(dir.path());
    // A reader that changes a value, drops a tag or invents one is reported as a difference.
    type Change = fn(&mut Vec<TagOccurrence>);
    let tamper: Vec<(&str, Change, &str)> = vec![
        (
            "a changed value",
            |all| {
                if let Some(o) = all.iter_mut().find(|o| o.tag.name == "Make") {
                    o.value = MetadataValue::Scalar("another".to_string());
                }
            },
            "Make: a value differs",
        ),
        (
            "a tag that is left out",
            |all| all.retain(|o| o.tag.name != "ExposureTime"),
            "ExposureTime: an occurrence is missing",
        ),
        (
            "a changed maker note name is still the maker note rule's",
            |all| {
                for o in all.iter_mut().filter(|o| o.tag.name == "FNumber") {
                    o.tag.name = "MakerNoteFNumber".to_string();
                }
            },
            "FNumber: an occurrence is missing",
        ),
    ];
    for (what, change, expected) in tamper {
        let subject = ReadOnly {
            name: "a tampered reader",
            read: |reading: &Reading| {
                let mut all = native::read_exif(&reading.bytes);
                change(&mut all);
                Ok(Snapshot { occurrences: all })
            },
        };
        let reads = Shadow {
            oracle: &oracle,
            subject: &subject,
            subject_numbers_copies: false,
            scope: Scope::Only(&["EXIF"]),
            rules: RULES,
        }
        .reads(&cases);
        let differences: Vec<&String> = reads.differences.keys().collect();
        assert!(
            differences.iter().any(|d| d.contains(expected)),
            "{what}: {expected} is not in {differences:?}"
        );
    }
}

#[test]
fn the_names_of_the_reader_are_the_names_of_the_oracle() {
    let Some(oracle) = oracle_or_report("the names") else {
        return;
    };
    use fasttagger_core::commit::MetadataBackend;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.jpg");
    std::fs::write(&path, photo(&every_name(true))).unwrap();
    let oracle_read = oracle.read(&Reading::of(&path).unwrap()).unwrap();
    let names = |all: &[TagOccurrence]| -> BTreeSet<(String, String)> {
        all.iter()
            .filter(|o| o.family0 == "EXIF")
            .map(|o| (o.tag.group.clone(), o.tag.name.clone()))
            .collect()
    };
    let ours = names(&native::read_exif(&std::fs::read(&path).unwrap()));
    let theirs = names(&oracle_read.occurrences);
    // Tags that ExifTool consumes or does not list (the structures it decodes into other groups, the
    // maker note, derived pictures).
    let not_listed = |(_, name): &&(String, String)| {
        name.starts_with("MakerNote")
            || [
                "SubIFD",
                "ApplicationNotes",
                "IPTC-NAA",
                "PhotoshopSettings",
                "ICC_Profile",
                "PrintIM",
                "ThumbnailTIFF",
            ]
            .contains(&name.as_str())
    };
    // ThumbnailTIFF is a picture that the oracle makes of the strips of IFD0: no tag of the file.
    let derived = |(_, name): &&(String, String)| name == "ThumbnailTIFF";
    let missing: Vec<&(String, String)> = theirs
        .iter()
        .filter(|n| !ours.contains(*n))
        .filter(|n| !derived(n))
        .collect();
    let unexplained: Vec<&(String, String)> = ours
        .iter()
        .filter(|n| !theirs.contains(*n))
        .filter(|n| !not_listed(n))
        .collect();
    assert!(missing.is_empty(), "names that only the oracle has: {missing:?}");
    assert!(
        unexplained.is_empty(),
        "names that only the reader has: {unexplained:?}"
    );
    assert!(theirs.len() > 400, "{} names", theirs.len());
}
