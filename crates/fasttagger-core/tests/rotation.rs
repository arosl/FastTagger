//! Rotate left and Rotate right (FPT's file operations, SPEC.md §3.2: lossless, by the orientation in
//! the metadata): the EXIF orientation of a JPEG or a PNG becomes the next one of the turn, staged and
//! written as an edit of a field is, through the transaction (SPEC.md §9, §10). The picture data is
//! never encoded again. A HEIC is turned by the rotation of its picture (`irot`), with its thumbnails
//! and auxiliary pictures, as readers of a HEIC go by that and not by its EXIF orientation.
//!
//! The photos are generated. What the oracle reads of a written photo is compared with the native reading.

mod common;

use common::oracle::{ExifToolBackend, Lane, Priority};
use common::{Lab, oracle_for};
use fasttagger_core::commit::{FileOutcome, MetadataBackend, Reading, Step};
use fasttagger_core::engine::Fault;
use fasttagger_core::jpeg::{self, SegmentClass};
use fasttagger_core::model::{MetadataValue, RefusalCode, Snapshot, TagId};
use fasttagger_core::plan::{self, PlanState, Turn};
use fasttagger_core::synth::{self, JpegSpec};
use fasttagger_core::{Error, native};
use std::path::{Path, PathBuf};

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("the photo is read")
}

/// The EXIF orientation of IFD0 in this reading, as a number.
fn orientation_in(snapshot: &Snapshot) -> Option<String> {
    let tag = TagId::new("IFD0", "Orientation");
    let found: Vec<&MetadataValue> = snapshot.all(&tag).map(|o| &o.value).collect();
    match found.as_slice() {
        [] => None,
        [MetadataValue::Scalar(value)] => Some(value.clone()),
        other => panic!("the orientation is there more than once, or is no number: {other:?}"),
    }
}

/// The EXIF orientation of the photo, as the native backend reads it.
fn orientation(photo: &Path) -> Option<String> {
    orientation_in(&native::read(&read(photo)).expect("the photo is read"))
}

/// A little-endian EXIF segment whose IFD0 holds a few tags and leads to an EXIF directory, and has the
/// orientation only where it is given. Its values lie behind the directories, as a camera writes them.
fn camera_exif(orientation: Option<u16>) -> Vec<u8> {
    let mut entries: Vec<(u16, u16, u32, [u8; 4])> = vec![
        (0x010f, 2, 6, [0; 4]),       // Make, "Maker", behind the directories
        (0x011a, 5, 1, [0; 4]),       // XResolution, behind them
        (0x0128, 3, 1, [2, 0, 0, 0]), // ResolutionUnit, inches
        (0x8769, 4, 1, [0; 4]),       // the EXIF directory
    ];
    if let Some(orientation) = orientation {
        let [low, high] = orientation.to_le_bytes();
        entries.insert(1, (0x0112, 3, 1, [low, high, 0, 0]));
    }
    let ifd0_end = 8 + 2 + entries.len() * 12 + 4;
    let exif_at = ifd0_end;
    let exif_end = exif_at + 2 + 12 + 4;
    let (make_at, resolution_at) = (exif_end, exif_end + 6);
    for entry in &mut entries {
        let at: Option<usize> = match entry.0 {
            0x010f => Some(make_at),
            0x011a => Some(resolution_at),
            0x8769 => Some(exif_at),
            _ => None,
        };
        if let Some(at) = at {
            entry.3 = u32::try_from(at).unwrap().to_le_bytes();
        }
    }
    let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
    tiff.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_le_bytes());
    for (tag, kind, count, value) in &entries {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&count.to_le_bytes());
        tiff.extend_from_slice(value);
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    // The EXIF directory: DateTimeOriginal would need a value too; ExifVersion fits its entry.
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&[0x00, 0x90, 7, 0, 4, 0, 0, 0]);
    tiff.extend_from_slice(b"0232");
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(b"Maker\0");
    tiff.extend_from_slice(&72u32.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let length = u16::try_from(payload.len() + 2).unwrap();
    [&[0xff, 0xe1][..], &length.to_be_bytes(), &payload].concat()
}

/// A JPEG of its own format whatever the program is, with these segments.
fn jpeg(segments: Vec<Vec<u8>>) -> Vec<u8> {
    let spec = JpegSpec {
        width: 96,
        height: 64,
        segments,
        ..JpegSpec::default()
    };
    synth::jpeg(&spec).expect("a synthetic JPEG")
}

fn put(lab: &Lab, name: &str, bytes: &[u8]) -> PathBuf {
    let path = lab.photos().join(name);
    std::fs::write(&path, bytes).expect("the photo is written");
    path
}

fn rotate(lab: &Lab, photo: &Path, turn: Turn) {
    let report = lab
        .engine
        .rotate(&[photo.to_path_buf()], turn)
        .expect("staging persists");
    assert_eq!(report.staged.len(), 1, "one turn is staged: {:?}", report.not_staged);
}

fn write_one(lab: &Lab) -> FileOutcome {
    let mut report = lab.write();
    assert_eq!(report.files.len(), 1, "{:?}", report.files);
    report.files.remove(0).1
}

fn is_committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

/// The bytes of the photo from its first scan on: the picture, as it is coded.
fn picture_data(bytes: &[u8]) -> Vec<u8> {
    let structure = jpeg::inspect(bytes);
    let scan = structure.segments.iter().find(|s| s.marker == 0xda).expect("a scan");
    bytes[scan.offset as usize..].to_vec()
}

