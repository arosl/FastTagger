//! The import of FastPhotoTagger settings (SPEC.md §3.10, one way) through its page. The export has
//! the structure of FPT's, a Java properties file, with invented labels and values.

use super::*;
use fasttagger_core::engine::{CaptionPlace, SlideshowSettings};
use fasttagger_core::plan::FieldDefinition;

const BUSY: &str = "FastTagger is busy; try again in a moment";
const REVIEWED: &str = "This is what the import will change. Nothing has changed yet.";

/// An export, saved elsewhere than in FPT's folder, where the list is that it names. FPT's folder is where
/// FPT keeps it in a user's home.
struct Fpt {
    data: tempfile::TempDir,
    home: tempfile::TempDir,
    elsewhere: tempfile::TempDir,
    photos: tempfile::TempDir,
}

impl Fpt {
    fn new(look: &str) -> Fpt {
        let made = Fpt {
            data: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            elsewhere: tempfile::tempdir().unwrap(),
            photos: tagged_folder().0,
        };
        std::fs::create_dir(made.fpt()).unwrap();
        std::fs::write(made.list(), "Norway\n Telemark\n").unwrap();
        // A file of FPT's own, which is noted and not used.
        std::fs::write(made.fpt().join("exiftool.txt"), "-Title=x\n").unwrap();
        std::fs::write(made.export(), EXPORT).unwrap();
        let look = format!(r#"{{"brightness":"{look}"}}"#);
        std::fs::write(made.data.path().join("window.json"), look).unwrap();
        made
    }

    /// FastPhotoTagger's own folder (`import::fpt_folder`).
    fn fpt(&self) -> PathBuf {
        self.home.path().join(".fastphototagger")
    }

    fn list(&self) -> PathBuf {
        self.fpt().join("places.txt")
    }

    fn export(&self) -> PathBuf {
        self.elsewhere.path().join("export.xml")
    }

    fn report(&self) -> PathBuf {
        self.elsewhere.path().join("import-report.txt")
    }

    /// Where Export Settings writes.
    fn settings(&self) -> PathBuf {
        self.elsewhere.path().join("fasttagger-settings.xml")
    }

    /// The window at the page, with a folder open behind it.
    fn start(&self) -> Window {
        let (export, report, settings) = (self.export(), self.report(), self.settings());
        let pick_file: FilePicker = Box::new(move |request, done| {
            done(match request {
                FileRequest::SettingsExport => Some(export.clone()),
                FileRequest::SaveReport => Some(report.clone()),
                FileRequest::SaveSettings => Some(settings.clone()),
                _ => None,
            });
        });
        let mut window = start_config(AppConfig {
            worker: WorkerConfig {
                data_dir: self.data.path().to_path_buf(),
                fpt_folder: Some(self.fpt()),
                home_trash: None,
                settings_file: None,
            },
            pick_folder: no_folder(),
            pick_file,
            initial_folder: None,
            #[cfg(feature = "ui-test")]
            photo_root: None,
            watch: None,
        });
        window.open(self.photos.path());
        window.open_import();
        window
    }

    /// What is in use: the settings, the fields, and the report of an import.
    fn in_use(&self) -> (Settings, Vec<FieldDefinition>, Option<String>) {
        let engine = Engine::open(self.data.path()).unwrap();
        (
            engine.settings().clone(),
            engine.fields().to_vec(),
            engine.import_report().unwrap().map(|(report, _)| report.to_string()),
        )
    }
}

const EXPORT: &str = "<properties>\
     <entry key=\"1.Keypath\">places.txt</entry>\
     <entry key=\"1.KeypathN\">1places.txt</entry>\
     <entry key=\"2.Keypath\">gone.txt</entry>\
     <entry key=\"2.KeypathN\">1gone.txt</entry>\
     <entry key=\"1.Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1</entry>\
     <entry key=\"2.Metadata.Background\">Custom:Thing|none|1</entry>\
     <entry key=\"Abbreviation.gy\">Geyser;</entry>\
     <entry key=\"Abbreviation.two words\">x</entry>\
     <entry key=\"colour\">blue</entry>\
     </properties>";

const GEYSER: &str = "gy → Geyser;";
const ONLY_FIELDS: &str = "Use only these fields, in place of the fields that are set";
const ONLY_ABBREVIATIONS: &str = "Use only these abbreviations, in place of the ones that are set";

impl Window {
    fn open_import(&mut self) {
        self.click("Menu");
        self.click("Import Settings…");
        assert_eq!(self.app().page(), Page::Import);
    }

