//! Search Metadata and the search folders of the Settings page, as FPT has them (SPEC.md §3.2, §15), in
//! the light and in the dark look.

use super::*;
use eframe::egui::Theme;
use fasttagger::search_page::VIEWS_LABEL;
use fasttagger_core::plan::default_fields;
use fasttagger_core::search::Index;
use fasttagger_core::thumbs::list_photos;

/// Runs a scenario in both looks.
fn in_both_looks(scenario: impl Fn(Theme)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        scenario(theme);
    }
}

/// A window that has this look, chosen in the menu.
fn start_in(theme: Theme, data: &Path, pick_folder: FolderPicker, pick_file: FilePicker) -> Window {
    let name = match theme {
        Theme::Light => "Light",
        Theme::Dark => "Dark",
    };
    let mut window = start_with(data, pick_folder, pick_file, None);
    window.harness.step();
    window.click("Menu");
    window.click_role(Role::RadioButton, name, Modifiers::NONE);
    assert_eq!(window.harness.ctx.theme(), theme);
    window.key(Key::Escape);
    window
}

/// The photos that are searched for: three folders of them.
fn photos_to_search() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (seed, folder, name, keywords) in [
        (1, "a", "one.jpg", &["dog"][..]),
        (2, "b", "three.jpg", &["cat"]),
        (3, "b", "two.jpg", &["dog", "cat"]),
        (4, "c", "four.jpg", &[]),
    ] {
        let folder = root.path().join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        put_photo(&folder, name, seed, keywords);
    }
    root
}

/// The settings name this search folder.
fn use_search_folder(data: &Path, folder: &Path) {
    let mut engine = Engine::open(data).unwrap();
    let settings = Settings {
        repositories: vec![folder.to_string_lossy().into_owned()],
        ..Settings::default()
    };
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
}

impl Window {
    /// Opens the page by its button, and waits until it says what it says of the index.
    fn open_search(&mut self, index: &str) {
        self.click("Search Metadata");
        assert_eq!(self.app().page(), Page::Search);
        self.until_index(index);
    }

    fn until_index(&mut self, text: &str) {
        let wanted = text.to_string();
        self.until(text, move |app| app.searching().index_note().contains(&wanted));
        assert!(self.says(text));
    }

    fn until_result(&mut self, text: &str) {
        let wanted = text.to_string();
        self.until(text, move |app| app.searching().note().contains(&wanted));
        assert!(self.says(text));
    }

    fn update_index(&mut self, text: &str) {
        self.click("Update Index");
        let wanted = text.to_string();
        self.until(text, move |app| {
            app.searching().update_note().contains(&wanted) && !app.searching().is_updating()
        });
        assert!(self.says(text));
    }

    /// Searches with Enter in an entry.
    fn search_for(&mut self, entry: &str, text: &str, result: &str) {
        self.type_into(entry, text);
        self.key(Key::Enter);
        self.until_result(result);
    }

    /// Chooses a line of a list.
    fn choose(&mut self, list: &str, line: &str) {
        self.click_role(Role::ComboBox, list, Modifiers::NONE);
        self.all_are_named(list);
        self.click(line);
    }

    fn view_found(&mut self, count: usize) {
        self.click("View the Photos");
        self.until("the photos are shown", move |app| {
            app.page() == Page::Browse && app.folders().is_empty() && app.entries().len() == count && app.is_read()
        });
    }

    fn photo_names(&self) -> Vec<String> {
        self.app().entries().iter().map(|entry| entry.name.clone()).collect()
    }

    /// The texts of the rows that have one.
    fn typed(&self) -> Vec<String> {
        let search = self.app().searching().search();
        let entries = search.terms.into_iter().flat_map(|term| term.entries);
        entries.map(|entry| entry.text).collect()
    }
}

