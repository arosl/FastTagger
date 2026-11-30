//! Portable use (SPEC.md §15): the settings travel with the program as a settings
//! file next to it, which is read at the start and written on Save. The store, the journal and the
//! retained originals stay in the data folder of the computer.

use super::*;
use fasttagger::worker::SettingsFile;
use fasttagger_core::plan::{FieldDefinition, default_fields};
use fasttagger_core::portable;

/// A USB stick: the program's folder with a list in it, a list next to that folder. Each computer that it
/// is plugged into has a data folder of its own.
struct Stick {
    stick: tempfile::TempDir,
    /// Where the stick is now, as another drive letter or another mount point moves it.
    root: PathBuf,
}

impl Stick {
    fn new() -> Stick {
        let stick = tempfile::tempdir().unwrap();
        let root = stick.path().join("E");
        for folder in ["FastTagger/lists", "Lists"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("FastTagger/lists/places.txt"), "Norway\n Telemark\n").unwrap();
        std::fs::write(root.join("Lists/nature.txt"), "Animals\n Fox\n").unwrap();
        Stick { stick, root }
    }

    fn file(&self) -> PathBuf {
        self.root.join("FastTagger").join(portable::FILE)
    }

    /// `path`, with `/` between its parts, on the stick in the form of this system: as a user's own path
    /// is, and as the settings file's relative path is read back.
    fn at(&self, path: &str) -> String {
        path.split('/')
            .fold(self.root.clone(), |whole, part| whole.join(part))
            .to_string_lossy()
            .into_owned()
    }

    /// The stick in another place.
    fn moved(&mut self, to: &str) {
        let new = self.stick.path().join(to);
        std::fs::rename(&self.root, &new).unwrap();
        self.root = new;
    }

    /// A window of a computer whose data folder is `data`, with the program on the stick.
    fn start(&self, data: &Path) -> Window {
        let mut config = config(data, no_folder(), no_file(), None);
        config.worker.settings_file = Some(self.file());
        let mut window = start_config(config);
        window.until("the worker says where the settings are", |app| {
            app.settings_file()
                .is_some_and(|state| state.kept || !state.said.is_empty())
        });
        window
    }
}

/// The fields of a new installation, with a field of the user's.
fn fields() -> Vec<FieldDefinition> {
    let mut fields = default_fields();
    fields.push(FieldDefinition {
        id: "headline".to_string(),
        label: "Headline".to_string(),
        tags: vec!["XMP-photoshop:Headline".to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "user".to_string(),
    });
    fields
}

impl Window {
    fn settings_open(&mut self) {
        self.click("Menu");
        self.click("Settings…");
        self.until("the settings are read", |app| {
            app.page() == Page::Settings && app.settings().draft().is_some()
        });
    }

    fn state(&self) -> SettingsFile {
        self.app()
            .settings_file()
            .cloned()
            .expect("there is a place for the file")
    }

    /// The menu offers to keep the settings next to the program.
    fn offers_to_keep(&mut self) -> bool {
        self.click("Menu");
        let offered = self.has(Role::Button, "Keep Settings Next to the Program");
        self.key(Key::Escape);
        offered
    }
}

#[test]
fn settings_next_to_the_program_are_shown_saved_into_and_read_again_at_the_next_start() {
    let stick = Stick::new();
    let settings = Settings {
        keyword_files: vec![
            KeywordFileSetting {
                path: stick.at("FastTagger/lists/places.txt"),
                active: true,
            },
            KeywordFileSetting {
                path: stick.at("Lists/nature.txt"),
                active: false,
            },
        ],
        abbreviations: vec![("yst".to_string(), "Yellowstone;".to_string())],
        use_abbreviations: true,
        ..Settings::default()
    };
    portable::write(&stick.file(), &fields(), &settings).unwrap();
    let written = std::fs::read_to_string(stick.file()).unwrap();
    assert!(
        written.contains(">lists/places.txt<") && written.contains(">../Lists/nature.txt<"),
        "{written}"
    );

    // A computer that never ran FastTagger: the file's fields and lists are in use and on the page.
    let home = tempfile::tempdir().unwrap();
    let mut window = stick.start(home.path());
    let state = window.state();
    assert!(state.kept && state.said.is_empty() && !state.problem, "{state:?}");
    assert!(!window.offers_to_keep(), "the settings are kept there already");
    window.settings_open();
    let line = format!(
        "Save keeps these settings on this computer and in {}, next to the program.",
        stick.file().display()
    );
    assert!(window.says(&line));
    assert_eq!(window.box_holds("Label of field 9"), "Headline");
    assert_eq!(window.box_holds("Tags of field 9"), "XMP-photoshop:Headline");
    window.click("Keyword lists");
    let places = format!("Use {}", stick.at("FastTagger/lists/places.txt"));
    let nature = format!("Use {}", stick.at("Lists/nature.txt"));
    assert!(window.ticked(&places) && !window.ticked(&nature));
    window.click("Abbreviations");
    assert!(window.ticked("Use Abbreviations"));
    window.all_are_named("the settings next to the program");
    // The store of this computer has them too.
    assert_eq!(Engine::open(home.path()).unwrap().fields()[8].label, "Headline");

    // A change goes into the file with Save.
    window.click("Keyword lists");
    window.tick(&nature);
    window.tick("Include Parent Keywords");
    window.click("Fields");
    window.type_into("Label of field 9", "Short headline");
    window.click("Save");
    window.until_saved();
    let written = std::fs::read_to_string(stick.file()).unwrap();
    assert!(
        written.contains("Metadata.Short headline\">XMP-photoshop:Headline||1<"),
        "{written}"
    );
    assert!(
        written.contains("<entry key=\"2000001.KeypathN\">1nature.txt</entry>"),
        "{written}"
    );
    assert!(
        written.contains("<entry key=\"FastTagger.chooser.parents\">true</entry>"),
        "{written}"
    );
    drop(window);

    // The next start, on another computer, has the change.
    let other = tempfile::tempdir().unwrap();
    let mut window = stick.start(other.path());
    assert!(window.state().kept);
    window.settings_open();
    assert_eq!(window.box_holds("Label of field 9"), "Short headline");
    window.click("Keyword lists");
    assert!(window.ticked(&places) && window.ticked(&nature));
    assert!(window.ticked("Include Parent Keywords"));
    let engine = Engine::open(other.path()).unwrap();
    assert_eq!(engine.fields()[8].label, "Short headline");
    assert!(engine.settings().chooser.parents);
    // Nothing but the settings file is on the stick: the store is in the data folder.
    let mut on_stick: Vec<String> = walk(&stick.root);
    on_stick.sort();
    assert_eq!(
        on_stick,
        [
            "FastTagger/fasttagger_settings.xml",
            "FastTagger/lists/places.txt",
            "Lists/nature.txt"
        ]
    );
}

/// Every file below `root`, with `/` between the parts of its path.
fn walk(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let parts: Vec<String> = path
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect();
                found.push(parts.join("/"));
            }
        }
    }
    found
}

