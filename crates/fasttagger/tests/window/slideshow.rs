//! The slideshow, as FPT has it (SPEC.md §3.2): Space, its keys and buttons, the captions,
//! Ctrl-F to the Fast Tagger and back, the export as numbered JPEGs, and its settings, in the light and
//! in the dark look.

use super::settings::{in_both_looks, start_in};
use super::*;
use fasttagger::slideshow::SlideshowView;
use fasttagger_core::engine::{CaptionPlace, SlideshowSettings};
use fasttagger_core::thumbs::{FULL, Picture, picture};

/// Saves these settings of the slideshow, with what else is saved.
fn show_settings(data: &Path, slideshow: SlideshowSettings) {
    let mut engine = Engine::open(data).unwrap();
    let settings = Settings {
        slideshow,
        ..engine.settings().clone()
    };
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
}

/// Stages a value of a field for a photo, as another window would.
fn stage_value(data: &Path, photo: &Path, field: &str, text: &str) {
    let engine = Engine::open(data).unwrap();
    let request = StageRequest {
        files: vec![photo.to_path_buf()],
        field_id: field.to_string(),
        text: text.to_string(),
    };
    assert_eq!(engine.stage(&request).unwrap().staged.len(), 1);
}

/// The caption is the Caption field and the keywords; it waits on the first slide and has its buttons.
fn waiting() -> SlideshowSettings {
    SlideshowSettings {
        caption_fields: vec!["caption".to_string(), "keywords".to_string()],
        auto_start: false,
        controls: true,
        seconds: 1,
        ..SlideshowSettings::default()
    }
}

impl Window {
    fn slides(&self) -> SlideshowView {
        self.app().slideshow().expect("the slideshow is open")
    }

    /// Waits until the slideshow shows the picture of this photo at this place.
    fn until_slide(&mut self, name: &str, position: &str) {
        let (name, position) = (name.to_string(), position.to_string());
        self.until(&format!("{name} is slide {position}"), move |app| {
            app.slideshow()
                .is_some_and(|show| show.name == name && show.position == position && show.settings.is_some())
                && app.larger_view().is_some_and(|view| view.size.is_some())
        });
    }

    fn until_slide_caption(&mut self, caption: &str) {
        let since = Instant::now();
        while self.app().slideshow().and_then(|show| show.caption).as_deref() != Some(caption) {
            let now = self.app().slideshow();
            assert!(since.elapsed() < WAIT, "the caption is not {caption:?}: {now:?}");
            self.turn_for(Duration::from_millis(5));
        }
    }

    /// The selection, the page, what is pending and the photos are as they were.
    fn slideshow_left_all(&mut self, selection: &[usize], pending: usize, originals: &[(PathBuf, Vec<u8>)]) {
        assert!(self.app().slideshow().is_none() && self.app().larger_view().is_none());
        self.turn_for(Duration::from_millis(100));
        assert_eq!(self.app().selection(), selection);
        assert_eq!(self.app().page(), Page::Browse);
        assert_eq!(self.app().pending_count(), pending);
        for (path, bytes) in originals {
            assert!(&std::fs::read(path).unwrap() == bytes, "{} was changed", path.display());
        }
    }

    fn slideshow_originals(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let entries = self.app().entries();
        entries
            .iter()
            .map(|entry| (entry.path.clone(), std::fs::read(&entry.path).unwrap()))
            .collect()
    }
}