#[test]
fn photos_are_searched_in_the_folders_of_the_settings_shown_and_tagged_and_searches_are_kept() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = photos_to_search();
        let root = photos.path().to_path_buf();
        let picked = root.clone();
        let pick_folder: FolderPicker = Box::new(move |request, done| {
            assert!(request.several);
            done(vec![picked.clone()]);
        });
        let file = data.path().join("search.xml");
        std::fs::write(
            &file,
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n<FastPhotoTaggerSearchAndroid><SearchTerm>\
             <row>0</row><col>0</col><link/><field>XMP-DC:SUBJECT</field><value>cat</value></SearchTerm>\
             </FastPhotoTaggerSearchAndroid>\n",
        )
        .unwrap();
        let pick_file: FilePicker = Box::new(move |request, done| {
            assert_eq!(request, FileRequest::SearchFile);
            done(Some(file.clone()));
        });
        let mut window = start_in(theme, data.path(), pick_folder, pick_file);
        window.choose_for("keywords");

        // Nothing is searched without folders; they are in the settings.
        window.open_search("No search folders");
        assert_eq!(window.focused(), "Search Title", "one can type at once");
        window.all_are_named("the search without an index");
        window.click("Update Index");
        window.until("an update without folders says so", |app| {
            app.searching().update_note().contains("There are no search folders")
        });
        assert!(!window.enabled("View the Photos"));
        window.click("Search");
        assert_eq!(window.app().searching().note(), "There is nothing to search for.");
        window.click("Search Folders…");
        window.until("the settings are read", |app| {
            app.page() == Page::Settings && app.settings().draft().is_some()
        });
        assert!(window.says("There is no search folder yet."));
        window.click("Add search folders…");
        window.until("the folder is there", |app| {
            app.settings()
                .draft()
                .is_some_and(|draft| draft.repositories.len() == 1)
        });
        // The same folder is there once.
        window.click("Add search folders…");
        window.turn_for(Duration::from_millis(50));
        assert!(window.says(&root.to_string_lossy()));
        window.all_are_named("the search folders");
        assert!(Engine::open(data.path()).unwrap().settings().repositories.is_empty());
        window.click("Save");
        window.until_saved();
        let saved = Engine::open(data.path()).unwrap().settings().repositories.clone();
        assert_eq!(saved, [root.to_string_lossy()]);
        window.click("Back to the photos");
        window.open_search("Index: 0 photos in 1 folder, never updated. Press Update Index.");

        // The index is made, and a search finds what is in it.
        window.click("Update Index");
        window.until("the index is made", |app| {
            app.searching().update_note().contains("The index holds 4 photos") && !app.searching().is_updating()
        });
        window.until_index("Index: 4 photos in 1 folder.");
        window.search_for("Search Keywords", "dog", "2 photos found in 4 photos.");
        assert_eq!(window.focused(), "Search Keywords", "one can type on");
        window.all_are_named("the search");
        window.view_found(2);
        assert_eq!(window.photo_names(), ["one.jpg", "two.jpg"]);
        assert!(window.has(Role::Button, "Folder: Search results"));
        assert!(window.says("one.jpg in a"), "the folder is said with the photo");
        assert_eq!(window.app().folder_status(), "2 photos");
        window.all_are_named("what was found");

        // The found photos are tagged like any others. The folders are as they were.
        window.select("one.jpg");
        window.type_keywords("bird");
        window.stage(1);
        assert_eq!(window.write(), "1 photo written.");
        assert_eq!(window.photo_names(), ["one.jpg", "two.jpg"]);
        assert!(window.cell_says("one.jpg").contains("written"));
        // They are listed again after the write, as a folder is.
        let now = list_photos(&[root.join("a").join("one.jpg")])
            .entries
            .remove(0)
            .revision;
        window.until("the photo is the written one", move |app| {
            app.entries()[0].revision == now
        });
        let written = Engine::open(data.path())
            .unwrap()
            .view(&root.join("a").join("one.jpg"))
            .unwrap();
        assert_eq!(written.text("keywords"), "dog; bird;");
        assert_eq!(
            names_in(&root.join("a")).len(),
            2,
            "the photo and FastTagger's own folder"
        );

        // The page keeps what was typed; what cannot be searched is said.
        window.open_search("Index: 4 photos");
        assert_eq!(window.box_holds("Search Keywords"), "dog");
        window.search_for("Search Keywords", "+dog cat", "Words with + or -");
        assert!(!window.enabled("View the Photos"), "nothing was found");
        window.search_for("Search Keywords", "+dog -cat", "1 photo found");
        window.text("s");
        assert_eq!(
            window.box_holds("Search Keywords"),
            "+dog -cats",
            "the keyboard stays in the entry"
        );
        window.key(Key::Backspace);
        // The index is of the time before the write, until it is updated.
        window.search_for("Search Keywords", "bird", "No photos found in 4 photos.");
        window.update_index("1 photo was read");
        window.search_for("Search Keywords", "bird", "1 photo found in 4 photos.");
        window.search_for("Search File path", "four", "No photos found");
        window.go_into("Search File path");
        window.key_with(Modifiers::COMMAND, Key::A);
        window.key(Key::Backspace);
        assert_eq!(window.typed(), ["bird"]);
        window.search_for("Search Keywords", "+dog -cat", "1 photo found");

        // Terms are joined with AND and OR.
        window.click("Add a Term");
        assert_eq!(window.app().searching().terms(), 2);
        assert_eq!(window.focused(), "Search Title in term 2");
        window.type_into("Search Keywords in term 2", "cat");
        window.click("Search");
        window.until_result("No photos found");
        window.choose("How term 2 is joined to the one before it", "OR");
        window.click("Search");
        window.until_result("3 photos found");
        window.all_are_named("two terms");
        window.click("Remove search term 2");
        assert_eq!(window.app().searching().terms(), 1);
        assert_eq!(window.focused(), "Add a Term");
        assert_eq!(window.box_holds("Search Keywords"), "+dog -cat");

        // Searches are saved and chosen again.
        assert!(!window.enabled("Save Search") && !window.enabled("Delete the saved search"));
        window.type_into("Name of the search", "dogs alone");
        window.click("Save Search");
        window.until("it is saved", |app| app.searching().saved() == ["dogs alone"]);
        assert!(window.says("The search was saved as \"dogs alone\"."));
        assert!(window.enabled("Delete the saved search"));
        window.click("Clear");
        assert!(window.typed().is_empty());
        assert_eq!(window.focused(), "Search Title");
        window.type_into("Name of the search", "nothing");
        window.click("Save Search");
        window.until_result("There is nothing to save");
        window.choose("Saved searches", "dogs alone");
        assert_eq!(window.typed(), ["+dog -cat"]);
        assert_eq!(window.box_holds("Name of the search"), "dogs alone");
        // The recent ones hold what was searched, and not what could not be.
        assert_eq!(
            window.app().searching().recent(),
            [
                "Keywords: +dog -cat OR Keywords: cat",
                "Keywords: +dog -cat AND Keywords: cat",
                "Keywords: +dog -cat",
                "Keywords: bird, File path: four",
                "Keywords: bird",
                "Keywords: dog",
            ]
        );
        window.choose("Recent searches", "Keywords: +dog -cat OR Keywords: cat");
        assert_eq!(window.typed(), ["+dog -cat", "cat"]);
        assert_eq!(window.app().searching().terms(), 2);

        // A search of FastPhotoTagger's file is loaded.
        window.click("Open a File…");
        window.until("the file is loaded", |app| app.searching().terms() == 1);
        assert_eq!(window.typed(), ["cat"]);
        window.click("Search");
        window.until_result("2 photos found");
        window.click("Delete the saved search");
        window.until("it is gone", |app| app.searching().saved().is_empty());
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse, "Esc leaves the page");
        drop(window);

        // After a restart the recent searches are there, and the page opens with its key.
        let mut window = start_in(theme, data.path(), no_folder(), no_file());
        window.until("the engine is ready", App::is_ready);
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::F);
        window.until_index("Index: 4 photos in 1 folder.");
        assert_eq!(window.app().searching().recent().len(), 7);
        assert!(window.typed().is_empty());
        // A folder that is taken out of the settings takes its photos out at the next update.
        window.click("Search Folders…");
        window.until("the settings are read", |app| app.settings().draft().is_some());
        window.click("Remove search folder 1");
        window.click("Save");
        window.until_saved();
        window.click("Back to the photos");
        window.open_search("No search folders");
    });
}

