//! The Preview and Information boxes of the right panel: a photo with every fact, one with
//! none, a PNG, several selected photos, a pending change, quick stepping, and the boxes closed, resized
//! and remembered. Every scenario runs in the light and in the dark look.

use super::settings::{in_both_looks, start_in};
use super::*;
use eframe::egui::{PointerButton, Pos2, Theme};
use fasttagger::desktop::Desktop;
use fasttagger::look::Look;
use fasttagger::reveal::Request;
use std::cell::RefCell;
use std::rc::Rc;

/// The EXIF segment of a camera: maker, model, lens, exposure, the date taken with its zone, a position.
fn camera_exif() -> Vec<u8> {
    use synth::ExifValue::{Ratios, Short, Text};
    let tiff = synth::exif_directories(
        &[(0x010f, Text("Canon")), (0x0110, Text("Canon EOS R5"))],
        &[
            (0x829a, Ratios(&[(1, 250)])),
            (0x829d, Ratios(&[(56, 10)])),
            (0x8827, Short(200)),
            (0x9003, Text("2024:05:01 10:20:30")),
            (0x9011, Text("+02:00")),
            (0x920a, Ratios(&[(50, 1)])),
            (0xa434, Text("RF24-105mm F4 L IS USM")),
        ],
        &[
            (0x0001, Text("S")),
            (0x0002, Ratios(&[(47, 1), (30, 1), (0, 1)])),
            (0x0003, Text("E")),
            (0x0004, Ratios(&[(8, 1), (15, 1), (0, 1)])),
        ],
    )
    .unwrap();
    synth::segment(0xe1, &[b"Exif\0\0".as_slice(), &tiff].concat()).unwrap()
}

/// A folder with a photo of a camera (`a camera.jpg`, with the keyword "river"), one that says nothing of
/// itself (`b bare.jpg`) and a PNG (`c picture.png`).
fn described_folder() -> tempfile::TempDir {
    let photos = tempfile::tempdir().unwrap();
    let camera = synth::jpeg(&synth::JpegSpec {
        width: 300,
        height: 200,
        segments: vec![
            camera_exif(),
            synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap(),
        ],
        ..synth::JpegSpec::default()
    })
    .unwrap();
    std::fs::write(photos.path().join("a camera.jpg"), camera).unwrap();
    put_photo(photos.path(), "b bare.jpg", 2, &[]);
    let png = synth::png(&synth::PngSpec {
        width: 120,
        height: 90,
        ..synth::PngSpec::default()
    })
    .unwrap();
    std::fs::write(photos.path().join("c picture.png"), png).unwrap();
    // The orientation 6 shows it on its side: 200 wide and 300 high.
    let turned = synth::jpeg(&synth::JpegSpec {
        width: 300,
        height: 200,
        segments: vec![synth::exif_segment(6, None).unwrap()],
        ..synth::JpegSpec::default()
    })
    .unwrap();
    std::fs::write(photos.path().join("d turned.jpg"), turned).unwrap();
    photos
}

impl Window {
    /// Waits until the Information box shows the facts of this photo, read after what was done last.
    fn until_described(&mut self, name: &str) {
        let wanted = name.to_string();
        self.until(&format!("{name} is described"), move |app| {
            app.information()
                .is_some_and(|facts| Path::new(&facts.path).file_name().is_some_and(|it| *it == *wanted))
        });
    }