    /// Choose, review and confirm the export that the picker gives.
    fn import_all(&mut self) {
        self.click("Choose the settings export…");
        self.until_summary("The file holds");
        self.review();
        self.click("Confirm and apply");
        self.until_summary("The import was applied");
    }

    /// Export Settings in the menu, and the notice that it answers with.
    fn export_settings(&mut self) -> (String, bool) {
        self.click("Menu");
        self.click("Export Settings…");
        self.until("the settings are exported", |app| {
            app.notices().iter().any(|notice| notice.about == About::Export)
        });
        let notices = self.app().notices();
        let notice = notices.iter().find(|notice| notice.about == About::Export).unwrap();
        (notice.text.clone(), notice.problem)
    }

    fn summary(&self) -> &str {
        self.app().importing().summary()
    }

    fn until_summary(&mut self, start: &str) {
        let start = start.to_string();
        self.until("the page answers", move |app| {
            app.importing().summary().starts_with(&start)
        });
    }

    /// Tries what the full queue refused again, until there is room.
    fn click_again(&mut self, label: &str) {
        self.hold.release();
        let since = Instant::now();
        while self.summary().ends_with(BUSY) {
            assert!(since.elapsed() < WAIT, "{label} is refused still");
            self.turn_for(Duration::from_millis(20));
            self.click(label);
        }
    }

    fn choose_export(&mut self) {
        self.click("Choose the settings export…");
        self.until_summary("The file holds 9 settings.");
    }

    fn review(&mut self) {
        self.click("Show what will change");
        self.until_summary(REVIEWED);
    }

    /// The lines of what would change.
    fn changes(&self) -> Vec<String> {
        let changes = self.app().importing().changes();
        changes.map(|changes| changes.lines.clone()).unwrap_or_default()
    }

    fn can_tick(&self, label: &str) -> bool {
        let node = self.harness.get_by_role_and_label(Role::CheckBox, label);
        !node.accesskit_node().is_disabled()
    }

