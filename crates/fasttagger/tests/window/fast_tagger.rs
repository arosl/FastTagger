//! The Fast Tagger, as FPT's behaves (SPEC.md §3.8: Enter stages and advances, and never writes), in
//! the light and in the dark look.

use super::*;
use eframe::egui::Theme;
use fasttagger::fast_tagger::FastTaggerView;
use fasttagger_core::plan::{FieldDefinition, default_fields};

const BUSY: &str = "Not staged: FastTagger is busy; try again in a moment";

/// Runs a scenario in both looks, with a folder of three photos; the first holds "river".
fn in_both_looks(scenario: impl Fn(&Path, &Path, &mut Window)) {
    for (theme, name) in [(Theme::Light, "Light"), (Theme::Dark, "Dark")] {
        eprintln!("the look: {theme:?}");
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start(data.path());
        window.harness.step();
        // The harness puts its own look in the place of one that was kept.
        window.click("Menu");
        window.click_role(Role::RadioButton, name, Modifiers::NONE);
        assert_eq!(window.harness.ctx.theme(), theme);
        window.key(Key::Escape);
        window.open(photos.path());
        scenario(data.path(), photos.path(), &mut window);
    }
}

/// What is pending: the file names, the fields and the changes, in the order they were staged.
fn staged(data: &Path) -> Vec<(String, String, String)> {
    let engine = Engine::open(data).unwrap();
    let pending = engine.pending().unwrap();
    pending
        .iter()
        .map(|op| {
            let name = Path::new(&op.path).file_name().unwrap().to_string_lossy().into_owned();
            let change = fasttagger_core::plan::entry_text(&op.action);
            (name, op.field_id.clone(), change)
        })
        .collect()
}

fn one(name: &str, field: &str, change: &str) -> Vec<(String, String, String)> {
    vec![(name.to_string(), field.to_string(), change.to_string())]
}

fn save_fields(data: &Path, fields: Vec<FieldDefinition>) {
    let mut other = Engine::open(data).unwrap();
    let settings = other.settings().clone();
    other.save_configuration(fields, settings, "user").unwrap();
}

impl Window {
    fn fast(&self) -> FastTaggerView {
        self.app().fast_tagger().expect("the Fast Tagger is open")
    }

    /// Ctrl-T, and waits until the photo can be tagged.
    fn open_fast_tagger(&mut self) {
        self.key_with(Modifiers::COMMAND, Key::T);
        assert_eq!(self.app().page(), Page::FastTagger);
        self.until_tagging();
    }

    fn until_tagging(&mut self) {
        self.until("the photo can be tagged", |app| {
            app.fast_tagger().is_some_and(|fast| fast.can_edit)
        });
    }