    /// Opens the menu of the line of the information with this value.
    fn line_menu(&mut self, value: &str, line: &str) {
        self.harness.get_by_label(value).click_secondary();
        // The press and the release are each a frame of their own; then the menu is laid out.
        let since = Instant::now();
        let wanted = format!("Copy {line}");
        loop {
            self.harness.step();
            if self.has(Role::Button, &wanted) {
                return;
            }
            assert!(since.elapsed() < WAIT, "the menu of the line {line} did not open");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn boxes(&mut self) -> fasttagger::look::Boxes {
        self.harness.state_mut().look_mut().boxes
    }

    /// The text that the window put onto the clipboard last.
    fn copied(&self) -> String {
        self.app().copied_text().to_string()
    }
}

#[test]
fn the_information_box_says_what_each_photo_holds_and_each_value_is_copied() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = described_folder();
        let mut window = start_in(theme, data.path(), no_file());
        // The other fields folded away: the keyword box needs less, and the preview is shown in
        // the harness's 900 points.
        window.harness.state_mut().look_mut().other_fields = false;
        window.open(photos.path());
        window.select("a camera.jpg");
        window.until_described("a camera.jpg");
        for text in [
            "a camera.jpg",
            "2024-05-01 10:20:30 +02:00",
            "300 × 200",
            "JPEG",
            "Canon EOS R5",
            "RF24-105mm F4 L IS USM",
            "1/250 s",
            "f/5.6",
            "200",
            "50 mm",
            "47.50000° S, 8.25000° E",
            "river;",
        ] {
            assert!(window.says(text), "the information says {text}");
        }
        assert!(window.says(&photos.path().to_string_lossy()), "the folder");
        assert!(window.has(Role::Image, "Preview of a camera.jpg"));
        window.until("the larger picture is there", |app| app.preview_shows(0));
        window.all_are_named("the boxes of a photo");

        // Any value can be copied, alone or with all the others. Without the keyword box the information has
        // the room for all of its lines.
        window.click("Keyword box");
        window.line_menu("Canon EOS R5", "Camera");
        window.click("Copy Camera");
        assert_eq!(window.copied(), "Canon EOS R5");
        assert_eq!(window.app().write_status(), "The camera was copied.");
        window.click("Copy all");
        let all = window.copied();
        for line in [
            "File name: a camera.jpg",
            "Date taken: 2024-05-01 10:20:30 +02:00",
            "Camera: Canon EOS R5",
            "Position: 47.50000° S, 8.25000° E",
            "Keywords: river;",
        ] {
            assert!(all.lines().any(|it| it == line), "{line} in {all}");
        }

        // A photo that says nothing of itself: no date of the file in the place of the date taken.
        window.select("b bare.jpg");
        window.until_described("b bare.jpg");
        assert!(window.says("not in the file"));
        assert!(!window.says("Canon EOS R5"));
        assert!(!window.says("Exposure time"));
        assert!(window.says("160 × 120"));
        window.until("the larger picture is there", |app| app.preview_shows(1));

        // A PNG.
        window.select("c picture.png");
        window.until_described("c picture.png");
        assert!(window.says("PNG") && window.says("120 × 90"));
        window.until("the larger picture is there", |app| app.preview_shows(2));

        // A photo that its orientation turns: the pixels as it is shown, and the size as stored beside them.
        window.select("d turned.jpg");
        window.until_described("d turned.jpg");
        assert!(window.says("200 × 300 (stored 300 × 200)"));

        // The date of the file is in the system's time zone, which it names: the offset, and the name of the
        // zone where the system has one (the window itself reads nothing of the zone).
        let date = window.app().information().unwrap().changed.clone();
        assert!(window.says(&date), "the information says {date}");
        let zone = date.splitn(3, ' ').nth(2).unwrap_or_default();
        assert!(zone.starts_with(['+', '-']), "{date}");

        // Reading never writes.
        window.select("c picture.png");
        window.until_described("c picture.png");
        let facts = window.app().information().unwrap().clone();
        assert_eq!(
            facts.size,
            std::fs::metadata(photos.path().join("c picture.png")).unwrap().len()
        );
        assert_eq!(window.app().pending_count(), 0);

        // The buttons under the information do what the menu of photos does, for the photo of the box. The
        // desktop is the test's: nothing is started.
        let asked: Rc<RefCell<Vec<Request>>> = Rc::default();
        let keep = asked.clone();
        window.harness.state_mut().set_desktop(Desktop {
            copy: Rc::new(|_| Ok(())),
            drag: None,
            hand: Rc::new(move |request, done| {
                done(Ok(()));
                keep.borrow_mut().push(request);
                Ok(())
            }),
        });
        let png = photos.path().join("c picture.png");
        window.click("Show in folder: c picture.png");
        window.until("it is shown", |app| {
            app.write_status() == "c picture.png is shown in its folder."
        });
        window.click("Open with the default program: c picture.png");
        assert_eq!(
            *asked.borrow(),
            [
                Request::ShowInFolder {
                    folder: photos.path().to_path_buf(),
                    photos: vec![png.clone()],
                },
                Request::Open(png.clone()),
            ]
        );
        window.click("Copy path: c picture.png");
        assert_eq!(window.copied(), png.to_string_lossy());
    });
}