    /// Types another text into an entry box.
    fn retype(&mut self, label: &str, text: &str) {
        self.go_into(label);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.text(text);
        assert_eq!(self.box_holds(label), text);
    }
}

/// What the page does is the same in both looks; each is drawn with its own colours.
fn previewed_and_only_what_is_ticked_is_in_use_after_confirm(look: &str) {
    let fpt = Fpt::new(look);
    let mut window = fpt.start();
    assert!(
        !window.has(Role::Button, "Show what will change"),
        "nothing was chosen yet"
    );
    window.all_are_named("the import without an export");
    window.choose_export();
    window.all_are_named("the import with an export");
    assert_eq!(
        window.summary(),
        "The file holds 9 settings. 2 keyword list files are named in it; 1 of them is there. 2 fields. 2 \
         abbreviations. Nothing of it is in use until FastTagger has shown you what will change and you have \
         confirmed it."
    );
    assert!(window.says("Settings export: export.xml"));

    // What FPT used is ticked, where it can be used here; what cannot be used cannot be ticked.
    let list = fpt.list().to_string_lossy().into_owned();
    let gone = fpt.elsewhere.path().join("gone.txt");
    let gone = format!("{}   (not there)", gone.to_string_lossy());
    let problem = "two words → x   (cannot be used: it is not one word)";
    for (label, ticked, can) in [
        (list.as_str(), true, true),
        (gone.as_str(), false, false),
        ("Use the field Words", true, true),
        ("Use the field Background", false, true),
        (ONLY_FIELDS, true, true),
        (GEYSER, true, true),
        (problem, false, false),
        (ONLY_ABBREVIATIONS, false, true),
    ] {
        assert_eq!((window.ticked(label), window.can_tick(label)), (ticked, can), "{label}");
    }
    assert_eq!(window.box_holds("Label of the field Words"), "Words");
    for text in [
        "IPTC:Keywords, XMP-dc:Subject; size large; in FPT's database",
        "Custom:Thing; size none; in FPT's database",
        "The field Background is read-only: ",
        "properties/colour = blue",
        "names the file gone.txt, which is not there",
        "exiftool.txt is a file of FastPhotoTagger's own. It is not used.",
    ] {
        assert!(window.says(text), "{text}");
    }
    // What cannot be ticked stays so when it is clicked.
    window.tick(problem);
    assert!(!window.ticked(problem));
    let before = fpt.in_use();
    assert!(before.0.keyword_files.is_empty() && before.0.abbreviations.is_empty() && before.2.is_none());

    // Where the fields are added to the ones that are set, a label that a field already has is refused
    // when the changes are asked for, and nothing at all is applied.
    window.tick(ONLY_FIELDS);
    window.retype("Label of the field Words", "Keywords");
    window.click("Show what will change");
    window.until_summary("Nothing was imported");
    assert_eq!(
        window.summary(),
        "Nothing was imported: Two fields have the label Keywords."
    );
    assert_eq!(fpt.in_use(), before);
    assert!(window.changes().is_empty());
    // Correcting the label takes the refusal away: the page says again what the export holds.
    window.tick(ONLY_FIELDS);
    window.retype("Label of the field Words", "All keywords");
    assert!(window.summary().starts_with("The file holds 9 settings."));

    // Nothing is in use when the abbreviation is taken out of the choice, and when it is put back.
    for count in [0, 1] {
        window.tick(GEYSER);
        window.review();
        let shown = window.changes();
        assert_eq!(shown.iter().filter(|line| line.contains("gy → ")).count(), count);
        window.click("Cancel the import");
        assert!(window.changes().is_empty());
        assert!(window.summary().starts_with("The file holds 9 settings."));
    }

    // "Show what will change" changes nothing; the lines say what goes and what is new.
    window.review();
    window.all_are_named("what the import will change");
    let changes = window.changes();
    assert_eq!(
        changes[0],
        format!(
            "The fields that are set ({}) are replaced by the fields of the export (1).",
            before.1.len()
        )
    );
    for default in &before.1 {
        let line = format!("  goes: {}: {}", default.label, default.tags.join(", "));
        assert!(changes.iter().any(|change| change.starts_with(&line)), "{line}");
    }
    for line in [
        "  new: All keywords: IPTC:Keywords, XMP-dc:Subject; a large entry box".to_string(),
        format!("  new: {GEYSER}"),
        format!("  new: {list}"),
    ] {
        assert!(changes.contains(&line), "{line} is not in {changes:?}");
        assert!(window.says(line.trim()), "{line} is on screen");
    }
    assert!(changes.iter().any(|line| line.contains("wait for your review")));
    // FPT's settings are next to FastTagger's, the ones that are not used too.
    let compared = window.app().importing().changes().unwrap().compared.clone();
    let rows: Vec<(&str, &str)> = compared
        .iter()
        .map(|row| (row.what.as_str(), row.now.as_str()))
        .collect();
    assert_eq!(rows.len(), 6);
    for row in [
        (
            "Field Words",
            "All keywords: IPTC:Keywords, XMP-dc:Subject; a large entry box",
        ),
        ("Field Background", "not used"),
        ("Abbreviation gy", "Geyser;"),
    ] {
        assert!(rows.contains(&row), "{row:?}");
        assert!(window.says(row.0), "{} is on screen", row.0);
    }
    assert!(window.says("of FastPhotoTagger, or of FastTagger"));
    assert_eq!(fpt.in_use(), before, "nothing is in use while the changes are shown");

    // Confirmed, the changes that were shown are applied, once.
    window.click("Confirm and apply");
    window.until_summary("The import was applied");
    assert_eq!(
        window.summary(),
        "The import was applied. In use because of it: 1 keyword list file, 1 field, 1 abbreviation."
    );
    assert!(!window.has(Role::Button, "Show what will change"));
    assert!(!window.has(Role::Button, "Confirm and apply"));
    window.all_are_named("the import report");
    {
        // The report is one text, under its title, which is its name too.
        let named = window.harness.root().children_recursive();
        let texts: Vec<String> = named
            .filter(|node| node.accesskit_node().label().as_deref() == Some("Import report"))
            .filter_map(|node| node.accesskit_node().value())
            .collect();
        let report = texts.iter().find(|text| text.starts_with("FastTagger import report "));
        let whole = report.is_some_and(|report| report.contains("properties/colour = blue"));
        assert!(whole, "{texts:?}");
    }
    assert_eq!(
        window.app().importing().report().unwrap().compared,
        compared,
        "the comparison that was shown is the comparison of the report"
    );
    let (settings, fields, report) = fpt.in_use();
    assert_eq!(settings.abbreviations, [("gy".to_string(), "Geyser;".to_string())]);
    assert!(settings.use_abbreviations);
    assert_eq!(
        settings.keyword_files,
        [KeywordFileSetting {
            path: list,
            active: true
        }]
    );
    assert!(report.unwrap().contains("properties/colour"));
    // The imported field replaced the ones that were there.
    assert_eq!(fields.len(), 1, "{fields:?}");
    let field = &fields[0];
    assert_eq!(field.label, "All keywords");
    assert!(field.provenance.starts_with("import:"), "{}", field.provenance);
    assert_eq!(field.tags, ["IPTC:Keywords", "XMP-dc:Subject"]);
    // FPT's size and database flag are kept with the field.
    assert_eq!(
        (field.legacy_size.as_deref(), field.legacy_db, field.multiline),
        (Some("large"), Some(true), true)
    );
    let read_only = std::fs::read_to_string(fpt.export()).unwrap();
    assert_eq!(read_only, EXPORT, "the export is only read");

    // The report is saved where the dialog says.
    window.click("Save the import report…");
    window.until_summary("The import report was saved as ");
    let report = std::fs::read_to_string(fpt.report()).unwrap();
    for text in [
        "properties/colour = blue",
        "FastPhotoTagger: IPTC:Keywords, XMP-dc:Subject; size large; in FPT's database",
        "FastTagger: All keywords: IPTC:Keywords, XMP-dc:Subject; a large entry box",
    ] {
        assert!(report.contains(text), "{text}: {report}");
    }

    // Back at the photos, the panel chooses for the imported field from the imported list.
    window.click("Back to the photos");
    let since = Instant::now();
    while !(window.has(Role::CheckBox, "Norway") && window.says("All keywords")) {
        assert!(since.elapsed() < WAIT, "the imported field and list are offered");
        window.turn_for(Duration::from_millis(10));
    }
    assert_eq!(window.app().held(), ["river"]);
    // The page begins anew.
    window.open_import();
    assert_eq!(window.summary(), "");
}

/// The application. `FASTTAGGER_BIN` names it where it is not at the place it was built (tools/wintest.sh).
fn program() -> std::path::PathBuf {
    std::env::var_os("FASTTAGGER_BIN").map_or_else(|| env!("CARGO_BIN_EXE_fasttagger").into(), std::path::PathBuf::from)
}

/// An agent imports the same export (SPEC.md §16, `import_apply` as a command) through the
/// window's function: the fields, the settings and the report in use afterwards are those that the window's
/// Confirm and apply put in use, but for the import's own ID and time.
#[test]
fn an_agents_import_of_an_export_equals_the_windows() {
    let fpt = Fpt::new("light");
    let mut window = fpt.start();
    window.import_all();
    drop(window);
    let agents = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(program())
        .args(["import", "apply", "--export"])
        .arg(fpt.export())
        .arg("--data-dir")
        .arg(agents.path())
        // FastPhotoTagger's own folder is looked for in the user's, as the window was told to.
        .env("HOME", fpt.home.path())
        .env("USERPROFILE", fpt.home.path())
        .output()
        .expect("the application runs");
    let answer = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{answer}");
    let answer: serde_json::Value = serde_json::from_str(&answer).expect("JSON");
    let in_use = |data: &Path| -> (String, serde_json::Value) {
        let engine = Engine::open(data).unwrap();
        let (report, provenance) = engine.import_report().unwrap().expect("the report is kept");
        let id = report["id"].as_str().expect("the import's ID").to_string();
        let mut timeless = report.clone();
        timeless["at_ms"] = 0.into();
        let all = serde_json::json!({
            "fields": engine.fields(), "settings": engine.settings(), "report": timeless, "from": provenance,
        });
        (all.to_string().replace(&id, "ID"), report)
    };
    let (agents, report) = in_use(agents.path());
    assert_eq!(answer, report, "the agent is answered with the report");
    let (windows, _) = in_use(fpt.data.path());
    assert!(
        windows.contains(&fpt.list().to_string_lossy().replace('\\', "\\\\")),
        "{windows}"
    );
    assert_eq!(agents, windows);
}

#[test]
fn an_export_is_previewed_and_only_what_is_ticked_is_in_use_after_confirm_in_the_light_look() {
    previewed_and_only_what_is_ticked_is_in_use_after_confirm("light");
}

#[test]
fn an_export_is_previewed_and_only_what_is_ticked_is_in_use_after_confirm_in_the_dark_look() {
    previewed_and_only_what_is_ticked_is_in_use_after_confirm("dark");
}

#[test]
fn the_import_works_from_the_keyboard_and_esc_changes_nothing() {
    let fpt = Fpt::new("system");
    let mut window = fpt.start();
    window.choose_export();
    let before = fpt.in_use();
    // Every box and button is reached with Tab.
    let mut reached = Vec::new();
    for _ in 0..40 {
        window.key(Key::Tab);
        let focused = window
            .harness
            .root()
            .children_recursive()
            .find(|node| node.is_focused());
        let label = focused.and_then(|node| node.accesskit_node().label());
        reached.extend(label.filter(|label| !reached.contains(label)));
    }
    for label in [
        "Choose the settings export…",
        "Use the field Words",
        "Label of the field Words",
        ONLY_FIELDS,
        GEYSER,
        ONLY_ABBREVIATIONS,
        "Show what will change",
    ] {
        assert!(reached.iter().any(|one| one == label), "{label} is not in {reached:?}");
    }
    let focus = |window: &mut Window, label: &str| {
        for _ in 0..40 {
            let focused = window
                .harness
                .root()
                .children_recursive()
                .find(|node| node.is_focused());
            if focused.and_then(|node| node.accesskit_node().label()).as_deref() == Some(label) {
                return;
            }
            window.key(Key::Tab);
        }
        panic!("{label} does not take the keyboard");
    };
    // Space ticks; Enter shows what will change.
    focus(&mut window, GEYSER);
    window.key(Key::Space);
    assert!(!window.ticked(GEYSER));
    focus(&mut window, "Show what will change");
    window.key(Key::Enter);
    window.until_summary(REVIEWED);
    assert!(!window.changes().iter().any(|line| line.contains(GEYSER)));
    // Esc goes back to the choice, and from there to the photos. What was ticked is there again.
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Import);
    assert!(window.changes().is_empty());
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);
    window.open_import();
    assert!(!window.ticked(GEYSER) && window.ticked("Use the field Words"));
    assert_eq!(fpt.in_use(), before);
}