    /// Waits until the Fast Tagger shows this photo with this value.
    fn fast_shows(&mut self, name: &str, value: &str) {
        let since = Instant::now();
        loop {
            self.harness.step();
            let fast = self.fast();
            if fast.name == name && fast.value == value && fast.can_edit {
                // What has the keyboard is settled in the frame after it.
                return self.harness.step();
            }
            assert!(since.elapsed() < WAIT, "not {name} with {value:?}: {fast:?}");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// Puts this text in the place of what the entry box, which has the keyboard, holds.
    fn enter_text(&mut self, text: &str) {
        self.until_tagging();
        let focused = self.harness.get_by_role_and_label(Role::TextInput, "Fast Tagger entry");
        assert!(focused.accesskit_node().is_focused(), "the entry has the keyboard");
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(text);
        assert_eq!(self.fast().entry, text);
    }

    fn until_pending(&mut self, count: usize) {
        self.until("it is pending", move |app| app.pending_count() == count);
    }

    /// The worker goes on, up to the end of its queue.
    fn drain(&mut self) {
        self.hold.release();
        self.turn_for(Duration::from_millis(300));
    }

    fn choose_to_tag(&mut self, label: &str) {
        self.click_role(Role::ComboBox, "The field to tag", Modifiers::NONE);
        self.click(label);
    }
}

#[test]
fn enter_stages_the_entry_and_goes_to_the_next_photo_and_nothing_is_written() {
    in_both_looks(|data, photos, window| {
        let files: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();
        let originals: Vec<Vec<u8>> = files.iter().map(|file| std::fs::read(file).unwrap()).collect();
        // With one photo selected, the Fast Tagger goes through the folder from that photo on.
        window.click("Menu");
        window.click("Fast Tagger");
        assert_eq!(window.app().page(), Page::FastTagger);
        window.fast_shows("IMG_00001.jpg", "river;");
        window.until("its picture is there", |app| {
            app.fast_tagger().is_some_and(|fast| fast.has_picture)
        });
        window.all_are_named("the Fast Tagger");
        let fast = window.fast();
        assert_eq!((fast.position.as_str(), fast.field.as_str()), ("1 of 3", "Keywords"));
        assert_eq!(
            fast.fields,
            ["Keywords", "Hierarchical Keywords"],
            "keyword fields only"
        );
        assert_eq!(fast.entry, "river;", "the entry starts as the value");
        assert!(!window.enabled("Prev") && window.enabled("Next"));

        // Enter on an entry that nobody touched stages nothing.
        window.key(Key::Enter);
        window.fast_shows("IMG_00002.jpg", "");
        window.click("Prev");
        window.fast_shows("IMG_00001.jpg", "river;");
        assert_eq!(staged(data), []);

        // Enter stages the entry and goes to the next photo. The keyboard stays in the entry, behind the
        // value.
        window.until_tagging();
        window.text(" one");
        assert_eq!(window.fast().entry, "river; one");
        window.key(Key::Enter);
        window.fast_shows("IMG_00002.jpg", "");
        assert_eq!(window.fast().position, "2 of 3");
        window.until_pending(1);
        // Undo does not bring back what was typed for another photo.
        window.enter_text("x");
        for _ in 0..4 {
            window.key_with(Modifiers::COMMAND, Key::Z);
        }
        assert!(["", "x"].contains(&window.fast().entry.as_str()), "{:?}", window.fast());
        // The prefixes work.
        window.enter_text("+++two");
        window.key(Key::Enter);
        window.fast_shows("IMG_00003.jpg", "");
        window.until_pending(2);
        // At the last photo Enter stages and stays; the value is the staged one.
        assert!(!window.enabled("Next"));
        window.enter_text("three");
        window.key(Key::Enter);
        window.fast_shows("IMG_00003.jpg", "three;");
        assert!(window.fast().staged && window.says("staged, not written"));
        assert_eq!(window.fast().entry, "three;");
        window.until_pending(3);
        // Enter on an entry that changes nothing stages nothing.
        window.enter_text("three;");
        window.key(Key::Enter);
        window.turn_for(Duration::from_millis(200));
        assert_eq!(window.app().pending_count(), 3);

        // Prev goes back. What is typed and not entered is staged when the Fast Tagger moves on.
        window.click("Prev");
        window.fast_shows("IMG_00002.jpg", "two;");
        window.enter_text("+++and more");
        window.click("Prev");
        window.fast_shows("IMG_00001.jpg", "river; one;");
        window.until_pending(4);

        // Esc closes it. No photo was touched, and the photo that it was at is selected.
        window.key(Key::Escape);
        assert_eq!(
            (window.app().page(), window.name()),
            (Page::Browse, "IMG_00001.jpg".to_string())
        );
        for (file, original) in files.iter().zip(&originals) {
            assert!(
                &std::fs::read(file).unwrap() == original,
                "{} was changed",
                file.display()
            );
        }
        window.until("the panel has it", |app| app.is_read());
        assert_eq!(window.write(), "3 photos written.");
        let flat: Vec<String> = on_disk(photos).into_iter().map(|(_, flat)| flat).collect();
        assert_eq!(flat, ["river; one;", "two; and more;", "three;"]);
    });
}

#[test]
fn with_several_photos_selected_it_goes_through_those_and_done_stages_what_was_typed() {
    in_both_looks(|data, _, window| {
        window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
        window.until("both are read", |app| app.is_read() && app.selection() == [0, 2]);
        window.open_fast_tagger();
        assert_eq!(
            (window.fast().name.as_str(), window.fast().position.as_str()),
            ("IMG_00001.jpg", "1 of 2")
        );
        window.click("Next");
        window.fast_shows("IMG_00003.jpg", "");
        assert!(!window.enabled("Next"));
        window.click("Done");
        assert_eq!(
            (window.app().page(), window.app().selection()),
            (Page::Browse, vec![0, 2])
        );
        assert_eq!(staged(data), []);

        // Done stages what was typed for the photo that was shown, and the selection is there again.
        window.open_fast_tagger();
        window.enter_text("+++typed then done");
        window.click("Done");
        assert_eq!(
            (window.app().page(), window.app().selection()),
            (Page::Browse, vec![0, 2])
        );
        window.until_pending(1);
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++typed then done"));

        // So does the window when it is closed.
        window.until("the panel has it", |app| app.is_read());
        window.open_fast_tagger();
        window.click("Next");
        window.fast_shows("IMG_00003.jpg", "");
        window.enter_text("closing");
        window.harness.state_mut().close();
        window.until_pending(2);
    });
}

#[test]
fn an_entry_that_the_full_queue_refused_stays_and_the_fast_tagger_with_it() {
    in_both_looks(|data, _, window| {
        window.open_fast_tagger();
        window.enter_text("+++glacier");
        window.fill_queue();
        let kept = |window: &Window| {
            let fast = window.fast();
            assert_eq!(
                (fast.name.as_str(), fast.entry.as_str()),
                ("IMG_00001.jpg", "+++glacier")
            );
            assert_eq!(fast.note, BUSY);
            assert!(window.says(BUSY));
            assert_eq!(
                (window.app().page(), window.app().selection()),
                (Page::FastTagger, vec![0])
            );
            assert!(!window.app().is_writing());
        };
        window.key(Key::Enter);
        kept(window);
        // The keyboard is still in the entry.
        window.text("s");
        assert_eq!(window.fast().note, "");
        window.key(Key::Backspace);
        for button in ["Next", "Done", "No pending changes", "Write Changed Metadata"] {
            window.click(button);
            kept(window);
        }
        window.key(Key::Escape);
        kept(window);
        window.key_with(Modifiers::COMMAND, Key::S);
        kept(window);
        // With room in the queue it is staged, and the Fast Tagger closes.
        window.drain();
        window.click("Done");
        assert_eq!(window.app().page(), Page::Browse);
        window.until_pending(1);
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++glacier"));
    });
}

#[test]
fn an_entry_that_the_engine_refused_is_there_again_with_the_reason() {
    in_both_looks(|data, _, window| {
        window.open_fast_tagger();
        window.enter_text("+++");
        window.key(Key::Enter);
        window.until("it is refused", |app| {
            let fast = app.fast_tagger().unwrap();
            fast.can_edit && fast.note == "Not staged: Type what to append after the prefix."
        });
        assert_eq!(
            (window.fast().name.as_str(), window.fast().entry.as_str()),
            ("IMG_00001.jpg", "+++")
        );
        // It can be corrected at once.
        window.harness.step();
        window.text("glacier");
        assert_eq!(
            (window.fast().entry.as_str(), window.fast().note.as_str()),
            ("+++glacier", "")
        );
        window.key(Key::Enter);
        window.fast_shows("IMG_00002.jpg", "");
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++glacier"));
        // After Done there is no box any more: the notice has what was typed.
        window.enter_text("---");
        window.click("Done");
        window.until("it is said", |app| {
            let notice = app.notices().iter().find(|notice| notice.about == About::Staging);
            notice.is_some_and(|notice| {
                notice.text
                    == "Not staged for IMG_00002.jpg: Type what to remove after the prefix. What was typed: “---”"
            })
        });
        assert_eq!(staged(data).len(), 1);
    });
}

#[test]
fn until_the_worker_answers_the_entry_waits_and_the_panel_ticks_nothing() {
    in_both_looks(|data, _, window| {
        window.open_fast_tagger();
        window.enter_text("+++glacier");
        window.hold.arm();
        window.harness.state_mut().check_pending();
        assert!(window.hold.reached());
        window.key(Key::Enter);
        let fast = window.fast();
        assert_eq!(
            (fast.name.as_str(), fast.note.as_str(), fast.can_edit),
            ("IMG_00001.jpg", "Staging…", false)
        );
        assert!(!window.enabled("Next") && !window.enabled("Prev"));
        // It can be left meanwhile. What the panel shows is read behind the entry.
        window.click("Done");
        assert!(!window.app().is_read());
        window.choose_for("keywords");
        window.hold.release();
        window.until_pending(1);
        window.until("the panel shows it", |app| {
            app.is_read() && app.held() == ["river", "glacier"]
        });
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++glacier"));
    });
}

#[test]
fn what_is_typed_is_written_by_a_write() {
    in_both_looks(|_, photos, window| {
        window.open_fast_tagger();
        window.enter_text("+++glacier");
        assert_eq!(window.write(), "1 photo written.");
        // The Fast Tagger goes on.
        window.fast_shows("IMG_00001.jpg", "river; glacier;");
        assert!(!window.fast().staged);
        window.click("Next");
        window.fast_shows("IMG_00002.jpg", "");
        assert_eq!(on_disk(photos)[0].1, "river; glacier;");
    });
}

#[test]
fn a_folder_that_is_opened_behind_the_fast_tagger_waits() {
    in_both_looks(|data, photos, window| {
        let (others, _) = tagged_folder();
        window.open_fast_tagger();
        window.harness.state_mut().open_folder(others.path());
        window.until("it waits", |app| {
            app.folder_status() == "The folder is shown when the Fast Tagger is closed."
        });
        assert_eq!(window.app().page(), Page::FastTagger);
        assert!(
            window
                .app()
                .entries()
                .iter()
                .all(|entry| entry.path.starts_with(photos))
        );
        window.enter_text("+++glacier");
        window.key(Key::Enter);
        window.fast_shows("IMG_00002.jpg", "");
        window.enter_text("+++moraine");
        window.key(Key::Escape);
        let wanted = others.path().to_path_buf();
        window.until("the folder is shown", move |app| {
            app.entries().iter().all(|entry| entry.path.starts_with(&wanted)) && app.is_read()
        });
        window.until_pending(2);
        let engine = Engine::open(data).unwrap();
        assert!(
            engine
                .pending()
                .unwrap()
                .iter()
                .all(|op| Path::new(&op.path).starts_with(photos))
        );
        // The selection is the folder's own.
        assert_eq!(window.app().selection(), [0]);
    });
}

#[test]
fn a_changed_folder_waits_while_the_fast_tagger_is_open() {
    in_both_looks(|data, photos, window| {
        window.select("IMG_00002.jpg");
        window.open_fast_tagger();
        put_photo(photos, "IMG_00000.jpg", 40, &["new"]);
        // Longer than the indexer takes to see it: the test before shows that it is seen.
        window.turn_for(Duration::from_millis(1500));
        assert_eq!(
            (window.app().entries().len(), window.fast().name.as_str()),
            (3, "IMG_00002.jpg")
        );
        window.enter_text("glacier");
        window.key(Key::Enter);
        window.fast_shows("IMG_00003.jpg", "");
        window.key(Key::Escape);
        window.until("it is shown", |app| app.entries().len() == 4 && app.is_read());
        assert_eq!(window.name(), "IMG_00003.jpg");
        assert_eq!(staged(data), one("IMG_00002.jpg", "keywords", "glacier;"));
    });
}

#[test]
fn another_field_is_chosen_and_the_entry_is_staged_for_its_own() {
    in_both_looks(|data, _, window| {
        window.open_fast_tagger();
        window.enter_text("+++glacier");
        // While the queue is full, the field and its entry stay.
        window.fill_queue();
        window.choose_to_tag("Hierarchical Keywords");
        assert_eq!(
            (window.fast().field.as_str(), window.fast().note.as_str()),
            ("Keywords", BUSY)
        );
        assert_eq!(window.fast().entry, "+++glacier");
        window.drain();
        window.choose_to_tag("Hierarchical Keywords");
        window.until("the field is chosen", |app| {
            let fast = app.fast_tagger().unwrap();
            fast.field == "Hierarchical Keywords" && fast.can_edit
        });
        assert_eq!(
            (window.fast().name.as_str(), window.fast().entry.as_str()),
            ("IMG_00001.jpg", "")
        );
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++glacier"));
        // The next photo is tagged in the field that was chosen.
        window.enter_text("land|glacier");
        window.key(Key::Enter);
        window.until("the next photo", |app| {
            let fast = app.fast_tagger().unwrap();
            fast.name == "IMG_00002.jpg" && fast.can_edit && fast.field == "Hierarchical Keywords"
        });
        assert!(staged(data).contains(&one("IMG_00001.jpg", "hierarchical-keywords", "land|glacier;")[0]));
    });
}

#[test]
fn an_entry_is_not_staged_for_another_field_when_its_own_is_taken_away() {
    in_both_looks(|data, _, window| {
        let all = default_fields();
        let mut without = all.clone();
        without.retain(|field| field.id != "hierarchical-keywords");
        window.open_fast_tagger();
        window.choose_to_tag("Hierarchical Keywords");
        window.enter_text("land|glacier");
        // Another FastTagger removes the field: no other one takes the entry.
        save_fields(data, without.clone());
        let gone = |app: &App| {
            let fast = app.fast_tagger().unwrap();
            fast.note
                .contains("“Hierarchical Keywords” is not there any more. What was typed")
        };
        window.until("the field is gone", gone);
        let fast = window.fast();
        assert_eq!(fast.field, "Hierarchical Keywords (not there any more)");
        assert_eq!(
            (fast.fields, fast.entry.as_str()),
            (vec!["Keywords".to_string()], "land|glacier")
        );
        assert!(!fast.can_edit);
        window.all_are_named("a field that is gone");
        // Enter does not leave the photo.
        window.key(Key::Enter);
        window.text("more");
        window.key(Key::Enter);
        assert_eq!(
            (window.fast().name.as_str(), window.fast().entry.as_str()),
            ("IMG_00001.jpg", "land|glacier")
        );

        // With the field there again, the entry is for it, and has the keyboard.
        save_fields(data, all);
        window.until_tagging();
        assert_eq!(window.fast().field, "Hierarchical Keywords");
        assert_eq!(window.fast().entry, "land|glacier");
        window.harness.step();
        window.text("s");
        assert_eq!(window.fast().entry, "land|glaciers");

        // Removed again, the entry does not go along to the field that is chosen instead.
        save_fields(data, without);
        window.until("the field is gone", gone);
        window.choose_to_tag("Keywords");
        window.fast_shows("IMG_00001.jpg", "river;");
        assert_eq!(window.fast().entry, "river;");
        // What is typed after that is staged for that field.
        window.enter_text("+++glacier");
        window.click("Done");
        window.until_pending(1);
        assert_eq!(staged(data), one("IMG_00001.jpg", "keywords", "+++glacier"));
    });
}

#[test]
fn a_photo_that_cannot_be_edited_says_why_and_enter_goes_past_it() {
    in_both_looks(|data, photos, window| {
        // Two XMP packets: FastTagger cannot tell which of them another program reads.
        let packet = |word: &str| synth::xmp_segment(&synth::xmp_packet(&[word])).unwrap();
        let spec = synth::JpegSpec {
            segments: vec![packet("river"), packet("lake")],
            ..synth::JpegSpec::default()
        };
        std::fs::write(photos.join("IMG_00002.jpg"), synth::jpeg(&spec).unwrap()).unwrap();
        window.turn_for(Duration::from_millis(50));
        window.open_fast_tagger();
        window.key(Key::Enter);
        window.until("it says why", |app| {
            let fast = app.fast_tagger().unwrap();
            fast.name == "IMG_00002.jpg" && fast.note.contains("more than one XMP segment")
        });
        assert!(!window.fast().can_edit);
        let entry = window
            .harness
            .get_by_role_and_label(Role::TextInput, "Fast Tagger entry");
        assert!(entry.accesskit_node().is_disabled());
        window.harness.step();
        window.key(Key::Enter);
        window.fast_shows("IMG_00003.jpg", "");
        window.enter_text("glacier");
        window.key(Key::Enter);
        window.until_pending(1);
        assert_eq!(staged(data)[0].0, "IMG_00003.jpg");
    });
}

#[test]
fn what_was_ticked_before_is_in_the_value() {
    in_both_looks(|data, _, window| {
        use_list(data, "delta\n", Options::default());
        window.choose_for("keywords");
        window.until("the list is there", |app| app.notices().is_empty() && app.is_read());
        let since = Instant::now();
        while !window.has(Role::CheckBox, "delta") {
            assert!(since.elapsed() < WAIT, "the list is not shown");
            window.turn_for(Duration::from_millis(10));
        }
        window.tick("delta");
        window.key_with(Modifiers::COMMAND, Key::T);
        window.until("the photo can be tagged", |app| {
            app.fast_tagger().is_some_and(|fast| fast.can_edit)
        });
        assert!(window.fast().entry.contains("delta;"), "{:?}", window.fast());
    });
}

/// The Fast Tagger goes through the photos by their places, as FPT's does: the order waits until it
/// is closed, and the photo that it reached is selected at its new place.
#[test]
fn the_order_waits_while_the_fast_tagger_is_open() {
    use fasttagger_core::sort::{Arrangement, Level, SortBy};
    for (theme, look) in [(Theme::Light, "Light"), (Theme::Dark, "Dark")] {
        eprintln!("the look: {theme:?}");
        let data = tempfile::tempdir().unwrap();
        let photos = tempfile::tempdir().unwrap();
        for (seed, (name, keyword)) in (70..).zip([("a", "zebra"), ("b", "yak"), ("c", "apple")]) {
            put_photo(photos.path(), &format!("{name}.jpg"), seed, &[keyword]);
        }
        let by_keywords = Arrangement {
            first: Level {
                by: SortBy::Field("keywords".to_string()),
                promote: String::new(),
            },
            ..Arrangement::default()
        };
        Engine::open(data.path())
            .unwrap()
            .save_arrangement(&by_keywords)
            .unwrap();
        let mut window = start(data.path());
        window.harness.step();
        window.click("Menu");
        window.click_role(Role::RadioButton, look, Modifiers::NONE);
        window.key(Key::Escape);
        assert_eq!(window.harness.ctx.theme(), theme);
        window.until("the engine is ready", App::is_ready);
        let names = |app: &App| -> Vec<String> { app.entries().iter().map(|entry| entry.name.clone()).collect() };

        // The folder is listed, and the worker has not read it yet.
        let hold = window.hold.clone();
        hold.arm();
        window.harness.state_mut().open_folder(photos.path());
        window.until("it is listed", |app| app.entries().len() == 3);
        assert!(hold.reached());
        window.click_photo("b.jpg", Modifiers::NONE);
        window.click("Menu");
        assert!(window.enabled("Fast Tagger"), "it opens before the photo is read");
        window.click("Fast Tagger");
        assert_eq!(window.app().page(), Page::FastTagger);
        hold.release();
        window.until_tagging();
        // The values for the order are read while it is open, and no photo moves.
        window.until("the values are there", |app| app.sort_status() == "Sorted by Keywords");
        window.turn_for(Duration::from_millis(100));
        assert_eq!(names(window.app()), ["a.jpg", "b.jpg", "c.jpg"], "no photo moves");
        let fast = window.fast();
        assert_eq!((fast.name.as_str(), fast.position.as_str()), ("b.jpg", "2 of 3"));
        // Enter stages for the photo that is shown and goes to the one that was next.
        window.enter_text("+++glacier");
        window.key(Key::Enter);
        window.fast_shows("c.jpg", "apple;");
        // Done puts them in order, and the photo that was reached is selected, at its place.
        window.click("Done");
        window.until("they are in order", move |app| {
            names(app) == ["c.jpg", "b.jpg", "a.jpg"]
        });
        assert_eq!(window.app().page(), Page::Browse);
        assert_eq!((window.app().selection(), window.name()), (vec![0], "c.jpg".into()));
        window.until_pending(1);
        assert_eq!(staged(data.path()), one("b.jpg", "keywords", "+++glacier"));
    }
}
