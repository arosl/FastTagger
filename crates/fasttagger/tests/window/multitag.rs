//! The MultiTagger, as FPT has it (SPEC.md §3.2), in the light and in the dark look.

use super::*;
use eframe::egui::{Theme, ViewportCommand, ViewportEvent, ViewportId};
use fasttagger::multi_panel::MultiTaggerView;
use fasttagger_core::keywords::Tick;

/// A box: its list, its value, its tick, and whether the value is in the list.
type Box4<'a> = (usize, &'a str, Tick, bool);

const NO: Tick = Tick::Unchecked;
const SOME: Tick = Tick::Partial;
const YES: Tick = Tick::Checked;

const FPT: &str = "[MWG:KEYWORDS]\n [animal]\n  dog\n\n[IPTC:COPYRIGHTNOTICE]\n [owner]\n  me\n\n";

/// Runs a scenario in both looks, with a folder of three photos; the first holds "river".
fn in_both_looks(scenario: impl Fn(&Path, &Path, &mut Window)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = settings::start_in(theme, data.path(), no_file());
        window.open(photos.path());
        scenario(data.path(), photos.path(), &mut window);
    }
}

fn list_file(data: &Path) -> PathBuf {
    data.join("multikeywords.txt")
}

impl Window {
    fn multi(&self) -> MultiTaggerView {
        self.app().multi_tagger().expect("the MultiTagger is open")
    }

    fn open_multi(&mut self) {
        self.click("Menu");
        self.click("MultiTagger");
        self.multi_settles();
    }

    /// Waits until the photos are read and the lists have arrived.
    fn multi_settles(&mut self) {
        self.until("the MultiTagger shows its photos", |app| {
            let multi = app.multi_tagger();
            multi.is_some_and(|multi| multi.settled && !multi.note.ends_with("the lists…"))
        });
    }