#[test]
fn space_shows_the_selected_photos_with_their_captions_and_its_keys_step_play_zoom_and_end_it() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        put_photo(photos.path(), "IMG_00004.jpg", 4, &["heron", "reed"]);
        show_settings(data.path(), waiting());
        stage_value(data.path(), &first, "caption", "Lazy day on the beach");
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        let originals = window.slideshow_originals();

        // Space on the photos: the selected ones, in the order of the grid.
        window.click_photo("IMG_00004.jpg", Modifiers::NONE);
        window.click_photo("IMG_00001.jpg", Modifiers::COMMAND);
        window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
        window.until("they are read", App::is_read);
        let pending = window.app().pending_count();
        window.key(Key::Space);
        window.until_slide("IMG_00001.jpg", "1 of 3");
        // The staged caption and the keywords of the file, one line each.
        window.until_slide_caption("Lazy day on the beach\nriver");
        assert!(
            window.says("Lazy day on the beach"),
            "a screen reader finds the caption"
        );
        let slides = window.slides();
        assert!(!slides.playing, "it waits, as the settings say");
        assert_eq!(slides.settings, Some(waiting()));
        assert!(!window.has(Role::Button, "Write Changed Metadata"), "the whole window");
        window.all_are_named("the slideshow");
        // What is typed goes nowhere, and nothing is staged from here.
        window.text("x");
        window.key_with(Modifiers::COMMAND, Key::S);

        // Right and Left go from slide to slide and stop at the ends while it waits.
        window.key(Key::ArrowRight);
        window.until_slide("IMG_00003.jpg", "2 of 3");
        window.until_slide_caption("");
        window.key(Key::ArrowRight);
        window.until_slide("IMG_00004.jpg", "3 of 3");
        window.until_slide_caption("heron; reed");
        window.key(Key::ArrowRight);
        window.turn_for(Duration::from_millis(100));
        assert_eq!(window.slides().position, "3 of 3", "the last slide stays");
        assert!(!window.enabled("Next photo"));
        window.click("Previous photo");
        window.until_slide("IMG_00003.jpg", "2 of 3");
        window.key(Key::ArrowLeft);
        window.key(Key::ArrowLeft);
        window.until_slide("IMG_00001.jpg", "1 of 3");

        // Up plays: each slide is seen for its second, and after the last the first comes again, with a
        // note.
        window.key(Key::ArrowUp);
        assert!(window.slides().playing);
        window.until_slide("IMG_00003.jpg", "2 of 3");
        window.until_slide("IMG_00004.jpg", "3 of 3");
        window.until("it starts again", |app| {
            app.slideshow()
                .is_some_and(|show| show.position == "1 of 3" && !show.alert.is_empty())
        });
        assert!(window.says("From the first photo again"));
        // Down waits, Space and the button do the other.
        window.key(Key::ArrowDown);
        let at = window.slides().position;
        window.turn_for(Duration::from_millis(300));
        assert!(!window.slides().playing);
        assert_eq!(window.slides().position, at, "it waits");
        window.key(Key::Space);
        assert!(window.slides().playing);
        window.click("Pause");
        assert!(!window.slides().playing);
        window.click("Play");
        assert!(window.slides().playing);
        window.key(Key::Space);
        assert!(!window.slides().playing);

        // + zooms, the button and a double click go back to fit.
        let name = window.slides().name;
        window.until_slide(&name, &window.slides().position);
        window.text("+");
        assert_ne!(window.app().larger_view().unwrap().zoom, "Fit");
        window.click("Zoom to fit");
        assert_eq!(window.app().larger_view().unwrap().zoom, "Fit");

        // Esc ends it; nothing was selected, staged, written or changed.
        window.key(Key::Escape);
        window.slideshow_left_all(&[0, 2, 3], pending, &originals);

        // By the menu, and the button ends it.
        window.click("Menu");
        window.click("Slideshow");
        window.until_slide("IMG_00001.jpg", "1 of 3");
        window.click("Back to the photos");
        window.slideshow_left_all(&[0, 2, 3], pending, &originals);
    });
}

#[test]
fn a_new_installation_waits_on_the_first_slide_with_its_buttons_and_the_caption_below_it() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.click_photo("IMG_00002.jpg", Modifiers::SHIFT);
    window.key(Key::Space);
    window.until_slide("IMG_00001.jpg", "1 of 2");
    let show = window.slides();
    assert!(!show.playing, "FPT 4.3's new installation has no auto start");
    assert!(window.has(Role::Button, "Play"), "and its buttons");
    let settings = show.settings.expect("the slide has its settings");
    assert_eq!(
        (
            settings.caption_fields.as_slice(),
            settings.caption_share,
            settings.caption_place,
            settings.overlay,
            settings.font_size,
            settings.seconds
        ),
        (
            ["caption".to_string()].as_slice(),
            30,
            CaptionPlace::Below,
            false,
            14,
            4
        ),
        "the values of FPT 4.3's new installation, with FastTagger's Caption field"
    );
    window.key(Key::Escape);
    assert!(window.app().slideshow().is_none());
}