impl Window {
    fn until_explored(&mut self, values: &[(&str, usize)]) {
        let wanted: Vec<(String, usize)> = values
            .iter()
            .map(|(value, photos)| (value.to_string(), *photos))
            .collect();
        let since = Instant::now();
        loop {
            self.harness.step();
            let searching = self.app().searching();
            if searching.explored() == wanted && !searching.is_exploring() {
                self.harness.step();
                return;
            }
            assert!(
                since.elapsed() < WAIT,
                "the explorer shows {:?} and not {wanted:?}: {} {}",
                searching.explored(),
                searching.explorer_summary(),
                searching.explorer_note()
            );
        }
    }
}

/// The Metadata Explorer at the bottom of the page, as FPT has it (SPEC.md §3.2): the
/// values of a field with their photos, filters in turn, its Search, the export of the index, and the
/// view counts of the found photos, which are kept by FastTagger and never in a photo.
#[test]
fn the_explorer_shows_filters_and_searches_values_exports_the_index_and_counts_views() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = photos_to_search();
        use_search_folder(data.path(), photos.path());
        let export = data.path().join("export.csv");
        let chosen = export.clone();
        let pick_file: FilePicker = Box::new(move |request, done| {
            assert_eq!(request, FileRequest::ExportIndex);
            done(Some(chosen.clone()));
        });
        let before: Vec<Vec<u8>> = ["a/one.jpg", "b/two.jpg", "b/three.jpg", "c/four.jpg"]
            .iter()
            .map(|photo| std::fs::read(photos.path().join(photo)).unwrap())
            .collect();
        let mut window = start_in(theme, data.path(), no_folder(), pick_file);
        window.open_search("never updated");
        window.update_index("The index holds 4 photos");

        // It opens with the first field; another is chosen.
        window.click("Metadata Explorer");
        window.until("the first field is read", |app| {
            !app.searching().is_exploring() && app.searching().explorer_summary() == "0 values in 4 photos."
        });
        assert!(window.says("No values."));
        window.choose("Field to explore", "Keywords");
        window.until_explored(&[("cat", 2), ("dog", 2)]);
        assert!(window.says("2 values in 4 photos."));
        window.all_are_named("the explorer");

        // Filters, one on what the other left; a filter that cannot be understood is said and stays typed.
        window.type_into("Filter the values", "+a -dog x");
        window.key(Key::Enter);
        window.until("it says why", |app| {
            app.searching().explorer_note().starts_with("Filter: Words with + or -")
        });
        assert_eq!(window.box_holds("Filter the values"), "+a -dog x");
        window.go_into("Filter the values");
        window.key_with(Modifiers::COMMAND, Key::A);
        window.text("t");
        window.click("Filter");
        window.until_explored(&[("cat", 2)]);
        assert_eq!(window.box_holds("Filter the values"), "");
        assert!(window.says("1 value of 2 in 4 photos, filtered by \"t\"."));
        assert!(window.app().searching().explorer_note().is_empty(), "the error is gone");
        window.click("Clear Filters");
        window.until_explored(&[("cat", 2), ("dog", 2)]);
        window.type_into("Filter the values", "do");
        window.key(Key::Enter);
        window.until_explored(&[("dog", 2)]);
        assert_eq!(window.focused(), "Filter the values", "one can filter on");

        // Its Search finds the photos of the values that are shown; viewing them counts a view of each.
        window.click("Search These Values");
        window.until_result("2 photos found in 4 photos.");
        assert!(window.app().searching().recent().is_empty(), "no search of the rows");
        window.view_found(2);
        assert_eq!(window.photo_names(), ["one.jpg", "two.jpg"]);
        window.open_search("Index: 4 photos");
        window.until_explored(&[("dog", 2)]);
        window.choose("Field to explore", VIEWS_LABEL);
        window.until_explored(&[("0", 2), ("1", 2)]);
        window.click("Search These Values");
        window.until_result("4 photos found");
        window.view_found(4);
        window.open_search("Index: 4 photos");
        window.until_explored(&[("1", 2), ("2", 2)]);
        // Choosing the field again takes the filters away.
        window.type_into("Filter the values", ">1");
        window.key(Key::Enter);
        window.until_explored(&[("2", 2)]);
        window.choose("Field to explore", VIEWS_LABEL);
        window.until_explored(&[("1", 2), ("2", 2)]);

        // The export holds every photo with its view count.
        window.click("Export CSV…");
        window.until("it is exported", |app| {
            app.searching().explorer_note().starts_with("4 photos exported to")
        });
        let text = std::fs::read_to_string(&export).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5, "{text}");
        assert!(lines[0].starts_with("File path\tFile date (GMT)\t") && lines[0].ends_with("\tView count\tNot read"));
        assert!(lines[1].starts_with(&photos.path().join("a").join("one.jpg").to_string_lossy().into_owned()));
        assert!(lines[1].ends_with("\t2\t"), "{}", lines[1]);

        // The counts are set back to zero after a question.
        window.click("Reset View Counts…");
        window.click("Cancel");
        assert!(!window.has(Role::Button, "Set to 0"));
        window.click("Reset View Counts…");
        window.all_are_named("the question");
        window.click("Set to 0");
        window.until_explored(&[("0", 4)]);
        assert!(window.says("The view counts are 0 again. 4 photos had views."));
        let after: Vec<Vec<u8>> = ["a/one.jpg", "b/two.jpg", "b/three.jpg", "c/four.jpg"]
            .iter()
            .map(|photo| std::fs::read(photos.path().join(photo)).unwrap())
            .collect();
        assert_eq!(after, before, "no photo was written");

        // It is closed and opened again with what it showed.
        window.click("Hide the Metadata Explorer");
        assert!(!window.has(Role::Button, "Search These Values"));
        window.click("Metadata Explorer");
        window.until_explored(&[("0", 4)]);
    });
}

