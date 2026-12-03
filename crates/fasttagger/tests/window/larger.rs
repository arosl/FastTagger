//! The larger photo view, FPT's single-image view (SPEC.md §3.2), with Ctrl-O (§3.8).

use super::*;
use eframe::egui::epaint::MarginF32;
use eframe::egui::{PointerButton, Pos2, Rect, SafeAreaInsets, Theme, ViewportId, pos2, vec2};
use fasttagger::photo::LargerView;

impl Window {
    fn view(&self) -> LargerView {
        self.app().larger_view().expect("the larger view is open")
    }

    fn is_viewing(&self) -> bool {
        self.app().larger_view().is_some()
    }

    /// Waits until the view shows the picture of this photo.
    fn until_viewed(&mut self, name: &str) {
        let wanted = name.to_string();
        self.until(&format!("{name} is in the larger view"), move |app| {
            app.larger_view()
                .is_some_and(|view| view.name == wanted && view.size.is_some() && view.note.is_empty())
        });
    }

    fn until_view_note(&mut self, start: &'static str) {
        self.until(start, move |app| {
            app.larger_view().is_some_and(|view| view.note.starts_with(start))
        });
        assert!(self.says(start), "a screen reader finds the note too");
    }

    fn until_full(&mut self) {
        self.until("it is at 100 %", |app| {
            app.larger_view()
                .is_some_and(|view| view.full.is_some() && view.note.is_empty())
        });
    }

    fn ctrl_o(&mut self) {
        self.key_with(Modifiers::COMMAND, Key::O);
    }

