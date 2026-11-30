//! Inspect and Compare, as FPT has them (SPEC.md §3.2), in the light and in the dark look.

use super::*;
use eframe::egui::{OutputCommand, PointerButton, Theme, ViewportCommand, ViewportEvent, ViewportId};
use fasttagger::table_page::TablePage;

const BUSY: &str = "FastTagger is busy; try again in a moment";

/// Runs a scenario in both looks.
fn in_both_looks(scenario: impl Fn(Theme)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        scenario(theme);
    }
}

/// Photos with these keywords: P1.jpg, P2.jpg and so on.
fn keyword_folder(keywords: &[&[&str]]) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for (seed, keywords) in (1..).zip(keywords) {
        put_photo(folder.path(), &format!("P{seed}.jpg"), seed, keywords);
    }
    folder
}

impl Window {
    fn table(&self) -> &TablePage {
        self.app().table_page()
    }

    /// The cells of the one column of Inspect.
    fn table_column(&self) -> Vec<String> {
        self.table().rows().into_iter().map(|row| row[1].clone()).collect()
    }

    /// A window with this look and this folder, whose photos are all selected.
    fn with_photos(theme: Theme, data: &Path, photos: &Path) -> Window {
        let mut window = start(data);
        window.harness.step();
        window.click("Menu");
        let look = if theme == Theme::Light { "Light" } else { "Dark" };
        window.click_role(Role::RadioButton, look, Modifiers::NONE);
        window.key(Key::Escape);
        assert_eq!(window.harness.ctx.theme(), theme);
        window.open(photos);
        window.key_with(Modifiers::COMMAND, Key::A);
        window.until("all are read", App::is_read);
        window
    }

    fn open_table(&mut self, entry: &str) {
        self.click("Menu");
        self.click(entry);
        self.table_is_read();
    }

    fn table_is_read(&mut self) {
        self.until("the table is read", |app| app.table_page().is_settled());
    }

    fn until_column(&mut self, wanted: &[&str]) {
        let wanted: Vec<String> = wanted.iter().map(|text| (*text).to_string()).collect();
        self.until("the cells", move |app| {
            let rows = app.table_page().rows();
            rows.iter().map(|row| &row[1]).eq(wanted.iter())
        });
    }

    /// The table has a cell, by what a screen reader says of it.
    fn has_table_cell(&self, label: &str) {
        let cells: Vec<String> = self.cells().into_iter().map(|(label, _)| label).collect();
        assert!(cells.iter().any(|cell| cell == label), "no {label:?}: {cells:?}");
    }

    fn click_table_cell(&mut self, label: &str, modifiers: Modifiers) {
        self.has_table_cell(label);
        self.click_role(Role::ListBoxOption, label, modifiers);
    }

