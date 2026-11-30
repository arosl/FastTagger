//! The Command Builder (Ctrl-E; SPEC.md §3.4): its five forms in the window, on
//! the selected photos. Keywords that a form produces are pending until Write; the other forms write no
//! photo.

use super::settings::{in_both_looks, start_in};
use super::*;
use fasttagger::command_page::Operation;

impl Window {
    /// Ctrl-E, and the page is there.
    fn open_commands(&mut self) {
        self.key_with(Modifiers::COMMAND, Key::E);
        self.until("the Command Builder", |app| {
            app.page() == Page::Commands && !app.commands().fields().is_empty()
        });
    }

    /// Waits until the order of the page has an answer, and returns what the page says of it.
    fn until_said(&mut self, operation: Operation) -> String {
        self.until("the answer", move |app| {
            !app.commands().is_busy() && !app.commands().note(operation).is_empty()
        });
        self.app().commands().note(operation).to_string()
    }

    fn select_all(&mut self) {
        self.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        let count = self.app().entries().len();
        self.until("all are read", move |app| {
            app.is_read() && app.selection().len() == count
        });
    }

    fn command_lines(&self) -> Vec<String> {
        self.app().commands().lines().to_vec()
    }
}

/// The dialogs of the page answer with these files.
fn command_files(reference: &Path, export: &Path, import: &Path) -> FilePicker {
    let (reference, export, import) = (reference.to_path_buf(), export.to_path_buf(), import.to_path_buf());
    Box::new(move |request, done| {
        done(match request {
            FileRequest::ReferencePhoto => Some(reference.clone()),
            FileRequest::ExportCsv => Some(export.clone()),
            FileRequest::ImportCsv => Some(import.clone()),
            _ => None,
        });
    })
}

/// A photo taken at this time (EXIF's DateTimeOriginal), or one without a date.
fn put_taken(folder: &Path, name: &str, seed: u32, date: Option<&str>) {
    let segments = date
        .map(|date| vec![synth::exif_texts_segment(&[(synth::DATE_TIME_ORIGINAL, date)]).unwrap()])
        .unwrap_or_default();
    let spec = synth::JpegSpec {
        width: 160,
        height: 120,
        seed,
        segments,
        ..synth::JpegSpec::default()
    };
    std::fs::write(folder.join(name), synth::jpeg(&spec).unwrap()).unwrap();
}

#[test]
fn the_keywords_of_a_reference_photo_are_staged_for_the_selected_photos_and_written() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let elsewhere = tempfile::tempdir().unwrap();
        put_photo(elsewhere.path(), "reference.jpg", 9, &["glacier", "sea"]);
        let reference = elsewhere.path().join("reference.jpg");
        let picker = command_files(
            &reference,
            &elsewhere.path().join("x.csv"),
            &elsewhere.path().join("y.csv"),
        );
        let mut window = start_in(theme, data.path(), picker);
        window.until("the engine is ready", App::is_ready);
        // Without a photo there is nothing to act on.
        window.key_with(Modifiers::COMMAND, Key::E);
        assert_eq!(window.app().page(), Page::Browse);
        window.open(photos.path());
        window.select("IMG_00002.jpg");
        window.click_photo("IMG_00003.jpg", Modifiers::SHIFT);
        window.until("both are read", |app| app.is_read() && app.selection() == [1, 2]);

        window.open_commands();
        assert!(window.says("Command Builder"));
        assert!(window.says("They act on the 2 photos that were selected"));
        assert_eq!(window.app().commands().chosen(), Operation::CopyKeywords);
        assert!(window.says("No reference photo is chosen."));
        assert!(!window.enabled("Stage for 2 photos"));
        window.all_are_named("the Command Builder");
        window.click("Choose the reference photo…");
        window.until("the reference is read", |app| app.commands().reference().is_some());
        assert!(window.says(&format!("Reference: {}", reference.display())));
        assert!(window.ticked("Keywords: glacier; sea"));
        assert!(window.says("Hierarchical Keywords: not copied, the photo holds no keywords in it"));
        window.all_are_named("a reference photo");
        window.click("Stage for 2 photos");
        let said = window.until_said(Operation::CopyKeywords);
        assert_eq!(
            said,
            "Staged: 2 pending changes for 2 photos. Write Changed Metadata writes them."
        );
        window.until("the indicators", |app| app.pending_count() == 2);
        assert_eq!(
            on_disk(photos.path())[1],
            (String::new(), String::new()),
            "staged, not written"
        );

        window.click("Back to the photos");
        window.until("the photos", |app| app.page() == Page::Browse);
        let status = window.write();
        assert_eq!(status, "2 photos written.");
        assert_eq!(
            on_disk(photos.path()),
            pairs([("", "river;"), ("", "glacier; sea;"), ("", "glacier; sea;")])
        );
    });
}