/// The explorer with 10,000 photos of a value each: only the lines on screen are made, a filter finds one,
/// and the view of all of them is counted at once.
#[test]
fn the_explorer_shows_the_values_of_ten_thousand_photos() {
    const COUNT: usize = 10_000;
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    for number in 0..COUNT {
        let folder = place.path().join(format!("f{}", number / 1000));
        if number % 1000 == 0 {
            std::fs::create_dir(&folder).unwrap();
        }
        let keyword = format!("serial {number:05}");
        let photo = synth::jpeg(&synth::JpegSpec {
            segments: vec![synth::xmp_segment(&synth::xmp_packet(&["all", &keyword])).unwrap()],
            ..synth::JpegSpec::default()
        })
        .unwrap();
        std::fs::write(folder.join(format!("IMG_{number:05}.jpg")), photo).unwrap();
    }
    use_search_folder(data.path(), place.path());
    let mut window = start(data.path());
    window.open_search("never updated");
    window.update_index("The index holds 10000 photos");
    window.click("Metadata Explorer");
    window.choose("Field to explore", "Keywords");
    let since = Instant::now();
    window.until("the values are there", |app| {
        app.searching().explored().len() == COUNT + 1 && !app.searching().is_exploring()
    });
    let shown = since.elapsed();
    assert_eq!(window.app().searching().explored()[0], ("all".to_string(), COUNT));
    assert!(window.says("10001 values in 10000 photos."));
    let lines = window.harness.query_all_by_label_contains("serial ").count();
    assert!((1..60).contains(&lines), "{lines} lines are made, not all of them");
    window.type_into("Filter the values", "{serial 09999}");
    window.key(Key::Enter);
    window.until_explored(&[("serial 09999", 1)]);
    assert!(window.says("serial 09999"));
    window.click("Clear Filters");
    window.type_into("Filter the values", "{all}");
    window.key(Key::Enter);
    window.until_explored(&[("all", COUNT)]);
    window.click("Search These Values");
    window.until_result("10000 photos found in 10000 photos.");
    window.view_found(COUNT);
    window.open_search("Index: 10000 photos");
    window.choose("Field to explore", VIEWS_LABEL);
    window.until_explored(&[("1", COUNT)]);
    eprintln!("10,000 values were shown in {shown:.1?}");
}

