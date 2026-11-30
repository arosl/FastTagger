//! The pictures of HEICs (SPEC.md §2, §10.8, §11.2, §14.1): through the decoder of
//! the system, the JPEG thumbnail of the EXIF block first and the thumbnail of the file before the picture, turned by
//! `irot` and `imir` alone, and an error that says why where nothing shows them.
//!
//! What the system has is the machine's: Linux has no decoder that FastTagger uses. On Windows,
//! `FASTTAGGER_TEST_HEIC_DECODERS` says which extensions the account has (`none`, `heif`, `both`): `tools/wintest.sh`
//! asks, and registers them for the runs after the first, so that each state is tested. Without it either state
//! passes, as long as the error names what is lacking. macOS: ImageIO, which every macOS has (run on
//! arm64).

mod common;

use common::heic::{self, Item, Layout, boxed};
use common::report;
use fasttagger_core::synth::{self, HEVC_QUARTERS, HEVC_QUARTERS_SMALL, HEVC_QUARTERS_THUMBNAIL, HeicSpec};
use fasttagger_core::system_decoders::{self, Lacking};
use fasttagger_core::thumbs::{self, FULL, Picture};
use std::path::{Path, PathBuf};

/// What the decoders of this machine do with the picture of a HEIC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decoders {
    Show,
    Lack(Lacking),
    /// Windows, without a word of which extensions it has.
    Either,
}

fn decoders() -> Decoders {
    if cfg!(target_os = "macos") {
        return Decoders::Show;
    }
    if !cfg!(windows) {
        return Decoders::Lack(Lacking::Decoder);
    }
    match std::env::var("FASTTAGGER_TEST_HEIC_DECODERS").as_deref() {
        Ok("none" | "hevc") => Decoders::Lack(Lacking::Heif),
        Ok("heif") => Decoders::Lack(Lacking::Hevc),
        Ok("both") => Decoders::Show,
        _ => Decoders::Either,
    }
}

fn file(folder: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The picture where the decoders of this machine show it. Where they cannot, the error must say what is lacking,
/// in the sentence and in the cell's line, and `None` comes back.
fn shown(path: &Path, edge: u32) -> Option<Picture> {
    let result = thumbs::picture(path, edge);
    let lacking = |why: &str| {
        Lacking::ALL
            .into_iter()
            .find(|lacking| why.contains(lacking.sentence()))
    };
    match (decoders(), result) {
        (Decoders::Show | Decoders::Either, Ok(picture)) => Some(picture),
        (Decoders::Lack(expected), Err(error)) => {
            let why = error.to_string();
            assert_eq!(lacking(&why), Some(expected), "{why}");
            assert_eq!(thumbs::cell_line(&why), expected.line());
            report(&format!(
                "HEIC PICTURE NOT_RUN: {}: {}",
                path.display(),
                expected.line()
            ));
            None
        }
        (Decoders::Either, Err(error)) => {
            let why = error.to_string();
            let what = lacking(&why).unwrap_or_else(|| panic!("an error that names no lacking decoder: {why}"));
            report(&format!("HEIC PICTURE NOT_RUN: {}: {}", path.display(), what.line()));
            None
        }
        (expected, got) => panic!("{expected:?}, but {got:?}"),
    }
}

/// The name of a colour, as the four quarters of the test pictures have them.
fn colour(rgb: &[u8]) -> &'static str {
    let [r, g, b] = [rgb[0], rgb[1], rgb[2]];
    match (r, g, b) {
        (200.., 200.., 200..) => "white",
        (200.., 180.., ..100) => "yellow",
        _ if r > g && r > b => "red",
        _ if g > r && g > b => "green",
        _ => "blue",
    }
}

/// The colours in the middle of the four quarters: top left, top right, bottom left, bottom right.
fn quarters(picture: &Picture) -> [&'static str; 4] {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let at = |x: usize, y: usize| colour(&picture.rgb[(y * w + x) * 3..]);
    [
        at(w / 4, h / 4),
        at(3 * w / 4, h / 4),
        at(w / 4, 3 * h / 4),
        at(3 * w / 4, 3 * h / 4),
    ]
}

const PICTURE: [&str; 4] = ["red", "green", "blue", "white"];

fn plain() -> Vec<u8> {
    Layout::new(1, vec![heic::decodable(1, &HEVC_QUARTERS)], vec![]).bytes()
}

