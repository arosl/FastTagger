//! The entry boxes of the fields under the keyword panel: FPT's Metadata for Selected, with
//! `***multiple_values***`, `+++`/`---`, and Change or Ctrl-S to stage (SPEC.md §3.2, §3.6, §3.7). They
//! behave as FPT's boxes and its keyword chooser do, and Caption and Title are edited too.

use super::*;
use fasttagger_core::plan::MULTIPLE_VALUES;

/// What is pending: file name, field and change, in the order they were staged.
fn staged(data: &Path) -> Vec<[String; 3]> {
    let engine = Engine::open(data).unwrap();
    let pending = engine.pending().unwrap();
    pending
        .iter()
        .map(|op| {
            let name = Path::new(&op.path).file_name().unwrap().to_string_lossy().into_owned();
            let change = fasttagger_core::plan::entry_text(&op.action);
            [name, op.field_id.clone(), change]
        })
        .collect()
}

fn row(name: &str, field: &str, change: &str) -> [String; 3] {
    [name.to_string(), field.to_string(), change.to_string()]
}

/// What the photos hold in these fields, as another engine reads them.
fn fields_on_disk(photos: &Path, fields: &[&str]) -> Vec<Vec<String>> {
    let data = tempfile::tempdir().unwrap();
    let reader = Engine::open(data.path()).unwrap();
    names_in(photos)
        .iter()
        .filter(|name| name.ends_with(".jpg"))
        .map(|name| {
            let view = reader.view(&photos.join(name)).unwrap();
            fields.iter().map(|field| view.text(field)).collect()
        })
        .collect()
}

fn texts<const N: usize, const M: usize>(rows: [[&str; M]; N]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|row| row.iter().map(|text| (*text).to_string()).collect())
        .collect()
}

impl Window {
    /// The box of a field: a large one takes several lines.
    fn field_role(&self, label: &str) -> Role {
        if self.has(Role::MultilineTextInput, label) {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        }
    }

    fn field_holds(&self, label: &str) -> String {
        let node = self.harness.get_by_role_and_label(self.field_role(label), label);
        node.accesskit_node().value().unwrap_or_default()
    }

    /// Clicks into the box of a field and goes to the end of its text. A box that the fields' scroll area
    /// hides is given the keyboard, which brings it into view, and is clicked then.
    fn go_into_field(&mut self, label: &str) {
        let role = self.field_role(label);
        self.harness.get_by_role_and_label(role, label).focus();
        for _ in 0..4 {
            self.harness.step();
        }
        self.click_role(role, label, Modifiers::NONE);
        self.key_with(Modifiers::COMMAND, Key::End);
        assert_eq!(self.focused(), label, "the box has the keyboard");
    }

    /// Empties the box of a field by the keyboard, as a user does.
    fn empty_box(&mut self, label: &str) {
        self.go_into_field(label);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.key(Key::Backspace);
        assert_eq!(self.field_holds(label), "", "{label} is empty");
    }

    /// Types into the box of a field, after what it holds.
    fn add_to(&mut self, label: &str, text: &str) {
        self.go_into_field(label);
        self.text(text);
    }

    /// Waits until the box of a field shows this: what was staged is shown as it was typed until the photos
    /// have been read again.
    fn until_holds(&mut self, label: &str, text: &str) {
        let since = Instant::now();
        while self.field_holds(label) != text {
            assert!(
                since.elapsed() < WAIT,
                "{label} holds {:?}, not {text:?}",
                self.field_holds(label)
            );
            self.turn_for(Duration::from_millis(5));
        }
    }

    /// Waits until nothing is on its way to be staged and the photos are read again.
    fn until_staged(&mut self, pending: usize) {
        self.until("it is staged", move |app| {
            app.pending_count() == pending && !app.is_staging() && app.is_read()
        });
    }
}