#[test]
fn a_file_that_is_no_export_says_why_and_a_full_queue_is_said_too() {
    let fpt = Fpt::new("system");
    std::fs::write(fpt.export(), "<properties><entry").unwrap();
    let mut window = fpt.start();
    window.click("Choose the settings export…");
    window.until_summary("This file cannot be read as a settings export: ");
    assert!(!window.has(Role::Button, "Show what will change"));
    // Corrected, it can be chosen again. Each command that the full queue refuses says so, and can be
    // tried again.
    std::fs::write(fpt.export(), EXPORT).unwrap();
    window.fill_queue();
    window.click("Choose the settings export…");
    assert_eq!(window.summary(), BUSY);
    window.click_again("Choose the settings export…");
    window.until_summary("The file holds 9 settings.");
    window.fill_queue();
    window.click("Show what will change");
    assert_eq!(window.summary(), BUSY);
    window.click_again("Show what will change");
    window.until_summary(REVIEWED);
    let before = fpt.in_use();
    window.fill_queue();
    window.click("Confirm and apply");
    assert_eq!(window.summary(), BUSY);
    assert!(!window.changes().is_empty(), "they are shown still");
    assert_eq!(fpt.in_use(), before);
    window.click_again("Confirm and apply");
    window.until_summary("The import was applied");
    window.fill_queue();
    window.click("Save the import report…");
    assert_eq!(window.summary(), format!("The import report was not saved: {BUSY}"));
    assert!(!fpt.report().exists());
    window.click_again("Save the import report…");
    window.until_summary("The import report was saved as ");
    assert!(fpt.report().exists());
}