/// The segments that decode the picture, as they are.
fn decoding_segments(bytes: &[u8]) -> Vec<Vec<u8>> {
    let structure = jpeg::inspect(bytes);
    let decoding = structure
        .segments
        .iter()
        .filter(|s| matches!(s.marker, 0xc0..=0xcf | 0xdb | 0xdd));
    decoding
        .map(|s| bytes[s.offset as usize..(s.offset + s.length) as usize].to_vec())
        .collect()
}

/// The oracle's reading of the photo, where there is the oracle: its orientation.
fn the_oracle_reads(photo: &Path, expected: &str, what: &str) {
    let Some(oracle) = oracle_for(what) else { return };
    let reading = Reading::of(photo).expect("the photo is read");
    let snapshot = oracle.read(&reading).expect("the oracle reads the photo");
    assert_eq!(orientation_in(&snapshot).as_deref(), Some(expected), "{what}");
}

/// Everything that the oracle reads of a photo, but its file system facts and its orientation.
fn the_oracle_reads_the_rest_alike(before: &Path, after: &Path, what: &str) {
    let Some(oracle) = oracle_for(what) else { return };
    let tags = |photo: &Path| -> Vec<(String, String, String, MetadataValue)> {
        let reading = Reading::of(photo).expect("the photo is read");
        let snapshot = oracle.read(&reading).expect("the oracle reads the photo");
        let kept = snapshot.occurrences.into_iter().filter(|o| {
            !matches!(o.family0.as_str(), "File" | "ExifTool" | "Composite") && o.tag.name != "Orientation"
        });
        kept.map(|o| (o.family0, o.tag.group, o.tag.name, o.value)).collect()
    };
    assert_eq!(tags(before), tags(after), "{what}");
}

#[test]
fn each_of_the_eight_orientations_is_turned_left_and_right() {
    if !common::writes_here("ROTATION") {
        return;
    }
    // TIFF 6.0: clockwise, 1 6 3 8 and the mirrored 2 7 4 5.
    let right = [(1, 6), (2, 7), (3, 8), (4, 5), (5, 2), (6, 3), (7, 4), (8, 1)];
    for (from, to) in right {
        for (turn, expected) in [
            (Turn::Right, to),
            (Turn::Left, right.iter().find(|(_, t)| *t == from).unwrap().0),
        ] {
            let lab = Lab::new();
            let photo = put(&lab, "a.jpg", &jpeg(vec![synth::exif_segment(from, None).unwrap()]));
            let original = read(&photo);
            rotate(&lab, &photo, turn);
            let outcome = write_one(&lab);
            assert!(is_committed(&outcome), "{from} {turn:?}: {outcome:?}");
            let written = read(&photo);
            assert_eq!(orientation(&photo), Some(expected.to_string()), "{from} {turn:?}");
            // In place: the same length, and two bytes differ.
            assert_eq!(written.len(), original.len(), "{from} {turn:?}");
            let differ = original.iter().zip(&written).filter(|(a, b)| a != b).count();
            assert_eq!(differ, 1, "{from} {turn:?}: only the low byte of the value");
            the_oracle_reads(&photo, &expected.to_string(), "the turned orientation");
            // Restore puts the photo back byte for byte.
            let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
            assert_eq!(restored.restored(), 1, "{:?}", restored.files);
            assert_eq!(read(&photo), original, "{from} {turn:?}");
        }
    }
}

#[test]
fn four_turns_give_the_orientation_back_and_write_nothing() {
    for start in 1..=8u16 {
        for turn in [Turn::Right, Turn::Left] {
            let lab = Lab::new();
            let photo = put(&lab, "a.jpg", &jpeg(vec![synth::exif_segment(start, None).unwrap()]));
            for _ in 0..4 {
                rotate(&lab, &photo, turn);
            }
            let review = lab.engine.review().expect("the review");
            let states: Vec<&PlanState> = review.plans.iter().map(|plan| &plan.state).collect();
            assert_eq!(states, [&PlanState::NoOp], "{start} {turn:?}");
        }
    }
    // Nor for a photo without an orientation, which is shown as one with the first.
    let lab = Lab::new();
    let photo = put(&lab, "a.jpg", &jpeg(vec![]));
    for _ in 0..4 {
        rotate(&lab, &photo, Turn::Right);
    }
    let review = lab.engine.review().expect("the review");
    assert_eq!(review.plans.len(), 1);
    assert_eq!(review.plans[0].state, PlanState::NoOp);
}

#[test]
fn turns_are_staged_on_what_the_photo_shows_with_the_turns_before() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    let photo = put(&lab, "a.jpg", &jpeg(vec![synth::exif_segment(1, None).unwrap()]));
    rotate(&lab, &photo, Turn::Right);
    rotate(&lab, &photo, Turn::Right);
    rotate(&lab, &photo, Turn::Left);
    rotate(&lab, &photo, Turn::Right);
    assert_eq!(lab.engine.pending().unwrap().len(), 4);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(orientation(&photo).as_deref(), Some("3"));
}