    /// A double click, also on the Preview box (`boxes.rs`).
    pub(super) fn double_click_at(&mut self, at: Pos2, modifiers: Modifiers) {
        // Every event is a frame of its own here, and a frame is a quarter of a second.
        let context = self.harness.ctx.clone();
        let delay = |seconds| context.options_mut(|options| options.input_options.max_double_click_delay = seconds);
        for _ in 0..4 {
            self.harness.step();
        }
        delay(2.5);
        self.harness.event(Event::PointerMoved(at));
        self.harness.event(Event::ModifiersChanged(modifiers));
        for pressed in [true, false, true, false] {
            self.harness.event(Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            });
        }
        self.harness.event(Event::ModifiersChanged(Modifiers::NONE));
        self.harness.step();
        delay(0.3);
        self.harness.step();
    }

    fn double_click_photo(&mut self, name: &str, modifiers: Modifiers) {
        let label = self.cell_says(name);
        let at = self
            .harness
            .get_by_role_and_label(Role::ListBoxOption, &label)
            .rect()
            .center();
        self.double_click_at(at, modifiers);
    }

    fn picture_middle(&self, name: &str) -> Pos2 {
        let label = format!("The photo {name}");
        self.harness.get_by_role_and_label(Role::Image, &label).rect().center()
    }

    /// The Back button of a mouse (on Windows XButton1), pressed and released over this place.
    pub(super) fn mouse_back(&mut self, at: Pos2) {
        self.harness.event(Event::PointerMoved(at));
        for pressed in [true, false] {
            self.harness.event(Event::PointerButton {
                pos: at,
                button: PointerButton::Extra1,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        self.harness.step();
    }

    /// "Back to the photos" is in the view's bar, on screen as a whole, before every other button of the
    /// bar (at their left, or above them where they have a row of their own) and over none of them, and
    /// above the photo.
    fn back_comes_first(&self, name: &str, place: &str) {
        let back = self.harness.get_by_role_and_label(Role::Button, "Back to the photos");
        assert!(!back.accesskit_node().is_disabled(), "{place}: it can be used");
        let back = back.rect();
        let screen = self.harness.ctx.content_rect();
        assert!(
            screen.contains_rect(back),
            "{place}: {back:?} is on the screen {screen:?}"
        );
        for other in ["Previous photo", "Next photo", "Zoom to fit", "Zoom to 100 %"] {
            let rect = self.harness.get_by_role_and_label(Role::Button, other).rect();
            assert!(
                (back.right() < rect.left() || back.bottom() < rect.top()) && !back.intersects(rect),
                "{place}: {back:?} comes before {other} {rect:?}"
            );
        }
        let photo = self
            .harness
            .get_by_role_and_label(Role::Image, &format!("The photo {name}"))
            .rect();
        assert!(back.bottom() <= photo.top(), "{place}: it covers nothing of the photo");
    }

    fn appearance(&mut self, theme: Theme) {
        self.click("Menu");
        self.click_role(
            Role::RadioButton,
            if theme == Theme::Dark { "Dark" } else { "Light" },
            Modifiers::NONE,
        );
        self.key(Key::Escape);
        self.harness.step();
        assert_eq!(self.harness.ctx.theme(), theme);
    }
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// The photos of the scenarios: the second is larger than the window and turned, the fourth is no
/// picture, and the fifth can be shown reduced only.
fn photos_to_view() -> tempfile::TempDir {
    let (photos, _) = tagged_folder();
    let put = |name: &str, spec: &synth::JpegSpec| {
        std::fs::write(photos.path().join(name), synth::jpeg(spec).unwrap()).unwrap();
    };
    put(
        "IMG_00002.jpg",
        &synth::JpegSpec {
            width: 2400,
            height: 2000,
            seed: 9,
            segments: vec![synth::exif_segment(6, None).unwrap()],
            ..synth::JpegSpec::default()
        },
    );
    std::fs::write(photos.path().join("IMG_00004.jpg"), b"not a picture").unwrap();
    put(
        "IMG_00005.jpg",
        &synth::JpegSpec {
            width: 16_400,
            height: 64,
            ..synth::JpegSpec::default()
        },
    );
    photos
}

/// In the whole window, as a double click on a photo of the grid opens it: opened and closed by each way,
/// it steps through the folder, zooms and pans, and leaves the selection, what is staged, what is ticked
/// and the photos as they are. (Beside the keyword panel: [`ctrl_o_shows_the_photo_beside_the_keywords`].)
fn the_view_opens_steps_zooms_and_closes(theme: Theme) {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\nvalley\n", Options::default());
    let photos = photos_to_view();
    let mut window = start(data.path());
    window.harness.input_mut().max_texture_side = Some(8192);
    window.open(photos.path());
    window.appearance(theme);
    let originals: Vec<Vec<u8>> = window.app().entries().iter().map(|entry| read(&entry.path)).collect();

    // One edit is staged, another is ticked and not staged.
    window.select("IMG_00003.jpg");
    window.tick("glacier");
    // The photo gets a row for the paths and one for the flat field.
    window.stage(2);
    window.tick("valley");
    let ticked = window.app().difference();
    assert!(!ticked.0.is_empty());
    let unchanged = |window: &mut Window, what: &str| {
        assert!(!window.is_viewing(), "{what}");
        window.turn_for(Duration::from_millis(150));
        let app = window.app();
        assert_eq!(app.selection(), [2], "{what}");
        assert_eq!(app.page(), Page::Browse, "{what}");
        assert_eq!(app.difference(), ticked, "{what}");
        assert_eq!(app.pending_count(), 2, "{what}");
        for (entry, original) in app.entries().iter().zip(&originals) {
            assert!(&read(&entry.path) == original, "{} was changed ({what})", entry.name);
        }
    };

    // A double click on the photo that is selected, after something was typed into an entry box.
    window.go_into("Search the keyword lists");
    window.double_click_photo("IMG_00003.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00003.jpg");
    let view = window.view();
    assert_eq!((view.position.as_str(), view.size), ("3 of 5", Some((160, 120))));
    assert!(!view.beside);
    assert!(window.says("IMG_00003.jpg   3 of 5"));
    assert!(!window.has(Role::Button, "Write Changed Metadata"), "the whole window");
    assert!(!window.has(Role::TextInput, "Search the keyword lists"), "no panel");
    window.all_are_named("the larger view");
    // What is typed goes nowhere, and nothing is staged, searched for or written from here.
    window.text("x");
    window.key_with(Modifiers::COMMAND, Key::S);
    window.key_with(Modifiers::COMMAND, Key::F);
    window.key_with(Modifiers::COMMAND, Key::A);
    // Left and Up, Right and Down: the photo before and after, without the ends.
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00002.jpg");
    assert_eq!(window.view().size, Some((2000, 2400)), "turned as its orientation says");
    window.key(Key::ArrowUp);
    window.until_viewed("IMG_00001.jpg");
    assert!(!window.enabled("Previous photo") && window.enabled("Next photo"));
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00001.jpg");
    assert_eq!(window.app().selection(), [2], "the arrow keys do not select");
    window.key(Key::ArrowDown);
    window.until_viewed("IMG_00002.jpg");
    window.key(Key::Escape);
    unchanged(&mut window, "after Esc");
    assert_eq!(window.box_holds("Search the keyword lists"), "");
    // Ctrl-O closes it too.
    window.double_click_photo("IMG_00003.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00003.jpg");
    window.ctrl_o();
    unchanged(&mut window, "after Ctrl-O");

    // By the buttons, with the pointer and with the keyboard alone.
    window.double_click_photo("IMG_00003.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00003.jpg");
    window.click("Next photo");
    // A photo that cannot be decoded says so, and has no 100 %; the one after it is shown.
    window.until_view_note("The photo cannot be shown: ");
    assert_eq!(window.view().name, "IMG_00004.jpg");
    assert_eq!(window.view().size, None);
    window.text("+");
    assert!(window.view().note.starts_with("The photo cannot be shown: "));
    assert!(!window.enabled("Zoom to 100 %") && !window.enabled("Zoom to fit"));
    window.click("Next photo");
    window.until_viewed("IMG_00005.jpg");
    assert!(!window.enabled("Next photo"), "the last one");
    assert_eq!(window.view().size.unwrap().0, 2560);
    // It has too many pixels for 100 %: it stays to fit, and the view says why.
    window.click("Zoom to 100 %");
    window.until_view_note("Not at 100 %: ");
    assert_eq!(window.view().full, None);
    assert!(window.view().size.is_some());
    // The keys work on after a button that cannot be used any more had the keyboard.
    window.key(Key::ArrowLeft);
    assert_eq!(window.view().name, "IMG_00004.jpg");
    window.click("Back to the photos");
    unchanged(&mut window, "after the button");
    window.double_click_photo("IMG_00003.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00003.jpg");
    let mut tabs = 0;
    while !window
        .harness
        .get_by_role_and_label(Role::Button, "Previous photo")
        .accesskit_node()
        .is_focused()
    {
        window.key(Key::Tab);
        tabs += 1;
        assert!(tabs < 8, "Tab comes to the buttons");
    }
    window.key(Key::Enter);
    window.until_viewed("IMG_00002.jpg");
    // Also with the keyboard on a button, the arrows step.
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00002.jpg");

    // 100 % starts in the middle, and the picture is moved by dragging and with the keyboard. No more
    // than what is on screen is handed to the graphics hardware.
    assert_eq!(window.view().zoom, "Fit");
    window.click("Zoom to 100 %");
    window.until_full();
    assert_eq!(window.view().size, Some((2000, 2400)));
    assert!(window.says("100 %") && window.view().zoom == "100 %");
    assert!(!window.enabled("Zoom to 100 %") && window.enabled("Zoom to fit"));
    let middle = |window: &Window| {
        let (x, y, _) = window.view().full.unwrap();
        (x.round(), y.round())
    };
    assert_eq!(middle(&window), (1000.0, 1200.0));
    let tiles = window.view().full.unwrap().2;
    assert!((4..=6).contains(&tiles), "{tiles} squares");
    let from = window.picture_middle("IMG_00002.jpg");
    window.harness.hover_at(from);
    window.harness.drag_at(from);
    window.harness.hover_at(from + vec2(60.0, 60.0));
    window.harness.hover_at(from + vec2(100.0, 100.0));
    window.harness.drop_at(from + vec2(100.0, 100.0));
    window.harness.step();
    assert_eq!(middle(&window), (900.0, 1100.0));
    assert!(window.is_viewing(), "a drag is no click");
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    assert_eq!(middle(&window), (1020.0, 1100.0));
    window.key_with(Modifiers::SHIFT, Key::ArrowUp);
    assert_eq!(middle(&window), (1020.0, 980.0));
    assert_eq!(window.view().name, "IMG_00002.jpg", "Shift and an arrow do not step");
    // Not past its edge.
    for _ in 0..20 {
        window.key_with(Modifiers::SHIFT, Key::ArrowUp);
        window.key_with(Modifiers::SHIFT, Key::ArrowLeft);
    }
    let corner = middle(&window);
    assert!(corner.0 < 750.0 && corner.1 < 500.0 && corner.1 > 300.0, "{corner:?}");
    window.click("Zoom to fit");
    assert_eq!((window.view().full, window.view().zoom.as_str()), (None, "Fit"));
    window.until_viewed("IMG_00002.jpg");
    window.click("Zoom to 100 %");
    window.until_full();
    // Another photo is shown to fit.
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    assert_eq!(window.view().full, None);
    // A photo that is smaller than the window is in the middle of it at 100 %.
    window.click("Zoom to 100 %");
    window.until_full();
    assert_eq!(middle(&window), (80.0, 60.0));
    window.key_with(Modifiers::SHIFT, Key::ArrowLeft);
    assert_eq!(middle(&window), (80.0, 60.0));
    // A double click closes it.
    let at = window.picture_middle("IMG_00003.jpg");
    window.double_click_at(at, Modifiers::NONE);
    unchanged(&mut window, "after a double click");
}

/// The larger view zooms, as FPT's does (SPEC.md §3.2): by the wheel and the pinch
/// around the pointer, and by the keys around the middle; from to fit up to 800 %.
#[test]
fn the_larger_view_zooms_by_the_wheel_the_pinch_and_the_keys() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_view();
    let mut window = start(data.path());
    window.harness.input_mut().max_texture_side = Some(8192);
    window.open(photos.path());
    window.select("IMG_00002.jpg");
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    let percent = |window: &Window| -> f32 {
        let zoom = window.view().zoom;
        let percent = zoom.strip_suffix(" %").expect("the level is in percent");
        percent.parse().unwrap()
    };
    let full = |window: &Window| window.view().full.unwrap();
    let middle = window.picture_middle("IMG_00002.jpg");
    // The pixel under a place of the window.
    let under = |window: &Window, place: Pos2| {
        let (x, y, _) = full(window);
        let away = (place - middle) / (percent(window) / 100.0);
        pos2(x + away.x, y + away.y)
    };
    let wheel = |window: &mut Window, place: Pos2, turned: f32, modifiers: Modifiers| {
        window.harness.hover_at(place);
        window.harness.event(Event::MouseWheel {
            unit: eframe::egui::MouseWheelUnit::Point,
            delta: vec2(0.0, turned),
            phase: eframe::egui::TouchPhase::Move,
            source: eframe::egui::MouseWheelSource::Unknown,
            modifiers,
        });
        for _ in 0..12 {
            window.harness.step();
        }
    };

    // To fit is as small as it gets, and nothing is read for it.
    let place = middle + vec2(150.0, -90.0);
    let height = (900.0 - middle.y) * 2.0;
    let fit = 100.0 * height / 2400.0;
    wheel(&mut window, place, -200.0, Modifiers::NONE);
    window.text("-");
    assert_eq!((window.view().zoom.as_str(), window.view().full), ("Fit", None));
    // The wheel zooms in around the pointer.
    wheel(&mut window, place, 120.0, Modifiers::NONE);
    window.until_full();
    let first = percent(&window);
    assert!(first > fit * 1.2 && first < 100.0, "{first} from {fit}");
    let before = under(&window, place);
    wheel(&mut window, place, 200.0, Modifiers::NONE);
    assert!(percent(&window) > first * 1.5, "{}", percent(&window));
    let after = under(&window, place);
    assert!(before.distance(after) < 12.0, "{before:?} {after:?}");
    // A pinch comes as a turn with Ctrl.
    let zoomed = percent(&window);
    wheel(&mut window, place, 60.0, Modifiers::COMMAND);
    assert!(percent(&window) > zoomed * 1.05, "{}", percent(&window));
    // The keys zoom around the middle and stop at 100 % on their way; the window stays as it is.
    let scale = window.harness.ctx.zoom_factor();
    window.key_with(Modifiers::COMMAND, Key::Num0);
    assert_eq!((window.view().zoom.as_str(), window.view().full), ("Fit", None));
    window.key_with(Modifiers::COMMAND, Key::Plus);
    window.until_full();
    assert!(percent(&window) > fit * 1.1, "{}", percent(&window));
    let mut stops = Vec::new();
    for _ in 0..20 {
        window.key_with(Modifiers::COMMAND, Key::Equals);
        stops.push(window.view().zoom);
    }
    assert!(stops.contains(&"100 %".to_string()), "{stops:?}");
    assert_eq!(stops.last().map(String::as_str), Some("800 %"));
    let (x, y, squares) = full(&window);
    assert_eq!((x.round(), y.round()), (1000.0, 1200.0));
    assert!((1..=4).contains(&squares), "{squares} squares");
    window.all_are_named("zoomed");
    // It is moved as far as it is dragged.
    window.harness.hover_at(middle);
    window.harness.drag_at(middle);
    window.harness.hover_at(middle + vec2(80.0, 0.0));
    window.harness.hover_at(middle + vec2(160.0, 80.0));
    window.harness.drop_at(middle + vec2(160.0, 80.0));
    window.harness.step();
    let (x, y, _) = full(&window);
    assert_eq!((x.round(), y.round()), (980.0, 1190.0));
    // Smaller again, down to fit. No more of it is there than is seen.
    let mut most = 0;
    for _ in 0..30 {
        window.key_with(Modifiers::COMMAND, Key::Minus);
        most = most.max(window.view().full.map_or(0, |(_, _, squares)| squares));
    }
    assert!((4..=9).contains(&most), "{most} squares");
    assert_eq!((window.view().zoom.as_str(), window.view().full), ("Fit", None));
    assert_eq!(
        window.harness.ctx.zoom_factor(),
        scale,
        "the window is as large as it was"
    );
    // FPT's keys do the same.
    window.text("+");
    window.until_full();
    window.text("=");
    assert!(percent(&window) > fit * 1.3);
    // Every photo begins to fit.
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00001.jpg");
    assert_eq!(window.view().zoom, "Fit");
    // A small photo is larger than 100 % when it fits, and gets no smaller than 100 %.
    window.text("-");
    window.until_full();
    for _ in 0..20 {
        window.text("-");
    }
    assert_eq!(window.view().zoom, "100 %");
    // One that cannot be shown pixel by pixel says so, and stays to fit.
    window.key_with(Modifiers::NONE, Key::Escape);
    window.select("IMG_00005.jpg");
    window.ctrl_o();
    window.until_viewed("IMG_00005.jpg");
    window.text("+");
    window.until_view_note("Not at 100 %: ");
    assert_eq!((window.view().zoom.as_str(), window.view().full), ("Fit", None));
}

#[test]
fn the_larger_view_opens_steps_zooms_and_closes_in_the_light_look() {
    the_view_opens_steps_zooms_and_closes(Theme::Light);
}

#[test]
fn the_larger_view_opens_steps_zooms_and_closes_in_the_dark_look() {
    the_view_opens_steps_zooms_and_closes(Theme::Dark);
}

/// Whether a change that names this keyword is staged for the photo of this name.
fn staged_for(data: &Path, name: &str, keyword: &str) -> bool {
    let pending = Engine::open(data).unwrap().pending().unwrap();
    pending
        .iter()
        .any(|op| Path::new(&op.path).ends_with(name) && format!("{:?}", op.action).contains(keyword))
}

/// Ctrl-O beside the keyword panel (SPEC.md §3.8): the
/// photo shown is the one selected, so a tick is staged for it; the arrow keys move the selection with
/// it; the panel keeps the keyboard where it has it; a double click fills the window; Esc goes back one
/// step at a time. Nothing is written.
fn ctrl_o_shows_the_photo_beside_the_keywords(theme: Theme) {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\nvalley\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.appearance(theme);
    let originals: Vec<Vec<u8>> = window.app().entries().iter().map(|entry| read(&entry.path)).collect();

    // Two photos are selected and something is ticked for them: Ctrl-O stages it for them, as a click
    // would, and the photo that was selected last is shown and selected alone.
    window.select("IMG_00001.jpg");
    window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
    window.until("both are read", |app| app.is_read() && app.selection() == [0, 2]);
    window.tick("glacier");
    window.ctrl_o();
    window.until_viewed("IMG_00003.jpg");
    let view = window.view();
    assert!(view.beside, "beside the panel");
    assert_eq!(view.position, "3 of 3");
    assert_eq!(window.app().selection(), [2]);
    window.until("it is staged", |app| {
        app.pending_count() == 4 && !app.is_staging() && app.is_read()
    });
    assert!(staged_for(data.path(), "IMG_00001.jpg", "glacier"));
    assert!(staged_for(data.path(), "IMG_00003.jpg", "glacier"));
    assert!(
        window.has(Role::TextInput, "Search the keyword lists"),
        "the panel is there"
    );
    assert!(
        !window.has(Role::Button, "Write Changed Metadata"),
        "the photos are not"
    );
    window.all_are_named("the larger view beside the keywords");

    // A tick is for the photo shown, and Ctrl-S stages it.
    window.tick("valley");
    assert_eq!(window.app().difference().0, ["valley"]);
    window.key_with(Modifiers::COMMAND, Key::S);
    window.until("it is staged", |app| {
        app.difference().0.is_empty() && !app.is_staging() && app.is_read()
    });
    assert!(staged_for(data.path(), "IMG_00003.jpg", "valley"));
    assert!(!staged_for(data.path(), "IMG_00001.jpg", "valley"));

    // Esc gives the keyboard to the photo; the arrow keys step and select. What was ticked for a photo is
    // staged for it when the next one is shown.
    window.key(Key::Escape);
    assert!(window.view().beside, "Esc only gave the keyboard to the photo");
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00002.jpg");
    assert_eq!(window.app().selection(), [1]);
    window.until("the photo is read", App::is_read);
    window.tick("valley");
    window.key(Key::Escape);
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    assert_eq!(window.app().selection(), [2]);
    window.until("it is staged", |app| {
        app.difference().0.is_empty() && !app.is_staging() && app.is_read()
    });
    assert!(staged_for(data.path(), "IMG_00002.jpg", "valley"));
    assert!(window.ticked("valley"), "the panel shows the photo shown");

    // An entry box of the panel keeps its keys, until Esc gives them to the photo.
    window.go_into("Search the keyword lists");
    window.text("gla");
    window.key(Key::ArrowLeft);
    assert_eq!(window.view().name, "IMG_00003.jpg");
    assert_eq!(window.box_holds("Search the keyword lists"), "gla");
    window.key(Key::Escape);
    assert!(window.is_viewing() && window.view().beside);
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00002.jpg");
    assert_eq!(window.app().selection(), [1]);
    // So does a click on the photo.
    window.go_into("Search the keyword lists");
    for _ in 0..3 {
        window.key(Key::Backspace);
    }
    assert_eq!(window.box_holds("Search the keyword lists"), "");
    assert_eq!(window.view().name, "IMG_00002.jpg");
    window.click_role(Role::Image, "The photo IMG_00002.jpg", Modifiers::NONE);
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");

    // A double click fills the window; the arrow keys still select. Esc goes back to the panel, and then
    // to the photos, where the photo shown is selected and the photos have the keyboard.
    let at = window.picture_middle("IMG_00003.jpg");
    window.double_click_at(at, Modifiers::NONE);
    assert!(!window.view().beside, "the whole window");
    assert!(!window.has(Role::TextInput, "Search the keyword lists"));
    window.all_are_named("the larger view in the whole window");
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00002.jpg");
    assert_eq!(window.app().selection(), [1]);
    window.key(Key::Escape);
    assert!(window.view().beside, "back beside the panel");
    assert_eq!(window.view().name, "IMG_00002.jpg");
    assert!(window.has(Role::TextInput, "Search the keyword lists"));
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    window.key(Key::Escape);
    assert!(!window.is_viewing());
    assert_eq!((window.app().page(), window.app().selection()), (Page::Browse, vec![2]));
    window.until("the photo is read", App::is_read);
    window.key(Key::ArrowLeft);
    assert_eq!(window.app().selection(), [1], "the photos have the keyboard");
    // A double click there goes back again too.
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    let at = window.picture_middle("IMG_00002.jpg");
    window.double_click_at(at, Modifiers::NONE);
    assert!(!window.view().beside);
    let at = window.picture_middle("IMG_00002.jpg");
    window.double_click_at(at, Modifiers::NONE);
    assert!(window.view().beside);
    // Ctrl-O closes it from the whole window, and "Back to the photos" from beside the panel.
    window.double_click_at(at, Modifiers::NONE);
    assert!(!window.view().beside);
    window.ctrl_o();
    assert!(!window.is_viewing());
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    window.click("Back to the photos");
    assert!(!window.is_viewing());
    // A double click on a photo of the grid fills the window at once, and Esc closes it.
    window.double_click_photo("IMG_00001.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00001.jpg");
    assert!(!window.view().beside);
    window.key(Key::Escape);
    assert!(!window.is_viewing());

    // While what is ticked cannot be staged, the photo stays, and with it the selection and the tick.
    window.until("the photo is read", App::is_read);
    window.ctrl_o();
    window.until_viewed("IMG_00001.jpg");
    window.tick("valley");
    window.key(Key::Escape);
    window.fill_queue();
    window.key(Key::ArrowRight);
    assert_eq!(window.view().name, "IMG_00001.jpg");
    assert_eq!(window.app().selection(), [0]);
    assert_eq!(window.app().difference().0, ["valley"]);
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00002.jpg");
    window.until("it is staged", |app| !app.is_staging() && app.is_read());
    assert!(staged_for(data.path(), "IMG_00001.jpg", "valley"));
    window.key(Key::Escape);
    assert!(!window.is_viewing());

    // The list of the keys says so.
    window.key(Key::F1);
    assert!(window.says("The larger photo beside the keywords, and back"));
    assert!(window.says("The photo fills the window; on a photo of the grid too"));
    assert!(window.says("Back, one step at a time"));
    window.key(Key::Escape);
    for (entry, original) in window.app().entries().iter().zip(&originals) {
        assert!(&read(&entry.path) == original, "{} was changed", entry.name);
    }
}

/// The way back to all the photos for a user of the mouse, who must not take the close button of the
/// window for it: "Back to the photos" is the first thing of the view's bar, in the smallest window, an
/// ordinary one, a maximised one and one on the whole screen, beside the panel and in the whole window.
/// It leaves the photos selected as Esc does. The Back button of the mouse is Esc: one step back.
fn the_way_back_to_the_photos_is_there_for_the_mouse(theme: Theme) {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\nvalley\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.appearance(theme);
    // The smallest window that main.rs allows, an ordinary one, a maximised one, and the whole screen.
    let sizes = [
        ("the smallest window", vec2(900.0, 560.0), false, false),
        ("an ordinary window", vec2(1400.0, 900.0), false, false),
        ("a maximised window", vec2(1920.0, 1040.0), true, false),
        ("the whole screen", vec2(2560.0, 1440.0), false, true),
    ];
    for (place, size, maximized, fullscreen) in sizes {
        window.harness.set_size(size);
        let root = window
            .harness
            .input_mut()
            .viewports
            .entry(ViewportId::ROOT)
            .or_default();
        (root.maximized, root.fullscreen) = (Some(maximized), Some(fullscreen));
        window.until("the photos are read", App::is_read);

        // Ctrl-O, beside the panel.
        window.click_photo("IMG_00002.jpg", Modifiers::NONE);
        window.ctrl_o();
        window.until_viewed("IMG_00002.jpg");
        assert!(window.view().beside);
        window.back_comes_first("IMG_00002.jpg", place);
        window.key(Key::ArrowRight);
        window.until_viewed("IMG_00003.jpg");
        window.click("Back to the photos");
        assert!(!window.is_viewing(), "{place}: beside the panel, back to the photos");
        assert_eq!((window.app().page(), window.app().selection()), (Page::Browse, vec![2]));
        assert!(
            window.has(Role::Button, "Write Changed Metadata"),
            "the photos are there"
        );

        // A double click on a photo of the grid: the whole window.
        window.until("the photo is read", App::is_read);
        window.double_click_photo("IMG_00001.jpg", Modifiers::NONE);
        window.until_viewed("IMG_00001.jpg");
        assert!(!window.view().beside);
        window.back_comes_first("IMG_00001.jpg", place);
        window.key(Key::ArrowRight);
        window.until_viewed("IMG_00002.jpg");
        window.click("Back to the photos");
        assert!(
            !window.is_viewing(),
            "{place}: from the whole window, back to the photos"
        );
        assert_eq!(window.app().selection(), [1], "the photo seen last, as after Esc");
    }

    // The button leaves the photos as Esc does, by each way that opens the view.
    window.until("the photo is read", App::is_read);
    let leave = |window: &mut Window, how: &str| match how {
        "Esc" => window.key(Key::Escape),
        "the button" => window.click("Back to the photos"),
        _ => {
            let at = window.picture_middle(&window.view().name);
            window.mouse_back(at);
        }
    };
    for how in ["Esc", "the button", "the Back button of the mouse"] {
        window.click_photo("IMG_00001.jpg", Modifiers::NONE);
        window.until("the photo is read", App::is_read);
        window.double_click_photo("IMG_00001.jpg", Modifiers::NONE);
        window.until_viewed("IMG_00001.jpg");
        window.key(Key::ArrowRight);
        window.until_viewed("IMG_00002.jpg");
        window.key(Key::ArrowRight);
        window.until_viewed("IMG_00003.jpg");
        leave(&mut window, how);
        assert!(!window.is_viewing(), "{how} closes the view");
        assert_eq!(window.app().selection(), [2], "{how}: the photo seen last is selected");
        window.until("the photo is read", App::is_read);
        window.ctrl_o();
        window.until_viewed("IMG_00003.jpg");
        window.key(Key::ArrowLeft);
        window.until_viewed("IMG_00002.jpg");
        leave(&mut window, how);
        assert!(!window.is_viewing(), "{how} closes the view beside the panel");
        assert_eq!(
            window.app().selection(),
            [1],
            "{how}: the selection went with the photos"
        );
        window.until("the photo is read", App::is_read);
    }

    // Beside the panel and then in the whole window: Esc and the Back button of the mouse go back one
    // step, to the panel; the button goes back to all the photos.
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    let at = window.picture_middle("IMG_00002.jpg");
    window.double_click_at(at, Modifiers::NONE);
    assert!(!window.view().beside);
    let at = window.picture_middle("IMG_00002.jpg");
    window.mouse_back(at);
    assert!(window.view().beside, "the mouse's Back goes back one step, as Esc does");
    // Also over the keyword panel.
    let at = window
        .harness
        .get_by_role_and_label(Role::TextInput, "Search the keyword lists")
        .rect()
        .center();
    window.mouse_back(at);
    assert!(!window.is_viewing());
    window.until("the photo is read", App::is_read);
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    let at = window.picture_middle("IMG_00002.jpg");
    window.double_click_at(at, Modifiers::NONE);
    assert!(!window.view().beside);
    window.click("Back to the photos");
    assert!(!window.is_viewing(), "the button goes back to all the photos at once");
    assert_eq!(window.app().selection(), [1]);
    window.all_are_named("the photos after the larger view");
}

#[test]
fn the_way_back_to_the_photos_is_there_for_the_mouse_in_the_light_look() {
    the_way_back_to_the_photos_is_there_for_the_mouse(Theme::Light);
}

#[test]
fn the_way_back_to_the_photos_is_there_for_the_mouse_in_the_dark_look() {
    the_way_back_to_the_photos_is_there_for_the_mouse(Theme::Dark);
}

/// About the height of the menu bar beside the camera of a MacBook with a notch, which a window in full
/// screen keeps out of.
const NOTCH: f32 = 38.0;

/// A landscape, a portrait and a wide photo.
fn shaped_photos() -> tempfile::TempDir {
    let photos = tempfile::tempdir().unwrap();
    for (name, width, height) in [
        ("1-landscape.jpg", 1500, 1000),
        ("2-portrait.jpg", 1000, 1500),
        ("3-wide.jpg", 1600, 900),
    ] {
        let spec = synth::JpegSpec {
            width,
            height,
            seed: u32::from(width) + u32::from(height),
            ..synth::JpegSpec::default()
        };
        std::fs::write(photos.path().join(name), synth::jpeg(&spec).unwrap()).unwrap();
    }
    photos
}

impl Window {
    /// The window of this size, in full screen or not; `notch` is kept free at its top (egui's safe area).
    fn window_of(&mut self, size: eframe::egui::Vec2, notch: f32, full: bool) {
        self.harness.set_size(size);
        let input = self.harness.input_mut();
        input.safe_area_insets = Some(SafeAreaInsets(MarginF32 {
            top: notch,
            ..MarginF32::default()
        }));
        let root = input.viewports.entry(ViewportId::ROOT).or_default();
        (root.maximized, root.fullscreen) = (Some(false), Some(full));
        self.turn_for(Duration::from_millis(60));
    }

    /// The bar has the height of its one row; under it, the ground of the photo goes to the edges of the
    /// screen, and the photo is in its middle, as large as the ground allows: what is left of the ground is
    /// as much on one side as on the other, and never at one side alone.
    fn fills_what_the_bar_leaves(&self, name: &str, place: &str) {
        let screen = self.harness.ctx.content_rect();
        let back = self
            .harness
            .get_by_role_and_label(Role::Button, "Back to the photos")
            .rect();
        let tools = self.harness.get_by_role_and_label(Role::Button, "Zoom to fit").rect();
        let ground = self
            .harness
            .get_by_role_and_label(Role::Image, &format!("The photo {name}"))
            .rect();
        assert!(
            (tools.center().y - back.center().y).abs() < 1.0,
            "{place}: the buttons are in one row"
        );
        // The bar's margin is 9 points above and below the row.
        let bar = ground.top() - screen.top();
        assert!(
            bar <= back.height() + 2.0 * 9.0 + 1.0,
            "{place}: the bar is {bar} points high, for a row of {}",
            back.height()
        );
        assert_eq!(
            (ground.left(), ground.right(), ground.bottom()),
            (screen.left(), screen.right(), screen.bottom()),
            "{place}: the ground {ground:?} goes to the edges of the screen {screen:?}"
        );
        self.fitted_in(name, ground, place);
    }

    /// The photo is in the middle of its ground, as large as the ground allows, and keeps its shape.
    pub(super) fn fitted_in(&self, name: &str, ground: Rect, place: &str) {
        let view = self.view();
        let drawn = view.drawn;
        let (width, height) = view.size.expect("the picture is there");
        let shape = |rect: Rect| rect.width() / rect.height();
        assert!(
            (shape(drawn) - width as f32 / height as f32).abs() < 0.01,
            "{place}: {name} keeps its shape: {drawn:?}"
        );
        assert!(
            (drawn.center() - ground.center()).length() < 0.5,
            "{place}: {name} {drawn:?} is in the middle of {ground:?}"
        );
        let wide = (drawn.width() - ground.width()).abs() < 0.5 && drawn.height() <= ground.height() + 0.5;
        let high = (drawn.height() - ground.height()).abs() < 0.5 && drawn.width() <= ground.width() + 0.5;
        assert!(
            wide || high,
            "{place}: {name} {drawn:?} is as large as {ground:?} allows"
        );
    }
}

/// In the full screen of a Mac, with and without the notch, the photo has all that the bar leaves, and a
/// change of the window's size fits it again: no band is left below it.
fn the_photo_has_the_whole_screen_but_the_bar_in_full_screen(theme: Theme) {
    let data = tempfile::tempdir().unwrap();
    let photos = shaped_photos();
    let mut window = start(data.path());
    window.open(photos.path());
    window.appearance(theme);
    window.double_click_photo("1-landscape.jpg", Modifiers::NONE);
    window.until_viewed("1-landscape.jpg");
    window.fills_what_the_bar_leaves("1-landscape.jpg", "an ordinary window");
    let before = window.view().drawn;
    let screens = [
        ("a 14-inch MacBook Pro", vec2(1512.0, 982.0), 0.0),
        ("a 16-inch MacBook Pro", vec2(1728.0, 1117.0), 0.0),
        (
            "a 14-inch MacBook Pro below its camera",
            vec2(1512.0, 982.0 - NOTCH),
            0.0,
        ),
        (
            "a 14-inch MacBook Pro with the notch as a safe area",
            vec2(1512.0, 982.0),
            NOTCH,
        ),
        (
            "a 16-inch MacBook Pro with the notch as a safe area",
            vec2(1728.0, 1117.0),
            NOTCH,
        ),
    ];
    for (screen, size, notch) in screens {
        // From the window to the full screen, the photo that is shown is fitted again.
        window.window_of(size, notch, true);
        assert_ne!(window.view().drawn, before, "{screen}: fitted again");
        window.fills_what_the_bar_leaves("1-landscape.jpg", screen);
        for name in ["2-portrait.jpg", "3-wide.jpg"] {
            window.key(Key::ArrowRight);
            window.until_viewed(name);
            window.fills_what_the_bar_leaves(name, screen);
        }
        window.key(Key::ArrowLeft);
        window.until_viewed("2-portrait.jpg");
        window.key(Key::ArrowLeft);
        window.until_viewed("1-landscape.jpg");
        // Back to the window: fitted again too.
        window.window_of(vec2(1400.0, 900.0), 0.0, false);
        window.fills_what_the_bar_leaves("1-landscape.jpg", "the window again");
        assert_eq!(
            window.view().drawn,
            before,
            "{screen}: as large as before in the window"
        );
    }
}

#[test]
fn the_photo_has_the_whole_screen_but_the_bar_in_full_screen_in_the_light_look() {
    the_photo_has_the_whole_screen_but_the_bar_in_full_screen(Theme::Light);
}

#[test]
fn the_photo_has_the_whole_screen_but_the_bar_in_full_screen_in_the_dark_look() {
    the_photo_has_the_whole_screen_but_the_bar_in_full_screen(Theme::Dark);
}

#[test]
fn ctrl_o_shows_the_photo_beside_the_keywords_in_the_light_look() {
    ctrl_o_shows_the_photo_beside_the_keywords(Theme::Light);
}

#[test]
fn ctrl_o_shows_the_photo_beside_the_keywords_in_the_dark_look() {
    ctrl_o_shows_the_photo_beside_the_keywords(Theme::Dark);
}

#[test]
fn a_double_click_opens_the_larger_view_and_the_photo_seen_last_is_selected_unless_something_is_ticked() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\nvalley\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    // With Ctrl it selects, and takes back.
    window.double_click_photo("IMG_00002.jpg", Modifiers::COMMAND);
    assert!(!window.is_viewing());
    assert_eq!(window.app().selection(), [0]);
    // It selects the photo, as every click does: what was ticked is staged for the photos it was
    // ticked for. Then it opens.
    window.until("the photo is read", App::is_read);
    window.tick("glacier");
    window.double_click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00002.jpg");
    window.until("it is staged", |app| app.pending_count() == 2 && !app.is_staging());
    window.key(Key::Escape);
    assert_eq!(window.app().selection(), [1]);
    // FPT: after a view that began with a double click, the photo that was looked at last is selected.
    window.double_click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00002.jpg");
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    assert_eq!(window.app().selection(), [1]);
    window.key(Key::Escape);
    assert_eq!(window.app().selection(), [2]);
    window.until("the photo is read", App::is_read);
    // The photos have the keyboard again.
    window.key(Key::ArrowLeft);
    assert_eq!(window.app().selection(), [1]);
    // After Ctrl-O the selection went with the photos all the time.
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00001.jpg");
    assert_eq!(window.app().selection(), [0]);
    window.key(Key::Escape);
    assert_eq!(window.app().selection(), [0]);
    // Not while something is ticked: the move would stage it.
    window.until("the photo is read", App::is_read);
    window.double_click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00002.jpg");
    window.key(Key::Escape);
    // The double click selected another photo: until its fields are read, a click on a box ticks
    // nothing, and the Esc below would move the selection.
    window.until("the photo is read", App::is_read);
    window.tick("valley");
    assert_eq!(window.app().difference().0, ["valley"], "the tick is taken");
    window.double_click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00002.jpg");
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00003.jpg");
    window.key(Key::Escape);
    assert_eq!(window.app().selection(), [1]);
    assert_eq!(window.app().difference().0, ["valley"]);
    assert_eq!(window.app().pending_count(), 2);
}

#[test]
fn photos_that_come_and_a_folder_that_is_opened_wait_until_the_larger_view_is_closed() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.select("IMG_00002.jpg");
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    put_photo(photos.path(), "A.jpg", 40, &[]);
    window.turn_for(Duration::from_millis(1500));
    assert_eq!(window.app().entries().len(), 3);
    assert_eq!(window.view().position, "2 of 3");
    window.ctrl_o();
    window.until("the new photo is there", |app| app.entries().len() == 4);
    assert_eq!(window.name(), "IMG_00002.jpg", "the same photo is selected");
    window.ctrl_o();
    window.until_viewed("IMG_00002.jpg");
    let (others, _) = tagged_folder();
    window.harness.state_mut().open_folder(others.path());
    window.until("the folder waits", |app| {
        app.folder_status() == "The folder is shown when the larger view is closed."
    });
    assert_eq!(window.view().position, "3 of 4");
    window.key(Key::Escape);
    let wanted = others.path().to_path_buf();
    window.until("the folder is shown", move |app| {
        app.entries().len() == 3 && app.entries().iter().all(|entry| entry.path.starts_with(&wanted))
    });

    // Without photos there is nothing to show, and neither on a page or behind a question.
    window.until("the photo is read", App::is_read);
    window.open_pending(0);
    window.ctrl_o();
    assert!(!window.is_viewing());
    window.click("Back to the photos");
    let empty = tempfile::tempdir().unwrap();
    window.harness.state_mut().open_folder(empty.path());
    window.until("the empty folder is shown", |app| app.entries().is_empty());
    window.ctrl_o();
    assert!(!window.is_viewing());
}

