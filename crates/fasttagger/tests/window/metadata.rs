//! View All Metadata (SPEC.md §3.3), in the light and in the dark look.

use super::settings::{in_both_looks, start_in};
use super::*;

impl Window {
    /// The lines as they are shown.
    fn metadata_lines(&self) -> Vec<[String; 3]> {
        let lines = self.app().metadata().lines();
        lines
            .into_iter()
            .map(|row| [row.group.clone(), row.tag.clone(), row.value.clone()])
            .collect()
    }

    fn metadata_has(&self, group: &str, tag: &str, value: &str) -> bool {
        self.metadata_lines().contains(&[group, tag, value].map(str::to_string))
    }

    fn until_metadata_of(&mut self, name: &str) {
        self.until("the file is read", |app| {
            let page = app.metadata();
            app.page() == Page::Metadata && page.name() == name && page.is_read() && !page.lines().is_empty()
        });
        assert_eq!(self.app().metadata().note(), "");
    }

    /// The lines on screen, and whether each is chosen.
    fn chosen_lines(&self) -> Vec<String> {
        self.cells()
            .into_iter()
            .filter_map(|(label, chosen)| chosen.then_some(label))
            .collect()
    }
}

#[test]
fn view_all_metadata_shows_what_is_in_the_file_without_pending_changes() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        use_list(data.path(), "pending only\n", Options::default());
        let (photos, first) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        window.click("Menu");
        assert!(!window.enabled("View All Metadata"), "no photo is selected");
        window.key(Key::Escape);
        window.open(photos.path());
        window.until("the lists are read", |app| app.held().is_empty() && app.is_read());
        window.tick("pending only");
        window.stage(2);
        window.click_photo("IMG_00002.jpg", Modifiers::SHIFT);
        window.until("both are read", |app| app.is_read() && app.selection() == [0, 1]);

        window.click("Menu");
        window.click("View All Metadata");
        window.until_metadata_of("IMG_00001.jpg");
        assert!(window.says("All metadata of IMG_00001.jpg"));
        assert!(window.says("1 of 2"));
        assert!(window.says("What is in the file now. Pending changes are not shown here."));
        assert!(
            window.metadata_has("XMP:XMP-dc", "Subject", "river"),
            "{:?}",
            window.metadata_lines()
        );
        assert!(window.metadata_has("IPTC", "Keywords", "river"));
        let pending = |line: &[String; 3]| line[2].contains("pending only");
        assert!(
            !window.metadata_lines().iter().any(pending),
            "what is staged is not in the file"
        );
        assert!(!window.enabled("Metadata of the previous photo"));
        window.all_are_named("View All Metadata");

        // The keyboard is in the list. The whole value of a line is below it.
        window.key(Key::End);
        let last = window.metadata_lines().pop().unwrap();
        let label = format!("{} {}: {}", last[0], last[1], last[2]);
        assert_eq!(window.chosen_lines(), [label]);
        window.key(Key::Home);
        window.key(Key::ArrowDown);
        let second = window.metadata_lines().swap_remove(1);
        let label = format!("{} {}: {}", second[0], second[1], second[2]);
        assert_eq!(window.chosen_lines(), [label]);
        assert!(window.has(Role::Label, &second[2]));
        // A click on a line chooses it too.
        window.click_role(Role::ListBoxOption, "IPTC Keywords: river", Modifiers::NONE);
        assert_eq!(window.chosen_lines(), ["IPTC Keywords: river"]);
        window.all_are_named("a line that is chosen");

        // A click on a column title sorts by it, a second one turns the order round, and the line
        // that was chosen stays so.
        window.click("Sort by Tag");
        let tags = |window: &Window| -> Vec<String> {
            let lines = window.metadata_lines();
            lines.iter().map(|line| line[1].to_lowercase()).collect()
        };
        let up = tags(&window);
        assert!(up.is_sorted(), "{up:?}");
        window.click("Sort by Tag");
        let down = tags(&window);
        assert!(down.iter().rev().is_sorted(), "{down:?}");
        assert_ne!(up, down);
        assert_eq!(window.chosen_lines(), ["IPTC Keywords: river"]);

        // The next selected photo has no keywords at all.
        window.click("Metadata of the next photo");
        window.until_metadata_of("IMG_00002.jpg");
        assert!(window.says("2 of 2"));
        assert!(!window.enabled("Metadata of the next photo"));
        let keywords = |line: &[String; 3]| line[1] == "Subject" || line[1] == "Keywords";
        assert!(!window.metadata_lines().iter().any(keywords));
        window.click("Metadata of the previous photo");
        window.until_metadata_of("IMG_00001.jpg");

        // What the write puts into the file is shown when it is there.
        assert!(window.write().starts_with("1 photo written."));
        window.until("the file is read again", |app| {
            let lines = app.metadata().lines();
            lines
                .iter()
                .any(|row| row.tag == "Subject" && row.value.contains("pending only"))
        });

        // A file that is gone says so, in the place of its lines.
        std::fs::remove_file(&first).unwrap();
        window.click("Metadata of the next photo");
        window.until_metadata_of("IMG_00002.jpg");
        window.click("Metadata of the previous photo");
        window.until("it is said", |app| app.metadata().is_read());
        assert!(window.metadata_lines().is_empty());
        assert!(!window.app().metadata().note().is_empty());
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// A photo whose EXIF ColorSpace holds this number, as a camera writes it: IFD0 points at the EXIF
/// directory, which holds the one tag (little-endian).
pub(super) fn put_colour_space(folder: &Path, name: &str, colour_space: u16) {
    let mut tiff = b"II\x2a\x00\x08\x00\x00\x00".to_vec();
    tiff.extend_from_slice(&[1, 0, 0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
    tiff.extend_from_slice(&[1, 0, 0x01, 0xa0, 3, 0, 1, 0, 0, 0]);
    tiff.extend_from_slice(&colour_space.to_le_bytes());
    tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    let spec = synth::JpegSpec {
        width: 160,
        height: 120,
        segments: vec![synth::segment(0xe1, &payload).unwrap()],
        ..synth::JpegSpec::default()
    };
    std::fs::write(folder.join(name), synth::jpeg(&spec).unwrap()).unwrap();
}

/// FPT's descriptive values (SPEC.md §3.2): the box shows what values mean, the chosen line shows what
/// is stored too, and the box stays as it was left.
#[test]
fn view_all_metadata_shows_descriptive_values_when_the_box_is_ticked() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = tempfile::tempdir().unwrap();
        put_colour_space(photos.path(), "IMG_00001.jpg", 1);
        put_colour_space(photos.path(), "IMG_00002.jpg", 7);
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.key_with(Modifiers::COMMAND, Key::A);
        window.until("both are read", |app| app.is_read() && app.selection() == [0, 1]);
        window.key_with(Modifiers::COMMAND, Key::I);
        window.until_metadata_of("IMG_00001.jpg");
        let line = |value: &str| format!("EXIF:ExifIFD ColorSpace: {value}");
        assert!(window.has(Role::ListBoxOption, &line("1")), "{:?}", window.cells());
        assert!(!window.ticked("Descriptive values"));

        window.tick("Descriptive values");
        assert!(window.ticked("Descriptive values"));
        assert!(window.has(Role::ListBoxOption, &line("sRGB")), "{:?}", window.cells());
        assert!(!window.has(Role::ListBoxOption, &line("1")));
        // The stored value is one click away: under the chosen line.
        window.click_role(Role::ListBoxOption, &line("sRGB"), Modifiers::NONE);
        assert!(window.has(Role::Label, "sRGB"));
        assert!(window.has(Role::Label, "Stored as 1"));
        window.all_are_named("descriptive values");
        // Nothing is staged or written by it.
        assert_eq!(window.app().pending_count(), 0);

        // A value without a known meaning is shown as stored, and has no second line.
        window.click("Metadata of the next photo");
        window.until_metadata_of("IMG_00002.jpg");
        window.click_role(Role::ListBoxOption, &line("7"), Modifiers::NONE);
        assert!(!window.says("Stored as"));

        // The box stays ticked when the page opens again, and unticked shows what is stored.
        window.key(Key::Escape);
        window.key_with(Modifiers::COMMAND, Key::I);
        window.until_metadata_of("IMG_00001.jpg");
        assert!(window.ticked("Descriptive values"));
        assert!(window.has(Role::ListBoxOption, &line("sRGB")));
        window.tick("Descriptive values");
        assert!(window.has(Role::ListBoxOption, &line("1")));
        assert!(!window.app().metadata().is_descriptive());
    });
}