/// The same picture, turned by these properties.
fn turned(turns: &[Vec<u8>], exif: Option<Item>) -> Vec<u8> {
    let mut picture = heic::decodable(1, &HEVC_QUARTERS);
    picture.properties.extend(turns.iter().cloned());
    let mut items = vec![picture];
    let mut references = vec![];
    if let Some(exif) = exif {
        references.push((b"cdsc", exif.id, vec![1]));
        items.push(exif);
    }
    Layout::new(1, items, references).bytes()
}

#[test]
fn the_decoder_of_the_system_shows_the_picture_whole_and_reduced() {
    let folder = tempfile::tempdir().unwrap();
    let path = file(folder.path(), "plain.heic", &plain());
    let Some(whole) = shown(&path, FULL) else { return };
    assert_eq!((whole.width, whole.height, whole.embedded), (128, 96, false));
    assert_eq!(quarters(&whole), PICTURE);
    let small = shown(&path, 32).unwrap();
    assert_eq!((small.width, small.height), (32, 24));
    assert_eq!(quarters(&small), PICTURE);
    // The colours are those of the decoder: a picture that does not say how its colours are coded is read with
    // other numbers by WIC than by libheif (red, coded as (230, 30, 30): (247, 49, 26) and (231, 30, 29)).
    #[cfg(windows)]
    {
        // The pixels are those that the decoder gives, read by another program through it.
        let theirs = by_windows(&path);
        assert_eq!((theirs.0, theirs.1), (whole.width, whole.height));
        assert!(theirs.2 == whole.rgb, "other pixels than the decoder's");
    }
}

/// WIC takes some 220 ms to say that it lacks the HEIF extension, for any file (measured): a decoder that is lacking is
/// not asked again for each picture of a folder. Other tests of this program may ask meanwhile, so the counts are
/// bounds.
#[test]
fn a_decoder_that_is_lacking_is_not_asked_for_every_picture() {
    let folder = tempfile::tempdir().unwrap();
    let path = file(folder.path(), "asked.heic", &plain());
    let before = system_decoders::times_asked();
    let shown = (0..10).filter(|_| thumbs::picture(&path, 32).is_ok()).count();
    let asked = system_decoders::times_asked() - before;
    match shown {
        10 => assert!(asked >= 10, "asked {asked} times for 10 pictures"),
        0 => assert!(asked < 10, "asked {asked} times though it lacks a decoder"),
        _ => panic!("{shown} of 10 shown"),
    }
}

#[test]
fn the_thumbnail_of_the_file_comes_before_its_picture() {
    let folder = tempfile::tempdir().unwrap();
    let items = vec![
        heic::decodable(1, &HEVC_QUARTERS),
        heic::decodable(2, &HEVC_QUARTERS_THUMBNAIL).hidden(),
    ];
    let bytes = Layout::new(1, items, vec![(b"thmb", 2, vec![1])]).bytes();
    let path = file(folder.path(), "thumbnail.heic", &bytes);
    let Some(small) = shown(&path, 48) else { return };
    assert_eq!((small.width, small.height, small.embedded), (48, 36, true));
    assert_eq!(quarters(&small), ["red", "green", "blue", "yellow"], "the thumbnail");
    // It is too small for a larger picture, and the whole picture never comes from it.
    for (edge, size) in [(96, (96, 72)), (FULL, (128, 96))] {
        let picture = shown(&path, edge).unwrap();
        assert_eq!(((picture.width, picture.height), picture.embedded), (size, false));
        assert_eq!(quarters(&picture), PICTURE, "the picture");
    }

    // A thumbnail that the decoder gives and cannot decode leaves the picture (WIC does so with this one, measured).
    let items = vec![
        heic::decodable(1, &HEVC_QUARTERS),
        heic::decodable(2, &HEVC_QUARTERS_SMALL).hidden(),
    ];
    let bytes = Layout::new(1, items, vec![(b"thmb", 2, vec![1])]).bytes();
    let path = file(folder.path(), "small-thumbnail.heic", &bytes);
    let shown = shown(&path, 24).unwrap();
    assert_eq!((shown.width, shown.height), (24, 18));
    let corner = if shown.embedded { "yellow" } else { "white" };
    assert_eq!(quarters(&shown), ["red", "green", "blue", corner]);
}