#[test]
fn the_larger_view_steps_from_a_jpeg_to_the_png_behind_it() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let spec = synth::PngSpec {
        width: 320,
        height: 200,
        seed: 7,
        ..synth::PngSpec::default()
    };
    std::fs::write(photos.path().join("IMG_00004.png"), synth::png(&spec).unwrap()).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.select("IMG_00003.jpg");
    window.ctrl_o();
    window.until_viewed("IMG_00003.jpg");
    assert_eq!(window.view().size, Some((160, 120)));
    window.key(Key::ArrowRight);
    window.until_viewed("IMG_00004.png");
    assert_eq!(window.view().size, Some((320, 200)));
    window.text("+");
    window.until_full();
    assert_eq!(window.view().size, Some((320, 200)));
    window.key(Key::ArrowLeft);
    window.until_viewed("IMG_00003.jpg");
}

#[test]
fn the_larger_view_fits_into_a_window_whose_graphics_take_small_pictures_only() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_view();
    let mut window = start(data.path());
    window.open(photos.path());
    assert_eq!(window.harness.ctx.input(|input| input.max_texture_side), 2048);
    // In the whole window.
    window.double_click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until_viewed("IMG_00002.jpg");
    let (width, height) = window.view().size.unwrap();
    assert!(width <= 2048 && height <= 2048, "{width} by {height}");
    window.text("+");
    window.until_full();
    assert_eq!(window.view().size, Some((2000, 2400)), "every pixel, in squares");
    assert!(window.picture_middle("IMG_00002.jpg").distance(pos2(700.0, 470.0)) < 40.0);
}