    /// Waits until the MultiTagger shows these boxes.
    fn shows_boxes(&mut self, expected: &[Box4]) {
        let since = Instant::now();
        loop {
            self.harness.step();
            let multi = self.multi();
            let boxes: Vec<Box4> = multi
                .boxes
                .iter()
                .map(|(at, text, tick, listed)| (*at, text.as_str(), *tick, *listed))
                .collect();
            if multi.settled && boxes == expected {
                return self.harness.step();
            }
            assert!(since.elapsed() < WAIT, "not {expected:?}: {multi:?}");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn multi_says(&mut self, what: &str) {
        let wanted = what.to_string();
        self.until(what, move |app| {
            app.multi_tagger().is_some_and(|multi| multi.note.contains(&wanted))
        });
        assert!(self.says(what), "{what} is on screen");
    }

    /// The values of the lists.
    fn listed(&self) -> Vec<(usize, String)> {
        let boxes = self.multi().boxes.into_iter().filter(|listed| listed.3);
        boxes.map(|(at, text, ..)| (at, text)).collect()
    }

    fn has_listed(&self, at: usize, text: &str) -> bool {
        self.listed().contains(&(at, text.to_string()))
    }

    /// Types a new value into a list.
    fn add_value(&mut self, list: &str, value: &str) {
        self.go_into(&format!("New value in the list {list}"));
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(value);
        self.key(Key::Enter);
    }

    fn add_list(&mut self, field: &str, name: &str) {
        self.click("Add List");
        self.click_role(Role::ComboBox, "The field of the new list", Modifiers::NONE);
        self.click(field);
        self.go_into("The name of the new list");
        self.text(name);
        self.click("Add the list");
    }

    /// Puts this text in the place of what the edit line holds.
    fn edit_line(&mut self, label: &str, text: &str) {
        self.go_into(label);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(text);
    }

    fn until_pending_is(&mut self, count: usize) {
        self.until("it is pending", move |app| app.pending_count() == count);
    }

    /// The user closes the window. What it answers.
    fn close_window(&mut self) -> Vec<ViewportCommand> {
        let input = self.harness.input_mut();
        let viewport = input.viewports.entry(ViewportId::ROOT).or_default();
        viewport.events.push(ViewportEvent::Close);
        self.harness.step();
        self.harness.output().viewport_output[&ViewportId::ROOT]
            .commands
            .clone()
    }

    /// The places from the left where an element of this name begins.
    fn left_of(&self, role: Role, label: &str) -> f32 {
        self.harness.get_by_role_and_label(role, label).rect().left()
    }
}

#[test]
fn a_matrix_of_lists_is_ticked_and_edited_and_saved_when_it_is_told_to() {
    in_both_looks(|data, folder, window| {
        let file = list_file(data);
        let photo = folder.join("IMG_00001.jpg");
        let before = std::fs::read(&photo).unwrap();
        window.open_multi();
        assert!(window.says("There is no list yet"));
        assert!(window.says("IMG_00001.jpg"));
        window.all_are_named("the MultiTagger without a list");

        // Two lists, made here, for fields of keywords only. What the photo holds and no list has is in
        // the first list of its field.
        window.add_list("Keywords", "nature");
        window.add_value("nature", "lake");
        // The box is empty and has the keyboard: the next value is typed at once.
        assert_eq!(window.box_holds("New value in the list nature"), "");
        window.text("geyser");
        window.key(Key::Enter);
        window.text("lake");
        window.key(Key::Enter);
        window.multi_says("“lake” is in the list already.");
        assert_eq!(window.box_holds("New value in the list nature"), "lake");
        window.add_list("Keywords", "town");
        window.add_value("town", "Boston");
        window.add_value("town", "[x]");
        window.multi_says("brackets");
        window.click("Add List");
        window.click_role(Role::ComboBox, "The field of the new list", Modifiers::NONE);
        assert!(window.has(Role::Button, "Hierarchical Keywords") && !window.has(Role::Button, "City"));
        window.key(Key::Escape);
        window.click("Add no list");
        window.shows_boxes(&[
            (0, "nature", NO, true),
            (0, "lake", NO, true),
            (0, "geyser", NO, true),
            (0, "river", YES, false),
            (1, "town", NO, true),
            (1, "Boston", NO, true),
        ]);
        window.all_are_named("the MultiTagger");

        // A tick stages at once, and the box shows it before it is staged. No file is touched.
        window.hold.arm_at(|seen| matches!(seen, Seen::Worker(Evt::Ticked(_))));
        window.tick("nature: geyser");
        assert!(window.ticked("nature: geyser"));
        assert!(!window.multi().settled, "it is on its way");
        window.hold.release();
        window.tick("town: Boston");
        window.tick("nature: river");
        let after = [
            (0, "nature", NO, true),
            (0, "lake", NO, true),
            (0, "geyser", YES, true),
            (1, "town", NO, true),
            (1, "Boston", YES, true),
        ];
        window.shows_boxes(&after);
        window.until_pending_is(3);
        assert!(window.says("staged, not written"));
        window.turn_for(Duration::from_millis(200));
        window.shows_boxes(&after);
        assert_eq!(
            std::fs::read(&photo).unwrap(),
            before,
            "nothing is written before Write"
        );
        assert!(!file.exists(), "the lists are written by Save Lists only");

        // The next photo by the button, then all of them: a box that some of them hold.
        window.click("Select the photo after");
        assert_eq!(window.name(), "IMG_00002.jpg");
        window.multi_settles();
        assert!(window.multi().boxes.iter().all(|shown| shown.2 == NO));
        window.click("Select All");
        assert_eq!(window.name(), "3 photos");
        window.shows_boxes(&[
            (0, "nature", NO, true),
            (0, "lake", NO, true),
            (0, "geyser", SOME, true),
            (1, "town", NO, true),
            (1, "Boston", SOME, true),
        ]);
        assert!(!window.ticked("nature: geyser") && window.says("+++"));
        // A half ticked box is ticked for all of them, and a ticked one is taken out of each.
        window.tick("nature: geyser");
        window.tick("nature: lake");
        window.tick("nature: lake");
        window.tick("town: Boston");
        window.tick("town: Boston");
        window.shows_boxes(&[
            (0, "nature", NO, true),
            (0, "lake", NO, true),
            (0, "geyser", YES, true),
            (1, "town", NO, true),
            (1, "Boston", NO, true),
        ]);
        assert_eq!(window.write(), "3 photos written.");
        // The first photo's "river" was ticked off before.
        assert_eq!(
            on_disk(folder),
            pairs([("", "geyser;"), ("", "geyser;"), ("", "geyser;")])
        );

        // Editing the lists: rename, move, remove, sort. The photos stay as they are.
        window.click("Edit geyser in the list nature");
        assert_eq!(window.multi().chosen.as_deref(), Some("geyser"));
        window.all_are_named("the edit line");
        window.edit_line("The value of the list nature", "lake");
        window.key(Key::Enter);
        window.multi_says("already");
        window.edit_line("The value of the list nature", "hot spring");
        window.click("Rename");
        assert_eq!(window.multi().chosen, None);
        window.add_value("nature", "Alp");
        window.click("Sort the list nature");
        window.click("Edit lake in the list nature");
        window.click("Move to the list after");
        assert_eq!(window.multi().chosen.as_deref(), Some("lake"), "it stays chosen there");
        let expected = [
            (0, "nature"),
            (0, "Alp"),
            (0, "hot spring"),
            (1, "town"),
            (1, "Boston"),
            (1, "lake"),
        ];
        assert_eq!(window.listed(), expected.map(|(at, text)| (at, text.to_string())));
        window.click("Remove");
        assert!(!window.has_listed(1, "lake"));
        // A list moves, and one is made and deleted.
        window.click("Edit nature in the list nature");
        window.click("Move the list to the right");
        assert_eq!(window.listed()[0], (0, "town".to_string()));
        window.click("Move the list to the left");
        assert_eq!(window.listed()[0], (0, "nature".to_string()));
        window.add_list("Hierarchical Keywords", "land");
        window.click("Edit land in the list land");
        window.click("Remove the list land");
        assert!(!window.has(Role::Button, "Sort the list land"));
        assert!(!file.exists());

        // Save Lists, with the value that only the photos hold.
        window.click("Save Lists");
        window.multi_says("The lists were saved in");
        let text = || std::fs::read_to_string(&file).unwrap();
        let saved = "[MWG:KEYWORDS]\n [nature]\n  Alp\n  hot spring\n  geyser\n [town]\n  Boston\n\n";
        assert_eq!(text(), saved);
        assert!(!window.multi().can_save);

        // Done asks while there are changes; "Do not save them" leaves the file as it is.
        window.add_value("town", "Oslo");
        window.click("Done");
        assert!(window.multi().asks);
        window.all_are_named("the question about changed lists");
        window.click("Back to the lists");
        assert!(window.has_listed(1, "Oslo"));
        window.click("Done");
        window.click("Do not save them");
        assert_eq!(window.app().multi_tagger(), None);
        assert!(
            window.has(Role::TextInput, "Search the keyword lists"),
            "the keyword panel"
        );
        assert_eq!(text(), saved);
        window.open_multi();
        assert!(window.has_listed(1, "Boston") && !window.has_listed(1, "Oslo"));

        // The file was changed by another program: nothing is saved over it.
        window.add_value("town", "Oslo");
        let edited = saved.replace("Boston", "Bergen");
        std::fs::write(&file, &edited).unwrap();
        window.click("Save Lists");
        window.multi_says("changed by something else");
        assert_eq!(text(), edited);
        assert!(window.has_listed(1, "Oslo"), "what was typed stays");
        window.click("Read Again");
        window.multi_says("once more");
        window.click("Read Again");
        window.multi_settles();
        assert!(window.has_listed(1, "Bergen") && !window.has_listed(1, "Oslo"));

        // "Save the lists" saves and closes; the file before is kept beside it.
        window.add_value("town", "Oslo");
        window.click("Done");
        window.click("Save the lists");
        window.until("it is closed", |app| app.multi_tagger().is_none());
        assert_eq!(text(), edited.replace("  Bergen\n", "  Bergen\n  Oslo\n"));
        let kept = data.join("multikeywords.txt.previous");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), edited);
        assert_eq!(window.app().pending_count(), 0, "editing lists stages nothing");
    });
}