#[test]
fn many_found_photos_are_shown_in_the_order_of_their_paths_and_a_folder_takes_their_place() {
    const FOLDERS: usize = 20;
    const EACH: usize = 50;
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let photo = synth::jpeg(&synth::JpegSpec {
        segments: vec![synth::xmp_segment(&synth::xmp_packet(&["dog"])).unwrap()],
        ..synth::JpegSpec::default()
    })
    .unwrap();
    let mut paths = Vec::new();
    for folder in 10..10 + FOLDERS {
        let folder = place.path().join(format!("f{folder}"));
        std::fs::create_dir(&folder).unwrap();
        for n in 0..EACH {
            paths.push(folder.join(format!("IMG_{n:03}.jpg")));
            std::fs::write(paths.last().unwrap(), &photo).unwrap();
        }
    }
    use_search_folder(data.path(), place.path());
    let first = place.path().join("f10");
    let mut window = start(data.path());
    window.open(&first);
    window.open_search("never updated");
    // An update that is stopped keeps what was read, and the next one goes on. One types on meanwhile.
    window.click("Update Index");
    window.until("it runs, or it has ended", |app| {
        app.searching().is_updating() || app.searching().update_note().contains("The index holds")
    });
    if window.has(Role::Button, "Stop the update of the index") {
        window.click("Stop the update of the index");
    }
    window.type_into("Search Keywords", "do");
    window.until("the update has ended", |app| !app.searching().is_updating());
    window.update_index("The index holds 1000 photos");
    window.until_index("Index: 1000 photos in 1 folder.");
    window.search_for("Search Keywords", "dog", "1000 photos found in 1000 photos.");
    window.view_found(FOLDERS * EACH);
    let shown: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();
    assert_eq!(shown, paths);
    // The keys go through all of them, and only what is on screen is decoded.
    let last = paths.len() - 1;
    window.key(Key::End);
    assert_eq!(window.app().selection(), [last]);
    window.until("the last one has its picture", move |app| app.has_picture(last));
    let pictures = window.app().pictures_shown();
    assert!(pictures < 300, "{pictures} pictures are kept");
    // A photo that is gone is said when they are shown again.
    std::fs::rename(&paths[0], place.path().join("away")).unwrap();
    window.open_search("Index: 1000 photos");
    window.view_found(last);
    let status = "999 photos · 1 photo of the search is not there any more: update the index.";
    assert_eq!(window.app().folder_status(), status);
    assert!(window.says(status));
    // The folder that was open before is opened again, and is a folder as ever.
    window.open(&first);
    assert_eq!(window.app().folders(), [first]);
    assert_eq!(window.app().entries().len(), EACH - 1);
    assert!(window.has(Role::Button, "Folder: f10"));
    assert!(!window.says("IMG_001.jpg in f10"));
    let since = Instant::now();
    while !window.enabled("Next folder") {
        assert!(since.elapsed() < WAIT, "there is a next folder");
        window.turn_for(Duration::from_millis(5));
    }
}

