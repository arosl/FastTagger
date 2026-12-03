//! The Settings page: fields, keyword lists and abbreviations (SPEC.md §3.2, §3.9), in the light and in
//! the dark look.

use super::*;
use eframe::egui::Theme;
use fasttagger::settings::Draft;
use fasttagger_core::plan::{FieldDefinition, default_fields};

/// The fields of a new installation.
const FIELDS: usize = 8;

/// Runs a scenario in both looks.
pub(super) fn in_both_looks(scenario: impl Fn(Theme)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        scenario(theme);
    }
}

/// A window that has this look. It is chosen in the menu: the harness puts its own in the place of one
/// that was kept.
pub(super) fn start_in(theme: Theme, data: &Path, pick_file: FilePicker) -> Window {
    let name = match theme {
        Theme::Light => "Light",
        Theme::Dark => "Dark",
    };
    let mut window = start_with(data, no_folder(), pick_file, None);
    window.harness.step();
    window.click("Menu");
    window.click_role(Role::RadioButton, name, Modifiers::NONE);
    assert_eq!(window.harness.ctx.theme(), theme);
    window.key(Key::Escape);
    window
}

/// A keyword list that the dialog answers with, as a spreadsheet saves it with tabs (as FPT takes them,
/// SPEC.md §3.2). Its last line cannot be chosen from.
fn list_to_pick(folder: &Path) -> (PathBuf, FilePicker) {
    let list = folder.join("places.csv");
    std::fs::write(&list, "Norway\t\r\n\tTelemark\t\r\nbad|line\t\r\n").unwrap();
    let chosen = list.clone();
    let pick: FilePicker = Box::new(move |request, done| {
        assert_eq!(request, FileRequest::KeywordList);
        done(Some(chosen.clone()));
    });
    (list, pick)
}