/// In the full screen of a Mac, with FPT 4.3's new installation (the caption below the photo, 30 % of the
/// screen, beside it): a slide with a caption leaves the band below the photo to it, and a slide whose
/// caption has no line has the whole screen above the buttons, with no empty band below the photo.
#[test]
fn a_slide_without_a_caption_leaves_no_empty_band_below_the_photo() {
    let data = tempfile::tempdir().unwrap();
    let (photos, first) = tagged_folder();
    stage_value(data.path(), &first, "caption", "Lazy day");
    let mut window = start(data.path());
    window.harness.set_size(eframe::egui::vec2(1512.0, 982.0));
    window.open(photos.path());
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.click_photo("IMG_00002.jpg", Modifiers::SHIFT);
    window.key(Key::Space);
    window.until_slide("IMG_00001.jpg", "1 of 2");
    window.until_slide_caption("Lazy day");
    window.turn_for(Duration::from_millis(60));
    let screen = window.harness.ctx.content_rect();
    let rect = |window: &Window, role, label: &str| window.harness.get_by_role_and_label(role, label).rect();
    // The bar of the buttons has a margin of 6 points above them (and the button's own of 1).
    let bar = rect(&window, Role::Button, "Back to the photos").top() - 6.0;
    let on_bar = |bottom: f32| bottom <= bar + 0.5 && bar - bottom < 2.0;
    let ground = rect(&window, Role::Image, "The photo IMG_00001.jpg");
    let band = rect(&window, Role::Label, "Lazy day");
    assert_eq!(ground.top(), screen.top());
    assert!(
        (ground.bottom() - band.top()).abs() < 0.5,
        "{ground:?} is above {band:?}"
    );
    assert!(on_bar(band.bottom()), "{band:?} is on the bar at {bar}");
    let share = band.height() / (band.bottom() - screen.top());
    assert!((share - 0.3).abs() < 0.01, "the caption has 30 %: {share}");
    window.fitted_in("IMG_00001.jpg", ground, "a slide with a caption");

    window.key(Key::ArrowRight);
    window.until_slide("IMG_00002.jpg", "2 of 2");
    window.until_slide_caption("");
    window.turn_for(Duration::from_millis(60));
    let ground = rect(&window, Role::Image, "The photo IMG_00002.jpg");
    assert_eq!(ground.top(), screen.top());
    assert!(on_bar(ground.bottom()), "{ground:?} goes down to the bar at {bar}");
    assert!(!window.says("Lazy day"), "no caption, and no band for it");
    window.fitted_in("IMG_00002.jpg", ground, "a slide without a caption");
    window.key(Key::Escape);
    assert!(window.app().slideshow().is_none());
}

#[test]
fn it_plays_from_the_start_without_buttons_and_one_photo_is_a_slideshow_too() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    show_settings(
        data.path(),
        SlideshowSettings {
            seconds: 1,
            auto_start: true,
            controls: false,
            ..SlideshowSettings::default()
        },
    );
    let mut window = start(data.path());
    window.open(photos.path());
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.click_photo("IMG_00003.jpg", Modifiers::SHIFT);
    window.key(Key::Space);
    window.until_slide("IMG_00002.jpg", "1 of 2");
    assert!(window.slides().playing, "it plays from the start");
    assert!(!window.has(Role::Button, "Pause"), "no buttons");
    window.until_slide("IMG_00003.jpg", "2 of 2");
    window.until_slide("IMG_00002.jpg", "1 of 2");
    window.key(Key::Escape);
    assert!(window.app().slideshow().is_none());

    // One photo: it stays, also while it plays.
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.key(Key::Space);
    window.until_slide("IMG_00001.jpg", "1 of 1");
    window.turn_for(Duration::from_millis(300));
    assert_eq!(window.slides().position, "1 of 1");
    // Without buttons, the Back button of the mouse ends it, as Esc does.
    let middle = window.harness.ctx.content_rect().center();
    window.mouse_back(middle);
    assert!(window.app().slideshow().is_none());
}