#[test]
fn view_all_metadata_opens_by_its_key_and_keeps_the_selection() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let packet = synth::png_xmp_chunk(&synth::xmp_packet(&["glacier"])).unwrap();
    let spec = synth::PngSpec {
        width: 160,
        height: 120,
        seed: 7,
        chunks: vec![packet],
        ..synth::PngSpec::default()
    };
    std::fs::write(photos.path().join("IMG_00004.png"), synth::png(&spec).unwrap()).unwrap();
    use_list(data.path(), "river\n", Options::default());
    let mut window = start(data.path());
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 4);
    window.key_with(Modifiers::COMMAND, Key::I);
    window.until_metadata_of("IMG_00001.jpg");
    // Esc goes back, and the selection is as it was.
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);
    assert_eq!(window.app().selection(), [0, 1, 2, 3]);

    // A PNG that was written has both tags of its keywords.
    window.select("IMG_00004.png");
    window.tick("river");
    window.stage(2);
    assert!(window.write().starts_with("1 photo written."));
    window.key(Key::Escape);
    window.key_with(Modifiers::COMMAND, Key::I);
    window.until_metadata_of("IMG_00004.png");
    let lines = window.metadata_lines();
    let holds = |group: &str, tag: &str| {
        lines
            .iter()
            .any(|line| line[0] == group && line[1] == tag && line[2].contains("glacier") && line[2].contains("river"))
    };
    assert!(holds("XMP:XMP-dc", "Subject"), "{lines:?}");
    assert!(holds("IPTC", "Keywords"), "{lines:?}");
}

#[test]
fn view_all_metadata_says_that_the_worker_is_busy_and_drops_an_older_answer() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    // The worker has not answered for the first photo when the second one is asked for.
    window.hold.arm();
    window.key_with(Modifiers::COMMAND, Key::I);
    assert!(window.hold.reached());
    window.click("Metadata of the next photo");
    assert!(!window.app().metadata().is_read());
    window.hold.release();
    window.until_metadata_of("IMG_00002.jpg");
    assert!(!window.metadata_has("IPTC", "Keywords", "river"));

    window.fill_queue();
    window.click("Metadata of the next photo");
    assert!(window.says("FastTagger is busy; try again in a moment"));
    assert!(window.metadata_lines().is_empty());
    window.hold.release();
}