#[test]
fn several_photos_a_pending_change_and_quick_stepping_show_the_focused_photo() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = tempfile::tempdir().unwrap();
        let paths = synth::write_folder(photos.path(), 100, 0).unwrap();
        let mut window = start_in(theme, data.path(), no_file());
        // The other fields folded away: the keyword box needs less, and the preview is shown in
        // the harness's 900 points.
        window.harness.state_mut().look_mut().other_fields = false;
        window.open(photos.path());
        window.select("IMG_00001.jpg");
        window.until_described("IMG_00001.jpg");

        // Several selected: the one that the keyboard is on, and how many there are.
        window.key_with(Modifiers::SHIFT, Key::ArrowRight);
        window.key_with(Modifiers::SHIFT, Key::ArrowRight);
        window.until("three are read", |app| app.selection().len() == 3 && app.is_read());
        window.until_described("IMG_00003.jpg");
        assert!(window.says("3 photos selected; this is IMG_00003.jpg"));
        assert!(window.has(Role::Image, "Preview of IMG_00003.jpg"));
        assert!(window.has(Role::Button, "Copy path: 3 photos"));

        // A pending change: what is to come, marked, with what the file holds.
        window.select("IMG_00002.jpg");
        window.type_keywords("harbour");
        window.stage(2);
        window.until("the change is pending", |app| {
            app.information().is_some_and(|facts| facts.staged == 2)
        });
        assert!(window.says("harbour;"), "the value to come");
        assert!(window.says("In the file: –"), "what the file holds");
        assert!(window.has(Role::Label, "pending"));
        assert!(
            std::fs::read(&paths[1]).unwrap()
                == synth::jpeg(&synth::JpegSpec {
                    seed: 2,
                    ..synth::JpegSpec::default()
                })
                .unwrap(),
            "nothing is written"
        );

        // Quick stepping while the worker is held: every key moves the selection at once, and only the
        // photo that the keyboard stops at is read. The keyboard goes back to the photos first.
        window.select("IMG_00002.jpg");
        window
            .hold
            .arm_at(|seen| matches!(seen, Seen::Worker(Evt::Facts { .. })));
        window.key(Key::ArrowRight);
        window.until_held("the facts of the next photo are being read");
        for step in 0..60 {
            window.key(Key::ArrowRight);
            assert_eq!(window.app().selection(), [step + 3], "the key is taken at once");
        }
        window.hold.release();
        window.until_described("IMG_00063.jpg");
        window.until("its picture is there", |app| app.preview_shows(62));
        assert!(
            window
                .app()
                .information()
                .unwrap()
                .fields
                .iter()
                .all(|field| field.staged_text.is_none())
        );

        // Beside the larger view (Ctrl-O) the boxes stay, and the information follows a step of the view.
        window.key_with(Modifiers::COMMAND, Key::O);
        window.until("the view is beside the panel", |app| {
            app.larger_view().is_some_and(|view| view.beside)
        });
        assert!(window.has(Role::Button, "Information box"));
        window.key(Key::ArrowRight);
        window.until_described("IMG_00064.jpg");
        window.key(Key::Escape);
        window.until("the view is closed", |app| app.larger_view().is_none());
        window.until("its picture is there", |app| app.preview_shows(63));
    });
}