#[test]
fn the_photos_go_into_a_csv_file_and_keywords_come_back_from_one() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let files = tempfile::tempdir().unwrap();
    let (export, import) = (files.path().join("export.csv"), files.path().join("import.csv"));
    let picker = command_files(&files.path().join("none.jpg"), &export, &import);
    let mut window = start_with(data.path(), no_folder(), picker, None);
    window.open(photos.path());
    window.select_all();
    window.open_commands();
    window.click("Export to CSV");
    assert!(window.says("pending changes are not in it"));
    // Each field of the settings can be left out; the keywords stay.
    for label in ["Title", "Caption", "Creator", "Copyright", "City", "Country"] {
        window.tick(label);
    }
    window.click_role(Role::RadioButton, "Columns separated by commas", Modifiers::NONE);
    window.all_are_named("the export");
    window.click("Export 3 photos…");
    let said = window.until_said(Operation::Export);
    assert_eq!(said, format!("3 photos exported to {}.", export.display()));
    let text = std::fs::read_to_string(&export).unwrap();
    let path = |name: &str| photos.path().join(name).display().to_string();
    assert_eq!(
        text,
        format!(
            "SourceFile,MWG:Keywords,XMP:XMP-lr:HierarchicalSubject\n{},river,\n{},,\n{},,\n",
            path("IMG_00001.jpg"),
            path("IMG_00002.jpg"),
            path("IMG_00003.jpg")
        )
    );

    // A spreadsheet changed the keywords; the title column is not imported.
    std::fs::write(
        &import,
        format!(
            "SourceFile,Keywords,Title\n{},'',T\n{},\"lake; forest\",T\n{},,T\n/elsewhere/IMG_9.jpg,x,\n",
            path("IMG_00001.jpg"),
            path("IMG_00002.jpg"),
            path("IMG_00003.jpg")
        ),
    )
    .unwrap();
    window.click("Import keywords from CSV");
    window.click("Choose a CSV file…");
    let said = window.until_said(Operation::Import);
    assert_eq!(
        said,
        "The file has keywords for the field Keywords. Its rows name 3 photos of the selected. 1 row names no \
         selected photo (line 5): a row names its photo by the full path."
    );
    assert_eq!(
        window.command_lines(),
        [
            "Column SourceFile: names the photo",
            "Column Keywords: keywords of Keywords",
            "Column Title: not imported, only keywords are edited",
            "IMG_00001.jpg: Keywords: no keywords",
            "IMG_00002.jpg: Keywords: lake; forest",
            "IMG_00003.jpg: Keywords: as it is",
        ]
    );
    assert!(window.says("Column Title: not imported, only keywords are edited"));
    window.all_are_named("the import");
    assert_eq!(window.app().pending_count(), 0, "reading the file stages nothing");
    window.click("Stage for 3 photos");
    let said = window.until_said(Operation::Import);
    assert_eq!(
        said,
        "Staged: 2 pending changes for 2 photos. Write Changed Metadata writes them."
    );
    window.until("the indicators", |app| app.pending_count() == 2);
    window.key(Key::Escape);
    window.until("the photos", |app| app.page() == Page::Browse);
    window.write();
    assert_eq!(
        on_disk(photos.path()),
        pairs([("", ""), ("", "lake; forest;"), ("", "")])
    );
}