fn field(id: &str, label: &str, tag: &str) -> FieldDefinition {
    FieldDefinition {
        id: id.to_string(),
        label: label.to_string(),
        tags: vec![tag.to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "user".to_string(),
    }
}

impl Window {
    /// Opens the settings by the menu, and waits until they are read.
    fn open_settings(&mut self) {
        self.click("Menu");
        self.click("Settings…");
        self.until("the settings are read", |app| {
            app.page() == Page::Settings && app.settings().draft().is_some()
        });
    }

    fn draft(&self) -> &Draft {
        self.app().settings().draft().expect("there is a working copy")
    }

    fn note(&self) -> String {
        self.app().settings().note().to_string()
    }

    /// Puts a text in the place of the one in an entry box.
    pub(super) fn type_into(&mut self, label: &str, text: &str) {
        self.go_into(label);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(text);
        // What has the keyboard says whether the click into the box was lost.
        assert_eq!(
            self.box_holds(label),
            text,
            "the keyboard is at {:?}, on the page {:?}",
            self.focused(),
            self.app().page()
        );
    }

    fn until_note(&mut self, text: &'static str) {
        self.until(text, move |app| app.settings().note().contains(text));
        assert!(self.says(text));
    }

    /// What was pressed is worked off by the worker.
    pub(super) fn until_saved(&mut self) {
        self.until_note("Saved. Changes that are already pending stay as they are.");
        assert!(!self.app().settings().is_changed());
        assert!(!self.enabled("Save"));
    }

    pub(super) fn focused(&self) -> String {
        let nodes = self.harness.root().children_recursive();
        let label = nodes
            .filter(|node| node.accesskit_node().is_focused())
            .find_map(|node| node.accesskit_node().label());
        label.unwrap_or_default()
    }
}

#[test]
fn settings_change_fields_keyword_lists_and_abbreviations_only_when_they_are_saved() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let lists = tempfile::tempdir().unwrap();
        let (list, pick) = list_to_pick(lists.path());
        let (photos, first) = tagged_folder();
        let mut window = start_in(theme, data.path(), pick);
        window.choose_for("keywords");
        window.open(photos.path());
        assert!(window.says("There is no keyword list yet"));
        window.open_settings();
        assert_eq!(window.note(), "");
        assert_eq!(window.draft().fields.len(), FIELDS);
        assert_eq!(window.box_holds("Label of field 1"), "Title");
        assert_eq!(window.box_holds("Tags of field 1"), "XMP:XMP-dc:Title");
        assert_eq!(window.draft().fields[3].flat, "Keywords");
        assert!(!window.enabled("Save"));
        assert!(window.has(Role::Button, "Back to the photos"));
        window.all_are_named("the fields");

        // A tag without a group cannot be written: its row says so as it is typed.
        window.type_into("Tags of field 1", "Title");
        assert!(window.says("names no group"));
        assert!(window.enabled("Save"));
        // Two tags for one field is FPT's way to write a value to two places.
        window.type_into("Tags of field 1", "IPTC:ObjectName, XMP-dc:Title");
        assert!(!window.says("names no group"));
        window.type_into("Label of field 1", "Headline");
        // A label that another field has is refused, and nothing is saved.
        window.click("Add a field");
        assert_eq!(window.focused(), "Label of field 9");
        window.text("Headline");
        window.key(Key::Tab);
        window.text("XMP-photoshop:Headline");
        assert_eq!(window.box_holds("Tags of field 9"), "XMP-photoshop:Headline");
        window.click("Save");
        assert_eq!(window.note(), "Nothing was saved: Two fields have the label Headline.");
        assert!(window.says("Two fields have the label Headline."));
        window.type_into("Label of field 9", "Short headline");

        window.click("Abbreviations");
        window.click("Add an abbreviation");
        assert_eq!(window.focused(), "Abbreviation 1");
        window.text("yst");
        window.type_into("Expansion 1", "Yellowstone;");
        window.tick("Use Abbreviations");
        window.all_are_named("the abbreviations");

        // A keyword list file is added through the file dialog; the worker reads it and says what is
        // wrong with it.
        window.click("Keyword lists");
        assert!(window.says("There is no keyword list yet."));
        window.click("Add a keyword list file…");
        let checked = list.clone();
        window.until("the list file is checked", move |app| {
            app.settings().list_problem(&checked).is_some()
        });
        assert!(window.says("1 of its lines cannot be chosen from. The first is line 3:"));
        assert!(window.ticked(&format!("Use {}", list.display())));
        // The boxes that the keyword panel starts with.
        window.tick("Include Parent Keywords");
        window.all_are_named("the keyword lists");
        // Nothing of this is in use yet.
        {
            let saved = Engine::open(data.path()).unwrap();
            assert_eq!(saved.fields().len(), FIELDS);
            assert_eq!(*saved.settings(), kept_defaults());
        }
        window.click("Save");
        window.until_saved();
        {
            let saved = Engine::open(data.path()).unwrap();
            let fields = saved.fields();
            assert_eq!(fields.len(), FIELDS + 1);
            let first = &fields[0];
            assert_eq!(
                (first.id.as_str(), first.label.as_str(), first.provenance.as_str()),
                ("title", "Headline", "user"),
                "a renamed field keeps its ID"
            );
            assert_eq!(first.tags, ["IPTC:ObjectName", "XMP-dc:Title"]);
            assert_eq!(
                fields[1],
                default_fields()[1],
                "a field that was not edited is as it was"
            );
            assert_eq!(fields[8].id, "short-headline");
            assert_eq!(fields[8].tags, ["XMP-photoshop:Headline"]);
            let settings = Settings {
                keyword_files: vec![KeywordFileSetting {
                    path: list.to_string_lossy().into_owned(),
                    active: true,
                }],
                abbreviations: vec![("yst".to_string(), "Yellowstone;".to_string())],
                use_abbreviations: true,
                chooser: Options {
                    parents: true,
                    ..Options::default()
                },
                ..kept_defaults()
            };
            assert_eq!(*saved.settings(), settings);
        }

        // Back at the photos the panel has the list and the boxes, and the window has the fields.
        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Browse);
        let since = Instant::now();
        while !window.has(Role::CheckBox, "Telemark") {
            assert!(since.elapsed() < WAIT, "the list is in use");
            window.turn_for(Duration::from_millis(10));
        }
        window.tick("Telemark");
        assert_eq!(window.app().difference().0, ["Norway", "Telemark"]);
        window.stage(1);
        // An abbreviation is expanded where an entry is corrected, and the field with two tags writes
        // both of them.
        let other = Engine::open(data.path()).unwrap();
        let title = StageRequest {
            files: vec![first.clone()],
            field_id: "title".to_string(),
            text: "Dawn".to_string(),
        };
        assert_eq!(other.stage(&title).unwrap().staged.len(), 1);
        window.until("it is pending", |app| app.pending_count() == 2);
        assert_eq!(window.write(), "1 photo written.");
        let tags: Vec<(String, String, String)> = other
            .all_metadata(&first)
            .unwrap()
            .into_iter()
            .map(|row| (row.group, row.tag, row.value))
            .collect();
        for group in [("IPTC", "ObjectName"), ("XMP:XMP-dc", "Title")] {
            let dawn = |row: &&(String, String, String)| (row.0.as_str(), row.1.as_str()) == group && row.2 == "Dawn";
            assert!(tags.iter().any(|row| dawn(&row)), "{group:?}: {tags:?}");
        }
        window.until("the photo is read", |app| app.held() == ["Norway", "Telemark", "river"]);
        stage_elsewhere(&other, &first, "+++lake");
        window.until("it is pending", |app| app.pending_count() == 1);
        window.open_pending(1);
        // The check that the page asks for by itself changes the lines above the rows.
        window.until("it is checked", |app| {
            app.pending_rows().iter().all(|row| !row.status.is_empty())
        });
        let row = window.pending().remove(0);
        window.click_role(
            Role::ListBoxOption,
            &format!("{}: {}: {}", row[0], row[1], row[2]),
            Modifiers::NONE,
        );
        window.type_into("The change of the selected row", "+++yst");
        window.click("Save this change");
        window.until("it is corrected", |app| {
            app.pending_rows()
                .first()
                .is_some_and(|row| row.change.contains("Yellowstone"))
        });
        drop(window);

        // The same after a restart.
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.open_settings();
        assert_eq!(window.box_holds("Label of field 9"), "Short headline");
        window.click("Keyword lists");
        assert!(window.ticked("Include Parent Keywords"));
        // A list that is not ticked stays in the settings, and one that is removed goes.
        window.tick(&format!("Use {}", list.display()));
        window.click("Save");
        window.until_saved();
        assert!(!Engine::open(data.path()).unwrap().settings().keyword_files[0].active);
        window.click("Remove keyword list 1");
        window.click("Save");
        window.until_saved();
        assert!(Engine::open(data.path()).unwrap().settings().keyword_files.is_empty());
        assert!(list.exists(), "the file is as it was");
    });
}