#[test]
fn the_boxes_are_closed_resized_and_remembered_and_the_preview_gives_way_first() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        // The other fields folded away: the keyword box needs less, and the preview is shown in
        // the harness's 900 points.
        window.harness.state_mut().look_mut().other_fields = false;
        window.open(photos.path());
        window.select("IMG_00001.jpg");
        window.until_described("IMG_00001.jpg");
        assert_eq!(window.boxes(), fasttagger::look::Boxes::default());

        // The line under the preview, by the keyboard and by the pointer.
        let shown = window.boxes().preview.height;
        window.click_role(Role::Splitter, "Height of the preview box", Modifiers::NONE);
        window.key(Key::ArrowUp);
        window.key(Key::ArrowUp);
        let lower = window.boxes().preview.height;
        assert!(lower < shown, "{lower} < {shown}");
        let line = window
            .harness
            .get_by_role_and_label(Role::Splitter, "Height of the information box");
        let at = line.rect().center();
        let to = Pos2::new(at.x, at.y + 40.0);
        for event in [
            Event::PointerMoved(at),
            Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerMoved(Pos2::new(at.x, at.y + 20.0)),
            Event::PointerMoved(to),
            Event::PointerButton {
                pos: to,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ] {
            window.harness.event(event);
            window.harness.step();
        }
        let information = window.boxes().information.height;
        assert!(information > 180.0, "the information box is higher: {information}");

        // Closed and opened.
        window.click("Preview box");
        assert!(!window.has(Role::Image, "Preview of IMG_00001.jpg"));
        window.click("Keyword box");
        assert!(!window.has(Role::TextInput, "Search the keyword lists"));
        window.click("Keyword box");
        assert!(window.has(Role::TextInput, "Search the keyword lists"));
        window.click("Information box");
        assert!(!window.says("File name"));
        window.click("Information box");
        window.until_described("IMG_00001.jpg");
        assert!(window.says("File name"));
        let left = window.boxes();
        assert!(!left.preview.open && left.information.open && left.keywords);

        // Remembered at the next start.
        window.harness.state_mut().close();
        drop(window);
        assert_eq!(Look::load(data.path()).boxes, left);
        // The look that was kept is chosen already.
        let mut window = start(data.path());
        window.harness.ctx.set_theme(theme);
        assert_eq!(window.boxes(), left);

        // In a low window the preview gives way first, then the information, but only down to their least
        // heights: where even those do not fit, the panel scrolls, and the keyword box keeps its rows.
        window.open(photos.path());
        window.select("IMG_00001.jpg");
        assert!(
            !window.has(Role::Image, "Preview of IMG_00001.jpg"),
            "it is closed as it was left"
        );
        window.click("Preview box");
        assert!(window.has(Role::Image, "Preview of IMG_00001.jpg"));
        // The preview was made as small as it may be with the arrow keys above, and stays so in any window.
        let preview = |window: &Window| window.rect_of(Role::Image, "Preview of IMG_00001.jpg").height();
        let information = |window: &Window| {
            let name = window.rect_of(Role::Button, "Information box");
            window.rect_of(Role::Splitter, "Height of the information box").top() - name.bottom()
        };
        assert_eq!(preview(&window), PICTURE_LEAST);
        window.resize(1400.0, 1300.0);
        let high = information(&window);
        assert!(high > 180.0, "the information is as high as it was made: {high}");
        assert_eq!(preview(&window), PICTURE_LEAST);
        window.resize(1400.0, 680.0);
        let low = information(&window);
        assert!(
            low < high && low >= 80.0,
            "the information gave way to its least: {low} < {high}"
        );
        assert_eq!(preview(&window), PICTURE_LEAST, "the preview kept its least");
        assert!(window.says("File name"), "the information is there");
        assert!(window.has(Role::TextInput, "Search the keyword lists"));
        window.resize(1400.0, 1300.0);
        assert_eq!(information(&window), high);
    });
}