    fn double_click_table_cell(&mut self, label: &str) {
        let cell = self.harness.get_by_role_and_label(Role::ListBoxOption, label);
        let pos = cell.rect().center();
        // Every event is a frame of its own here, and a frame is a quarter of a second.
        let context = self.harness.ctx.clone();
        let delay = |seconds| context.options_mut(|options| options.input_options.max_double_click_delay = seconds);
        for _ in 0..4 {
            self.harness.step();
        }
        delay(2.5);
        self.harness.event(Event::PointerMoved(pos));
        for pressed in [true, false, true, false] {
            self.harness.event(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        self.harness.step();
        delay(0.3);
        self.harness.step();
    }

    /// "Change", until so many changes are pending and the rows were read again.
    fn change_cells(&mut self, pending: usize) {
        self.click("Stage the changed cells");
        self.until("the cells are staged", move |app| {
            app.pending_count() == pending && app.table_page().is_settled()
        });
    }

    fn copy_from_table(&mut self) -> String {
        self.harness.event(Event::Copy);
        self.harness.step();
        let commands = &self.harness.output().platform_output.commands;
        let copied = commands.iter().find_map(|command| match command {
            OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
        copied.expect("the cells are on the clipboard")
    }

    fn paste_into_table(&mut self, text: &str) {
        self.harness.event(Event::Paste(text.to_string()));
        self.harness.step();
        self.harness.step();
    }
}

/// Inspect with Search & Replace (SPEC.md §3.2; FPT: "a handy way to replace one keyword with another in
/// a large number of files"): the cells are edited like a spreadsheet's, nothing is staged until Change, and nothing is
/// written but by "Write Changed Metadata".
#[test]
fn inspect_is_edited_like_a_spreadsheet_and_stages_only_on_change() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = keyword_folder(&[&["dog", "ox"], &["cat"], &["Dog"], &[], &["dog"]]);
        let file = |number: usize| photos.path().join(format!("P{number}.jpg"));
        stage_elsewhere(&Engine::open(data.path()).unwrap(), &file(1), "+++staged");
        let before: Vec<Vec<u8>> = (1..=5).map(|number| std::fs::read(file(number)).unwrap()).collect();
        let mut window = Window::with_photos(theme, data.path(), photos.path());

        // Every photo is a row, and what is staged is in it (FPT: "DOES include pending changes").
        window.open_table("Inspect Metadata");
        assert_eq!(window.app().page(), Page::Inspect);
        assert_eq!(window.table().title(), "Inspect Metadata: 5 photos");
        assert!(window.says("Inspect Metadata: 5 photos"));
        assert_eq!(window.table_column(), ["dog; ox; staged;", "cat;", "Dog;", "", "dog;"]);
        window.has_table_cell("P1.jpg: dog; ox; staged; (staged)");
        window.all_are_named("Inspect");
        assert!(!window.enabled("Stage the changed cells"));
        // The table has the keyboard at once.
        window.key(Key::ArrowDown);
        assert_eq!(window.table().current(), (1, 0));

        // Enter starts to type at the end of what the cell holds; Enter takes it over and goes down.
        window.click_table_cell("P2.jpg: cat;", Modifiers::NONE);
        assert_eq!(window.table().current_text(), "cat;");
        assert!(window.says("The current cell: cat;"));
        let last = |window: &Window| {
            let cell = window
                .harness
                .get_by_role_and_label(Role::ListBoxOption, "P5.jpg: dog;");
            cell.rect()
        };
        let before_entry = last(&window);
        window.key(Key::Enter);
        assert!(window.table().is_editing());
        assert_eq!(last(&window), before_entry, "the rows stay where they are");
        window.all_are_named("a cell that is typed into");
        window.text(" lion");
        window.key(Key::Enter);
        assert!(!window.table().is_editing());
        assert_eq!(window.table_column()[1], "cat; lion");
        window.has_table_cell("P2.jpg: cat; lion (changed)");
        assert_eq!(window.table().current(), (2, 0));
        // Typing replaces; Esc gives it up, and does not leave the page.
        window.text("x");
        assert!(window.table().is_editing());
        window.text("y");
        assert_eq!(window.box_holds("The cell that is typed into"), "xy");
        window.key(Key::Escape);
        assert!(!window.table().is_editing());
        assert_eq!(window.app().page(), Page::Inspect);
        assert_eq!(window.table_column()[2], "Dog;");
        // The keys and a double click go on from there.
        window.key(Key::ArrowDown);
        assert_eq!(window.table().current(), (3, 0));
        window.text("new");
        // A click into another cell takes over what was typed.
        window.click_table_cell("P5.jpg: dog;", Modifiers::NONE);
        assert_eq!(window.table_column()[3], "new");
        assert_eq!(window.table().changed(), 2);
        window.double_click_table_cell("P4.jpg: new (changed)");
        assert!(window.table().is_editing());
        window.key(Key::Escape);
        assert!(!window.table().is_editing());

        // Search minds no case, starts at the current cell and wraps around.
        window.type_into("Search for", "dog;");
        window.click("Search");
        assert_eq!(window.table().current(), (4, 0));
        window.click("Search");
        assert_eq!(window.table().current(), (0, 0));
        window.click("Search");
        assert_eq!(window.table().current(), (2, 0), "Dog");
        window.has_table_cell("P3.jpg: Dog; (found)");
        // Replace does: here nothing is replaced. It goes on to the next one.
        window.type_into("Replace with", "wolf;");
        window.click("Replace");
        assert_eq!(window.table_column()[2], "Dog;");
        assert_eq!(window.table().current(), (4, 0));
        window.click("Replace");
        assert_eq!(window.table_column()[4], "wolf;");
        window.click("Replace All");
        assert_eq!(window.table().note(), "1 cell changed.");
        assert!(window.says("1 cell changed."));
        assert_eq!(
            window.table_column(),
            ["wolf; ox; staged;", "cat; lion", "Dog;", "new", "wolf;"]
        );
        assert_eq!(window.table().changed(), 4);
        assert!(window.says("4 changed cells"));
        assert_eq!(window.app().pending_count(), 1, "nothing is staged until Change");
        window.all_are_named("changed cells");

        // With changed cells the page is not left, nothing is written and the window stays: Esc, the
        // button, the title bar.
        window.click_table_cell("P3.jpg: Dog; (found)", Modifiers::NONE);
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Inspect);
        let stays = "Changed cells are not staged. Press Change to stage them. Press Discard to drop them.";
        assert_eq!(window.table().note(), stays);
        window.click("Back to the photos");
        window.click("1 pending change");
        window.click("Write Changed Metadata");
        assert_eq!(window.app().page(), Page::Inspect);
        assert!(!window.app().is_writing());
        let viewport = window
            .harness
            .input_mut()
            .viewports
            .entry(ViewportId::ROOT)
            .or_default();
        viewport.events.push(ViewportEvent::Close);
        window.harness.step();
        let commands = &window.harness.output().viewport_output[&ViewportId::ROOT].commands;
        assert!(commands.contains(&ViewportCommand::CancelClose), "{commands:?}");
        assert_eq!(window.table().changed(), 4);

        // Now they are staged, and still not written.
        window.change_cells(5);
        window.until_column(&["wolf; ox; staged;", "cat; lion;", "Dog;", "new;", "wolf;"]);
        assert_eq!(window.table().changed(), 0);
        assert_eq!(window.table().note(), "4 changes are staged.");
        // Ctrl-S is Change too, also while a cell is typed into.
        window.click_table_cell("P3.jpg: Dog; (found)", Modifiers::NONE);
        window.text("+++pup");
        window.key_with(Modifiers::COMMAND, Key::S);
        window.until("it is staged", |app| app.pending_count() == 6);
        window.until_column(&["wolf; ox; staged;", "cat; lion;", "Dog; pup;", "new;", "wolf;"]);
        for (number, bytes) in (1..=5).zip(&before) {
            assert_eq!(&std::fs::read(file(number)).unwrap(), bytes, "P{number}.jpg");
        }

        // Back at the photos the selection is as it was, and the panel shows what is staged.
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
        assert_eq!(window.app().selection(), [0, 1, 2, 3, 4]);
        window.until("the panel has read them", App::is_read);
        let status = window.write();
        assert!(status.starts_with('5'), "{status}");
        let engine = Engine::open(data.path()).unwrap();
        let held: Vec<String> = (1..=5)
            .map(|number| engine.view(&file(number)).unwrap().text("keywords"))
            .collect();
        assert_eq!(held, ["wolf; ox; staged;", "cat; lion;", "Dog; pup;", "new;", "wolf;"]);
    });
}