/// Caption and Title for one photo and for several; `***multiple_values***` is shown and left as it is;
/// `+++` and `---` on a list field; the field's Change and Ctrl-S stage, and so does a move of the selection;
/// Pending Changes has the rows; the write is verified, and Restore puts every byte back.
#[test]
fn caption_and_title_are_typed_for_one_photo_and_for_several_and_written_and_restored() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let names = ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"];
    let before: Vec<Vec<u8>> = names
        .iter()
        .map(|name| std::fs::read(photos.path().join(name)).unwrap())
        .collect();
    let now = || -> Vec<Vec<u8>> {
        names
            .iter()
            .map(|name| std::fs::read(photos.path().join(name)).unwrap())
            .collect()
    };
    let mut window = start(data.path());
    window.open(photos.path());

    // One photo: the field's own Change stages it, and nothing is written.
    assert_eq!(window.field_holds("Caption"), "");
    window.add_to("Caption", "A river at dawn");
    assert!(window.has(Role::Button, "Change Caption"), "a typed box has its Change");
    assert!(!window.has(Role::Button, "Change Title"), "an untouched one has none");
    window.click("Change Caption");
    window.until_staged(1);
    assert_eq!(
        staged(data.path()),
        [row("IMG_00001.jpg", "caption", "A river at dawn")]
    );
    assert_eq!(window.field_holds("Caption"), "A river at dawn");
    assert!(window.says("staged, not written"));
    assert_eq!(now(), before, "staging writes nothing");
    // Ctrl-S stages what is typed.
    window.add_to("Title", "Dawn");
    window.stage(2);
    // What is typed and not staged is staged when the selection moves on, for the photo it was typed for.
    window.select("IMG_00002.jpg");
    assert_eq!(window.field_holds("Caption"), "");
    window.add_to("Caption", "Second");
    window.select("IMG_00003.jpg");
    window.until_staged(3);
    assert_eq!(staged(data.path())[2], row("IMG_00002.jpg", "caption", "Second"));
    assert_eq!(window.field_holds("Caption"), "", "the third photo has no caption");

    // Several photos: what they do not share is ***multiple_values***, and an untouched box stages nothing.
    window.harness.state_mut().select_first(3);
    window.until("all are read", |app| app.is_read() && app.selection().len() == 3);
    assert_eq!(window.field_holds("Caption"), MULTIPLE_VALUES);
    assert_eq!(window.field_holds("Title"), MULTIPLE_VALUES);
    assert_eq!(window.field_holds("Keywords"), MULTIPLE_VALUES);
    window.empty_box("Title");
    window.text("Trip");
    // A list field: +++ adds to each photo's own value, --- takes out of it.
    window.empty_box("Keywords");
    window.text("+++lake; dawn");
    // Each photo gets its Title and its Keywords; the first one's Title comes after its "Dawn".
    window.stage(9);
    assert_eq!(window.field_holds("Title"), "Trip");
    assert_eq!(window.field_holds("Caption"), MULTIPLE_VALUES, "left as it was");
    window.empty_box("Keywords");
    window.text("---river; dawn");
    window.click("Remove Keywords");
    window.until_staged(12);
    // Every photo holds lake alone.
    window.until_holds("Keywords", "lake;");
    assert_eq!(window.field_holds("Caption"), MULTIPLE_VALUES);

    // Pending Changes has a row for each photo and field.
    window.open_pending(window.app().pending_count());
    let pending = window.pending();
    let has = |file: &str, field: &str, change: &str| {
        pending
            .iter()
            .any(|row| row == &[file.to_string(), field.to_string(), change.to_string()])
    };
    assert!(has("IMG_00001.jpg", "Caption", "A river at dawn"), "{pending:?}");
    assert!(has("IMG_00002.jpg", "Caption", "Second"), "{pending:?}");
    for name in names {
        assert!(has(name, "Title", "Trip"), "{pending:?}");
        assert!(!has(name, "Caption", MULTIPLE_VALUES), "{pending:?}");
    }
    window.click("Back to the photos");

    // The write is verified by the commit; another reader finds what was typed.
    assert_eq!(window.write(), "3 photos written.");
    assert_eq!(
        fields_on_disk(photos.path(), &["caption", "title", "keywords"]),
        texts([
            ["A river at dawn", "Trip", "lake;"],
            ["Second", "Trip", "lake;"],
            ["", "Trip", "lake;"],
        ])
    );
    assert_eq!(window.field_holds("Caption"), MULTIPLE_VALUES);
    assert_eq!(window.field_holds("Title"), "Trip");

    // Restore puts every byte back.
    window.until("the batch can be restored", |app| app.restorable_photos() == 3);
    window.click("Menu");
    window.click("Restore batch (3 photos)…");
    window.click("Restore them");
    window.until("they are restored", |app| !app.is_writing() && app.results().len() == 3);
    assert!(now() == before, "every photo is as it was, byte for byte");
}