#[test]
fn what_is_ticked_is_staged_before_the_found_photos_take_the_place_of_the_folder() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_search();
    use_search_folder(data.path(), photos.path());
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(&photos.path().join("c"));
    window.open_search("never updated");
    window.update_index("The index holds 4 photos");
    window.search_for("Search Keywords", "cat", "2 photos found");
    window.key(Key::Escape);
    window.until("the photos are there", |app| {
        app.page() == Page::Browse && app.is_read()
    });
    window.type_keywords("sea");
    // While the worker is at something else the folder stays; its ticks are staged when the page opens.
    window.hold.arm();
    window.click("Search Metadata");
    assert!(window.hold.reached(), "the worker is at the tick");
    window.click("View the Photos");
    assert_eq!(window.app().page(), Page::Browse);
    assert_eq!(window.app().folder_status(), "Reading the found photos…");
    assert_eq!(window.photo_names(), ["four.jpg"], "they are not listed yet");
    // A folder that is asked for after them wins.
    window.harness.state_mut().open_folder(&photos.path().join("a"));
    window.hold.release();
    window.until("the folder is open", |app| {
        app.is_read() && app.entries().iter().all(|entry| entry.name == "one.jpg")
    });
    window.turn_for(Duration::from_millis(200));
    assert_eq!(window.photo_names(), ["one.jpg"]);
    assert_eq!(window.app().folders(), [photos.path().join("a")]);
    window.until("it is staged", |app| app.pending_count() == 1);
    let rows: Vec<[String; 3]> = {
        window.open_pending(1);
        window.pending()
    };
    assert_eq!(rows[0][0], "four.jpg");
    assert!(rows[0][2].contains("sea"), "{rows:?}");
}