/// Inspect with its count of words (SPEC.md §3.2): other fields are shown and searched, and only keywords are
/// edited.
#[test]
fn inspect_counts_words_sorts_and_shows_other_fields_to_be_read() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = keyword_folder(&[&["b", "wild"], &["a"], &[], &["wild", "boar"]]);
        let mut window = Window::with_photos(theme, data.path(), photos.path());
        window.open_table("Inspect Metadata");
        let words = |window: &Window| -> Vec<String> {
            let words = window.table().words().iter();
            words.map(|(word, count)| format!("{word} {count}")).collect()
        };
        assert_eq!(words(&window), ["a; 1", "b; 1", "boar; 1", "wild; 2"]);
        // The picture is that of the current row's photo, and no other is kept.
        window.until("the picture", |app| app.table_page().pictures() == 1);

        // A click on a word finds it, from the top.
        window.click_table_cell("P4.jpg: wild; boar;", Modifiers::NONE);
        window.until("the other picture", |app| app.table_page().pictures() == 1);
        window.click("Find wild; 2");
        assert_eq!(window.table().current(), (0, 0));
        assert_eq!(window.table().search(), "wild;");
        let found: Vec<bool> = (0..4).map(|at| window.table().cells(at)[0].found).collect();
        assert_eq!(found, [true, false, false, true]);
        window.type_into("Search for", "nowhere");
        window.key(Key::Enter);
        assert_eq!(window.table().note(), "Not found.");
        assert_eq!(window.focused(), "Search for", "one may go on typing");

        // A click on a column title sorts, blanks on top; a second one turns the order round. What is
        // changed stays with its photo.
        window.click_table_cell("P2.jpg: a;", Modifiers::NONE);
        window.text("z");
        window.click("Sort by Keywords");
        assert_eq!(window.table_column(), ["", "b; wild;", "wild; boar;", "z"]);
        assert_eq!(window.table().current(), (3, 0), "the cell stays the current one");
        assert_eq!(words(&window), ["b; 1", "boar; 1", "wild; 2", "z; 1"]);
        window.click("Sort by Keywords");
        assert_eq!(window.table_column(), ["z", "wild; boar;", "b; wild;", ""]);
        window.click("Sort by File");
        assert_eq!(window.table_column(), ["b; wild;", "z", "", "wild; boar;"]);

        // Another field is shown when nothing is changed.
        let choose = |window: &mut Window, field: &str| {
            window.click_role(Role::ComboBox, "The field to inspect", Modifiers::NONE);
            window.click(field);
        };
        choose(&mut window, "Title");
        assert!(window.table().note().starts_with("Changed cells are not staged."));
        assert!(window.has(Role::Button, "Sort by Keywords"));
        window.click("Discard the changed cells");
        assert_eq!(window.table_column()[1], "a;");
        choose(&mut window, "Title");
        window.until("the titles", |app| {
            app.table_page().is_settled() && app.table_page().rows().iter().all(|row| row[1].is_empty())
        });
        assert!(window.has(Role::Button, "Sort by Title"));
        // It is read, and not edited.
        window.click_table_cell("P2.jpg: ", Modifiers::NONE);
        let only_keywords = "Title is shown here and not edited: only keywords are.";
        assert_eq!(window.table().current_note(), only_keywords);
        assert!(window.says(only_keywords));
        window.text("t");
        window.key(Key::Enter);
        assert!(!window.table().is_editing());
        assert_eq!(window.table().changed(), 0);
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// FPT: "You may copy and paste contiguous groups of cells."
#[test]
fn groups_of_cells_are_copied_and_pasted() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = keyword_folder(&[&["a"], &["b", "c"], &[], &[]]);
        let mut window = Window::with_photos(theme, data.path(), photos.path());
        window.open_table("Inspect Metadata");
        window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
        window.key_with(Modifiers::SHIFT, Key::ArrowDown);
        assert_eq!(window.table().selected(), ((0, 0), (1, 0)));
        // A click with Shift selects up to the cell too.
        window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
        window.click_table_cell("P2.jpg: b; c;", Modifiers::SHIFT);
        assert_eq!(window.table().selected(), ((0, 0), (1, 0)));
        let copied = window.copy_from_table();
        assert_eq!(copied, "a;\nb; c;");
        window.click_table_cell("P3.jpg: ", Modifiers::NONE);
        window.paste_into_table(&copied);
        assert_eq!(window.table_column(), ["a;", "b; c;", "a;", "b; c;"]);
        assert_eq!(window.table().note(), "2 cells pasted.");
        // One value goes into each selected cell.
        window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
        let copied = window.copy_from_table();
        window.key_with(Modifiers::COMMAND, Key::A);
        window.paste_into_table(&copied);
        assert_eq!(window.table_column(), ["a;"; 4]);
        assert_eq!(window.table().changed(), 3);
        // A cell that is typed into has the keys of any entry box: it takes the text in.
        window.click_table_cell("P2.jpg: a; (changed)", Modifiers::NONE);
        window.key(Key::Enter);
        window.paste_into_table(&copied);
        assert_eq!(window.box_holds("The cell that is typed into"), "a;a;");
        window.key(Key::Enter);
        assert_eq!(window.table_column()[1], "a;a;");
        window.change_cells(3);
        window.until_column(&["a;"; 4]);
        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// Compare with Search & Replace (SPEC.md §3.2): two to eight photos side by side, differences marked, values copied.