/// Typed text is never dropped: a refusal keeps it in its box with the reason, and a field that every photo
/// refuses is shown as text.
#[test]
fn a_refused_entry_stays_in_its_box_with_the_reason() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.harness.state_mut().select_first(2);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    // The mixed-value marker is a display state: typed after it, it is refused.
    window.add_to("Keywords", "x");
    window.stage(0);
    assert_eq!(window.field_holds("Keywords"), format!("{MULTIPLE_VALUES}x"));
    assert!(window.says("is not a value"), "the reason is under the box");
    // The next selection keeps it back until it can be staged.
    window.empty_box("Keywords");
    window.text("+++fjord");
    window.select("IMG_00003.jpg");
    window.until_staged(2);
    assert_eq!(
        staged(data.path()),
        [
            row("IMG_00001.jpg", "keywords", "+++fjord"),
            row("IMG_00002.jpg", "keywords", "+++fjord"),
        ]
    );
}

/// An emptied box takes the value out only by Change or Ctrl-S: leaving the photos stages nothing for it, also
/// where it showed `***multiple_values***` (as in FPT; SPEC.md §3.6 "Clearing the mixed indicator is not
/// 'delete all' without an explicit request").
#[test]
fn an_emptied_box_takes_the_value_out_only_by_change_or_ctrl_s() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.add_to("Title", "Dawn");
    window.stage(1);
    // The selection moves on: the emptied box is not staged, and a notice says so.
    window.empty_box("Title");
    window.select("IMG_00002.jpg");
    window.until_staged(1);
    assert!(window.says("Not staged: Title emptied"), "{:?}", window.app().notices());
    // Of photos that differ, neither.
    window.harness.state_mut().select_first(2);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    assert_eq!(window.field_holds("Title"), MULTIPLE_VALUES);
    window.empty_box("Title");
    window.select("IMG_00003.jpg");
    window.until_staged(1);
    assert_eq!(staged(data.path()), [row("IMG_00001.jpg", "title", "Dawn")]);
    // Ctrl-S and Change take it out.
    window.select("IMG_00001.jpg");
    assert_eq!(window.field_holds("Title"), "Dawn");
    window.empty_box("Title");
    window.stage(2);
    window.select("IMG_00002.jpg");
    window.add_to("Title", "Noon");
    window.stage(3);
    window.empty_box("Title");
    window.click("Change Title");
    window.until_staged(4);
    assert_eq!(
        staged(data.path()),
        [
            row("IMG_00001.jpg", "title", "Dawn"),
            row("IMG_00001.jpg", "title", ""),
            row("IMG_00002.jpg", "title", "Noon"),
            row("IMG_00002.jpg", "title", ""),
        ]
    );
}

/// A box is compared with what it shows, not with what was read last: while a staging is not answered, and until
/// the photos are read again, an emptied box is a change. The answer of an earlier staging leaves the later notice.
#[test]
fn a_box_emptied_before_the_photos_are_read_again_is_not_dropped() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.add_to("Title", "Dawn");
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::Staged { .. })));
    window.key_with(Modifiers::COMMAND, Key::S);
    assert!(window.hold.reached(), "the worker answers the staging");
    window.empty_box("Title");
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    assert!(window.says("Not staged: Title emptied"), "{:?}", window.app().notices());
    window.hold.release();
    window.until_staged(1);
    assert!(window.says("Not staged: Title emptied"), "{:?}", window.app().notices());

    // Answered, and the photos not read again: Ctrl-S takes the value out.
    window.select("IMG_00003.jpg");
    window.add_to("Title", "Noon");
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::View { .. })));
    window.key_with(Modifiers::COMMAND, Key::S);
    // The window asks for the new reading when it takes the answer, so it goes on turning first.
    window.until("it is answered", |app| app.pending_count() == 2 && !app.is_staging());
    assert!(window.hold.reached(), "the worker reads the photo again");
    window.empty_box("Title");
    window.key_with(Modifiers::COMMAND, Key::S);
    window.hold.release();
    window.until_staged(3);
    assert_eq!(
        staged(data.path()),
        [
            row("IMG_00001.jpg", "title", "Dawn"),
            row("IMG_00003.jpg", "title", "Noon"),
            row("IMG_00003.jpg", "title", ""),
        ]
    );
}

