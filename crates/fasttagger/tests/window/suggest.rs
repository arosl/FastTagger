//! Suggestions while a keyword is typed, as in FPT (SPEC.md §3.2): the list under
//! the entry boxes of the keyword panel and of the Fast Tagger, what its keys do, and where the
//! suggested keywords come from.

use super::*;
use fasttagger::suggest_list::SuggestView;

const EXTRA: &str = "Keywords that are in no list";
const ENTRY: &str = "Fast Tagger entry";

/// The data folder of a window, with these keywords suggested already.
fn data_with(suggested: &str) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("suggestions.txt"), suggested).unwrap();
    data
}

fn suggestions_file(data: &Path) -> String {
    std::fs::read_to_string(data.join("suggestions.txt")).unwrap_or_default()
}

fn view(rows: &[&str], current: usize) -> Option<SuggestView> {
    Some(SuggestView {
        rows: rows.iter().map(|row| row.to_string()).collect(),
        current,
    })
}

impl Window {
    fn list(&self) -> Option<SuggestView> {
        self.app().suggestion_list()
    }

    fn until_suggested(&mut self, keyword: &str) {
        let keyword = keyword.to_string();
        self.until("the keyword is suggested", move |app| {
            app.suggested().is_some_and(|known| known.contains(&keyword))
        });
    }

    fn has_keyboard(&self, label: &str) -> bool {
        let node = self.harness.get_by_role_and_label(Role::TextInput, label);
        node.accesskit_node().is_focused()
    }

    /// Puts this text in the place of what the box, which has the keyboard, holds.
    fn retype_in(&mut self, label: &str, text: &str) {
        assert!(self.has_keyboard(label), "{label} has the keyboard");
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(text);
        assert_eq!(self.box_holds(label), text);
    }
}

#[test]
fn in_the_panel_the_keywords_used_before_are_suggested_and_taking_one_stages_nothing() {
    let data = data_with("apple pie\nApple\nZebra\närger\n");
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    // The keywords of the folder are added to the file, which keeps what was in it.
    window.until_suggested("river");
    assert_eq!(suggestions_file(data.path()), "apple pie\nApple\nZebra\närger\nriver\n");
    window.select("IMG_00002.jpg");

    // From the first letter on, without regard to case and accents, the first row chosen.
    window.type_keywords("AP");
    assert_eq!(window.list(), view(&["Apple", "apple pie"], 0));
    window.all_are_named("the list of suggestions");
    assert!(window.has(Role::ListItem, "apple pie"));
    window.key(Key::ArrowDown);
    window.key(Key::ArrowDown);
    assert_eq!(
        window.list(),
        view(&["Apple", "apple pie"], 1),
        "it stops at the last row"
    );
    window.key(Key::ArrowUp);
    window.key(Key::ArrowDown);
    assert!(window.has_keyboard(EXTRA), "Up and Down stay in the box");

    // Enter takes the row, as if it was typed; nothing is staged.
    window.key(Key::Enter);
    assert_eq!(window.box_holds(EXTRA), "apple pie; ");
    assert_eq!(window.list(), None);
    assert!(window.has_keyboard(EXTRA));
    assert_eq!(window.app().pending_count(), 0);

    // Esc closes the list only.
    window.text("arg");
    assert_eq!(window.list(), view(&["ärger"], 0));
    window.key(Key::Escape);
    assert_eq!(window.list(), None);
    assert!(window.has_keyboard(EXTRA), "the box keeps the keyboard");
    assert_eq!(window.box_holds(EXTRA), "apple pie; arg");
    assert_eq!(window.app().page(), Page::Browse);

    // Typing on lists them again, and a click takes one.
    window.text("e");
    assert_eq!(window.list(), view(&["ärger"], 0));
    window.click_role(Role::ListItem, "ärger", Modifiers::NONE);
    assert_eq!(window.box_holds(EXTRA), "apple pie; ärger; ");
    assert_eq!(window.list(), None);
    assert!(window.has_keyboard(EXTRA), "the keyboard is back in the box");

    // Without a list, Enter is Change.
    window.key(Key::Enter);
    window.until("it is staged", |app| app.pending_count() > 0 && !app.is_staging());
    let engine = Engine::open(data.path()).unwrap();
    let staged: Vec<String> = engine
        .pending()
        .unwrap()
        .iter()
        .map(|op| fasttagger_core::plan::entry_text(&op.action))
        .collect();
    assert!(
        staged
            .iter()
            .any(|text| text.contains("apple pie") && text.contains("ärger")),
        "{staged:?}"
    );

    // The list goes with the box's keyboard, and with another photo.
    window.go_into(EXTRA);
    window.text("zeb");
    assert_eq!(window.list(), view(&["Zebra"], 0));
    window.select("IMG_00003.jpg");
    assert_eq!(window.list(), None);
}