#[test]
fn fields_that_another_fasttagger_saved_are_used_and_save_does_not_replace_them() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        // The other fields are shown at first.
        assert!(window.has(Role::Button, "Hide the other fields"));
        assert!(!window.says("Mood"));
        let mut other = Engine::open(data.path()).unwrap();
        let save_another = |other: &mut Engine, extra: &[(&str, &str)]| {
            let mut fields = default_fields();
            fields.extend(
                extra
                    .iter()
                    .map(|(id, label)| field(id, label, "XMP-photoshop:Headline")),
            );
            let settings = other.settings().clone();
            other.save_configuration(fields, settings, "user").unwrap();
        };
        save_another(&mut other, &[("mood", "Mood")]);
        let since = Instant::now();
        while !window.says("Mood") {
            assert!(since.elapsed() < WAIT, "the panel has the field");
            window.turn_for(Duration::from_millis(10));
        }
        // The page, unchanged, shows what another one saves while it is open.
        window.open_settings();
        assert_eq!(window.draft().fields.len(), FIELDS + 1);
        save_another(&mut other, &[("mood", "Mood"), ("place", "Place")]);
        window.until("it is shown", |app| {
            app.settings()
                .draft()
                .is_some_and(|draft| draft.fields.len() == FIELDS + 2)
        });
        assert!(window.says("Fields or settings were saved elsewhere. They are shown here now."));
        assert!(!window.app().settings().is_changed());
        // With a change typed on the page, the page says that Save would replace what the other one
        // saved, and Save refuses.
        window.type_into("Label of field 1", "Headline");
        save_another(&mut other, &[("mood", "Mood"), ("place", "Place"), ("scene", "Scene")]);
        window.until_note("Saving here would replace them, so it is refused");
        assert_eq!(window.box_holds("Label of field 1"), "Headline", "what was typed stays");
        assert_eq!(window.draft().fields.len(), FIELDS + 2);
        window.click("Save");
        window.until_note("Nothing was saved");
        assert_eq!(other.fields().len(), FIELDS + 3);
        let stored = Engine::open(data.path()).unwrap();
        assert_eq!(stored.fields().len(), FIELDS + 3);
        assert_eq!(stored.fields()[0].label, "Title");
        // The warning is there again as soon as the user goes on typing.
        window.type_into("Label of field 1", "Head");
        assert!(window.says("Saving here would replace them"));
        // Closed and opened again, the page has what is saved.
        window.click("Back without saving");
        window.open_settings();
        assert_eq!(window.draft().fields.len(), FIELDS + 3);
        assert_eq!(window.box_holds("Label of field 1"), "Title");
        window.type_into("Label of field 1", "Headline");
        window.click("Save");
        window.until_saved();
        let stored = Engine::open(data.path()).unwrap();
        assert_eq!(
            (stored.fields().len(), stored.fields()[0].label.as_str()),
            (FIELDS + 3, "Headline")
        );
    });
}