#[test]
fn a_search_that_another_fasttagger_saved_and_fields_that_it_changed_are_on_the_page() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_search();
    use_search_folder(data.path(), photos.path());
    let mut window = start(data.path());
    window.open_search("never updated");
    window.type_into("Search Keywords", "dog");
    let mut other = Engine::open(data.path()).unwrap();
    let search = window.app().searching().search();
    other.save_search("theirs", &search).unwrap();
    window.until("it is on the page", |app| app.searching().saved() == ["theirs"]);
    // What is typed stays with its field, and a search names what is not there any more.
    let mut fields = default_fields();
    fields.retain(|field| field.id != "title");
    let settings = other.settings().clone();
    other
        .save_configuration(fields.clone(), settings.clone(), "user")
        .unwrap();
    let since = Instant::now();
    while window.has(Role::TextInput, "Search Title") {
        assert!(since.elapsed() < WAIT, "the field is gone");
        window.turn_for(Duration::from_millis(10));
    }
    assert_eq!(window.box_holds("Search Keywords"), "dog");
    fields.retain(|field| field.id != "keywords");
    for field in &mut fields {
        field.flat_field = None;
    }
    other.save_configuration(fields, settings, "user").unwrap();
    let since = Instant::now();
    while window.has(Role::TextInput, "Search Keywords") {
        assert!(since.elapsed() < WAIT, "the field is gone");
        window.turn_for(Duration::from_millis(10));
    }
    window.choose("Saved searches", "theirs");
    assert!(window.typed().is_empty());
    assert_eq!(
        window.app().searching().note(),
        "1 row of this search was left out: it searches a field that is not there any more."
    );
}

#[cfg(feature = "ui-test")]
#[test]
fn a_test_build_neither_adds_folders_nor_shows_photos_outside_its_root() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_search();
    use_search_folder(data.path(), photos.path());
    let root = photos.path().join("a").canonicalize().unwrap();
    let mut window = start_inside(
        data.path(),
        picks(&photos.path().join("b")),
        no_file(),
        None,
        Some(root),
    );
    window.open_search("never updated");
    window.update_index("The index holds 4 photos");
    window.search_for("Search Keywords", "cat", "2 photos found");
    window.click("View the Photos");
    assert!(window.app().folder_status().contains("only photos inside --photo-root"));
    assert!(window.app().entries().is_empty());
    window.click("Search Folders…");
    window.until("the settings are read", |app| app.settings().draft().is_some());
    window.click("Add search folders…");
    window.until("it says why", |app| app.settings().note().contains("--photo-root"));
    assert!(!window.app().settings().is_changed());
}

#[test]
fn closing_the_window_while_the_index_is_updated_ends_the_update() {
    let data = tempfile::tempdir().unwrap();
    let photos = photos_to_search();
    use_search_folder(data.path(), photos.path());
    let mut window = start(data.path());
    window.open_search("never updated");
    window.click("Update Index");
    let since = Instant::now();
    drop(window);
    assert!(since.elapsed() < WAIT);
    // What was read is kept, and the next update has the rest.
    let engine = Engine::open(data.path()).unwrap();
    assert!(engine.index_status().unwrap().photos <= 4);
    let mut index = Index::open(engine.index_folder()).unwrap();
    let request = engine.index_request().unwrap();
    let report = index.update(&request, &AtomicBool::new(false), &mut |_| ()).unwrap();
    assert_eq!(report.photos, 4);
}