#[test]
fn a_stick_with_another_drive_letter_still_finds_its_keyword_lists() {
    let mut stick = Stick::new();
    let settings = Settings {
        keyword_files: vec![KeywordFileSetting {
            path: stick.at("Lists/nature.txt"),
            active: true,
        }],
        ..Settings::default()
    };
    portable::write(&stick.file(), &fields(), &settings).unwrap();
    let home = tempfile::tempdir().unwrap();
    drop(stick.start(home.path()));
    assert_eq!(
        Engine::open(home.path()).unwrap().settings().keyword_files[0].path,
        stick.at("Lists/nature.txt")
    );

    // The same computer gives the stick another letter.
    stick.moved("F");
    let (photos, _) = tagged_folder();
    let mut window = stick.start(home.path());
    assert!(window.state().kept, "{:?}", window.state());
    window.open(photos.path());
    // The list's category is in the keyword panel.
    let since = Instant::now();
    while !window.says("Animals") {
        assert!(since.elapsed() < WAIT, "the list of the stick is not read");
        window.turn_for(Duration::from_millis(20));
    }
    let in_use = Engine::open(home.path()).unwrap().settings().keyword_files.clone();
    assert_eq!(
        in_use,
        [KeywordFileSetting {
            path: stick.at("Lists/nature.txt"),
            active: true,
        }]
    );
    assert!(Path::new(&in_use[0].path).is_file());
}

#[test]
fn the_menu_keeps_the_settings_next_to_the_program_and_a_file_that_cannot_be_used_is_left_alone() {
    let stick = Stick::new();
    let home = tempfile::tempdir().unwrap();
    // Without the file the settings are this computer's, and the menu offers to keep them on the stick.
    let mut config = config(home.path(), no_folder(), no_file(), None);
    config.worker.settings_file = Some(stick.file());
    let mut window = start_config(config);
    window.turn_for(Duration::from_millis(100));
    assert!(!window.state().kept);
    assert!(window.offers_to_keep());
    window.click("Menu");
    window.click("Keep Settings Next to the Program");
    window.until("the settings are kept next to the program", |app| {
        app.settings_file().is_some_and(|state| state.kept)
    });
    let notices = window.app().notices().to_vec();
    let notice = notices.iter().find(|notice| notice.about == About::Portable).unwrap();
    assert!(!notice.problem);
    assert!(
        notice.text.starts_with(&format!(
            "The settings are kept next to the program now, in {}. FastTagger reads them there when it starts",
            stick.file().display()
        )),
        "{}",
        notice.text
    );
    assert!(window.says("The settings are kept next to the program now"));
    assert!(!window.offers_to_keep());
    let engine = Engine::open(home.path()).unwrap();
    let (fields, settings) = portable::read(&engine, &stick.file()).unwrap();
    assert_eq!(fields.len(), default_fields().len());
    assert_eq!(settings, Settings::default());
    drop(window);

    // A file that cannot be used is said at the start, and Save does not write into it.
    let broken = "<properties><entry key=\"1.Metadata.Title\">";
    std::fs::write(stick.file(), broken).unwrap();
    let mut window = stick.start(home.path());
    let state = window.state();
    assert!(!state.kept && state.problem, "{state:?}");
    assert!(
        state.said.starts_with(&format!(
            "The settings file next to the program, {}, cannot be used: ",
            stick.file().display()
        )) && state
            .said
            .ends_with("FastTagger uses the settings of this computer, and writes nothing into that file."),
        "{}",
        state.said
    );
    assert!(window.says("cannot be used: "));
    window.settings_open();
    assert!(
        !window.says("next to the program."),
        "the page does not say that it saves there"
    );
    window.click("Keyword lists");
    window.tick("Include Parent Keywords");
    window.click("Save");
    window.until_saved();
    assert_eq!(std::fs::read_to_string(stick.file()).unwrap(), broken);
    // Nor does the menu replace it.
    window.click("Back to the photos");
    window.click("Menu");
    window.click("Keep Settings Next to the Program");
    window.until("the menu is answered", |app| {
        app.settings_file()
            .is_some_and(|state| state.said.starts_with("There is a settings file"))
    });
    assert!(window.state().problem && !window.state().kept);
    assert_eq!(std::fs::read_to_string(stick.file()).unwrap(), broken);
}