/// The least height of the preview's picture while its box is open (`boxes::PICTURE_LEAST`).
const PICTURE_LEAST: f32 = 100.0;

impl Window {
    /// The rectangle of the only element of this role and name.
    fn rect_of(&self, role: Role, label: &str) -> eframe::egui::Rect {
        self.harness.get_by_role_and_label(role, label).rect()
    }

    /// Turns the window until the element's rectangle is as wanted (a frame or more after a change of the
    /// window's size or of the keyboard), or fails with the last one.
    fn until_rect(&mut self, role: Role, label: &str, wanted: impl Fn(eframe::egui::Rect) -> bool) {
        let since = Instant::now();
        loop {
            self.harness.step();
            let rect = self.rect_of(role, label);
            if wanted(rect) {
                self.harness.step();
                return;
            }
            assert!(since.elapsed() < WAIT, "{role:?} {label} is not as wanted: {rect:?}");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Changes the window's size, and waits until the photos are laid out in it.
    fn resize(&mut self, width: f32, height: f32) {
        self.harness.set_size(eframe::egui::vec2(width, height));
        self.until_rect(Role::List, "Photos", |list| {
            list.bottom() <= height && list.bottom() > height - 100.0 && list.right() < width
        });
    }

    /// Waits until the open preview shows the larger picture of the photo at this place of the grid.
    fn until_previewed(&mut self, at: usize) {
        self.until("the preview shows the picture", move |app| app.preview_shows(at));
    }
}

/// At the default window size (1380 × 900) the keyword box with Caption and Title must not leave the open
/// preview without room (the line under it right under its name): each open box keeps its least height,
/// at the default size and at the smallest that the window allows (900 × 560), where the panel scrolls; a
/// box that the user made small stays as they left it.
#[test]
fn an_open_preview_shows_its_picture_at_the_default_and_the_smallest_window_size() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\nvalley\nriver\nlake\nsea\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.harness.set_size(eframe::egui::vec2(1380.0, 900.0));
    window.open(photos.path());
    window.select("IMG_00001.jpg");
    window.click_photo("IMG_00002.jpg", Modifiers::SHIFT);
    window.until_described("IMG_00002.jpg");
    // The second place of the grid.
    window.until_previewed(1);
    assert_eq!(window.boxes(), fasttagger::look::Boxes::default());
    for size in [[1380.0, 900.0], [900.0, 560.0]] {
        window.resize(size[0], size[1]);
        // Caption and Title are shown under the keyword tree.
        assert!(window.has(Role::Button, "Hide the other fields"), "{size:?}");
        assert!(window.has(Role::TextInput, "Title"), "{size:?}");
        assert!(window.has(Role::MultilineTextInput, "Caption"), "{size:?}");
        let picture = window.rect_of(Role::Image, "Preview of IMG_00002.jpg");
        assert!(
            picture.height() >= PICTURE_LEAST,
            "{size:?}: the picture has {picture:?}"
        );
        let line = window.rect_of(Role::Splitter, "Height of the preview box");
        assert!(
            line.top() >= picture.bottom(),
            "{size:?}: the line {line:?} is under the picture {picture:?}"
        );
        assert!(
            window.app().preview_shows(1),
            "{size:?}: the preview shows IMG_00002.jpg"
        );
        // The information has its least too, and the keyword tree its rows, one part under the other.
        let information = window.rect_of(Role::Splitter, "Height of the information box");
        let search = window.rect_of(Role::TextInput, "Search the keyword lists");
        let tree = window.rect_of(Role::Tree, "Keyword lists");
        let extra = window.rect_of(Role::TextInput, "Keywords that are in no list");
        assert!(
            information.top() - line.bottom() >= 80.0,
            "{size:?}: {line:?} {information:?}"
        );
        assert!(
            search.top() > information.bottom(),
            "{size:?}: {information:?} {search:?}"
        );
        assert!(tree.height() >= 52.0, "{size:?}: two rows of the tree in {tree:?}");
        assert!(
            extra.top() >= tree.bottom(),
            "{size:?}: the foot {extra:?} is under the tree {tree:?}"
        );
    }
    // In the smallest window the panel scrolls: the box of the caption comes into view with the keyboard.
    assert!(window.rect_of(Role::MultilineTextInput, "Caption").top() > 560.0);
    window
        .harness
        .get_by_role_and_label(Role::MultilineTextInput, "Caption")
        .focus();
    window.until_rect(Role::MultilineTextInput, "Caption", |caption| caption.bottom() <= 560.0);

    // A preview that the user made small with its line stays so, also in a high window.
    window.resize(1380.0, 1300.0);
    let high = window.rect_of(Role::Image, "Preview of IMG_00002.jpg").height();
    assert!(
        high > PICTURE_LEAST + 40.0,
        "the preview is as high as at first: {high}"
    );
    window.click_role(Role::Splitter, "Height of the preview box", Modifiers::NONE);
    for _ in 0..8 {
        window.key(Key::ArrowUp);
    }
    window.until_rect(Role::Image, "Preview of IMG_00002.jpg", |picture| {
        picture.height() <= PICTURE_LEAST
    });
    let small = window.rect_of(Role::Image, "Preview of IMG_00002.jpg").height();
    assert_eq!(small, PICTURE_LEAST, "made as small as it may be");
    window.resize(1380.0, 1600.0);
    assert_eq!(
        window.rect_of(Role::Image, "Preview of IMG_00002.jpg").height(),
        small,
        "it stays"
    );
    assert!(window.app().preview_shows(1));
}

impl Window {
    /// Turns the wheel by so many points over this place; with Ctrl it is a pinch.
    fn wheel_at(&mut self, place: Pos2, turned: f32) {
        self.harness.hover_at(place);
        self.harness.event(Event::MouseWheel {
            unit: eframe::egui::MouseWheelUnit::Point,
            delta: eframe::egui::vec2(0.0, turned),
            phase: eframe::egui::TouchPhase::Move,
            source: eframe::egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        });
        for _ in 0..12 {
            self.harness.step();
        }
    }