#[test]
fn a_flat_list_field_is_chosen_and_follows_its_field_to_another_label() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let mut window = start_in(theme, data.path(), no_file());
        window.until("the engine is ready", App::is_ready);
        window.open_settings();
        let flat = |window: &Window, row: usize| window.draft().fields[row].flat.clone();
        // Typed anew, from an empty box on, and through a label that another field has.
        window.go_into("Label of field 3");
        for _ in 0.."Keywords".len() {
            window.key(Key::Backspace);
        }
        assert_eq!(flat(&window, 3), "");
        for letter in ["T", "i", "t", "l", "e", "s"] {
            window.text(letter);
        }
        assert_eq!(flat(&window, 3), "Titles");
        assert!(window.draft().refusal().is_none());
        // A label that leads through one of another field takes nothing of that one's.
        window.type_into("Label of field 5", "Titles");
        window.type_into("Label of field 5", "Author");
        assert_eq!(flat(&window, 3), "Titles");
        // Chosen from the fields that hold a list; no other is offered.
        window.click_role(Role::ComboBox, "Flat list field of field 4", Modifiers::NONE);
        window.all_are_named("the flat list fields");
        let choices =
            |window: &Window, label: &str| window.has(Role::ListBoxOption, label) || window.has(Role::Button, label);
        assert!(choices(&window, "none") && choices(&window, "Titles"));
        assert!(!choices(&window, "City") && !choices(&window, "Hierarchical Keywords"));
        window.click("none");
        assert_eq!(flat(&window, 3), "");
        // Rows are removed by name, and the keyboard stays at the same place.
        window.click("Remove field 8");
        assert_eq!(window.focused(), "Remove field 7");
        window.click("Remove field 1");
        assert_eq!(window.draft().fields.len(), FIELDS - 2);
        assert_eq!(window.focused(), "Remove field 1");
        assert_eq!(window.box_holds("Label of field 2"), "Titles");
        // An undo does not bring the text of a removed row into another one.
        window.go_into("Label of field 2");
        window.key_with(Modifiers::COMMAND, Key::Z);
        assert_eq!(window.box_holds("Label of field 2"), "Titles");
        assert!(window.draft().fields[0].large, "the caption");
        window.tick("Large entry box for field 1");
        assert!(!window.draft().fields[0].large);
        window.click("Use the fields of a new installation");
        assert_eq!(window.box_holds("Label of field 8"), "Country");
        assert_eq!(flat(&window, 3), "Keywords");
        assert!(!window.app().settings().is_changed());
    });
}