/// What the cell of a HEIC whose picture the decoders of this machine cannot show says of why: none on
/// Linux; on Windows what `FASTTAGGER_TEST_HEIC_DECODERS` says (`tools/wintest.sh`), unknown without it.
fn lacking_here() -> Option<Option<fasttagger_core::system_decoders::Lacking>> {
    use fasttagger_core::system_decoders::Lacking;
    if cfg!(target_os = "macos") {
        return Some(None);
    }
    if !cfg!(windows) {
        return Some(Some(Lacking::Decoder));
    }
    match std::env::var("FASTTAGGER_TEST_HEIC_DECODERS").as_deref() {
        Ok("none" | "hevc") => Some(Some(Lacking::Heif)),
        Ok("heif") => Some(Some(Lacking::Hevc)),
        Ok("both") => Some(None),
        _ => None,
    }
}

/// HEICs among JPEGs (SPEC.md §11.2): each cell shows the
/// picture, or says in one line why it cannot; the larger view says it in a sentence.
#[test]
fn heics_show_their_pictures_or_say_why_not_in_their_cells_and_in_the_larger_view() {
    use fasttagger_core::synth::{HEVC_QUARTERS, HeicSpec, heic_of};
    use fasttagger_core::thumbs::NOT_SHOWN;
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    put_photo(photos.path(), "IMG_00001.jpg", 1, &[]);
    let thumbnail = synth::jpeg(&synth::JpegSpec {
        width: 160,
        height: 120,
        seed: 4,
        ..synth::JpegSpec::default()
    })
    .unwrap();
    let exif = synth::exif_segment(1, Some(&thumbnail)).unwrap();
    let heics = [
        // The JPEG thumbnail of its EXIF block needs no decoder of the system.
        HeicSpec {
            size: (1600, 1200),
            exif: Some(&exif),
            ..HeicSpec::default()
        },
        HeicSpec {
            coded: Some(&HEVC_QUARTERS),
            size: (128, 96),
            ..HeicSpec::default()
        },
        // More pixels than FastTagger lets a decoder make.
        HeicSpec {
            size: (30_000, 30_000),
            ..HeicSpec::default()
        },
    ];
    for (number, spec) in (2..).zip(heics) {
        std::fs::write(photos.path().join(format!("IMG_0000{number}.heic")), heic_of(&spec)).unwrap();
    }
    let whole = synth::heic(None);
    std::fs::write(photos.path().join("IMG_00005.heic"), &whole[..whole.len() / 2]).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("every cell shows a picture or why not", |app| app.pictures_shown() == 5);
    let failures: Vec<Option<&str>> = (0..5).map(|index| window.app().picture_failure(index)).collect();
    assert_eq!(failures[..2], [None, None], "a JPEG, and a HEIC by its EXIF thumbnail");
    assert_eq!(
        failures[3..],
        [Some(NOT_SHOWN), Some(NOT_SHOWN)],
        "too large, and damaged"
    );
    assert_eq!(window.cell_says("IMG_00005.heic"), "IMG_00005.heic, cannot be shown");
    let lacking = lacking_here();
    if let Some(lacking) = lacking {
        assert_eq!(failures[2], lacking.map(|lacking| lacking.line()));
    }
    let Some(lacking) = lacking.flatten().or_else(|| {
        let line = failures[2]?;
        let all = fasttagger_core::system_decoders::Lacking::ALL;
        all.into_iter().find(|lacking| lacking.line() == line)
    }) else {
        // The decoders of this machine show it.
        window.select("IMG_00003.heic");
        window.ctrl_o();
        window.until_viewed("IMG_00003.heic");
        return;
    };
    assert_eq!(
        window.cell_says("IMG_00003.heic"),
        format!("IMG_00003.heic, cannot be shown: {}", lacking.line())
    );
    window.select("IMG_00003.heic");
    window.ctrl_o();
    window.until_view_note("The photo cannot be shown: ");
    let note = window.view().note;
    assert!(note.contains(lacking.sentence()), "{note}");
}