/// What ImageIO is given of the thumbnail: asked for the thumbnail of the file itself, it reduced the
/// picture and said nothing of it. A HEIC whose only picture is the thumbnail, with the thumbnail's own properties in
/// their order and its data, wherever the file keeps them. libheif 1.23.7 (pillow-heif 1.9.0) shows each of these files
/// 48 × 64 with the yellow quarter.
#[test]
fn the_thumbnail_of_the_file_is_a_heic_of_its_own_whose_picture_it_is() {
    let rotate = boxed(b"irot", &[1]);
    let thumbnail = || {
        let mut thumbnail = heic::decodable(2, &HEVC_QUARTERS_THUMBNAIL).hidden();
        thumbnail.properties.push(rotate.clone());
        thumbnail
    };
    let exif = heic::exif_of(3, &synth::exif_segment(6, None).unwrap());
    for (name, thumbnail) in [
        ("in the media data", thumbnail()),
        ("in idat", thumbnail().in_tables()),
        ("in pieces", thumbnail().in_pieces(3)),
    ] {
        let mut picture = heic::decodable(1, &HEVC_QUARTERS);
        picture.properties.push(rotate.clone());
        let items = vec![picture, thumbnail, exif.clone()];
        let references = vec![(b"thmb", 2, vec![1]), (b"cdsc", 3, vec![1])];
        let bytes = Layout::new(1, items, references).bytes();
        let facts = fasttagger_core::heic::picture(&bytes).unwrap();
        let [found] = facts.thumbnails.as_slice() else {
            panic!("{name}: {:?}", facts.thumbnails)
        };
        assert_eq!((found.item, found.size), (2, (64, 48)), "{name}");

        let alone = fasttagger_core::heic::thumbnail_alone(&bytes, 2).unwrap();
        let shown = fasttagger_core::heic::picture(&alone).unwrap();
        assert_eq!(shown.size, (64, 48), "{name}");
        assert_eq!(shown.turns, [fasttagger_core::heic::Turn::Anticlockwise(1)], "{name}");
        assert!(shown.thumbnails.is_empty() && shown.exif.is_none(), "{name}");
        let structure = fasttagger_core::heic::inspect(&alone);
        assert!(structure.problems.is_empty(), "{name}: {:?}", structure.problems);
        let apart = heic::taken_apart(&alone);
        assert_eq!(apart.primary, 1, "{name}");
        assert_eq!(apart.items.keys().collect::<Vec<_>>(), [&1], "{name}");
        assert_eq!(apart.items[&1].kind, *b"hvc1", "{name}");
        assert_eq!(apart.items[&1].data, HEVC_QUARTERS_THUMBNAIL.data, "{name}");
        assert_eq!(&alone[4..8], b"ftyp");
        assert_eq!(
            alone[..alone[3] as usize],
            bytes[..bytes[3] as usize],
            "{name}: the file's ftyp"
        );

        // Of the EXIF block, and of an item that is not there, there is none.
        assert_eq!(fasttagger_core::heic::thumbnail_alone(&bytes, 3), None, "{name}");
        assert_eq!(fasttagger_core::heic::thumbnail_alone(&bytes, 9), None, "{name}");
    }
}

#[test]
fn a_heic_is_turned_by_irot_and_imir_and_never_by_its_exif_orientation() {
    let folder = tempfile::tempdir().unwrap();
    // The EXIF orientation says clockwise, `irot` anticlockwise: the decoder turns it by `irot`.
    let exif = heic::exif_of(2, &synth::exif_segment(6, None).unwrap());
    let rotate = boxed(b"irot", &[1]);
    let (top_bottom, left_right) = (boxed(b"imir", &[0]), boxed(b"imir", &[1]));
    // As libheif 1.23.7 shows them (pillow-heif 1.9.0): in the order of the properties, as ISO/IEC
    // 23008-12 has it. WIC turns before it mirrors, whatever the order (measured on Windows).
    let mirrored_then_turned = match cfg!(windows) {
        true => ["red", "blue", "green", "white"],
        false => ["white", "green", "blue", "red"],
    };
    let cases = [
        (
            "anticlockwise",
            vec![rotate.clone()],
            (96, 128),
            ["green", "white", "red", "blue"],
        ),
        (
            "top-bottom",
            vec![top_bottom.clone()],
            (128, 96),
            ["blue", "white", "red", "green"],
        ),
        (
            "left-right",
            vec![left_right],
            (128, 96),
            ["green", "red", "white", "blue"],
        ),
        (
            "turned-then-mirrored",
            vec![rotate.clone(), top_bottom.clone()],
            (96, 128),
            ["red", "blue", "green", "white"],
        ),
        (
            "mirrored-then-turned",
            vec![top_bottom, rotate],
            (96, 128),
            mirrored_then_turned,
        ),
    ];
    for (name, turns, size, expected) in cases {
        let path = file(
            folder.path(),
            &format!("{name}.heic"),
            &turned(&turns, Some(exif.clone())),
        );
        let Some(picture) = shown(&path, FULL) else { continue };
        assert_eq!(
            ((picture.width, picture.height), quarters(&picture)),
            (size, expected),
            "{name}"
        );
        let small = shown(&path, 32).unwrap();
        assert_eq!(quarters(&small), expected, "{name}, reduced");
    }
}