#[test]
fn nothing_can_be_ticked_while_the_worker_answers_and_confirm_applies_once() {
    let fpt = Fpt::new("system");
    let mut window = fpt.start();
    window.choose_export();
    // The worker is held at its next event, and what would change is asked for behind that.
    window.hold.arm();
    window.harness.state_mut().check_pending();
    assert!(window.hold.reached());
    window.click("Show what will change");
    assert_eq!(window.summary(), "Finding what will change…");
    assert!(!window.can_tick(GEYSER) && !window.enabled("Show what will change"));
    window.tick(GEYSER);
    assert!(window.ticked(GEYSER));
    window.hold.release();
    window.until_summary(REVIEWED);
    // The same for what is applied: a second click, Cancel and Esc come too late.
    window.hold.arm();
    window.harness.state_mut().check_pending();
    assert!(window.hold.reached());
    window.click("Confirm and apply");
    assert!(!window.enabled("Confirm and apply") && !window.enabled("Cancel the import"));
    window.key(Key::Escape);
    assert!(!window.changes().is_empty());
    window.hold.release();
    window.until_summary("The import was applied");
    assert_eq!(fpt.in_use().0.abbreviations.len(), 1);
}

#[test]
fn what_would_change_is_not_applied_when_the_settings_changed_meanwhile() {
    let fpt = Fpt::new("system");
    let mut window = fpt.start();
    window.choose_export();
    window.review();
    // Another FastTagger saves an abbreviation.
    let mut engine = Engine::open(fpt.data.path()).unwrap();
    let settings = Settings {
        abbreviations: vec![("ob".to_string(), "Old bridge;".to_string())],
        ..engine.settings().clone()
    };
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
    drop(engine);
    window.until_summary("The fields or settings in use were changed in the meantime.");
    assert!(!window.has(Role::Button, "Confirm and apply"));
    // Looked at again and confirmed, the abbreviation is added to the other one.
    window.review();
    window.click("Confirm and apply");
    window.until_summary("The import was applied");
    let abbreviations = fpt.in_use().0.abbreviations;
    let short: Vec<&str> = abbreviations.iter().map(|(short, _)| short.as_str()).collect();
    assert_eq!(short, ["ob", "gy"]);
}