/// The decoders work side by side, so the picture of a HEIC's cell, which needs the system's decoder,
/// can fail before the small picture from its EXIF thumbnail has come. Its cell keeps the small one all the
/// same, as when that one comes first, and says nothing in between, which the test before took for its answer.
#[test]
fn a_heic_whose_larger_picture_fails_before_its_thumbnail_has_come_shows_the_thumbnail() {
    use fasttagger_core::synth::{HeicSpec, heic_of};
    // Where the system decodes HEICs, nothing fails; one decoding thread takes the small picture first.
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 6) - 1);
    if !lacking_here().is_some_and(|lacking| lacking.is_some()) || threads < 2 {
        return;
    }
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    put_photo(photos.path(), "IMG_00001.jpg", 1, &[]);
    let thumbnail = synth::jpeg(&synth::JpegSpec {
        width: 160,
        height: 120,
        seed: 4,
        ..synth::JpegSpec::default()
    })
    .unwrap();
    let exif = synth::exif_segment(1, Some(&thumbnail)).unwrap();
    let spec = HeicSpec {
        size: (1600, 1200),
        exif: Some(&exif),
        ..HeicSpec::default()
    };
    std::fs::write(photos.path().join("IMG_00002.heic"), heic_of(&spec)).unwrap();
    let mut window = start(data.path());
    // The decoder of the small picture (160 pixels) of the HEIC waits; the others go on.
    window
        .pictures
        .shut_at(|seen| matches!(seen, Seen::Picture(key) if key.edge == 160 && key.path.ends_with("IMG_00002.heic")));
    window.open(photos.path());
    let gate = window.pictures.clone();
    window.until("the small picture of the HEIC waits", move |_| gate.waiting() > 0);
    window.until("the picture of the HEIC's cell has failed", |app| {
        app.has_cell_picture(1)
    });
    assert_eq!(
        window.app().picture_failure(1),
        None,
        "the cell waits for the small picture"
    );
    assert!(!window.app().has_picture(1));
    assert_eq!(window.cell_says("IMG_00002.heic"), "IMG_00002.heic");
    window.pictures.open();
    window.until("the small picture is shown", |app| app.has_picture(1));
    assert_eq!(window.app().picture_failure(1), None);
    assert_eq!(window.app().picture_size(1), Some([160, 120]));
    assert!(
        window.app().has_cell_picture(1),
        "the cell's size is not asked for again"
    );
}