/// A picture turned a quarter anticlockwise, by the test's own reckoning.
fn anticlockwise(picture: &Picture) -> Vec<u8> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let mut turned = Vec::with_capacity(picture.rgb.len());
    // The new picture is h wide and w high; its pixel (x, y) is the old one at (w - 1 - y, x).
    for y in 0..w {
        for x in 0..h {
            let at = (x * w + (w - 1 - y)) * 3;
            turned.extend_from_slice(&picture.rgb[at..at + 3]);
        }
    }
    turned
}

#[test]
fn the_jpeg_thumbnail_of_the_exif_block_needs_no_decoder_and_is_turned_as_the_picture_is() {
    let folder = tempfile::tempdir().unwrap();
    let spec = synth::JpegSpec {
        width: 160,
        height: 120,
        seed: 5,
        ..synth::JpegSpec::default()
    };
    let jpeg = synth::jpeg(&spec).unwrap();
    let alone = thumbs::picture(&file(folder.path(), "alone.jpg", &jpeg), FULL).unwrap();
    // The EXIF orientation (6, clockwise) is not applied; `irot` (anticlockwise) is.
    let exif = synth::exif_segment(6, Some(&jpeg)).unwrap();
    let mut picture = heic::coded(1, 3);
    picture.properties = vec![heic::extent(1600, 1200), boxed(b"irot", &[1])];
    let bytes = Layout::new(1, vec![picture, heic::exif_of(2, &exif)], vec![(b"cdsc", 2, vec![1])]).bytes();
    let path = file(folder.path(), "exif.heic", &bytes);
    let shown = thumbs::picture(&path, 160).unwrap();
    assert_eq!((shown.width, shown.height, shown.embedded), (120, 160, true));
    assert!(
        shown.rgb == anticlockwise(&alone),
        "turned a quarter anticlockwise, and only that"
    );
    let reduced = thumbs::picture(&path, 80).unwrap();
    assert_eq!((reduced.width, reduced.height, reduced.embedded), (60, 80, true));
    // Larger than the thumbnail: the picture, which nothing decodes (it is no HEVC).
    assert!(thumbs::picture(&path, 161).is_err());

    // A thumbnail of another shape belongs to an earlier version of the picture.
    let mut picture = heic::coded(1, 3);
    picture.properties = vec![heic::extent(1600, 1600)];
    let bytes = Layout::new(1, vec![picture, heic::exif_of(2, &exif)], vec![(b"cdsc", 2, vec![1])]).bytes();
    let other = file(folder.path(), "other-shape.heic", &bytes);
    assert!(thumbs::picture(&other, 120).is_err());

    // The generated HEIC of the window's tests shows it in the same way.
    let spec = HeicSpec {
        size: (160, 120),
        exif: Some(&exif),
        ..HeicSpec::default()
    };
    let path = file(folder.path(), "synth.heic", &synth::heic_of(&spec));
    let shown = thumbs::picture(&path, 160).unwrap();
    assert_eq!((shown.width, shown.height, shown.embedded), (160, 120, true));
}