#[test]
fn compare_shows_a_few_photos_side_by_side_and_copies_keywords_between_them() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let all: [&[&str]; 9] = [&["a"], &["b", "c"], &["a"], &[], &[], &[], &[], &[], &[]];
        let photos = keyword_folder(&all);
        let mut window = Window::with_photos(theme, data.path(), photos.path());
        // Nine photos, and one, are not compared.
        let can = |window: &mut Window, wanted: bool| {
            window.click("Menu");
            assert_eq!(window.enabled("Compare Metadata"), wanted);
            assert!(window.enabled("Inspect Metadata"));
            window.key(Key::Escape);
        };
        assert_eq!(window.app().selection().len(), 9);
        can(&mut window, false);
        window.click_photo("P1.jpg", Modifiers::NONE);
        can(&mut window, false);
        window.click_photo("P3.jpg", Modifiers::SHIFT);
        assert_eq!(window.app().selection(), [0, 1, 2]);
        window.until("they are read", App::is_read);
        can(&mut window, true);
        window.open_table("Compare Metadata");
        assert_eq!(window.app().page(), Page::Compare);
        assert_eq!(window.table().title(), "Compare Metadata: 3 photos");
        for name in ["P1.jpg", "P2.jpg", "P3.jpg"] {
            assert!(window.has(Role::Button, &format!("Sort by {name}")), "{name}");
        }
        window.until("each photo shows its picture", |app| app.table_page().pictures() == 3);
        window.all_are_named("Compare");
        let rows = window.table().rows();
        let has = |row: &[&str]| rows.iter().any(|one| one == row);
        assert!(has(&["Field", "Keywords", "a;", "b; c;", "a;"]), "{rows:?}");
        assert!(has(&["XMP:XMP-dc", "Subject", "a", "b; c", "a"]), "{rows:?}");
        assert!(has(&["Field", "Title", "", "", ""]), "{rows:?}");
        window.has_table_cell("Field Keywords of P2.jpg: b; c; (differs)");
        window.has_table_cell("Field Title of P2.jpg: ");

        // The filter.
        window.tick("Only differences");
        let rows = window.table().rows();
        assert!(!rows.is_empty() && rows.iter().all(|row| row[1] != "Title"), "{rows:?}");
        window.tick("Only the fields of the settings");
        assert_eq!(window.table().rows(), [["Field", "Keywords", "a;", "b; c;", "a;"]]);

        // Keywords are copied from the current cell to one photo, or to all others.
        window.click_table_cell("Field Keywords of P2.jpg: b; c; (differs)", Modifiers::NONE);
        assert!(!window.has(Role::Button, "Copy to P2.jpg"), "it is the current one");
        window.click("Copy to P3.jpg");
        assert_eq!(window.table().rows(), [["Field", "Keywords", "a;", "b; c;", "b; c;"]]);
        window.click("Discard the changed cells");
        window.click("Copy to all others");
        assert_eq!(
            window.table().rows(),
            [["Field", "Keywords", "b; c;", "b; c;", "b; c;"]]
        );
        assert_eq!(window.table().note(), "2 cells copied.");
        // And edited cell by cell.
        window.key(Key::ArrowRight);
        window.text("typed");
        window.key(Key::Enter);
        window.change_cells(2);
        window.until("what is staged is read", |app| {
            app.table_page().rows() == [["Field", "Keywords", "b; c;", "b; c;", "typed;"]]
        });
        window.has_table_cell("Field Keywords of P3.jpg: typed; (differs) (staged)");

        // The tags below show the files as they are, and are not edited.
        window.tick("Only the fields of the settings");
        window.click_table_cell("XMP:XMP-dc Subject of P1.jpg: a (differs)", Modifiers::NONE);
        assert!(window.table().current_note().contains("as it is on disk"));
        window.text("x");
        assert!(!window.table().is_editing());
        window.click("Copy to P2.jpg");
        assert_eq!(window.table().changed(), 0);
        // A tag is found by its name too.
        window.type_into("Search for", "SUBJECT");
        window.click("Search");
        let at = window.table().current().0;
        assert_eq!(window.table().rows()[at][1], "Subject");
        window.click("Sort by Tag");
        let tags = window.table().rows().into_iter().map(|row| row[1].to_lowercase());
        assert!(tags.is_sorted());

        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Browse);
        assert_eq!(window.app().selection(), [0, 1, 2]);
        assert_eq!(Engine::open(data.path()).unwrap().pending().unwrap().len(), 2);
    });
}