#[test]
fn ctrl_f_tags_the_slide_in_the_fast_tagger_and_the_slideshow_goes_on_after_it() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    show_settings(
        data.path(),
        SlideshowSettings {
            caption_fields: vec!["keywords".to_string()],
            seconds: 3600,
            auto_start: true,
            ..SlideshowSettings::default()
        },
    );
    let mut window = start(data.path());
    window.open(photos.path());
    let originals = window.slideshow_originals();
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
    window.key(Key::Space);
    window.until_slide("IMG_00001.jpg", "1 of 2");
    assert!(window.slides().playing);

    // Ctrl-F: the Fast Tagger goes through the slides from this one.
    window.key_with(Modifiers::COMMAND, Key::F);
    assert_eq!(window.app().page(), Page::FastTagger);
    assert!(window.app().slideshow_waits());
    window.until("the slide can be tagged", |app| {
        app.fast_tagger()
            .is_some_and(|fast| fast.can_edit && fast.name == "IMG_00001.jpg" && fast.position == "1 of 2")
    });
    window.text(" heron");
    window.key(Key::Enter);
    window.until("the next slide can be tagged", |app| {
        app.fast_tagger()
            .is_some_and(|fast| fast.can_edit && fast.name == "IMG_00003.jpg" && fast.position == "2 of 2")
    });
    window.until("it is staged", |app| app.pending_count() == 1);
    // Esc: the slideshow goes on, playing, at the photo where the Fast Tagger was, and its caption has
    // what was staged.
    window.key(Key::Escape);
    window.until_slide("IMG_00003.jpg", "2 of 2");
    assert!(window.slides().playing && !window.app().slideshow_waits());
    window.key(Key::ArrowLeft);
    window.until_slide("IMG_00001.jpg", "1 of 2");
    window.until_slide_caption("river; heron");
    window.key(Key::Escape);
    // The slides are selected as before, and nothing was written.
    window.slideshow_left_all(&[0, 2], 1, &originals);

    // From another page than the photos it does not come back.
    window.key(Key::Space);
    window.until_slide("IMG_00001.jpg", "1 of 2");
    window.key_with(Modifiers::COMMAND, Key::F);
    window.until("the Fast Tagger is open", |app| app.page() == Page::FastTagger);
    window.key_with(Modifiers::COMMAND, Key::Comma);
    window.until("the settings are open", |app| app.page() == Page::Settings);
    assert!(window.app().slideshow().is_none() && !window.app().slideshow_waits());
}

/// The colours of a picture's pixels in a rectangle: how many are nearly black, nearly white, and the
/// others.
fn tally(picture: &Picture, left: u32, top: u32, right: u32, bottom: u32) -> (usize, usize, usize) {
    let (mut black, mut white, mut other) = (0, 0, 0);
    for y in top..bottom {
        for x in left..right {
            let at = ((y * picture.width + x) * 3) as usize;
            let [r, g, b] = [picture.rgb[at], picture.rgb[at + 1], picture.rgb[at + 2]];
            if r.max(g).max(b) < 40 {
                black += 1;
            } else if r.min(g).min(b) > 200 {
                white += 1;
            } else {
                other += 1;
            }
        }
    }
    (black, white, other)
}