#[test]
fn photos_are_renamed_by_their_date_taken_and_the_grid_shows_their_new_names() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = tempfile::tempdir().unwrap();
        put_taken(photos.path(), "IMG_1.jpg", 1, Some("2019:06:23 15:27:38"));
        put_taken(photos.path(), "IMG_2.jpg", 2, Some("2019:06:23 15:27:38"));
        put_taken(photos.path(), "IMG_3.jpg", 3, None);
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.select_all();
        window.open_commands();
        window.click("Rename by date taken");
        window.until("the names", |app| {
            app.commands().renames().is_some() && !app.commands().is_busy()
        });
        assert_eq!(
            window.command_lines(),
            [
                "IMG_1.jpg becomes 20190623_152738.jpg",
                "IMG_2.jpg becomes 20190623_152738-1.jpg",
                "IMG_3.jpg: stays, the photo has no date taken"
            ]
        );
        assert_eq!(
            window.app().commands().note(Operation::Rename),
            "2 photos get a new name. 1 photo keeps its name: see the list."
        );
        assert!(window.says("IMG_2.jpg becomes 20190623_152738-1.jpg"));
        window.all_are_named("the rename");
        assert_eq!(
            names_in(photos.path()),
            ["IMG_1.jpg", "IMG_2.jpg", "IMG_3.jpg"],
            "nothing is renamed before the button"
        );
        window.click("Rename 2 photos");
        let said = window.until_said(Operation::Rename);
        assert_eq!(said, "Renamed: 2 photos.");
        assert_eq!(
            window.command_lines(),
            [
                "IMG_1.jpg is 20190623_152738.jpg now",
                "IMG_2.jpg is 20190623_152738-1.jpg now"
            ]
        );
        assert_eq!(
            names_in(photos.path()),
            ["20190623_152738-1.jpg", "20190623_152738.jpg", "IMG_3.jpg"]
        );
        let renamed = photos.path().join("20190623_152738.jpg");
        assert!(
            window.app().commands().photos().contains(&renamed),
            "the page has the new names"
        );
        assert!(!window.enabled("Rename 0 photos"));
        window.click("Read the dates again");
        window.until("the names", |app| {
            app.commands().renames().is_some() && !app.commands().is_busy()
        });
        assert_eq!(window.command_lines()[0], "20190623_152738.jpg: has this name already");
        window.click("Back to the photos");
        window.until("the grid has the new names", |app| {
            let mut names: Vec<&str> = app.entries().iter().map(|entry| entry.name.as_str()).collect();
            names.sort_unstable();
            names == ["20190623_152738-1.jpg", "20190623_152738.jpg", "IMG_3.jpg"]
        });
    });
}

#[test]
fn the_selected_photos_are_validated_and_nothing_is_written() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    std::fs::write(
        photos.path().join("IMG_00003.xmp"),
        b"<x:xmpmeta xmlns:x='adobe:ns:meta/'/>",
    )
    .unwrap();
    std::fs::write(photos.path().join("IMG_00004.jpg"), b"not a photo").unwrap();
    let before: Vec<Vec<u8>> = names_in(photos.path())
        .iter()
        .map(|name| std::fs::read(photos.path().join(name)).unwrap())
        .collect();
    let mut window = start(data.path());
    window.open(photos.path());
    window.until("four photos", |app| app.entries().len() == 4);
    window.select_all();
    window.open_commands();
    window.click("Validate");
    window.all_are_named("the check");
    window.click("Validate 4 photos");
    let said = window.until_said(Operation::Validate);
    assert_eq!(
        said,
        "Checked: 4 photos. Good: 2; with notes: 0; read only: 1; cannot be read: 1."
    );
    let lines = window.command_lines();
    assert_eq!(lines[0], "IMG_00001.jpg: good");
    assert!(
        lines[2].starts_with("IMG_00003.jpg: read only. This photo has an XMP sidecar file."),
        "{lines:?}"
    );
    assert!(lines[3].starts_with("IMG_00004.jpg: cannot be read."), "{lines:?}");
    assert!(window.says("IMG_00001.jpg: good"));
    let after: Vec<Vec<u8>> = names_in(photos.path())
        .iter()
        .map(|name| std::fs::read(photos.path().join(name)).unwrap())
        .collect();
    assert_eq!(before, after);
    assert_eq!(window.app().pending_count(), 0);
}