#[test]
fn a_photo_without_exif_gets_a_block_with_the_orientation_alone() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    let original = jpeg(vec![common::xmp(&["kept"]), common::iptc(&["kept"])]);
    let photo = put(&lab, "a.jpg", &original);
    let copy = put(&lab, "copy.jpg", &original);
    rotate(&lab, &photo, Turn::Left);
    // The review says so before the write.
    let review = lab.engine.review().expect("the review");
    let said = &review.plans[0].footprint.side_effects;
    assert!(
        said.iter()
            .any(|s| s == "An EXIF block is created, with the orientation alone."),
        "{said:?}"
    );
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(orientation(&photo).as_deref(), Some("8"));
    let written = read(&photo);
    // The new segment is the one difference: without it the photo is what it was.
    let structure = jpeg::inspect(&written);
    let exif: Vec<_> = structure
        .segments
        .iter()
        .filter(|s| s.class == SegmentClass::Exif)
        .collect();
    assert_eq!(exif.len(), 1);
    let (at, length) = (exif[0].offset as usize, exif[0].length as usize);
    assert_eq!([&written[..at], &written[at + length..]].concat(), original);
    // Behind the JFIF segment, where ExifTool puts it.
    let place = structure
        .segments
        .iter()
        .position(|s| s.class == SegmentClass::Exif)
        .unwrap();
    assert_eq!(structure.segments[place - 1].class, SegmentClass::Jfif);
    assert_eq!(picture_data(&written), picture_data(&original));
    the_oracle_reads(&photo, "8", "the orientation of a new EXIF block");
    the_oracle_reads_the_rest_alike(&copy, &photo, "what a new EXIF block leaves");
    let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
    assert_eq!(restored.restored(), 1);
    assert_eq!(read(&photo), original);
}

#[test]
fn an_exif_block_without_an_orientation_gets_it_in_a_copy_of_its_first_directory() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    let original = jpeg(vec![camera_exif(None), common::xmp(&["kept"])]);
    let photo = put(&lab, "a.jpg", &original);
    let copy = put(&lab, "copy.jpg", &original);
    rotate(&lab, &photo, Turn::Right);
    let outcome = write_one(&lab);
    assert!(is_committed(&outcome), "{outcome:?}");
    assert_eq!(orientation(&photo).as_deref(), Some("6"));
    let written = read(&photo);
    assert_eq!(picture_data(&written), picture_data(&original));
    assert_eq!(decoding_segments(&written), decoding_segments(&original));
    // Every other tag is read as it was, by both readers.
    let others = |photo: &Path| {
        let snapshot = native::read(&read(photo)).unwrap();
        let kept = snapshot.occurrences.into_iter().filter(|o| o.tag.name != "Orientation");
        kept.map(|o| (o.tag, o.value)).collect::<Vec<_>>()
    };
    assert_eq!(others(&copy), others(&photo));
    the_oracle_reads(&photo, "6", "the orientation in a copy of the first directory");
    the_oracle_reads_the_rest_alike(&copy, &photo, "what a copy of the first directory leaves");
    // A second turn changes it in place.
    let once = read(&photo);
    rotate(&lab, &photo, Turn::Right);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(orientation(&photo).as_deref(), Some("3"));
    assert_eq!(read(&photo).len(), once.len());
    // And the camera's own orientation in place.
    let with = put(&lab, "b.jpg", &jpeg(vec![camera_exif(Some(1))]));
    let before = read(&with);
    rotate(&lab, &with, Turn::Left);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(orientation(&with).as_deref(), Some("8"));
    assert_eq!(read(&with).len(), before.len());
    the_oracle_reads(&with, "8", "the camera's orientation turned in place");
}

#[test]
fn a_png_is_turned_in_its_exif_chunk() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    // With a block, and without one.
    let with = common::png::photo(vec![common::png::chunk(
        b"eXIf",
        &synth::exif_segment(6, None).unwrap()[10..],
    )]);
    let without = common::png::photo(vec![]);
    for (name, original, expected) in [("with.png", with, "1"), ("without.png", without, "8")] {
        let photo = put(&lab, name, &original);
        rotate(&lab, &photo, Turn::Left);
        let outcome = write_one(&lab);
        assert!(is_committed(&outcome), "{name}: {outcome:?}");
        assert_eq!(orientation(&photo).as_deref(), Some(expected), "{name}");
        the_oracle_reads(&photo, expected, "the orientation of a PNG");
        // The image data is as it was.
        let idat = |bytes: &[u8]| -> Vec<u8> {
            let at = bytes.windows(4).position(|w| w == b"IDAT").unwrap() - 4;
            bytes[at..].to_vec()
        };
        assert_eq!(idat(&read(&photo)), idat(&original), "{name}");
        let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
        assert_eq!(restored.restored(), 1, "{name}");
        assert_eq!(read(&photo), original, "{name}");
    }
}

// ---------------------------------------------------------------------------------------------
// HEIC: turned by the rotation of its picture, of its thumbnails and of its auxiliary pictures

use common::heic::{Turned, after, shown};

/// Every item's turns, by the tests' own reader.
fn turns_of(bytes: &[u8]) -> std::collections::BTreeMap<u32, Vec<Turned>> {
    common::heic::turns(bytes).0
}

/// A picture with these turns, a thumbnail with its own, and an EXIF block whose orientation says 6, which a HEIC
/// does not go by.
fn heic_with(picture: &[(&[u8; 4], u8)], thumbnail: &[(&[u8; 4], u8)]) -> Vec<u8> {
    use common::heic::{Layout, coded, exif_of, with_turns};
    let items = vec![
        with_turns(coded(1, 1), picture),
        with_turns(coded(2, 7), thumbnail).hidden(),
        exif_of(3, &synth::exif_segment(6, None).unwrap()).hidden(),
    ];
    let references = vec![(b"thmb", 2, vec![1]), (b"cdsc", 3, vec![1])];
    let mut layout = Layout::new(1, items, references);
    layout.essential = true;
    layout.bytes()
}

/// The data of every item: the picture as it is coded, and all else.
fn item_data(bytes: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let apart = common::heic::taken_apart(bytes);
    apart.items.into_iter().map(|(id, item)| (id, item.data)).collect()
}