/// A field's button reads Append for a `+++` entry, Remove for a `---` entry and Change for any other, as FPT 4.3's
/// does (SPEC.md §3.6); the one that is pressed stages the edit of that kind.
#[test]
fn a_fields_button_reads_append_remove_or_change_by_its_entry() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    let words = ["Append", "Remove", "Change"];
    let only = |window: &Window, word: &str| {
        for other in words {
            assert_eq!(
                window.has(Role::Button, &format!("{other} Caption")),
                other == word,
                "with the {word} entry, the button {other} is {}",
                if other == word { "missing" } else { "shown" }
            );
        }
    };
    // None while the entry shows what the photo holds.
    for word in words {
        assert!(!window.has(Role::Button, &format!("{word} Caption")));
    }
    window.add_to("Caption", "A river");
    only(&window, "Change");
    window.click("Change Caption");
    window.until_staged(1);
    // +++ appends: the button's word changes with the entry, and only that field has one.
    window.empty_box("Caption");
    window.text("+++at dawn");
    only(&window, "Append");
    assert!(!window.has(Role::Button, "Append Title"), "no other field has a button");
    window.click("Append Caption");
    window.until_staged(2);
    // --- removes.
    window.empty_box("Caption");
    window.text("---dawn");
    only(&window, "Remove");
    window.click("Remove Caption");
    window.until_staged(3);
    assert_eq!(
        staged(data.path()),
        [
            row("IMG_00001.jpg", "caption", "A river"),
            row("IMG_00001.jpg", "caption", "+++at dawn"),
            row("IMG_00001.jpg", "caption", "---dawn"),
        ]
    );
}

/// A field that cannot be edited is shown as text with the reason, and gets no box: FPT's "Image Size"
/// (`Composite:ImageSize`, a field of a new FPT installation) is no tag of the file.
#[test]
fn a_field_that_cannot_be_edited_is_text_with_the_reason() {
    let data = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(data.path()).unwrap();
    let mut fields = engine.fields().to_vec();
    let mut size = fields[0].clone();
    size.id = "image-size".to_string();
    size.label = "Image Size".to_string();
    size.tags = vec!["Composite:ImageSize".to_string()];
    fields.push(size);
    engine.save_configuration(fields, Settings::default(), "user").unwrap();
    let why = engine
        .fields()
        .last()
        .unwrap()
        .writable()
        .expect_err("it is read-only")
        .message;
    drop(engine);
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    assert!(window.says("Image Size"));
    assert!(
        !window.has(Role::TextInput, "Image Size"),
        "nothing can be typed for it"
    );
    assert!(window.says(&why), "the reason is shown: {why}");
    assert!(
        window.has(Role::TextInput, "Title"),
        "the other fields can be typed into"
    );
}

/// A field with an IPTC tag that has no XMP tag in its place, `IPTC:By-line`, is text with the reason for a HEIC
/// alone, which has no place for IPTC, and gets no box; for a JPEG, and for the JPEG and the HEIC together, it is a
/// box (SPEC.md §2, §3.7 "unsupported items stay visible"). Staging names the HEIC then.
#[test]
fn a_field_with_another_iptc_tag_is_text_with_the_reason_for_a_heic_alone() {
    let data = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(data.path()).unwrap();
    let mut fields = engine.fields().to_vec();
    let mut by_line = fields.iter().find(|field| field.id == "title").unwrap().clone();
    by_line.id = "by-line".to_string();
    by_line.label = "By-line".to_string();
    by_line.tags = vec!["IPTC:By-line".to_string()];
    fields.push(by_line);
    engine.save_configuration(fields, Settings::default(), "user").unwrap();
    drop(engine);
    let why = fasttagger_core::heic::no_place_for_iptc().message;
    let photos = tempfile::tempdir().unwrap();
    let jpeg = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    std::fs::write(photos.path().join("a.jpg"), jpeg).unwrap();
    std::fs::write(photos.path().join("b.heic"), synth::heic(None)).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());

    window.select("b.heic");
    assert!(window.says("By-line"));
    assert!(
        !window.has(Role::TextInput, "By-line"),
        "nothing can be typed for it in a HEIC"
    );
    assert!(window.says(&why), "the reason is shown: {why}");
    assert!(
        window.has(Role::TextInput, "Title"),
        "the other fields can be typed into"
    );

    window.select("a.jpg");
    assert!(window.has(Role::TextInput, "By-line"), "a JPEG takes it");
    assert!(!window.says(&why));

    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    assert!(window.has(Role::TextInput, "By-line"), "the JPEG of the two takes it");
    window.add_to("By-line", "Ann");
    window.stage(1);
    assert_eq!(staged(data.path()), [row("a.jpg", "by-line", "Ann;")]);
    let note = format!("The first, b.heic: {why}");
    assert!(window.says(&note), "the field says it: {note}");
}