/// A HEIC that FastTagger turned and wrote is shown turned: by the decoder of the system, its
/// picture and its thumbnail, and without one by the JPEG thumbnail of its EXIF block.
#[test]
fn a_heic_that_fasttagger_turned_is_shown_turned() {
    if !common::writes_here("HEIC PICTURES") {
        return;
    }
    use fasttagger_core::plan::Turn;
    let turn_and_write = |lab: &common::Lab, path: &Path, turn: Turn| {
        let report = lab.engine.rotate(&[path.to_path_buf()], turn).unwrap();
        assert_eq!(report.staged.len(), 1, "{:?}", report.not_staged);
        let written = lab.write();
        assert!(
            matches!(
                written.files[0].1,
                fasttagger_core::commit::FileOutcome::Committed { .. }
            ),
            "{:?}",
            written.files
        );
    };
    let lab = common::Lab::new();
    // The picture and its thumbnail, decoded by the system.
    let items = vec![
        heic::decodable(1, &HEVC_QUARTERS),
        heic::decodable(2, &HEVC_QUARTERS_THUMBNAIL).hidden(),
    ];
    let path = file(
        &lab.photos(),
        "decoded.heic",
        &Layout::new(1, items, vec![(b"thmb", 2, vec![1])]).bytes(),
    );
    turn_and_write(&lab, &path, Turn::Right);
    // Clockwise: what was on the left is on top.
    if let Some(picture) = shown(&path, FULL) {
        assert_eq!((picture.width, picture.height), (96, 128));
        assert_eq!(quarters(&picture), ["blue", "red", "white", "green"]);
    }
    // The 64 × 48 thumbnail at an edge of 48 (unturned it is 48 × 36 there), with its yellow quarter.
    if let Some(thumbnail) = shown(&path, 48) {
        assert_eq!((thumbnail.width, thumbnail.height, thumbnail.embedded), (36, 48, true));
        assert_eq!(
            quarters(&thumbnail),
            ["blue", "red", "yellow", "green"],
            "the thumbnail"
        );
    }
    // The JPEG thumbnail of the EXIF block, which needs no decoder: turned as the picture is, anticlockwise.
    let spec = synth::JpegSpec {
        width: 160,
        height: 120,
        seed: 5,
        ..synth::JpegSpec::default()
    };
    let jpeg = synth::jpeg(&spec).unwrap();
    let alone = thumbs::picture(&file(&lab.photos(), "alone.jpg", &jpeg), FULL).unwrap();
    let exif = synth::exif_segment(6, Some(&jpeg)).unwrap();
    let mut picture = heic::coded(1, 3);
    picture.properties = vec![heic::extent(1600, 1200)];
    let bytes = Layout::new(1, vec![picture, heic::exif_of(2, &exif)], vec![(b"cdsc", 2, vec![1])]).bytes();
    let path = file(&lab.photos(), "exif.heic", &bytes);
    let before = thumbs::picture(&path, 160).unwrap();
    assert_eq!((before.width, before.height), (160, 120));
    turn_and_write(&lab, &path, Turn::Left);
    let shown = thumbs::picture(&path, 160).unwrap();
    assert_eq!((shown.width, shown.height, shown.embedded), (120, 160, true));
    assert!(shown.rgb == anticlockwise(&alone), "turned a quarter anticlockwise");
}

/// A HEIC with a tone-mapped picture and a stereo pair, turned right by FastTagger. WIC shows neither a
/// tone-mapped picture nor the right picture of a pair (measured): it shows the picture of the file, turned.
#[test]
fn a_tone_mapped_heic_and_a_stereo_pair_that_fasttagger_turned_are_shown_turned() {
    if !common::writes_here("HEIC PICTURES") {
        return;
    }
    use fasttagger_core::plan::Turn;
    let lab = common::Lab::new();
    // The picture (1), its gain map (2), the tone-mapped picture of the two (3), the alternatives of each other.
    let mut map = heic::decodable(2, &HEVC_QUARTERS_THUMBNAIL).hidden();
    let role = heic::versioned(b"auxC", 0, 0, b"urn:com:samsung:photo:2024:aux:hdrgainmap\0");
    map.properties.push(role);
    let toned = heic::with_turns(heic::tone_map(3, (128, 96)), &[(b"irot", 0)]);
    let items = vec![heic::decodable(1, &HEVC_QUARTERS), map, toned];
    let references = vec![(b"auxl", 2, vec![1]), (b"dimg", 3, vec![1, 2])];
    let mut toned = Layout::new(1, items, references);
    toned.extra.push(heic::group(4, &[3, 1]));
    // The left picture (1) and the right one (2) of a stereo pair.
    let items = vec![
        heic::decodable(1, &HEVC_QUARTERS),
        heic::decodable(2, &HEVC_QUARTERS_THUMBNAIL),
    ];
    let mut pair = Layout::new(1, items, vec![]);
    pair.extra.push(heic::groups(&[(b"ster", 3, &[1, 2])]));
    for (name, layout) in [("toned.heic", toned), ("pair.heic", pair)] {
        let path = file(&lab.photos(), name, &layout.bytes());
        let report = lab.engine.rotate(std::slice::from_ref(&path), Turn::Right).unwrap();
        assert_eq!(report.staged.len(), 1, "{name}: {:?}", report.not_staged);
        let written = lab.write();
        assert!(
            matches!(
                written.files[0].1,
                fasttagger_core::commit::FileOutcome::Committed { .. }
            ),
            "{name}: {:?}",
            written.files
        );
        // Clockwise: what was on the left is on top.
        if let Some(picture) = shown(&path, FULL) {
            assert_eq!((picture.width, picture.height), (96, 128), "{name}");
            assert_eq!(quarters(&picture), ["blue", "red", "white", "green"], "{name}");
        }
    }
}