/// The field Orientation of a HEIC, as FastTagger reads it.
fn shown_by_fasttagger(bytes: &[u8]) -> String {
    let snapshot = native::read(bytes).expect("the photo is read");
    let profile = plan::reading_profile(bytes, &snapshot);
    plan::display(&plan::read_field(plan::orientation_field(), &snapshot, &profile))
}

/// The oracle's reading of the turns of each item (`-G3`: `Main` for the picture, `Doc1` for the thumbnail), as
/// `Rotation` and `Mirroring` with `-n`. ExifTool shows a property that two items share once, as the first one's.
fn oracle_turns(oracle: &ExifToolBackend, photo: &Path) -> Vec<String> {
    let args = [
        "-args",
        "-G3",
        "-a",
        "-n",
        "-Rotation",
        "-Mirroring",
        photo.to_str().unwrap(),
    ]
    .map(str::to_string);
    let answer = oracle
        .supervisor()
        .run(Lane::Read, Priority::Verification, args.to_vec())
        .unwrap();
    let text = String::from_utf8(answer.stdout).unwrap();
    text.lines().map(str::to_string).collect()
}

#[test]
fn each_state_of_a_heic_is_turned_left_and_right_by_its_rotation() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let oracle = oracle_for("the turns of a HEIC");
    let rotations = [None, Some(0), Some(1), Some(2), Some(3)];
    let mirrors = [None, Some(0), Some(1)];
    let mut written = 0;
    for rotation in rotations {
        for mirror in mirrors {
            let mut picture: Vec<(&[u8; 4], u8)> = Vec::new();
            picture.extend(rotation.map(|angle| (b"irot", angle)));
            picture.extend(mirror.map(|axis| (b"imir", axis)));
            let original = heic_with(&picture, &[]);
            let before = turns_of(&original);
            let from = shown(&before[&1]);
            assert_eq!(
                shown_by_fasttagger(&original),
                if picture.is_empty() {
                    String::new()
                } else {
                    from.to_string()
                }
            );
            for turn in [Turn::Right, Turn::Left] {
                let what = format!("{rotation:?} {mirror:?} {turn:?}");
                let lab = Lab::new();
                let photo = put(&lab, "a.heic", &original);
                rotate(&lab, &photo, turn);
                let outcome = write_one(&lab);
                assert!(is_committed(&outcome), "{what}: {outcome:?}");
                written += 1;
                let bytes = read(&photo);
                let now = turns_of(&bytes);
                let to = after(from, turn);
                assert_eq!(shown(&now[&1]), to, "{what}: the picture");
                assert_eq!(shown_by_fasttagger(&bytes), to.to_string(), "{what}");
                // The mirror stays, and the rotation is in front of it, essential.
                let kinds = |turns: &[([u8; 4], u8, bool)]| -> Vec<[u8; 4]> { turns.iter().map(|t| t.0).collect() };
                let mirrored = |turns: &[([u8; 4], u8, bool)]| turns.iter().find(|t| t.0 == *b"imir").map(|t| t.1);
                assert_eq!(mirrored(&now[&1]), mirror, "{what}");
                assert_eq!(kinds(&now[&1]).first(), Some(b"irot"), "{what}");
                assert!(now[&1].iter().all(|t| t.2), "{what}: essential");
                // The thumbnail is turned by the same quarter: it was shown as stored.
                assert_eq!(shown(&now[&2]), after(1, turn), "{what}: the thumbnail");
                // In place where the picture had a rotation of its own.
                if rotation.is_some() {
                    assert_eq!(
                        bytes.len(),
                        original.len() + 9 + 1,
                        "{what}: a new rotation for the thumbnail"
                    );
                }
                // No coded byte changed, nor the EXIF block with its orientation, which a HEIC does not go by.
                assert_eq!(item_data(&bytes), item_data(&original), "{what}");
                assert_eq!(orientation(&photo).as_deref(), Some("6"), "{what}");
                if let Some(oracle) = &oracle {
                    let angle = now[&1].iter().find(|t| t.0 == *b"irot").map(|t| t.1).unwrap();
                    let said = oracle_turns(oracle, &photo);
                    assert!(said.contains(&format!("-Main:Rotation={angle}")), "{what}: {said:?}");
                    if let Some(axis) = mirror {
                        assert!(said.contains(&format!("-Main:Mirroring={axis}")), "{what}: {said:?}");
                    }
                    let thumbnail = now[&2].iter().find(|t| t.0 == *b"irot").map(|t| t.1).unwrap();
                    if thumbnail != angle {
                        assert!(
                            said.contains(&format!("-Doc1:Rotation={thumbnail}")),
                            "{what}: {said:?}"
                        );
                    }
                }
                // Restore puts it back byte for byte.
                let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
                assert_eq!(restored.restored(), 1, "{what}: {:?}", restored.files);
                assert_eq!(read(&photo), original, "{what}");
            }
        }
    }
    common::report(&format!("HEIC TURNS: {written} written, each verified and restored"));
}