#[test]
fn settings_that_were_not_saved_stay_on_the_way_through_other_pages_until_they_are_dropped() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let lists = tempfile::tempdir().unwrap();
        let (list, pick) = list_to_pick(lists.path());
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), pick);
        window.open(photos.path());
        // The key of the settings, and typing without the pointer.
        window.key_with(Modifiers::COMMAND, Key::Comma);
        window.until("the settings are read", |app| app.settings().draft().is_some());
        for _ in 0..60 {
            if window.focused() == "Label of field 1" {
                break;
            }
            window.key(Key::Tab);
        }
        assert_eq!(window.focused(), "Label of field 1", "by Tab alone");
        window.key(Key::End);
        window.text(" 2");
        assert!(window.says("not saved"));
        // Esc and another page leave it, and nothing is lost or in use.
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
        window.click("No pending changes");
        assert_eq!(window.app().page(), Page::Pending);
        // A keyword list that is added meanwhile goes to what is not saved, and does not overtake it.
        window.click("Menu");
        assert!(window.has(Role::Button, "Settings (not saved)…"));
        window.click("Add a Keyword List…");
        window.until("the page is there", |app| app.page() == Page::Settings);
        assert!(window.ticked(&format!("Use {}", list.display())));
        window.click("Fields");
        assert_eq!(window.box_holds("Label of field 1"), "Title 2");
        assert_eq!(*Engine::open(data.path()).unwrap().settings(), kept_defaults());
        // Dropped, by the button that says so.
        window.click("Back without saving");
        assert_eq!(window.app().page(), Page::Browse);
        window.open_settings();
        assert_eq!(window.box_holds("Label of field 1"), "Title");
        assert!(window.draft().files.is_empty());
        // Ctrl-S saves here. While the worker is at something else, the page waits and takes nothing.
        window.type_into("Label of field 1", "Name");
        window.hold.arm();
        window.harness.state_mut().check_pending();
        assert!(window.hold.reached());
        window.key_with(Modifiers::COMMAND, Key::S);
        assert_eq!(window.note(), "Saving…");
        assert!(!window.enabled("Save"));
        window.text("x");
        assert_eq!(window.box_holds("Label of field 1"), "Name");
        window.hold.release();
        window.until_saved();
        assert_eq!(Engine::open(data.path()).unwrap().fields()[0].label, "Name");
        // With nothing to save, a list that is added through the panel is in use at once.
        window.click("Back to the photos");
        window.click("Add a Keyword List…");
        let since = Instant::now();
        while !window.has(Role::CheckBox, "Telemark") {
            assert!(
                since.elapsed() < WAIT,
                "the list is in use: {:?}",
                window.app().notices()
            );
            window.turn_for(Duration::from_millis(10));
        }
        assert_eq!(window.app().page(), Page::Browse);
    });
}