#[test]
fn the_file_of_fpt_is_read_and_a_file_that_holds_other_lines_is_never_saved() {
    for theme in [Theme::Light, Theme::Dark] {
        let data = tempfile::tempdir().unwrap();
        let place = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = place.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let files = [
            file("keywords.txt", "fruit\n apple\n"),
            file("multikeywords.txt", FPT),
            file("deeper.txt", "[MWG:KEYWORDS]\n [animal]\n  dog\n   poodle\n"),
        ];
        let chosen = Mutex::new(files.clone().into_iter());
        let pick: FilePicker = Box::new(move |request, done| {
            assert_eq!(request, FileRequest::MultiLists);
            done(chosen.lock().unwrap().next());
        });
        let (photos, _) = tagged_folder();
        let mut window = settings::start_in(theme, data.path(), pick);
        window.open(photos.path());
        window.open_multi();
        // A keyword list is no file of the MultiTagger: it is not used.
        window.click("Open Lists…");
        window.multi_says("holds no list for the MultiTagger (line 1:");
        assert_eq!(window.multi().boxes, []);
        // FPT's file. A list whose tag no field has cannot be ticked, and says why.
        window.click("Open Lists…");
        window.shows_boxes(&[
            (0, "animal", NO, true),
            (0, "dog", NO, true),
            (0, "river", YES, false),
            (1, "owner", NO, true),
            (1, "me", NO, true),
        ]);
        let notes = window.multi().list_notes;
        assert_eq!(
            notes,
            ["owner: no field of the settings has the tag IPTC:COPYRIGHTNOTICE."]
        );
        assert!(window.says(&notes[0]));
        window.tick("owner: me");
        window.tick("animal: dog");
        window.until_pending_is(1);
        assert_eq!(std::fs::read_to_string(&files[1]).unwrap(), FPT);
        // A file with lines that would be lost: it is ticked from, and never saved.
        window.click("Open Lists…");
        window.multi_says("can be ticked and not changed");
        let problem = "Line 4: “poodle”: the line is no [tag], no [list] below a tag and no value below a list";
        assert_eq!(window.multi().problems, [problem]);
        assert!(window.says(problem));
        assert!(!window.multi().editable && !window.multi().can_save);
        assert!(!window.enabled("Save Lists") && !window.enabled("Add List"));
        assert!(!window.has(Role::TextInput, "New value in the list animal"));
        assert!(!window.has(Role::Button, "Edit dog in the list animal"));
        window.all_are_named("lists that cannot be changed");
        window.multi_settles();
        window.tick("animal: animal");
        window.until_pending_is(2);
        assert!(window.close_window().is_empty(), "there is nothing to ask");
        // The file stays the one in use.
        window.click("Done");
        let lists = Engine::open(data.path()).unwrap().multi_lists().unwrap();
        assert_eq!(lists.path, files[2]);
    }
}