#[test]
fn four_turns_of_a_heic_give_it_back_and_turns_in_a_row_are_one_write() {
    for picture in [
        vec![],
        vec![(b"irot", 3)],
        vec![(b"irot", 1), (b"imir", 0)],
        vec![(b"imir", 1)],
    ] {
        for turn in [Turn::Right, Turn::Left] {
            let lab = Lab::new();
            let photo = put(&lab, "a.heic", &heic_with(&picture, &[]));
            for _ in 0..4 {
                rotate(&lab, &photo, turn);
            }
            let review = lab.engine.review().expect("the review");
            let states: Vec<&PlanState> = review.plans.iter().map(|plan| &plan.state).collect();
            assert_eq!(states, [&PlanState::NoOp], "{picture:?} {turn:?}");
        }
    }
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    let original = heic_with(&[(b"irot", 1), (b"imir", 1)], &[(b"irot", 2)]);
    let photo = put(&lab, "a.heic", &original);
    let from = shown(&turns_of(&original)[&1]);
    for turn in [Turn::Right, Turn::Right, Turn::Left, Turn::Right] {
        rotate(&lab, &photo, turn);
    }
    assert!(is_committed(&write_one(&lab)));
    let now = turns_of(&read(&photo));
    assert_eq!(shown(&now[&1]), after(after(from, Turn::Right), Turn::Right));
    // Each in place: the picture and the thumbnail have rotations of their own.
    assert_eq!(read(&photo).len(), original.len());
    // And again, on what was written.
    rotate(&lab, &photo, Turn::Left);
    assert!(is_committed(&write_one(&lab)));
    assert_eq!(shown(&turns_of(&read(&photo))[&1]), after(from, Turn::Right));
}

#[test]
fn the_thumbnails_and_auxiliary_pictures_turn_with_the_picture_and_nothing_else_does() {
    if !common::writes_here("ROTATION") {
        return;
    }
    use common::heic::{Layout, coded, gain_map, grid, with_turns};
    // As a phone stores it: tiles, the grid that they make, a thumbnail and a gain map, the three sharing one rotation.
    // `shared_with_a_tile`: the first tile has the same rotation too, which a turn must leave to it.
    // `mirrored_thumbnail`: the thumbnail has a mirror behind the shared rotation, so it needs another angle.
    for (case, shared_with_a_tile, mirrored_thumbnail) in [
        ("shared by the three", false, false),
        ("shared with a tile", true, false),
        ("with a mirrored thumbnail", false, true),
    ] {
        let rotation: (&[u8; 4], u8) = (b"irot", 3);
        let mut tile = coded(1, 1).hidden();
        if shared_with_a_tile {
            tile = with_turns(tile, &[rotation]);
        }
        let mut picture = grid(3, 1, 2);
        // The grid of the tests has a rotation of 0: this one has the phone's.
        picture.properties.retain(|property| &property[4..8] != b"irot");
        let thumbnail_turns: Vec<(&[u8; 4], u8)> = match mirrored_thumbnail {
            true => vec![rotation, (b"imir", 1)],
            false => vec![rotation],
        };
        let items = vec![
            tile,
            coded(2, 2).hidden(),
            with_turns(picture, &[rotation]),
            with_turns(coded(4, 9), &thumbnail_turns).hidden(),
            with_turns(gain_map(5, 5), &[rotation]),
        ];
        let references = vec![(b"dimg", 3, vec![1, 2]), (b"thmb", 4, vec![3]), (b"auxl", 5, vec![3])];
        let mut layout = Layout::new(3, items, references);
        layout.essential = true;
        let original = layout.bytes();
        let (before, properties) = common::heic::turns(&original);
        let lab = Lab::new();
        let photo = put(&lab, "a.heic", &original);
        rotate(&lab, &photo, Turn::Right);
        let outcome = write_one(&lab);
        assert!(is_committed(&outcome), "{case}: {outcome:?}");
        let bytes = read(&photo);
        let (now, properties_now) = common::heic::turns(&bytes);
        for item in [3, 4, 5] {
            let from = shown(&before[&item]);
            assert_eq!(shown(&now[&item]), after(from, Turn::Right), "{case}: item {item}");
        }
        for item in [1, 2] {
            assert_eq!(now.get(&item), before.get(&item), "{case}: the tile {item} stays");
        }
        let new_ones = match (shared_with_a_tile, mirrored_thumbnail) {
            // One new rotation for the three, as the tile keeps the old one.
            (true, _) => 1,
            // The picture's in place, a new one for the mirrored thumbnail.
            (_, true) => 1,
            (false, false) => 0,
        };
        assert_eq!(properties_now, properties + new_ones, "{case}");
        assert_eq!(item_data(&bytes), item_data(&original), "{case}");
        let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
        assert_eq!(restored.restored(), 1, "{case}");
        assert_eq!(read(&photo), original, "{case}");
    }
}