/// SPEC.md §1.1, §3.9: the table may be older than the photo. Nothing is staged over what another FastTagger
/// staged meanwhile, and what was typed stays until the user drops it.
#[test]
fn a_table_beside_another_fasttagger_stages_nothing_unseen_and_the_folder_waits_for_it() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = keyword_folder(&[&["a"], &["b"]]);
        let mut window = Window::with_photos(theme, data.path(), photos.path());
        window.open_table("Inspect Metadata");
        window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
        window.text("mine");
        window.key(Key::Enter);
        // The second one is being typed when the rows are read again.
        window.text("mine ");
        let other = Engine::open(data.path()).unwrap();
        stage_elsewhere(&other, &photos.path().join("P1.jpg"), "theirs");
        window.until("it is seen", |app| app.pending_count() == 1);
        window.until("the rows are read again", |app| app.table_page().cells(0)[0].staged);
        assert!(window.table().is_editing());
        window.text("too");
        window.key(Key::Enter);
        assert_eq!(window.table_column(), ["mine", "mine too"], "what was typed stays");

        window.change_cells(2);
        let note = window.table().note();
        assert!(
            note.contains("1 change is staged. 1 changed cell not staged. P1.jpg:"),
            "{note}"
        );
        window.until_column(&["mine", "mine too;"]);
        assert_eq!(window.table().changed(), 1);
        // A folder that is opened meanwhile waits for the page.
        let elsewhere = keyword_folder(&[&["z"]]);
        window.harness.state_mut().open_folder(elsewhere.path());
        window.until("it says so", |app| {
            app.folder_status() == "The folder is shown when this page is closed."
        });
        assert_eq!(window.app().page(), Page::Inspect);
        assert_eq!(window.app().entries().len(), 2);
        window.click("Discard the changed cells");
        assert_eq!(window.table_column(), ["theirs;", "mine too;"]);
        window.key(Key::Escape);
        window.until("the folder is shown", |app| app.entries().len() == 1 && app.is_read());
        let pending: Vec<String> = other
            .pending()
            .unwrap()
            .iter()
            .map(|op| fasttagger_core::plan::entry_text(&op.action))
            .collect();
        assert_eq!(pending, ["theirs;", "mine too;"]);

        // With nothing changed the page is closed for a folder, also by the menu of the folders.
        window.open_table("Inspect Metadata");
        window.harness.state_mut().open_folder(photos.path());
        window.until("the first folder is shown", |app| {
            app.entries().len() == 2 && app.is_read()
        });
        assert_eq!(window.app().page(), Page::Browse);
    });
}