#[test]
fn lists_of_fields_that_hold_no_keywords_are_shown_and_not_ticked() {
    in_both_looks(|data, folder, window| {
        let lists = "[XMP:XMP-PHOTOSHOP:CITY]\n [town]\n  Boston\n  Bergen\n\n[MWG:KEYWORDS]\n [nature]\n  river\n\n";
        std::fs::write(list_file(data), lists).unwrap();
        {
            let engine = Engine::open(data).unwrap();
            let photo = folder.join("IMG_00001.jpg");
            let entry = StageRequest {
                files: vec![photo],
                field_id: "city".to_string(),
                text: "Boston".to_string(),
            };
            assert_eq!(engine.stage(&entry).unwrap().staged.len(), 1);
        }
        window.until_pending_is(1);
        window.open_multi();
        window.shows_boxes(&[
            (0, "town", NO, true),
            (0, "Boston", YES, true),
            (0, "Bergen", NO, true),
            (1, "nature", NO, true),
            (1, "river", YES, true),
        ]);
        assert_eq!(
            window.multi().list_notes,
            ["town: only keywords are edited; City is shown."]
        );
        let box_of = window.harness.get_by_role_and_label(Role::CheckBox, "town: Bergen");
        assert!(box_of.accesskit_node().is_disabled());
        window.tick("town: Bergen");
        window.tick("town: Boston");
        window.turn_for(Duration::from_millis(100));
        assert_eq!(window.app().pending_count(), 1, "nothing more is staged");
        // The list itself is the user's, and is edited like the others.
        window.add_value("town", "Oslo");
        window.click("Save Lists");
        window.multi_says("The lists were saved in");
        let saved = std::fs::read_to_string(list_file(data)).unwrap();
        assert_eq!(saved, lists.replace("  Bergen\n", "  Bergen\n  Oslo\n"));
    });
}