/// A reader that shows a tone-mapped picture makes it of the turned picture and gain map, as libheif and WIC make
/// a derived picture of turned ones, and as phones store a turned photo. So the grid, its thumbnail and the gain map
/// turn by the quarter, and the tone-mapped picture keeps its rotation and becomes as large as the grid is shown.
#[test]
fn a_tone_mapped_picture_turns_with_its_picture_and_gain_map_and_keeps_its_own_rotation() {
    if !common::writes_here("ROTATION") {
        return;
    }
    use common::heic::{sizes, toned_phone};
    let oracle = oracle_for("the turns of a tone-mapped HEIC");
    // Landscape as the Samsung S25 Ultra stores it: no rotation, the tone-mapped picture with the grid's size. Portrait
    // as phones store a turned photo: one rotation for the grid, its thumbnail and the gain map, the tone-mapped picture
    // at the size that the grid is shown in. And a gain map that is only made into the tone-mapped picture.
    for (case, rotation, auxiliary) in [
        ("landscape", None, true),
        ("portrait", Some(3), true),
        ("a gain map that is no auxiliary picture", Some(1), false),
    ] {
        let original = toned_phone(rotation, auxiliary).bytes();
        let (before, properties) = common::heic::turns(&original);
        let sizes_before = sizes(&original);
        for turn in [Turn::Right, Turn::Left] {
            let what = format!("{case} {turn:?}");
            let lab = Lab::new();
            let photo = put(&lab, "a.heic", &original);
            rotate(&lab, &photo, turn);
            let outcome = write_one(&lab);
            assert!(is_committed(&outcome), "{what}: {outcome:?}");
            let bytes = read(&photo);
            let (now, properties_now) = common::heic::turns(&bytes);
            for item in [3, 4, 5] {
                let from = shown(&before[&item]);
                assert_eq!(shown(&now[&item]), after(from, turn), "{what}: item {item}");
            }
            for item in [1, 2, 6] {
                assert_eq!(now.get(&item), before.get(&item), "{what}: the turns of {item} stay");
            }
            let sizes_now = sizes(&bytes);
            let (width, height) = sizes_before[&6];
            assert_eq!(sizes_now[&6], (height, width), "{what}: the tone-mapped picture");
            for item in [1, 2, 3, 4, 5] {
                assert_eq!(
                    sizes_now.get(&item),
                    sizes_before.get(&item),
                    "{what}: the size of {item}"
                );
            }
            let new_ones = match rotation {
                // A rotation for the three, which had none, and a size for the tone-mapped picture, whose size the grid
                // has too.
                None => 2,
                // Both in place: only they have them. A byte and two numbers change.
                Some(_) => 0,
            };
            assert_eq!(properties_now, properties + new_ones, "{what}");
            if rotation.is_some() {
                assert_eq!(bytes.len(), original.len(), "{what}");
            }
            assert_eq!(item_data(&bytes), item_data(&original), "{what}");
            if let Some(oracle) = &oracle {
                let angle = now[&3].iter().find(|t| t.0 == *b"irot").map(|t| t.1).unwrap();
                let said = oracle_turns(oracle, &photo);
                assert!(said.contains(&format!("-Main:Rotation={angle}")), "{what}: {said:?}");
            }
            let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
            assert_eq!(restored.restored(), 1, "{what}: {:?}", restored.files);
            assert_eq!(read(&photo), original, "{what}");
        }
    }
}

/// libheif shows both pictures of a stereo pair, each by its own turns, and a reader shows one of a group
/// of alternatives: each of them turns by the quarter, with its thumbnail.
#[test]
fn both_pictures_of_a_stereo_pair_and_all_alternatives_turn_together() {
    if !common::writes_here("ROTATION") {
        return;
    }
    use common::heic::{Layout, coded, group, stereo_pair, with_turns};
    let alternatives = {
        let mut layout = Layout::simple(vec![with_turns(coded(2, 2), &[(b"irot", 2)])], vec![]);
        layout.essential = true;
        layout.extra.push(group(9, &[1, 2]));
        layout
    };
    let mirrored: &[(&[u8; 4], u8)] = &[(b"irot", 3), (b"imir", 1)];
    let cases = [
        (
            "a stereo pair, the left turned",
            stereo_pair(&[(b"irot", 1)], &[]),
            vec![1, 2, 3, 4],
        ),
        (
            "a stereo pair, mirrored",
            stereo_pair(mirrored, mirrored),
            vec![1, 2, 3, 4],
        ),
        ("alternatives", alternatives, vec![1, 2]),
    ];
    for (case, layout, turned) in cases {
        let original = layout.bytes();
        let before = turns_of(&original);
        for turn in [Turn::Right, Turn::Left] {
            let what = format!("{case} {turn:?}");
            let lab = Lab::new();
            let photo = put(&lab, "a.heic", &original);
            rotate(&lab, &photo, turn);
            let outcome = write_one(&lab);
            assert!(is_committed(&outcome), "{what}: {outcome:?}");
            let bytes = read(&photo);
            let now = turns_of(&bytes);
            for item in &turned {
                let from = shown(&before[item]);
                assert_eq!(shown(&now[item]), after(from, turn), "{what}: item {item}");
            }
            assert_eq!(item_data(&bytes), item_data(&original), "{what}");
            let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
            assert_eq!(restored.restored(), 1, "{what}: {:?}", restored.files);
            assert_eq!(read(&photo), original, "{what}");
        }
    }
}