#[test]
fn a_table_that_the_full_queue_refused_stays() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = keyword_folder(&[&["a"], &["b"]]);
        let mut window = Window::with_photos(theme, data.path(), photos.path());
        window.open_table("Inspect Metadata");
        window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
        window.text("typed");
        window.fill_queue();
        // Change takes over what is being typed, and is refused.
        window.click("Stage the changed cells");
        assert_eq!(window.table().note(), format!("Not staged: {BUSY}"));
        assert_eq!(window.table_column(), ["typed", "b;"]);
        assert_eq!(window.table().changed(), 1);
        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Inspect);
        // With room in the queue it is staged.
        window.hold.release();
        let since = Instant::now();
        window.click("Stage the changed cells");
        while window.table().note().contains(BUSY) {
            assert!(since.elapsed() < WAIT, "the queue has room again");
            window.turn_for(Duration::from_millis(10));
            window.click("Stage the changed cells");
        }
        window.until("it is staged", |app| {
            app.pending_count() == 1 && app.table_page().is_settled()
        });
        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// The window ends without being asked whether it may (the session ends): what was changed is staged.
#[test]
fn what_is_changed_in_a_table_is_staged_when_the_window_ends() {
    let data = tempfile::tempdir().unwrap();
    let photos = keyword_folder(&[&["a"], &["b"]]);
    let mut window = Window::with_photos(Theme::Light, data.path(), photos.path());
    window.open_table("Inspect Metadata");
    window.click_table_cell("P1.jpg: a;", Modifiers::NONE);
    window.text("changed");
    window.key(Key::Enter);
    window.text("being typed");
    window.harness.state_mut().close();
    drop(window);
    assert_eq!(Engine::open(data.path()).unwrap().pending_count().unwrap(), 2);
}