#[test]
fn the_keyboard_alone_ticks_and_edits_the_lists() {
    in_both_looks(|data, _, window| {
        std::fs::write(
            list_file(data),
            "[MWG:KEYWORDS]\n [nature]\n  lake\n  geyser\n [town]\n  Oslo\n\n",
        )
        .unwrap();
        window.open_multi();
        // From the photos to the boxes with Tab.
        let since = Instant::now();
        loop {
            let boxes = window.harness.query_by_role_and_label(Role::Grid, "Boxes of the lists");
            if boxes.expect("the boxes are there").accesskit_node().is_focused() {
                break;
            }
            assert!(since.elapsed() < WAIT, "Tab does not reach the boxes");
            window.key(Key::Tab);
        }
        window.key(Key::ArrowDown);
        window.key(Key::Space);
        assert!(window.ticked("nature: lake"));
        window.key(Key::End);
        // What only the photo holds is the last one.
        window.key(Key::ArrowUp);
        window.key(Key::Space);
        assert!(window.ticked("nature: geyser") && window.ticked("nature: river"));
        window.key(Key::ArrowRight);
        window.key(Key::Space);
        assert!(window.ticked("town: Oslo"));
        window.until_pending_is(3);
        // Enter edits the list, and Enter in the edit line renames.
        window.multi_settles();
        window.key(Key::Enter);
        assert_eq!(window.multi().chosen.as_deref(), Some("Oslo"));
        window.key_with(Modifiers::COMMAND, Key::A);
        window.text("Bergen");
        window.key(Key::Enter);
        assert!(window.has_listed(1, "Bergen") && !window.has_listed(1, "Oslo"));
        // Esc goes back step by step: out of the edit line, to the photos, out of the MultiTagger. The
        // changed lists stay here.
        window.click("Edit Bergen in the list town");
        window.key(Key::Escape);
        assert_eq!(window.multi().chosen, None);
        window.key(Key::ArrowRight);
        assert_eq!(window.name(), "IMG_00002.jpg", "the photos have the keyboard");
        window.key(Key::Escape);
        assert_eq!(window.app().multi_tagger(), None);
        assert!(!list_file(data).with_extension("txt.previous").exists());
        window.click("Menu");
        window.click("MultiTagger (lists not saved)");
        window.multi_settles();
        assert!(window.has_listed(1, "Bergen"));
        // Another page and back: the MultiTagger is there as it was.
        window.key_with(Modifiers::COMMAND, Key::Comma);
        assert_eq!(window.app().page(), Page::Settings);
        window.key(Key::Escape);
        assert!(window.has_listed(1, "Bergen"));
    });
}

#[test]
fn a_tick_is_for_the_photos_that_it_was_made_for_and_a_refused_one_is_not_shown() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(list_file(data.path()), "[MWG:KEYWORDS]\n [nature]\n  lake\n\n").unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.open_multi();
    // The selection goes on while a tick is on its way: the boxes are those of the next photo.
    window.hold.arm_at(|seen| matches!(seen, Seen::Worker(Evt::Ticked(_))));
    window.tick("nature: lake");
    window.click("Select the photo after");
    assert!(window.multi().boxes.iter().all(|shown| shown.2 == NO));
    window.tick("nature: lake");
    assert!(
        !window.ticked("nature: lake"),
        "a photo that is not read is not ticked for"
    );
    window.hold.release();
    window.until_pending_is(1);
    window.shows_boxes(&[(0, "nature", NO, true), (0, "lake", NO, true)]);
    window.click("Select the photo before");
    window.shows_boxes(&[
        (0, "nature", NO, true),
        (0, "lake", YES, true),
        (0, "river", YES, false),
    ]);

    // A tick that the full queue does not take: the box is as it was, with the reason.
    window.fill_queue();
    window.tick("nature: nature");
    assert!(!window.ticked("nature: nature"));
    assert_eq!(
        window.multi().note,
        "Not staged: FastTagger is busy; try again in a moment"
    );
    // So is Save Lists, and the lists stay changed.
    window.add_value("nature", "moss");
    window.click("Save Lists");
    assert!(
        window
            .multi()
            .note
            .contains("The lists were not saved: FastTagger is busy")
    );
    assert!(window.multi().can_save);
    window.hold.release();
    // The photos are read again when the worker has gone through what waits.
    window.click("Select the photo after");
    window.multi_settles();
    window.click("Select the photo before");
    window.multi_settles();
    window.tick("nature: nature");
    window.until_pending_is(2);

    // The photo is made read-only meanwhile: the tick is refused by the engine and is not shown.
    window.multi_settles();
    window.click("Select the photo after");
    window.multi_settles();
    let photo = photos.path().join("IMG_00002.jpg");
    std::fs::write(&photo, b"no photo").unwrap();
    window.tick("nature: lake");
    window.until("the refusal is said", |app| {
        app.multi_tagger()
            .is_some_and(|multi| multi.note.starts_with("Not staged"))
    });
    window.until("the box is not ticked", |app| {
        let boxes = app.multi_tagger().map(|multi| multi.boxes).unwrap_or_default();
        boxes.iter().all(|shown| shown.2 == NO)
    });
    assert_eq!(window.app().pending_count(), 2);
}