    /// Drags from one place through the others, and lets go at the last.
    fn drag_through(&mut self, from: Pos2, through: &[Pos2]) {
        self.harness.hover_at(from);
        self.harness.drag_at(from);
        for place in through {
            self.harness.hover_at(*place);
        }
        self.harness.drop_at(*through.last().unwrap_or(&from));
        self.harness.step();
    }

    /// The place of the photo that the preview shows under this place of the window, from 0 to 1 of its sides.
    fn preview_under(&self, place: Pos2) -> eframe::egui::Vec2 {
        let drawn = self.app().preview_zoom().drawn;
        (place - drawn.min) / drawn.size()
    }

    fn preview_level(&self) -> String {
        self.app().preview_zoom().level
    }
}

/// The Preview box zooms around the pointer, as the larger view does, and goes back to fit (SPEC.md §3.2).
/// The wheel zooms the preview around the pointer and does
/// not scroll the panel; past the pixels of the preview's picture every pixel of the photo is read; a drag moves
/// it, never past its edges; after a click the larger view's keys zoom and move it (Ctrl with +, - and 0, Shift
/// with an arrow key), and the other keys are the photos' again; "Zoom to fit" and another photo show it fitted;
/// a double click opens the larger view, as it did.
#[test]
fn the_preview_zooms_around_the_pointer_moves_within_its_edges_and_fits_again() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let large = synth::jpeg(&synth::JpegSpec {
        width: 2400,
        height: 1600,
        seed: 9,
        ..synth::JpegSpec::default()
    })
    .unwrap();
    std::fs::write(photos.path().join("IMG_00002.jpg"), large).unwrap();
    let mut window = start(data.path());
    window.harness.input_mut().max_texture_side = Some(8192);
    window.harness.set_size(eframe::egui::vec2(1380.0, 900.0));
    window.open(photos.path());
    window.select("IMG_00002.jpg");
    window.until_previewed(1);
    let preview = "Preview of IMG_00002.jpg";
    let rect = window.rect_of(Role::Image, preview);
    assert_eq!(window.preview_level(), "Fit");
    assert!(rect.expand(0.5).contains_rect(window.app().preview_zoom().drawn));
    let fit = "Zoom the preview to fit";
    assert!(!window.enabled(fit));