/// FPT's autokeywords.txt is an import source (SPEC.md §1.6): its keywords are
/// suggested here when the box is ticked, and the file itself is only read.
#[test]
fn the_keywords_that_fpt_suggested_are_suggested_here_when_their_box_is_ticked() {
    let fpt = Fpt::new("light");
    let autokeywords = fpt.fpt().join("autokeywords.txt");
    std::fs::write(&autokeywords, "Geysir\ngeothermal\n").unwrap();
    let mut window = fpt.start();
    window.until("the folder's keywords are suggested", |app| {
        app.suggested()
            .is_some_and(|known| known.contains(&"river".to_string()))
    });
    window.choose_export();
    let label = format!(
        "Suggest the keywords that FastPhotoTagger suggested (2, in {})",
        autokeywords.to_string_lossy()
    );
    assert!(
        window.ticked(&label) && window.can_tick(&label),
        "ticked as FPT used them"
    );
    assert!(
        !window.says("autokeywords.txt is a file of FastPhotoTagger's own"),
        "it is not among the files that are not used"
    );
    window.all_are_named("the import with suggested keywords");
    window.review();
    let added = "Keywords that are suggested while you type: 2 of FastPhotoTagger's are added.";
    assert!(
        window.changes().iter().any(|line| line == added),
        "{:?}",
        window.changes()
    );
    assert_eq!(window.app().suggested().unwrap(), ["river"], "nothing is added yet");
    window.click("Confirm and apply");
    window.until_summary("The import was applied");
    assert!(
        window.summary().ends_with(", 2 suggested keywords."),
        "{}",
        window.summary()
    );
    let report = window.app().importing().report().unwrap().text();
    let line = format!("Suggested keywords: 2, of {}", autokeywords.to_string_lossy());
    assert!(report.contains(&line), "{report}");
    assert!(fpt.in_use().2.is_some(), "the report is kept");
    window.until("they are suggested", |app| {
        app.suggested()
            .is_some_and(|known| known == ["geothermal", "Geysir", "river"])
    });
    assert_eq!(std::fs::read_to_string(&autokeywords).unwrap(), "Geysir\ngeothermal\n");
}