#[test]
fn a_damaged_or_too_large_heic_is_an_error_that_says_why() {
    let folder = tempfile::tempdir().unwrap();
    let error = |name: &str, bytes: &[u8], edge: u32| {
        let why = thumbs::picture(&file(folder.path(), name, bytes), edge)
            .unwrap_err()
            .to_string();
        assert_eq!(thumbs::cell_line(&why), thumbs::NOT_SHOWN, "{why}");
        why
    };
    // FastTagger's own bounds come first: no decoder of the system sees these.
    let spec = HeicSpec {
        coded: Some(&HEVC_QUARTERS),
        size: (30_000, 30_000),
        ..HeicSpec::default()
    };
    let why = error("large.heic", &synth::heic_of(&spec), 160);
    assert!(why.contains("30000 × 30000 pixels are too many"), "{why}");
    let mut without_size = heic::decodable(1, &HEVC_QUARTERS);
    without_size.properties.truncate(1);
    let why = error("no-size.heic", &Layout::new(1, vec![without_size], vec![]).bytes(), 160);
    assert!(why.contains("the size of its picture is not said"), "{why}");
    let why = error("no-angle.heic", &turned(&[boxed(b"irot", &[])], None), 160);
    assert!(why.contains("a turn of its picture cannot be read"), "{why}");
    let whole = plain();
    for cut in [40, whole.len() / 2, whole.len() - 1] {
        let why = error("cut.heic", &whole[..cut], 160);
        assert!(why.contains("the photo cannot be shown"), "{why}");
    }
    // A file larger than FastTagger reads to show it; its length is all that is looked at.
    let path = file(folder.path(), "long.heic", &whole);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(129 * 1024 * 1024)
        .unwrap();
    let why = thumbs::picture(&path, 160).unwrap_err().to_string();
    assert!(why.contains("more than 128 MB"), "{why}");

    // A picture that the decoder of the system cannot decode.
    let mut damaged = heic::decodable(1, &HEVC_QUARTERS);
    damaged.properties[0] = boxed(b"hvcC", &[0x01; 23]);
    let path = file(
        folder.path(),
        "damaged.heic",
        &Layout::new(1, vec![damaged], vec![]).bytes(),
    );
    let result = thumbs::picture(&path, FULL);
    match decoders() {
        Decoders::Show => {
            let why = result.unwrap_err().to_string();
            assert_eq!(thumbs::cell_line(&why), thumbs::NOT_SHOWN, "{why}");
        }
        _ => assert!(result.is_err()),
    }
}

/// The picture as another program reads it through the decoders of Windows: WPF's, in Windows PowerShell.
#[cfg(windows)]
fn by_windows(path: &Path) -> (u32, u32, Vec<u8>) {
    let script = format!(
        "Add-Type -AssemblyName PresentationCore; \
         $s = [IO.File]::OpenRead('{}'); \
         $d = [Windows.Media.Imaging.BitmapDecoder]::Create($s, \
              [Windows.Media.Imaging.BitmapCreateOptions]::IgnoreColorProfile, \
              [Windows.Media.Imaging.BitmapCacheOption]::OnLoad); \
         $f = New-Object Windows.Media.Imaging.FormatConvertedBitmap($d.Frames[0], \
              [Windows.Media.PixelFormats]::Rgb24, $null, 0); \
         $b = New-Object byte[] ($f.PixelWidth * $f.PixelHeight * 3); \
         $f.CopyPixels($b, $f.PixelWidth * 3, 0); \
         '{{0}} {{1}} {{2}}' -f $f.PixelWidth, $f.PixelHeight, [BitConverter]::ToString($b)",
        path.display().to_string().replace('\'', "''")
    );
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let mut words = text.split_whitespace();
    let mut number = || words.next().and_then(|word| word.parse::<u32>().ok());
    let (width, height) = (number(), number());
    let bytes = text.split_whitespace().nth(2).unwrap_or_default();
    let pixels: Vec<u8> = bytes
        .split('-')
        .filter_map(|byte| u8::from_str_radix(byte, 16).ok())
        .collect();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(width.is_some() && height.is_some(), "PowerShell said: {text} {stderr}");
    (width.unwrap_or(0), height.unwrap_or(0), pixels)
}