#[test]
fn settings_that_cannot_be_read_or_saved_now_say_why_and_can_be_tried_again() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let busy = "FastTagger is busy; try again in a moment";
        let mut window = start_in(theme, data.path(), no_file());
        window.until("the engine is ready", App::is_ready);
        window.fill_queue();
        window.click("Menu");
        window.click("Settings…");
        assert_eq!(window.note(), busy);
        assert!(window.app().settings().draft().is_none());
        window.hold.release();
        window.turn_for(Duration::from_millis(300));
        window.click("Read the settings again");
        window.until("they are read", |app| app.settings().draft().is_some());
        window.type_into("Label of field 1", "Name");
        window.fill_queue();
        window.click("Save");
        assert_eq!(window.note(), format!("Nothing was saved: {busy}"));
        assert_eq!(window.box_holds("Label of field 1"), "Name");
        window.hold.release();
        window.turn_for(Duration::from_millis(300));
        window.click("Save");
        window.until_saved();
        drop(window);

        // A store that is none: there are no settings to edit, and the page says why.
        let data = tempfile::tempdir().unwrap();
        std::fs::write(
            data.path().join("fasttagger.sqlite3"),
            "this is no database".repeat(100),
        )
        .unwrap();
        let mut window = start_in(theme, data.path(), no_file());
        window.until("the engine says why", |app| !app.notices().is_empty());
        window.click("Menu");
        window.click("Settings…");
        window.until_note("not a database");
        assert!(window.app().settings().draft().is_none());
        assert!(!window.enabled("Save"));
        window.all_are_named("settings that cannot be read");
        window.click("Back to the photos");
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// "Keep a copy of each original after a write" (SPEC.md §8.8): not ticked in a new installation, so a
/// write keeps no copy of the photo that it replaced, and "Restore last write" says so. Ticked on its tab
/// and saved, the next write keeps its copy, and the box stays ticked after a restart.
#[test]
fn keeping_a_copy_of_each_original_is_shown_saved_and_read_back() {
    let keep = fasttagger::settings_page::KEEP_ORIGINALS;
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let originals = photos.path().join(".fasttagger").join("originals");
    let mut window = start_config(installed_config(data.path(), no_folder(), no_file(), None));
    window.open(photos.path());

    // A write keeps no copy, and the menu says why there is nothing to restore.
    stage_elsewhere(&Engine::open(data.path()).unwrap(), &photo, "+++glacier");
    window.until("it is pending", |app| app.pending_count() == 1);
    assert_eq!(window.write(), "1 photo written.");
    let copies = std::fs::read_dir(&originals).map_or(0, Iterator::count);
    assert_eq!(copies, 0, "{}", originals.display());
    window.select("IMG_00001.jpg");
    window.until("the panel is read", App::no_copy_kept);
    assert!(!window.app().can_restore_last());
    window.click("Menu");
    assert!(!window.enabled("Restore last write (no copy kept)"));
    window.key(Key::Escape);

    window.open_settings();
    window.click("Writing");
    assert!(!window.ticked(keep), "off in a new installation");
    assert!(!window.draft().keep_originals);
    assert!(!window.enabled("Save"));
    window.tick(keep);
    assert!(window.ticked(keep));
    assert!(window.enabled("Save"));
    window.all_are_named("the writing settings");
    assert!(
        !Engine::open(data.path()).unwrap().settings().keep_originals,
        "nothing is saved yet"
    );
    window.click("Save");
    window.until_saved();
    assert!(Engine::open(data.path()).unwrap().settings().keep_originals);
    window.click("Back to the photos");

    // The next write keeps its copy, which restores the photo.
    stage_elsewhere(&Engine::open(data.path()).unwrap(), &photo, "+++moraine");
    window.until("it is pending", |app| app.pending_count() == 1);
    assert_eq!(window.write(), "1 photo written.");
    let copies = std::fs::read_dir(&originals).map_or(0, Iterator::count);
    assert_eq!(copies, 1, "{}", originals.display());
    window.select("IMG_00002.jpg");
    window.select("IMG_00001.jpg");
    window.until("the panel is read", App::can_restore_last);
    assert!(!window.app().no_copy_kept());
    drop(window);

    // Still ticked after a restart.
    let mut window = start(data.path());
    window.open(photos.path());
    window.open_settings();
    window.click("Writing");
    assert!(window.ticked(keep));
    assert!(window.draft().keep_originals);
}