#[test]
fn a_window_with_changed_lists_asks_before_it_is_closed() {
    in_both_looks(|data, _, window| {
        std::fs::write(list_file(data), "[MWG:KEYWORDS]\n [nature]\n  lake\n\n").unwrap();
        window.open_multi();
        window.add_value("nature", "moss");
        // Also behind another page.
        window.key_with(Modifiers::COMMAND, Key::Comma);
        assert_eq!(window.app().page(), Page::Settings);
        assert!(window.close_window().contains(&ViewportCommand::CancelClose));
        window.harness.step();
        assert!(window.says("Save the changed lists of the MultiTagger?"));
        // Esc is back to the lists: nothing is closed or left.
        window.key(Key::Escape);
        assert!(!window.says("Save the changed lists of the MultiTagger?"));
        assert_eq!(window.app().page(), Page::Settings);
        assert!(window.close_window().contains(&ViewportCommand::CancelClose));
        window.harness.step();
        window
            .hold
            .arm_at(|seen| matches!(seen, Seen::Worker(Evt::ListsSaved(_))));
        window.click("Save the lists");
        window.until_held("the save");
        // It is being saved: closing waits for it, and does not ask again.
        assert!(window.close_window().contains(&ViewportCommand::CancelClose));
        window.harness.step();
        assert!(!window.says("Save the changed lists of the MultiTagger?"));
        window.hold.release();
        let since = Instant::now();
        loop {
            window.harness.step();
            let commands = &window.harness.output().viewport_output[&ViewportId::ROOT].commands;
            if commands.contains(&ViewportCommand::Close) {
                break;
            }
            assert!(since.elapsed() < WAIT, "the window does not close");
            std::thread::sleep(Duration::from_millis(3));
        }
        let saved = std::fs::read_to_string(list_file(data)).unwrap();
        assert_eq!(saved, "[MWG:KEYWORDS]\n [nature]\n  lake\n  moss\n  river\n\n");
        // Now nothing is in its way.
        assert!(!window.close_window().contains(&ViewportCommand::CancelClose));
    });
}

#[test]
fn many_lists_are_scrolled_with_their_names_and_the_keyboard_brings_them_into_view() {
    in_both_looks(|data, _, window| {
        let mut lists = "[MWG:KEYWORDS]\n".to_string();
        for list in 0..9 {
            lists.push_str(&format!(" [list {list}]\n"));
            (0..300).for_each(|value| lists.push_str(&format!("  value {list} {value}\n")));
        }
        std::fs::write(list_file(data), lists).unwrap();
        window.open_multi();
        assert!(window.has(Role::CheckBox, "list 0: value 0 0"));
        assert!(
            !window.has(Role::CheckBox, "list 0: value 0 299"),
            "only what is on screen is drawn"
        );
        assert!(!window.has(Role::CheckBox, "list 8: value 8 0"));
        let boxes = window.harness.get_by_role_and_label(Role::Grid, "Boxes of the lists");
        boxes.focus();
        for _ in 0..8 {
            window.key(Key::ArrowRight);
        }
        for _ in 0..3 {
            window.harness.step();
        }
        assert!(window.has(Role::CheckBox, "list 8: value 8 0"));
        let (name, value) = (
            window.left_of(Role::Button, "Sort the list list 8"),
            window.left_of(Role::CheckBox, "list 8: value 8 0"),
        );
        assert!(
            (name - value).abs() < 1.0,
            "the name at {name} is over its boxes at {value}"
        );
        window.key(Key::End);
        window.harness.step();
        assert!(window.has(Role::CheckBox, "list 8: value 8 299"));
        // A new value comes into view, at the end of its list.
        window.add_value("list 8", "one more");
        window.harness.step();
        assert!(window.has(Role::CheckBox, "list 8: one more"));
        // The entry box of a list that is not on screen brings its list.
        window
            .harness
            .get_by_role_and_label(Role::TextInput, "New value in the list list 0")
            .focus();
        for _ in 0..4 {
            window.harness.step();
        }
        let name = window.left_of(Role::Button, "Sort the list list 0");
        let panel = window.left_of(Role::Grid, "Boxes of the lists");
        assert!((name - panel).abs() < 1.0, "the name at {name}, the panel at {panel}");
    });
}