/// The keyboard alone: Tab goes from the photos to the entry boxes and through them, a large box takes a line
/// break, and Ctrl-S stages each field (a scenario of the former Slint window's `gui.rs`).
#[test]
fn the_keyboard_alone_tabs_through_the_entry_boxes_and_stages() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.click_photo("IMG_00002.jpg", Modifiers::NONE);
    window.until("the photo is read", App::is_read);
    // Tab leaves the photos; the boxes come in the order of the fields: Title, then Caption.
    let mut presses = 0;
    while window.focused() != "Title" {
        presses += 1;
        assert!(
            presses <= 40,
            "Tab never reaches the Title box: at {:?}",
            window.focused()
        );
        window.key(Key::Tab);
    }
    window.text("Fjord");
    window.key(Key::Tab);
    assert_eq!(window.focused(), "Caption", "Tab goes on to the next box");
    window.text("Steep");
    // Enter breaks the line of a large box; staging makes it one space, as in FPT.
    window.key(Key::Enter);
    window.text("walls");
    assert_eq!(window.field_holds("Caption"), "Steep\nwalls");
    window.stage(2);
    assert_eq!(
        staged(data.path()),
        [
            row("IMG_00002.jpg", "title", "Fjord"),
            row("IMG_00002.jpg", "caption", "Steep walls"),
        ]
    );
    window.until_holds("Caption", "Steep walls");
    assert_eq!(
        window.focused(),
        "Caption",
        "the box keeps the keyboard after it is staged"
    );
    // A one-line box takes no line break, and Enter stages nothing there, as in FPT.
    window.key_with(Modifiers::SHIFT, Key::Tab);
    assert_eq!(window.focused(), "Title");
    window.key(Key::End);
    window.text("s");
    window.key(Key::Enter);
    window.turn_for(Duration::from_millis(100));
    assert_eq!(window.app().pending_count(), 2, "Enter staged nothing");
    assert_eq!(window.focused(), "Title", "and the box keeps the keyboard");
    assert_eq!(window.field_holds("Title"), "Fjords");
    // A later edit of a field is staged after the one before it.
    window.stage(3);
    assert_eq!(staged(data.path())[2], row("IMG_00002.jpg", "title", "Fjords"));
}

/// FPT's Caption and Keywords fields, `IPTC:Caption-Abstract` and `IPTC:Keywords`, write the XMP description and
/// keywords in a HEIC, and Pending Changes says both for each row of the HEIC and neither for the JPEG
/// (SPEC.md §2, §5.7). The write puts both fields in both photos.
#[test]
fn pending_changes_says_that_fpts_caption_field_writes_the_xmp_description_in_a_heic() {
    let data = tempfile::tempdir().unwrap();
    let mut engine = Engine::open(data.path()).unwrap();
    let mut fields = engine.fields().to_vec();
    for field in fields.iter_mut() {
        let tag = match field.id.as_str() {
            "caption" => "IPTC:Caption-Abstract",
            "keywords" => "IPTC:Keywords",
            "title" => "XMP:Title",
            _ => continue,
        };
        field.tags = vec![tag.to_string()];
    }
    engine.save_configuration(fields, Settings::default(), "user").unwrap();
    drop(engine);
    let photos = tempfile::tempdir().unwrap();
    let jpeg = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    std::fs::write(photos.path().join("a.jpg"), jpeg).unwrap();
    std::fs::write(photos.path().join("b.heic"), synth::heic(None)).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.key_with(Modifiers::COMMAND, Key::A);
    window.until("both are read", |app| app.is_read() && app.selection().len() == 2);
    let caption = "Ved elva, ø ☃";
    window.add_to("Caption", caption);
    window.type_keywords(" glacier");
    window.stage(4);
    window.open_pending(4);
    window.until("they are checked", |app| {
        app.pending_rows().iter().all(|row| !row.status.is_empty())
    });
    let notes = [
        fasttagger_core::plan::CAPTION_IN_XMP,
        fasttagger_core::plan::KEYWORDS_IN_XMP,
    ];
    for row in window.app().pending_rows() {
        assert!(!row.problem, "{}: {}", row.file, row.status);
        let label = format!("{}: {}: {}", row.file, row.field, row.change);
        window.click_role(Role::ListBoxOption, &label, Modifiers::NONE);
        assert!(
            window.says(&format!("{} in", row.file)),
            "{label}: its details are shown"
        );
        for note in notes {
            assert_eq!(window.says(note), row.file == "b.heic", "{label}: {note}");
        }
    }
    window.click("Back to the photos");
    assert_eq!(window.write(), "2 photos written.");
    let engine = Engine::open(data.path()).unwrap();
    for name in ["a.jpg", "b.heic"] {
        let view = engine.view(&photos.path().join(name)).unwrap();
        let shown = (view.text("caption"), view.text("keywords"));
        assert_eq!(shown, (caption.to_string(), "glacier;".to_string()), "{name}");
    }
}