    // The wheel zooms in. While the photo is narrower than the box it stays in the middle across, as in the
    // larger view.
    let place = rect.center() + eframe::egui::vec2(60.0, -30.0);
    window.wheel_at(place, 60.0);
    let level = window.preview_level();
    assert!(level.starts_with("× "), "{level}");
    assert_eq!(window.rect_of(Role::Image, preview), rect, "the panel stays");
    assert!(window.enabled(fit));
    // Larger than the box, the point of the photo under the pointer stays there. Nothing more is read while the
    // preview's picture has the pixels (it has 1024 for a box of 100 points).
    let drawn = window.app().preview_zoom().drawn;
    let before = window.preview_under(place);
    window.wheel_at(place, 270.0);
    assert!(drawn.width() < rect.width(), "{drawn:?} was narrower than {rect:?}");
    assert!(window.app().preview_zoom().drawn.contains_rect(rect));
    let level = window.preview_level();
    assert!(level.starts_with("× "), "{level}");
    assert_eq!(window.app().preview_zoom().full, None);
    let before = {
        let after = window.preview_under(place);
        assert!((after.y - before.y).abs() < 0.005, "{before:?} {after:?}");
        after
    };
    window.wheel_at(place, 60.0);
    let after = window.preview_under(place);
    assert!((after - before).length() < 0.005, "{before:?} {after:?}");
    assert_eq!(window.app().preview_zoom().full, None);
    let before = after;
    // Past them, every pixel of the photo is read, and the point stays under the pointer.
    window.wheel_at(place, 240.0);
    window.until("every pixel of the photo is there", |app| {
        app.preview_zoom().full.is_some()
    });
    let level = window.preview_level();
    assert!(level.ends_with(" %"), "{level}");
    assert_eq!(window.app().preview_zoom().full, Some((2400, 1600)));
    let after = window.preview_under(place);
    assert!((after - before).length() < 0.005, "{before:?} {after:?}");

    // A drag moves it as far as it is dragged; a long one stops at its edge, and the box stays covered.
    let center = rect.center();
    let drawn = window.app().preview_zoom().drawn;
    window.drag_through(
        center,
        &[
            center + eframe::egui::vec2(40.0, 0.0),
            center + eframe::egui::vec2(80.0, 40.0),
        ],
    );
    let moved = window.app().preview_zoom().drawn.min - drawn.min;
    assert!((moved - eframe::egui::vec2(80.0, 40.0)).length() < 1.0, "{moved:?}");
    window.drag_through(
        center,
        &[
            center + eframe::egui::vec2(400.0, 400.0),
            center + eframe::egui::vec2(4000.0, 4000.0),
        ],
    );
    let drawn = window.app().preview_zoom().drawn;
    assert!((drawn.min - rect.min).length() < 1.0, "{drawn:?} in {rect:?}");
    assert!(drawn.expand(0.5).contains_rect(rect), "{drawn:?} covers {rect:?}");
    assert!(window.app().larger_view().is_none(), "a drag is no double click");

