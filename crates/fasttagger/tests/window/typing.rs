//! Accented and composed input (SPEC.md §12.1, §17.4): what the system hands over for a key, a dead key and
//! an input method is what stands in the box, is staged and is in the photo, letter by letter.

use super::*;
use eframe::egui::ImeEvent;

const KEYWORDS: &str = "Keywords that are in no list";
const SEARCH: &str = "Search the keyword lists";

impl Window {
    fn ime(&mut self, event: ImeEvent) {
        self.harness.event(Event::Ime(event));
        self.harness.step();
        self.harness.step();
    }

    /// What an input method shows while it is not decided.
    fn composing(&mut self, text: &str) {
        self.ime(ImeEvent::Preedit {
            text: text.to_string(),
            active_range_chars: None,
        });
    }

    fn composed(&mut self, text: &str) {
        self.ime(ImeEvent::Commit(text.to_string()));
    }

    /// Goes into a box and empties it.
    fn empty(&mut self, label: &str) {
        self.go_into(label);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.key(Key::Backspace);
        assert_eq!(self.box_holds(label), "");
    }
}

#[test]
fn accented_and_composed_keywords_are_staged_and_written_as_they_were_entered() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);

    // A key, or what a dead key and a letter make, comes as one letter.
    window.type_keywords(" bl");
    for letter in ["å", "b", "æ", "r", ";", " ", "c", "a", "f", "\u{e9}"] {
        window.text(letter);
    }
    // The same letter as two characters stays two: nothing is folded to another form.
    window.text("; cafe\u{301}");
    // Letters beyond 16 bits, and a script that needs an input method: what is being composed is replaced
    // by every next state of it, and what is decided is there once.
    window.text("; \u{1f98a}; ");
    for state in ["み", "みず", "水"] {
        window.composing(state);
    }
    window.composed("水");
    // The same for a letter that macOS or a Linux desktop composes: the acute alone, then the letter.
    window.text("; Krak");
    window.composing("\u{b4}");
    window.composed("ó");
    window.text("w");
    let typed = "river; blåbær; caf\u{e9}; cafe\u{301}; \u{1f98a}; 水; Kraków";
    assert_eq!(window.box_holds(KEYWORDS), typed);

    // Enter is Change; nothing was decided for the user before that.
    assert_eq!(window.app().pending_count(), 0);
    window.key(Key::Enter);
    window.until("it is staged", |app| {
        app.pending_count() == 1 && !app.is_staging() && app.is_read()
    });
    let keywords = [
        "river",
        "blåbær",
        "caf\u{e9}",
        "cafe\u{301}",
        "\u{1f98a}",
        "水",
        "Kraków",
    ];
    assert_eq!(window.app().held(), keywords);
    assert_eq!(window.write(), "1 photo written.");
    window.until("it is read back", |app| app.held() == keywords);
    assert_eq!(
        on_disk(photos.path())[0].1,
        "river; blåbær; caf\u{e9}; cafe\u{301}; \u{1f98a}; 水; Kraków;"
    );
}

#[test]
fn a_composition_that_is_given_up_leaves_the_box_as_it_was() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.until("it is read", |app| app.held() == ["river"]);
    window.go_into(KEYWORDS);
    let before = window.box_holds(KEYWORDS);
    for state in ["n", "ni", "に", ""] {
        window.composing(state);
    }
    assert_eq!(window.box_holds(KEYWORDS), before);
    assert_eq!(window.app().difference(), (vec![], vec![]));
    assert!(!window.enabled("Change"), "nothing was entered");
}

#[test]
fn the_search_of_the_lists_finds_accented_letters_however_they_are_entered() {
    let data = tempfile::tempdir().unwrap();
    use_list(
        data.path(),
        "Places\n\tFærøyene\n\tKraków\n\tOslo\n日本\n\t東京\n",
        Options::default(),
    );
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("the lists are there", |app| app.is_read());
    for (found, states, letter) in [
        ("Færøyene", &["\u{e6}"][..], "ærø"),
        ("Kraków", &["\u{b4}"][..], "ków"),
        ("東京", &["と", "とう", "東"][..], "東"),
    ] {
        // As keys, also of the other letter case where there is one.
        for text in [letter.to_string(), letter.to_uppercase()] {
            window.empty(SEARCH);
            window.text(&text);
            assert_eq!(window.box_holds(SEARCH), text);
            assert!(window.has(Role::CheckBox, found), "{text} finds {found}");
            assert!(!window.has(Role::CheckBox, "Oslo"), "{text} finds nothing else");
        }
        // From an input method.
        window.empty(SEARCH);
        for state in states {
            window.composing(state);
        }
        window.composed(letter);
        assert_eq!(window.box_holds(SEARCH), letter);
        assert!(window.has(Role::CheckBox, found), "{letter} finds {found}");
        assert!(!window.has(Role::CheckBox, "Oslo"), "{letter} finds nothing else");
    }
    assert_eq!(window.app().difference(), (vec![], vec![]), "a search ticks nothing");
}