#[test]
fn export_writes_the_slides_with_their_captions_as_numbered_jpegs_into_a_new_folder() {
    let data = tempfile::tempdir().unwrap();
    let (photos, first) = tagged_folder();
    std::fs::write(photos.path().join("IMG_00004.jpg"), b"not a picture").unwrap();
    let out = tempfile::tempdir().unwrap();
    // The caption below the photo, a fifth of the slide.
    show_settings(
        data.path(),
        SlideshowSettings {
            caption_fields: vec!["caption".to_string()],
            caption_place: CaptionPlace::Below,
            overlay: false,
            caption_share: 20,
            font_size: 40,
            ..SlideshowSettings::default()
        },
    );
    stage_value(data.path(), &first, "caption", "Lazy day");
    let mut window = start_with(data.path(), picks(out.path()), no_file(), None);
    window.open(photos.path());
    let originals = window.slideshow_originals();
    let pending = window.app().pending_count();
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.click_photo("IMG_00004.jpg", Modifiers::SHIFT);
    window.click("Menu");
    window.click("Export Slideshow…");
    window.until("the export ended", |app| {
        app.export().is_some_and(|export| !export.running)
    });
    let export = window.app().export().unwrap().clone();
    let folder = out.path().join("Slideshow");
    assert_eq!(export.folder, folder);
    assert_eq!((export.slides, export.written, export.stopped.as_str()), (4, 3, ""));
    assert_eq!(export.left_out.len(), 1);
    assert!(export.left_out[0].0.ends_with("IMG_00004.jpg"));
    assert!(window.says("The slideshow was exported: 3 slides in"));
    assert!(window.says("Left out because it cannot be read: IMG_00004.jpg"));
    assert_eq!(names_in(&folder), ["0000.jpg", "0001.jpg", "0002.jpg"]);
    if let Some(dir) = std::env::var_os("FASTTAGGER_SCREENSHOT_DIR") {
        // To look at; never committed.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            folder.join("0000.jpg"),
            Path::new(&dir).join("slideshow-export-0000.jpg"),
        )
        .unwrap();
    }

    // Each is a JPEG of the window's size: the photo in the upper part, the caption below it.
    let slides: Vec<Picture> = names_in(&folder)
        .iter()
        .map(|name| picture(&folder.join(name), FULL).unwrap())
        .collect();
    for slide in &slides {
        assert_eq!((slide.width, slide.height), (1400, 900));
    }
    let band = 900 - 900 / 5;
    let (black, white, _) = tally(&slides[0], 0, band, 1400, 900);
    assert!(
        white > 200 && black > 100_000,
        "the caption is written: {white} white, {black} black"
    );
    // The photo is in the middle of what the caption leaves, as large as it fits, as the slideshow draws
    // it. A slide without a caption has no band: the photo has the whole slide.
    let heights = [band, 900, 900];
    for ((slide, name), high) in slides
        .iter()
        .zip(["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"])
        .zip(heights)
    {
        let photo = picture(&photos.path().join(name), FULL).unwrap();
        let (width, height) = (high * 4 / 3, high);
        let left = (1400 - width) / 2;
        let (_, _, colour) = tally(slide, left + 4, 4, left + width - 4, height - 4);
        assert!(
            colour + 100 > ((width - 8) * (height - 8)) as usize / 2,
            "{name} is drawn"
        );
        // Down to its own bottom edge: no empty band is left below it.
        let (_, _, colour) = tally(slide, left + 4, height - 40, left + width - 4, height - 4);
        assert!(
            colour + 100 > ((width - 8) * 36) as usize / 2,
            "{name} is drawn down to {height}"
        );
        let (black, _, _) = tally(slide, 0, 0, left - 4, high);
        assert_eq!(
            black,
            ((left - 4) * high) as usize,
            "{name}: beside the photo the ground"
        );
        // The middle of the slide has the colour of the middle of the photo.
        let middle = |p: &Picture, x: u32, y: u32| {
            let at = ((y * p.width + x) * 3) as usize;
            [p.rgb[at], p.rgb[at + 1], p.rgb[at + 2]]
        };
        let (a, b) = (middle(slide, 700, high / 2), middle(&photo, 80, 60));
        for (a, b) in a.iter().zip(b) {
            assert!(a.abs_diff(b) < 24, "{name}: {a} and {b}");
        }
    }

    // Again: another new folder, and the first one stays as it is.
    let kept: Vec<Vec<u8>> = names_in(&folder)
        .iter()
        .map(|name| std::fs::read(folder.join(name)).unwrap())
        .collect();
    window.click("Menu");
    window.click("Export Slideshow…");
    window.until("the second export ended", |app| {
        app.export()
            .is_some_and(|export| !export.running && export.folder.ends_with("Slideshow 2"))
    });
    assert_eq!(names_in(&out.path().join("Slideshow 2")).len(), 3);
    let again: Vec<Vec<u8>> = names_in(&folder)
        .iter()
        .map(|name| std::fs::read(folder.join(name)).unwrap())
        .collect();
    assert!(again == kept);
    window.slideshow_left_all(&[0, 1, 2, 3], pending, &originals);
}