    // After a click on it the larger view's keys are its own: smaller, to fit, larger, and Shift with an arrow
    // key moves it.
    window.harness.get_by_role_and_label(Role::Image, preview).click();
    window.harness.step();
    let level = window.preview_level();
    window.key_with(Modifiers::COMMAND, Key::Minus);
    assert_ne!(window.preview_level(), level);
    window.key_with(Modifiers::COMMAND, Key::Num0);
    assert_eq!(window.preview_level(), "Fit");
    assert!(!window.enabled(fit));
    for _ in 0..8 {
        window.key_with(Modifiers::COMMAND, Key::Plus);
    }
    assert!(window.preview_level().starts_with("× "), "{}", window.preview_level());
    let drawn = window.app().preview_zoom().drawn;
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    let moved = window.app().preview_zoom().drawn.min - drawn.min;
    assert!((moved - eframe::egui::vec2(-120.0, 0.0)).length() < 1.0, "{moved:?}");
    assert_eq!(
        window.harness.ctx.zoom_factor(),
        1.0,
        "the window is as large as it was"
    );
    let selected = |window: &Window| {
        let cells = window.cells();
        let selected: Vec<_> = cells.iter().filter(|(_, selected)| *selected).collect();
        selected
            .iter()
            .map(|(label, _)| label.split(", ").next().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        selected(&window),
        ["IMG_00002.jpg"],
        "Shift with Right moved the photo, not the selection"
    );
    // Another key is the photos' again, in the same press: Right selects the next photo, which is fitted.
    window.key(Key::ArrowRight);
    window.until_previewed(2);
    assert_eq!(selected(&window), ["IMG_00003.jpg"]);
    assert_eq!(window.preview_level(), "Fit");
    window.key(Key::ArrowLeft);
    window.until_previewed(1);
    assert_eq!(
        window.preview_level(),
        "Fit",
        "a photo is shown fitted when it is chosen again"
    );

    // "Zoom to fit" fits it.
    window.wheel_at(place, 120.0);
    assert!(window.preview_level().starts_with("× "));
    window.all_are_named("the preview zoomed");
    window.click(fit);
    assert_eq!(window.preview_level(), "Fit");
    assert!(!window.enabled(fit));

    // A double click opens the larger view, zoomed or not, as it did; beside it the preview is fitted and not
    // zoomed (the view shows the photo larger), and it stays fitted when the view is closed.
    window.wheel_at(place, 120.0);
    assert!(window.preview_level().starts_with("× "));
    window.double_click_at(place, Modifiers::NONE);
    window.until("the larger view is open", |app| app.larger_view().is_some());
    window.until("the preview is fitted", |app| app.preview_zoom().level == "Fit");
    window.key(Key::Escape);
    window.until("the larger view is closed", |app| app.larger_view().is_none());
    window.until_previewed(1);
    assert_eq!(window.preview_level(), "Fit");

    // In a low window the panel scrolls: the wheel over the preview zooms it and does not scroll the panel,
    // over the name of the box it scrolls the panel.
    window.resize(900.0, 560.0);
    let rect = window.rect_of(Role::Image, preview);
    let place = rect.center();
    window.wheel_at(place, 240.0);
    let zoomed = window.preview_level();
    assert!(zoomed.starts_with("× "), "{zoomed}");
    window.wheel_at(place, -60.0);
    assert_ne!(window.preview_level(), zoomed, "zoomed out a step");
    assert!(window.preview_level().starts_with("× "));
    assert_eq!(window.rect_of(Role::Image, preview), rect, "the panel did not scroll");
    let name = window.rect_of(Role::Button, "Preview box");
    window.wheel_at(name.center(), -60.0);
    let scrolled = window.rect_of(Role::Image, preview);
    assert!(
        scrolled.top() < rect.top() - 10.0,
        "the panel scrolled: {rect:?} {scrolled:?}"
    );
}