/// When another FastTagger on the same store (an agent's import_apply, a second window) imports an
/// export with FPT's suggested keywords, the open window suggests them without a user action.
#[test]
fn the_keywords_that_another_fasttaggers_import_added_are_suggested_in_the_open_window() {
    let fpt = Fpt::new("light");
    let autokeywords = fpt.fpt().join("autokeywords.txt");
    std::fs::write(&autokeywords, "Geysir\ngeothermal\n").unwrap();
    let mut window = start(fpt.data.path());
    window.open(fpt.photos.path());
    window.until("the folder's keywords are suggested", |app| {
        app.suggested().is_some_and(|known| known == ["river"])
    });

    let mut other = Engine::open(fpt.data.path()).unwrap();
    let preview = fasttagger_core::import::preview(&fpt.export(), Some(&fpt.fpt())).unwrap();
    let choice = preview.suggested();
    assert!(choice.suggestions, "the suggested keywords are imported");
    let report = fasttagger_core::import::apply(&mut other, &preview, &choice).unwrap();
    assert_eq!(report.suggestions, 2);
    drop(other);
    window.until("they are suggested", |app| {
        app.suggested()
            .is_some_and(|known| known == ["geothermal", "Geysir", "river"])
    });
    assert_eq!(window.app().page(), Page::Browse, "the user did nothing");
}

/// Export Settings, in the format of FPT's export (SPEC.md §3.2): one FastTagger exports its setup, and a
/// colleague's FastTagger imports the file through the page of the import, with its preview.
#[test]
fn settings_exported_in_the_menu_are_imported_by_another_fasttagger() {
    let fpt = Fpt::new("light");
    let mut window = fpt.start();
    window.import_all();
    let (shared, _, _) = fpt.in_use();
    // What the Settings page has and did not save is not in the file, and the notice says so.
    window.click("Back to the photos");
    window.click("Menu");
    window.click("Settings…");
    window.until("the settings are read", |app| {
        app.page() == Page::Settings && app.settings().draft().is_some()
    });
    window.click("Abbreviations");
    window.tick("Use Abbreviations");
    assert!(window.app().settings().is_changed());
    let (text, problem) = window.export_settings();
    let file = fpt.settings().display().to_string();
    assert_eq!(
        text,
        format!(
            "The settings were exported to {file}, in FastPhotoTagger's format. Another FastTagger can import them \
             with Import Settings. What is changed on the Settings page and not saved is not in the file."
        )
    );
    assert!(!problem);
    assert!(window.says("The settings were exported to "), "the notice is on screen");
    let written = std::fs::read_to_string(fpt.settings()).unwrap();
    assert!(
        written.contains("Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1<"),
        "{written}"
    );
    assert!(
        written.contains("<entry key=\"Abbreviation.gy\">Geyser;</entry>"),
        "{written}"
    );

    // Another FastTagger, in its dark look, with fields of its own.
    let colleague = Fpt::new("dark");
    std::fs::copy(fpt.settings(), colleague.export()).unwrap();
    let mut other = colleague.start();
    other.click("Choose the settings export…");
    other.until_summary("The file holds");
    assert!(
        other.summary().starts_with(
            "The file holds 14 settings. One of them names a keyword list file, which is there. 1 field. 1 abbreviation. \
             9 slideshow settings."
        ),
        "{}",
        other.summary()
    );
    other.all_are_named("the import of FastTagger's own export");
    other.review();
    other.click("Confirm and apply");
    other.until_summary("The import was applied");
    let (settings, fields, report) = colleague.in_use();
    assert_eq!(settings.keyword_files, shared.keyword_files);
    assert_eq!(settings.abbreviations, shared.abbreviations);
    assert!(settings.use_abbreviations);
    let shape = |fields: &[fasttagger_core::plan::FieldDefinition]| -> Vec<(String, Vec<String>, bool)> {
        fields
            .iter()
            .map(|field| (field.label.clone(), field.tags.clone(), field.multiline))
            .collect()
    };
    assert_eq!(shape(&fields), shape(&fpt.in_use().1));
    assert!(
        report.unwrap().contains("FastTagger Settings"),
        "the comment is kept in the report"
    );
}

/// FPT's Slideshow group as FPT 4.3's panel writes it (SPEC.md §3.10), with invented values:
/// the first ticked tag in `metadata`, the others in `metaother`.
const SLIDESHOW: &str = "<properties>\
     <comment>FastPhotoTagger Settings</comment>\
     <entry key=\"Slideshow.metaother\">XMP:Description,Custom:Nothing</entry>\
     <entry key=\"Slideshow.metadata\">XMP:Title</entry>\
     <entry key=\"Slideshow.auto\">true</entry>\
     <entry key=\"Slideshow.controls\">false</entry>\
     <entry key=\"Slideshow.fontsize\">24</entry>\
     <entry key=\"Slideshow.overlaid\">true</entry>\
     <entry key=\"Slideshow.size\">70</entry>\
     <entry key=\"Slideshow.location\">above</entry>\
     <entry key=\"Slideshow.time\">7</entry>\
     </properties>";