/// FPT's descriptive values (SPEC.md §3.2): the tags of Compare show what their values mean when the box
/// is ticked, the current cell says what is stored, and what differs is what is stored.
#[test]
fn compare_shows_descriptive_values_when_the_box_is_ticked() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    super::metadata::put_colour_space(photos.path(), "P1.jpg", 1);
    super::metadata::put_colour_space(photos.path(), "P2.jpg", 65535);
    let mut window = Window::with_photos(Theme::Light, data.path(), photos.path());
    window.open_table("Compare Metadata");
    let row = |window: &Window| {
        let rows = window.table().rows();
        rows.into_iter().find(|row| row[1] == "ColorSpace").unwrap_or_default()
    };
    assert_eq!(row(&window), ["EXIF:ExifIFD", "ColorSpace", "1", "65535"]);
    window.tick("Descriptive values");
    assert_eq!(row(&window), ["EXIF:ExifIFD", "ColorSpace", "sRGB", "Uncalibrated"]);
    window.click_table_cell(
        "EXIF:ExifIFD ColorSpace of P2.jpg: Uncalibrated (differs)",
        Modifiers::NONE,
    );
    assert_eq!(window.table().current_text(), "Uncalibrated (stored as 65535)");
    window.all_are_named("Compare with descriptive values");
    // View All Metadata opens with the box as Compare left it.
    window.key(Key::Escape);
    window.key_with(Modifiers::COMMAND, Key::I);
    window.until("the file is read", |app| {
        app.page() == Page::Metadata && app.metadata().is_read()
    });
    assert!(window.app().metadata().is_descriptive());
}

/// Eight photos with long names, in a small window: every button of the page is there, and inside it.
#[test]
fn eight_photos_are_compared_in_a_small_window() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    for seed in 1..=8 {
        let name = format!("A photo with a rather long name, number {seed}.jpg");
        put_photo(photos.path(), &name, seed, &["a"]);
    }
    let mut window = Window::with_photos(Theme::Light, data.path(), photos.path());
    window.harness.set_size(eframe::egui::vec2(900.0, 600.0));
    window.turn_for(Duration::from_millis(30));
    window.open_table("Compare Metadata");
    window.all_are_named("eight photos");
    for label in [
        "Copy to all others",
        "Stage the changed cells",
        "Discard the changed cells",
        "Replace All",
        "Sort by A photo with a rather long name, number 8.jpg",
    ] {
        let rect = window.harness.get_by_role_and_label(Role::Button, label).rect();
        assert!(rect.right() <= 900.0 && rect.bottom() <= 600.0, "{label}: {rect:?}");
    }
    for label in [
        "Only differences",
        "Only the fields of the settings",
        "Descriptive values",
    ] {
        let rect = window.harness.get_by_role_and_label(Role::CheckBox, label).rect();
        let title = window.harness.get_by_label("Compare Metadata: 8 photos").rect();
        assert!(
            rect.left() >= title.right() && rect.right() <= 900.0,
            "{label}: {rect:?}, the title {title:?}"
        );
    }
    // Rows are seen between what is above and what is below them.
    assert!(window.cells().len() >= 16, "{:?}", window.cells());
}