#[test]
fn in_the_fast_tagger_enter_takes_a_suggestion_and_the_next_enter_goes_on() {
    let data = data_with("fruit|apple\nApple\n");
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until_suggested("river");
    window.key_with(Modifiers::COMMAND, Key::T);
    assert_eq!(window.app().page(), Page::FastTagger);
    window.until("the photo can be tagged", |app| {
        app.fast_tagger()
            .is_some_and(|fast| fast.can_edit && fast.entry == "river;")
    });

    // A path is suggested only in a field for hierarchical keywords.
    window.retype_in(ENTRY, "fr");
    assert_eq!(window.list(), None, "Keywords holds no paths");
    window.retype_in(ENTRY, "river; ap");
    assert_eq!(window.list(), view(&["Apple"], 0));
    window.all_are_named("the list in the Fast Tagger");

    window.key(Key::Enter);
    let fast = window.app().fast_tagger().unwrap();
    assert_eq!(
        (fast.name.as_str(), fast.entry.as_str()),
        ("IMG_00001.jpg", "river; Apple; ")
    );
    assert_eq!(window.list(), None);
    assert_eq!(window.app().pending_count(), 0, "taking stages nothing");
    window.key(Key::Enter);
    window.until("the next photo", |app| {
        app.fast_tagger()
            .is_some_and(|fast| fast.name == "IMG_00002.jpg" && fast.can_edit)
    });
    assert_eq!(window.app().pending_count(), 1);

    // Esc closes the list, and the next one the Fast Tagger.
    window.click_role(Role::ComboBox, "The field to tag", Modifiers::NONE);
    window.click("Hierarchical Keywords");
    window.until("the field can be tagged", |app| {
        app.fast_tagger()
            .is_some_and(|fast| fast.field == "Hierarchical Keywords" && fast.can_edit)
    });
    window.click_role(Role::TextInput, ENTRY, Modifiers::NONE);
    window.text("fr");
    assert_eq!(window.list(), view(&["fruit|apple"], 0));
    window.key(Key::Escape);
    assert_eq!(window.list(), None);
    assert_eq!(window.app().page(), Page::FastTagger);
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);
}

#[test]
fn the_keywords_of_a_folder_are_read_only_when_its_pictures_have_been_made() {
    let data = data_with("");
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    // The decoders stop before they read a photo for its picture.
    window.pictures.shut_at(|seen| matches!(seen, Seen::Picture(_)));
    // The revisions are slow to come. Where the folder does not give them with the names, no picture
    // is asked for without them, and nothing is being made: the folder is still being read all the same.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Folder(FolderEvent::Revisions { .. })));
    window.open(photos.path());
    window.until_held("the indexer has read the revisions");
    window.turn_for(Duration::from_secs(3));
    assert_eq!(window.app().suggested(), Some(Vec::new()));
    assert!(!window.app().keywords_collected());
    window.hold.release();
    let gate = window.pictures.clone();
    window.until("a decoder starts on a picture", move |_| gate.waiting() > 0);
    // Long after the open, while a picture is being made, no photo is read for its keywords.
    window.turn_for(Duration::from_secs(4));
    assert_eq!(window.app().suggested(), Some(Vec::new()));
    assert!(!window.app().keywords_collected());
    assert_eq!(suggestions_file(data.path()), "");
    // Once the pictures are there, the keywords of the folder are suggested.
    window.pictures.open();
    window.until("the pictures are there", |app| {
        (0..3).all(|index| app.has_picture(index))
    });
    window.until_suggested("river");
    window.until("every photo is read for its keywords", App::keywords_collected);
    assert_eq!(suggestions_file(data.path()), "river\n");
}

#[test]
fn the_keywords_of_a_write_are_suggested_and_none_are_when_suggestions_are_off() {
    let data = data_with("");
    let (photos, second) = (tagged_folder().0, "IMG_00002.jpg");
    let mut window = start(data.path());
    window.open(photos.path());
    window.until_suggested("river");
    // What another program puts into a photo is suggested once FastTagger wrote that photo.
    let mut engine = Engine::open(data.path()).unwrap();
    stage_elsewhere(&engine, &photos.path().join(second), "lynx;");
    window.until("it is pending", |app| app.pending_count() == 1);
    window.write();
    window.until_suggested("lynx");
    assert_eq!(suggestions_file(data.path()), "river\nlynx\n");

    // Switched off by another FastTagger: the window hears of it and lists nothing.
    let mut settings = engine.settings().clone();
    settings.use_suggestions = false;
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
    window.until("none are suggested", |app| app.suggested().is_none());
    window.select("IMG_00003.jpg");
    window.type_keywords("ri");
    assert_eq!(window.list(), None);
    // A write adds nothing then.
    stage_elsewhere(&engine, &photos.path().join("IMG_00001.jpg"), "otter;");
    window.until("it is pending", |app| app.pending_count() == 1);
    window.write();
    window.turn_for(Duration::from_millis(300));
    assert_eq!(suggestions_file(data.path()), "river\nlynx\n");
}

#[test]
fn the_settings_switch_suggestions_off_and_say_where_they_are_and_what_is_wrong() {
    // A file that is not UTF-8 is read and not written to.
    let data = tempfile::tempdir().unwrap();
    let file = data.path().join("suggestions.txt");
    std::fs::write(&file, b"caf\xe9\n").unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("the problem is said", |app| !app.suggestions_problem().is_empty());
    assert_eq!(window.app().suggested().unwrap(), ["café"]);
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9\n");

    // The page has its tabs when the worker has answered with the settings: until then there is nothing
    // to click, and a click before a slow answer would miss.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::Configuration(_))));
    window.key_with(Modifiers::COMMAND, Key::Comma);
    assert_eq!(window.app().page(), Page::Settings);
    assert!(window.hold.reached(), "the answer is held");
    window.turn_for(Duration::from_millis(20));
    assert!(window.says("Reading the settings…"));
    assert!(!window.has(Role::Button, "Keyword lists"));
    window.hold.release();
    window.until("the settings are read", |app| app.settings().draft().is_some());
    window.click("Keyword lists");
    assert!(window.ticked("Use Suggestions"), "on, as in a new FPT");
    assert!(window.says(&file.to_string_lossy()));
    assert!(window.says("Keywords are added only to a file in UTF-8"));
    window.all_are_named("the settings of suggestions");
    window.tick("Use Suggestions");
    window.click("Save");
    window.until("none are suggested", |app| app.suggested().is_none());
    assert!(!Engine::open(data.path()).unwrap().settings().use_suggestions);
}