#[test]
fn an_exported_slideshow_is_previewed_and_on_the_settings_page_after_confirm() {
    let fpt = Fpt::new("system");
    std::fs::write(fpt.export(), SLIDESHOW).unwrap();
    let mut window = fpt.start();
    window.click("Choose the settings export…");
    window.until_summary("The file holds 10 settings.");
    assert!(
        window.summary().contains(" 9 slideshow settings. "),
        "{}",
        window.summary()
    );
    window.all_are_named("the import of a slideshow");
    let usable = "Use FastPhotoTagger's slideshow settings, in place of the ones that are set";
    assert!(window.ticked(usable) && window.can_tick(usable));
    for text in [
        "Metadata Tag for caption: XMP:Title, XMP:Description, Custom:Nothing",
        "Caption size as % of window: 70",
        "Caption location: above",
        "Overlay caption: true",
        "Caption font size: 24",
        "Slide view time (seconds): 7",
        "Auto start slideshow: true",
        "Show slideshow controls: false",
    ] {
        assert!(window.says(text), "{text}");
    }
    assert!(
        !window.says("Slideshow.size"),
        "the settings of the slideshow are not only kept"
    );

    // What will change, and FPT's settings next to FastTagger's.
    window.review();
    let changes = window.changes();
    for line in [
        "Slideshow:",
        "  Metadata Tag for caption: Caption → Title, Caption",
        "  Caption size as % of window: 30 % → 70 %",
        "  Caption location: below → above",
        "  Overlay caption: beside the photo → over the photo",
        "  Caption font size: 14 points → 24 points",
        "  Slide view time (seconds): 4 seconds → 7 seconds",
        "  Auto start slideshow: waits on the first photo → plays from the start",
        "  Show slideshow controls: buttons at the bottom → no buttons",
    ] {
        assert!(
            changes.iter().any(|change| change == line),
            "{line} is not in {changes:?}"
        );
        assert!(window.says(line.trim()), "{line} is on screen");
    }
    assert!(window.says("No field has the tag Custom:Nothing"));
    assert_eq!(fpt.in_use().0.slideshow, SlideshowSettings::default());

    window.click("Confirm and apply");
    window.until_summary("The import was applied");
    assert_eq!(
        window.summary(),
        "The import was applied. In use because of it: no keyword list file, no field, no abbreviation, 8 slideshow \
         settings."
    );
    let saved = SlideshowSettings {
        caption_fields: vec!["title".to_string(), "caption".to_string()],
        caption_share: 70,
        caption_place: CaptionPlace::Above,
        overlay: true,
        font_size: 24,
        seconds: 7,
        auto_start: true,
        controls: false,
    };
    assert_eq!(fpt.in_use().0.slideshow, saved);

    // Settings > Slideshow has them.
    window.click("Back to the photos");
    window.click("Menu");
    window.click("Settings…");
    window.until("the settings are read", |app| {
        app.page() == Page::Settings && app.settings().draft().is_some()
    });
    window.click("Slideshow");
    for (label, on) in [
        ("Caption from Title", true),
        ("Caption from Caption", true),
        ("Caption from Keywords", false),
        ("Over the photo, on a dark band", true),
        ("Plays from the start (else it waits on the first photo)", true),
        ("Buttons at the bottom of the slideshow", false),
    ] {
        assert_eq!(window.ticked(label), on, "{label}");
    }
    let chosen = |window: &Window, place: &str| {
        let node = window.harness.get_by_role_and_label(Role::RadioButton, place);
        let node = node.accesskit_node();
        node.toggled() == Some(eframe::egui::accesskit::Toggled::True) || node.is_selected() == Some(true)
    };
    let places: Vec<bool> = ["Below", "Above", "Left", "Right"]
        .iter()
        .map(|place| chosen(&window, place))
        .collect();
    assert_eq!(places, [false, true, false, false]);
    for (label, value) in [
        ("Size of the caption, in % of the screen", 70.0),
        ("Size of the letters, in points", 24.0),
        ("Seconds for each photo", 7.0),
    ] {
        let node = window.harness.get_by_role_and_label(Role::SpinButton, label);
        assert_eq!(node.accesskit_node().numeric_value(), Some(value), "{label}");
    }
}