#[test]
fn a_heic_that_readers_could_show_otherwise_after_a_turn_is_not_turned_and_says_why() {
    use common::heic::{Item, Layout, coded, extent, group, groups, phone, tone_mapped, with_turns};
    let turned = |turns: &[(&[u8; 4], u8)]| {
        let mut layout = Layout::new(1, vec![with_turns(coded(1, 1), turns)], vec![]);
        layout.essential = true;
        layout.bytes()
    };
    let simple_with = |group: Vec<u8>| {
        let mut layout = Layout::simple(vec![coded(2, 2)], vec![]);
        layout.extra.push(group);
        layout.bytes()
    };
    let overlay = Item {
        properties: vec![extent(64, 64)],
        ..Item::new(2, b"iovl", &[0, 0, 0, 0, 0, 64, 0, 64, 0, 0, 0, 0]).in_tables()
    };
    let overlay = Layout::simple(vec![overlay], vec![(b"dimg", 2, vec![1])]).bytes();
    // An alternative of the grid that is one of its tiles.
    let mut tile = phone(1, 2, None);
    tile.extra.push(group(9, &[3, 1]));
    // A picture that says it is the thumbnail of another one, which libheif shows instead.
    let thumbnail_of_another = Layout::simple(vec![coded(2, 2)], vec![(b"thmb", 1, vec![2])]).bytes();
    let cases = [
        (
            // The grid of the layout is twice as wide as its tone-mapped picture.
            "a tone-mapped picture of another size",
            tone_mapped(vec![]).bytes(),
            "a tone-mapped picture of it",
        ),
        ("an overlay made of it", overlay, "is made of a picture of it"),
        (
            "a tile among its alternatives",
            tile.bytes(),
            "is made of a picture of it",
        ),
        (
            "the thumbnail of another",
            thumbnail_of_another,
            "a thumbnail or an auxiliary picture of another one",
        ),
        (
            "in a burst",
            simple_with(groups(&[(b"brst", 9, &[1, 2])])),
            "group of pictures",
        ),
        (
            "in a group with a track",
            simple_with(group(9, &[1, 99])),
            "a picture of its group",
        ),
        (
            "mirror before rotation",
            turned(&[(b"imir", 1), (b"irot", 1)]),
            "has them in the wrong order",
        ),
        (
            "two rotations",
            turned(&[(b"irot", 1), (b"irot", 2)]),
            "turned or mirrored more than once",
        ),
        ("scaled", turned(&[(b"irot", 1), (b"iscl", 0)]), "scaled"),
    ];
    for (case, original, reason) in cases {
        let lab = Lab::new();
        let photo = put(&lab, "a.heic", &original);
        let report = lab
            .engine
            .rotate(std::slice::from_ref(&photo), Turn::Right)
            .expect("staging persists");
        assert!(report.staged.is_empty(), "{case}");
        let said = format!("{:?}", report.not_staged);
        assert!(said.contains(reason), "{case}: {said}");
        assert_eq!(read(&photo), original, "{case}");
    }
}

#[test]
fn keywords_and_a_turn_of_a_heic_are_written_together() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let lab = Lab::new();
    for (name, packet) in [("new.heic", None), ("old.heic", Some(&["old"][..]))] {
        use common::heic::{Layout, coded, with_turns, xmp};
        let mut items = vec![with_turns(coded(1, 1), &[(b"irot", 0)])];
        items.extend(packet.map(|keywords| xmp(2, keywords)));
        let references = packet.map(|_| (b"cdsc", 2, vec![1])).into_iter().collect();
        let original = Layout::new(1, items, references).bytes();
        let photo = put(&lab, name, &original);
        rotate(&lab, &photo, Turn::Left);
        let staged = lab.stage(&photo, "river");
        assert_eq!(staged.staged.len(), 1, "{name}: {:?}", staged.not_staged);
        let outcome = write_one(&lab);
        assert!(is_committed(&outcome), "{name}: {outcome:?}");
        let bytes = read(&photo);
        assert_eq!(shown(&turns_of(&bytes)[&1]), 8, "{name}");
        let snapshot = native::read(&bytes).unwrap();
        let subject = snapshot
            .first(&TagId::new("XMP-dc", "Subject"))
            .map(|o| o.value.clone());
        assert_eq!(
            subject,
            Some(MetadataValue::OrderedList(vec!["river".to_string()])),
            "{name}"
        );
        // The picture itself is where its entry leads, as it was.
        let picture = |bytes: &[u8]| common::heic::taken_apart(bytes).items[&1].data.clone();
        assert_eq!(picture(&bytes), picture(&original), "{name}");
        let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
        assert_eq!(restored.restored(), 1, "{name}");
        assert_eq!(read(&photo), original, "{name}");
    }
}

#[test]
fn a_turn_of_a_heic_interrupted_at_any_step_leaves_it_whole() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let original = heic_with(&[(b"irot", 0)], &[]);
    let from = shown(&turns_of(&original)[&1]);
    for step in Step::ALL {
        let mut lab = Lab::new();
        let photo = put(&lab, "a.heic", &original);
        rotate(&lab, &photo, Turn::Right);
        lab.engine.set_fault(Some(stop_at(step)));
        let outcome = write_one(&lab);
        assert!(!is_committed(&outcome), "{step:?}: {outcome:?}");
        let lab = lab.restart();
        lab.engine.recover().expect("the recovery runs");
        // The old photo byte for byte, or the turned one, whole.
        if read(&photo) == original {
            assert_eq!(
                lab.engine.pending().unwrap().len(),
                1,
                "{step:?}: the turn is still pending"
            );
            assert!(is_committed(&write_one(&lab)), "{step:?}");
        } else {
            assert!(lab.engine.pending().unwrap().is_empty(), "{step:?}");
        }
        let bytes = read(&photo);
        assert_eq!(shown(&turns_of(&bytes)[&1]), after(from, Turn::Right), "{step:?}");
        assert_eq!(item_data(&bytes), item_data(&original), "{step:?}");
        let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
        assert_eq!(restored.restored(), 1, "{step:?}: {:?}", restored.files);
        assert_eq!(read(&photo), original, "{step:?}");
    }
}

#[test]
fn a_photo_with_a_second_orientation_in_its_xmp_is_not_turned() {
    let lab = Lab::new();
    let packet = synth::xmp_packet(&[]).replace(
        "<rdf:Description rdf:about=''",
        "<rdf:Description rdf:about='' xmlns:tiff='http://ns.adobe.com/tiff/1.0/' tiff:Orientation='1'",
    );
    assert!(packet.contains("tiff:Orientation"), "{packet}");
    let segment = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
    let length = u16::try_from(segment.len() + 2).unwrap();
    let xmp = [&[0xff, 0xe1][..], &length.to_be_bytes(), &segment].concat();
    let photo = put(&lab, "a.jpg", &jpeg(vec![synth::exif_segment(1, None).unwrap(), xmp]));
    let report = lab
        .engine
        .rotate(std::slice::from_ref(&photo), Turn::Right)
        .expect("staging persists");
    assert!(report.staged.is_empty());
    assert!(
        format!("{:?}", report.not_staged).contains("second orientation"),
        "{:?}",
        report.not_staged
    );
}