#[test]
fn an_export_of_many_slides_goes_in_parts_and_can_be_stopped() {
    // More slides than the export asks the captions of at once, so that it goes in parts.
    const SLIDES: usize = 20;
    // A slide is as large as the window. A debug build draws and encodes a slide of the full window
    // in more than a second, so the export of all the slides is made in a small window.
    const SMALL: [f32; 2] = [480.0, 300.0];
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), SLIDES as u32, 0).unwrap();
    let out = tempfile::tempdir().unwrap();
    show_settings(
        data.path(),
        SlideshowSettings {
            caption_fields: Vec::new(),
            ..SlideshowSettings::default()
        },
    );
    let mut window = start_with(data.path(), picks(out.path()), no_file(), None);
    window.open(photos.path());
    window.click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.key_with(Modifiers::COMMAND, Key::A);
    window.harness.set_size(eframe::egui::Vec2::from(SMALL));
    window.turn_for(Duration::from_millis(100));
    window.click("Menu");
    window.click("Export Slideshow…");
    window.until("it ended", |app| app.export().is_some_and(|export| !export.running));
    let folder = out.path().join("Slideshow");
    let names = names_in(&folder);
    assert_eq!(names.len(), SLIDES);
    assert_eq!(names[0], "0000.jpg");
    assert_eq!(names[SLIDES - 1], format!("{:04}.jpg", SLIDES - 1));
    assert_eq!(window.app().export().unwrap().written, SLIDES);
    let slide = picture(&folder.join("0000.jpg"), FULL).unwrap();
    assert_eq!(
        [slide.width as f32, slide.height as f32],
        SMALL,
        "a slide is as large as the window"
    );

    // Stopped, it writes no more after the slide that it is at. The slides are as large as the
    // window of the other tests again, so that the export is still at work when it is stopped.
    window.harness.set_size(eframe::egui::vec2(1400.0, 900.0));
    window.turn_for(Duration::from_millis(100));
    window.click("Menu");
    window.click("Export Slideshow…");
    window.until("it has begun", |app| {
        app.export().is_some_and(|export| export.written >= 1)
    });
    window.click("Stop the export");
    let export = window.app().export().unwrap().clone();
    assert!(!export.running && export.stopped == "Stopped.");
    window.turn_for(Duration::from_millis(500));
    let written = names_in(&out.path().join("Slideshow 2")).len();
    assert!(
        written < SLIDES && written <= export.written + 1,
        "{written} after {}",
        export.written
    );
    assert!(window.says("The slideshow export ended after"));
}

#[test]
fn the_slideshow_settings_are_edited_and_saved_on_their_page() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let mut window = start_in(theme, data.path(), no_file());
        window.key_with(Modifiers::COMMAND, Key::Comma);
        window.until("the settings are there", |app| app.settings().draft().is_some());
        window.click("Slideshow");
        window.all_are_named("the slideshow settings");
        assert!(window.ticked("Caption from Caption"), "the default caption");
        window.tick("Caption from Caption");
        window.tick("Caption from Title");
        window.tick("Caption from City");
        window.click_role(Role::RadioButton, "Above", Modifiers::NONE);
        window.tick("Over the photo, on a dark band");
        window.tick("Plays from the start (else it waits on the first photo)");
        window.tick("Buttons at the bottom of the slideshow");
        window.click("Save");
        window.until("it is saved", |app| !app.settings().is_changed());
        let saved = Engine::open(data.path()).unwrap().settings().slideshow.clone();
        assert_eq!(
            saved,
            SlideshowSettings {
                caption_fields: vec!["title".to_string(), "city".to_string()],
                caption_place: CaptionPlace::Above,
                overlay: true,
                auto_start: true,
                controls: false,
                ..SlideshowSettings::default()
            }
        );
    });
}