#[test]
fn a_photo_with_two_exif_segments_is_not_turned() {
    let lab = Lab::new();
    let exif = synth::exif_segment(1, None).unwrap();
    let photo = put(&lab, "a.jpg", &jpeg(vec![exif.clone(), exif]));
    let report = lab.engine.rotate(&[photo], Turn::Right).expect("staging persists");
    assert!(report.staged.is_empty());
    let refused = format!("{:?}", report.not_staged);
    assert!(refused.contains("it has more than one EXIF segment"), "{refused}");
}

#[test]
fn an_orientation_that_is_none_of_the_eight_is_not_turned() {
    let lab = Lab::new();
    let photo = put(&lab, "a.jpg", &jpeg(vec![synth::exif_segment(9, None).unwrap()]));
    let report = lab.engine.rotate(&[photo], Turn::Right).expect("staging persists");
    assert!(report.staged.is_empty());
    let refused = format!("{:?}", report.not_staged);
    assert!(refused.contains("none of the eight"), "{refused}");
    assert!(
        refused.contains(&format!("{:?}", RefusalCode::InvalidValue)),
        "{refused}"
    );
}

/// The transaction stops at `step`, as if the process had died there.
fn stop_at(step: Step) -> Fault {
    Box::new(move |at| {
        if at == step {
            Err(Error::internal(format!("stopped at {step:?} by the test")))
        } else {
            Ok(())
        }
    })
}

#[test]
fn a_turn_interrupted_at_any_step_leaves_the_photo_whole() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let png = common::png::photo(vec![common::png::chunk(
        b"eXIf",
        &synth::exif_segment(6, None).unwrap()[10..],
    )]);
    let photos = [
        ("a.jpg", jpeg(vec![synth::exif_segment(6, None).unwrap()]), "3"),
        ("a.jpg", jpeg(vec![]), "6"),
        ("a.png", png, "3"),
    ];
    for (name, original, expected) in photos {
        for step in Step::ALL {
            let mut lab = Lab::new();
            let photo = put(&lab, name, &original);
            rotate(&lab, &photo, Turn::Right);
            lab.engine.set_fault(Some(stop_at(step)));
            let outcome = write_one(&lab);
            assert!(!is_committed(&outcome), "{step:?}: {outcome:?}");
            let lab = lab.restart();
            lab.engine.recover().expect("the recovery runs");
            let on_disk = read(&photo);
            // The old photo byte for byte, or the turned one, whole.
            match on_disk == original {
                true => {
                    assert_eq!(
                        lab.engine.pending().unwrap().len(),
                        1,
                        "{step:?}: the turn is still pending"
                    );
                    assert!(is_committed(&write_one(&lab)), "{step:?}");
                }
                false => assert!(lab.engine.pending().unwrap().is_empty(), "{step:?}"),
            }
            assert_eq!(orientation(&photo).as_deref(), Some(expected), "{name} {step:?}");
            let picture = |bytes: &[u8]| match bytes.starts_with(b"\x89PNG") {
                true => bytes[bytes.windows(4).position(|w| w == b"IDAT").unwrap()..].to_vec(),
                false => picture_data(bytes),
            };
            assert_eq!(picture(&read(&photo)), picture(&original), "{name} {step:?}");
            let restored = lab.engine.restore_last_write(&photo).expect("the restore runs");
            assert_eq!(restored.restored(), 1, "{step:?}: {:?}", restored.files);
            assert_eq!(read(&photo), original, "{step:?}");
        }
    }
}

#[test]
fn the_native_writer_and_the_oracle_read_the_same_of_every_turned_photo() {
    if !common::writes_here("ROTATION") {
        return;
    }
    let Some(oracle) = oracle_for("the readings of turned photos") else {
        return;
    };
    let lab = Lab::new();
    let photos = [
        ("exif.jpg", jpeg(vec![synth::exif_segment(2, None).unwrap()])),
        ("camera.jpg", jpeg(vec![camera_exif(None)])),
        ("none.jpg", jpeg(vec![common::xmp(&["a"])])),
        (
            "thumbnail.jpg",
            jpeg(vec![synth::exif_segment(5, Some(&jpeg(vec![]))).unwrap()]),
        ),
    ];
    for (name, bytes) in photos {
        let photo = put(&lab, name, &bytes);
        rotate(&lab, &photo, Turn::Right);
        assert!(is_committed(&write_one(&lab)), "{name}");
        let reading = Reading::of(&photo).unwrap();
        let theirs = oracle.read(&reading).unwrap();
        let ours = native::read(&reading.bytes).unwrap();
        let exif = |snapshot: &Snapshot| -> Vec<(TagId, MetadataValue)> {
            let of_exif = snapshot.occurrences.iter().filter(|o| o.family0 == "EXIF");
            let mut tags: Vec<(TagId, MetadataValue)> = of_exif.map(|o| (o.tag.clone(), o.value.clone())).collect();
            // The oracle's answer is in an order of its own.
            tags.sort_by(|a, b| a.0.cmp(&b.0));
            tags
        };
        assert_eq!(exif(&ours), exif(&theirs), "{name}");
    }
}
