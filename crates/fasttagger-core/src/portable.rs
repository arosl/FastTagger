//! Portable use (FPT's portable install, SPEC.md §15): the settings travel with the program, as a
//! settings file next to it. The file has the form of Export Settings (the form of FPT's own export,
//! which FPT 4.3 imports), with FastTagger's own settings that FPT's form has no key for, and the
//! import's reader reads it ([`import::preview`]). It is read when FastTagger starts and written on
//! every save of the fields and settings ([`crate::engine::Engine::keep_settings_in`]).
//!
//! The store, the pending changes, the journal and the retained originals stay in the computer's
//! local data folder, with its permissions (SPEC.md §14.1, §15): nothing about a write of a photo
//! depends on this file or on the stick that holds it.
//!
//! A keyword list file or a search folder on the volume of the program is kept relative to the
//! program's folder, with `/` between the parts of its path, so that a stick that has another drive
//! letter, or that is mounted elsewhere, still finds it.

use crate::engine::{Engine, KeywordFileSetting, Settings};
use crate::import::{self, ImportChoice};
use crate::model::{Error, Result};
use crate::plan::{FieldDefinition, new_field_id};
use std::collections::HashMap;
use std::path::{Component, MAIN_SEPARATOR_STR, Path, PathBuf};

/// The name of the settings file next to the program.
pub const FILE: &str = "fasttagger_settings.xml";

/// The comment of the file, which says what it is.
const COMMENT: &str = "FastTagger Settings (portable)";

/// The keys of FastTagger's own settings start with this.
const OWN: &str = "FastTagger.";

/// The key of "Keep a copy of each original after a write" (SPEC.md §8.8). Earlier versions wrote the
/// setting as `keepOriginals`, with its old default, on, whether the user chose it or not. That key is
/// not read: such a file leaves the setting as this computer has it, off by default.
const KEEP_ORIGINALS: &str = "keepOriginalCopies";

/// The origin of a field that came from the file, and that this computer did not have.
pub const PROVENANCE: &str = "portable";

/// Where the settings file of a portable FastTagger is: next to the program `program` (the path of
/// the running executable). On macOS, next to the `.app` that holds it, as nothing may be written into
/// a signed application.
pub fn file_beside(program: &Path) -> Option<PathBuf> {
    let mut folder = program.parent()?;
    if folder.ends_with("Contents/MacOS")
        && let Some(app) = folder.parent().and_then(Path::parent)
        && app
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
    {
        folder = app.parent()?;
    }
    Some(folder.join(FILE))
}

/// The text of the settings file for these fields and settings, kept next to the program in `folder`.
pub fn text(fields: &[FieldDefinition], settings: &Settings, folder: &Path) -> Result<String> {
    let on_the_stick = Settings {
        keyword_files: settings
            .keyword_files
            .iter()
            .map(|file| KeywordFileSetting {
                path: carried(folder, &file.path),
                active: file.active,
            })
            .collect(),
        ..settings.clone()
    };
    let mut entries = import::export_entries(fields, &on_the_stick)?;
    let word = |on: bool| if on { "true" } else { "false" }.to_string();
    let chooser = settings.chooser;
    for (name, on) in [
        ("useAbbreviations", settings.use_abbreviations),
        ("useSuggestions", settings.use_suggestions),
        (KEEP_ORIGINALS, settings.keep_originals),
        ("chooser.parents", chooser.parents),
        ("chooser.categories", chooser.categories),
        ("chooser.synonyms", chooser.synonyms),
    ] {
        entries.push((format!("{OWN}{name}"), word(on)));
    }
    for (number, repository) in (1..).zip(&settings.repositories) {
        entries.push((format!("{OWN}searchFolder.{number}"), carried(folder, repository)));
    }
    import::properties_text(COMMENT, &entries)
}

/// Writes the settings file `file` for these fields and settings. A file that is there is replaced
/// only by a complete one.
pub fn write(file: &Path, fields: &[FieldDefinition], settings: &Settings) -> Result<()> {
    let folder = file.parent().unwrap_or(Path::new(""));
    import::write_whole(file, &text(fields, settings, folder)?).map_err(|e| {
        Error::new(
            e.kind,
            format!(
                "The settings file next to the program, {}, could not be written: {}",
                file.display(),
                e.message
            ),
        )
        .at(file)
    })
}

/// The fields and settings that the settings file `file` holds, as the import's reader reads it. A field
/// that this computer has already, with the same label and tags, keeps its ID and its origin; a keyword
/// list file that is not there stays in the list, as the settings page keeps one. What the file does
/// not say stays as `engine` has it. Nothing is saved.
pub fn read(engine: &Engine, file: &Path) -> Result<(Vec<FieldDefinition>, Settings)> {
    let unusable = |why: String| {
        Error::invalid(format!(
            "The settings file next to the program, {}, cannot be used: {why}",
            file.display()
        ))
        .at(file)
    };
    let preview = import::preview(file, None).map_err(|e| unusable(e.message))?;
    if preview.fields.is_empty() {
        return Err(unusable("it holds no field".to_string()));
    }
    let folder = file.parent().unwrap_or(Path::new(""));
    let choice = ImportChoice {
        // FastTagger shows every field it has, and so every field of its file.
        fields: preview
            .fields
            .iter()
            .map(|field| (field.key.clone(), field.label.clone()))
            .collect(),
        replace_fields: true,
        abbreviations: preview
            .abbreviations
            .iter()
            .filter(|abbreviation| abbreviation.problem.is_empty())
            .map(|abbreviation| abbreviation.key.clone())
            .collect(),
        replace_abbreviations: true,
        slideshow: preview.slideshow_usable(),
        ..ImportChoice::default()
    };
    let (planned, mut settings) =
        import::planned_configuration(engine, &preview, &choice, PROVENANCE).map_err(|e| unusable(e.message))?;
    let fields = keep_ids(engine.fields(), planned, &mut settings, choice.slideshow);
    if choice.abbreviations.is_empty() {
        settings.abbreviations.clear();
    }
    settings.keyword_files = preview
        .keyword_files
        .iter()
        .map(|list| KeywordFileSetting {
            path: found_at(folder, &list.written, &list.path),
            active: list.active == Some(true),
        })
        .collect();

    // FastTagger's own settings, the last of each.
    let own: HashMap<&str, &str> = preview
        .entries
        .iter()
        .filter_map(|entry| {
            let name = entry.key.strip_prefix("properties/")?.strip_prefix(OWN)?;
            Some((name, entry.value.trim()))
        })
        .collect();
    let flag = |name: &str, now: &mut bool| {
        if let Some(value) = own.get(name) {
            *now = value.eq_ignore_ascii_case("true");
        }
    };
    flag("useAbbreviations", &mut settings.use_abbreviations);
    flag("useSuggestions", &mut settings.use_suggestions);
    flag(KEEP_ORIGINALS, &mut settings.keep_originals);
    flag("chooser.parents", &mut settings.chooser.parents);
    flag("chooser.categories", &mut settings.chooser.categories);
    flag("chooser.synonyms", &mut settings.chooser.synonyms);
    // A file with FastTagger's own settings names all of its search folders, also none.
    if !own.is_empty() {
        let mut folders: Vec<(u64, String)> = own
            .iter()
            .filter_map(|(name, value)| {
                let number = name.strip_prefix("searchFolder.")?.parse().ok()?;
                (!value.is_empty()).then(|| (number, found_at(folder, value, value)))
            })
            .collect();
        folders.sort();
        settings.repositories = folders.into_iter().map(|(_, path)| path).collect();
    }
    crate::engine::check_configuration(&fields, &settings).map_err(|e| unusable(e.message))?;
    Ok((fields, settings))
}

/// The fields of the file with the IDs that they have on this computer, where it has them: what was
/// staged, and every setting that names a field, keeps to its field. The others get new IDs, and the
/// fields and the slideshow (when it came from the file) name the fields by them.
fn keep_ids(
    current: &[FieldDefinition],
    planned: Vec<FieldDefinition>,
    settings: &mut Settings,
    slideshow: bool,
) -> Vec<FieldDefinition> {
    let same = |a: &FieldDefinition, b: &FieldDefinition| {
        a.label.trim().to_lowercase() == b.label.trim().to_lowercase() && a.tags == b.tags
    };
    // Labels are unique on both sides, so a field of this computer is the field of one of the file at most.
    let known: Vec<Option<&FieldDefinition>> = planned
        .iter()
        .map(|field| current.iter().find(|old| same(old, field)))
        .collect();
    let mut taken: Vec<String> = known.iter().flatten().map(|old| old.id.clone()).collect();
    let mut renamed: HashMap<String, String> = HashMap::new();
    let mut fields = Vec::with_capacity(planned.len());
    for (field, old) in planned.into_iter().zip(known) {
        let id = match old {
            Some(old) => old.id.clone(),
            None => {
                let ids: Vec<&str> = taken.iter().map(String::as_str).collect();
                let id = new_field_id(&field.label, &ids);
                taken.push(id.clone());
                id
            }
        };
        renamed.insert(field.id.clone(), id.clone());
        let provenance = old.map_or_else(|| PROVENANCE.to_string(), |old| old.provenance.clone());
        fields.push(FieldDefinition {
            id,
            provenance,
            ..field
        });
    }
    let follow = |id: &mut String| {
        if let Some(new) = renamed.get(id.as_str()) {
            new.clone_into(id);
        }
    };
    for field in &mut fields {
        if let Some(flat) = &mut field.flat_field {
            follow(flat);
        }
    }
    if slideshow {
        settings.slideshow.caption_fields.iter_mut().for_each(follow);
    }
    fields
}

/// The path that the file names as `written`, which the import's reader found at `path`: one that is
/// relative is the path from the program's folder, in the form of this system.
fn found_at(folder: &Path, written: &str, path: &str) -> String {
    if import::is_rooted(written) {
        return path.to_string();
    }
    let own = written.replace('/', MAIN_SEPARATOR_STR);
    normal(&folder.join(own)).to_string_lossy().into_owned()
}

/// What the file keeps of `path`: the path from the program's folder where both are on one volume,
/// else `path` as it is.
fn carried(folder: &Path, path: &str) -> String {
    relative(folder, Path::new(path)).unwrap_or_else(|| path.to_string())
}

/// `path` from `folder`, with `/` between its parts, where both are full paths on one volume.
fn relative(folder: &Path, path: &Path) -> Option<String> {
    if !folder.is_absolute() || !path.is_absolute() || !same_volume(folder, path) {
        return None;
    }
    let (from, to) = (normal(folder), normal(path));
    let (from, to): (Vec<Component>, Vec<Component>) = (from.components().collect(), to.components().collect());
    let common = from.iter().zip(&to).take_while(|(a, b)| same_part(a, b)).count();
    // On Windows a path on another drive has nothing in common with the folder.
    if common == 0 {
        return None;
    }
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    for part in &to[common..] {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Whether two parts of paths are one: on Windows, whatever the case of their letters.
fn same_part(a: &Component, b: &Component) -> bool {
    if cfg!(windows) {
        a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// Whether two full paths are on one volume. On Windows the drive or share at their start says it.
#[cfg(unix)]
fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // A file that is not there is on the volume of the nearest folder that is.
    let device = |path: &Path| {
        path.ancestors()
            .find_map(|place| std::fs::metadata(place).ok())
            .map(|found| found.dev())
    };
    matches!((device(a), device(b)), (Some(a), Some(b)) if a == b)
}

#[cfg(not(unix))]
fn same_volume(_: &Path, _: &Path) -> bool {
    true
}

/// The path without `.` and with each `..` taken away with the part before it, as written.
fn normal(path: &Path) -> PathBuf {
    let mut parts: Vec<Component> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(parts.last(), Some(Component::Normal(_))) => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{CaptionPlace, SlideshowSettings};
    use crate::keywords::Options;
    use crate::plan::default_fields;

    /// A stick: the program's folder in it, a list next to that folder, and a data folder on this computer.
    struct Stick {
        stick: tempfile::TempDir,
        data: tempfile::TempDir,
    }

    impl Stick {
        fn new() -> Stick {
            let made = Stick {
                stick: tempfile::tempdir().unwrap(),
                data: tempfile::tempdir().unwrap(),
            };
            for folder in ["FastTagger/lists", "Lists", "Photos"] {
                std::fs::create_dir_all(made.stick.path().join(folder)).unwrap();
            }
            std::fs::write(made.stick.path().join("FastTagger/lists/nature.txt"), "Animals\n Fox\n").unwrap();
            std::fs::write(made.stick.path().join("Lists/places.txt"), "Norway\n").unwrap();
            made
        }

        fn file(&self) -> PathBuf {
            self.stick.path().join("FastTagger").join(FILE)
        }

        fn at(&self, path: &str) -> String {
            native(self.stick.path(), path)
        }
    }

    /// `path`, with `/` between its parts, below `root`, in the form of this system: as a user's own
    /// path is, and as a relative path of the file is read back.
    fn native(root: &Path, path: &str) -> String {
        path.split('/')
            .fold(root.to_path_buf(), |whole, part| whole.join(part))
            .to_string_lossy()
            .into_owned()
    }

    fn settings(stick: &Stick) -> Settings {
        Settings {
            keyword_files: vec![
                KeywordFileSetting {
                    path: stick.at("FastTagger/lists/nature.txt"),
                    active: true,
                },
                KeywordFileSetting {
                    path: stick.at("Lists/places.txt"),
                    active: false,
                },
                KeywordFileSetting {
                    path: stick.at("Lists/gone.txt"),
                    active: true,
                },
            ],
            abbreviations: vec![("yst".to_string(), "Yellowstone;".to_string())],
            use_abbreviations: false,
            use_suggestions: false,
            chooser: Options {
                parents: true,
                categories: false,
                synonyms: true,
            },
            repositories: vec![stick.at("Photos")],
            slideshow: SlideshowSettings {
                caption_fields: vec!["title".to_string(), "keywords".to_string()],
                caption_place: CaptionPlace::Right,
                seconds: 7,
                overlay: true,
                ..SlideshowSettings::default()
            },
            // Not the default, so that the file must carry it.
            keep_originals: true,
        }
    }

    #[test]
    fn the_file_gives_back_the_fields_and_settings_and_paths_on_the_stick_are_relative() {
        let stick = Stick::new();
        let mut fields = default_fields();
        // A renamed field keeps its ID on this computer.
        fields[2].label = "Tags".to_string();
        let settings = settings(&stick);
        write(&stick.file(), &fields, &settings).unwrap();
        let text = std::fs::read_to_string(stick.file()).unwrap();
        for written in [
            "<comment>FastTagger Settings (portable)</comment>",
            "<entry key=\"2000000.Keypath\">lists/nature.txt</entry>",
            "<entry key=\"2000000.KeypathN\">1nature.txt</entry>",
            "<entry key=\"2000001.Keypath\">../Lists/places.txt</entry>",
            "<entry key=\"2000001.KeypathN\">0places.txt</entry>",
            "<entry key=\"FastTagger.useAbbreviations\">false</entry>",
            "<entry key=\"FastTagger.chooser.synonyms\">true</entry>",
            "<entry key=\"FastTagger.searchFolder.1\">../Photos</entry>",
            "<entry key=\"FastTagger.keepOriginalCopies\">true</entry>",
        ] {
            assert!(text.contains(written), "{written} in {text}");
        }

        let mut engine = Engine::open(stick.data.path()).unwrap();
        engine
            .save_configuration(fields.clone(), settings.clone(), "user")
            .unwrap();
        let (read_fields, read_settings) = read(&engine, &stick.file()).unwrap();
        // FPT's size word and database flag are what the file says of them; all else is as it was.
        let shape = |fields: &[FieldDefinition]| -> Vec<FieldDefinition> {
            fields
                .iter()
                .map(|field| FieldDefinition {
                    legacy_size: None,
                    legacy_db: None,
                    ..field.clone()
                })
                .collect()
        };
        assert_eq!(shape(&read_fields), shape(&fields));
        assert_eq!(read_fields[2].legacy_size.as_deref(), Some("large"));
        assert_eq!(read_settings, settings);
    }

    #[test]
    fn a_stick_in_another_place_finds_its_lists_and_a_new_computer_gives_new_fields_their_ids() {
        let stick = Stick::new();
        let mut fields = default_fields();
        fields[2].label = "Tags".to_string();
        let settings = settings(&stick);
        write(&stick.file(), &fields, &settings).unwrap();
        // The stick is moved, as another drive letter or another mount point moves it.
        let moved = tempfile::tempdir().unwrap();
        let elsewhere = moved.path().join("E");
        std::fs::rename(stick.stick.path(), &elsewhere).unwrap();
        let file = elsewhere.join("FastTagger").join(FILE);
        // A computer that never saw these settings.
        let other = tempfile::tempdir().unwrap();
        let engine = Engine::open(other.path()).unwrap();
        let (read_fields, read_settings) = read(&engine, &file).unwrap();
        let at = |path: &str| native(&elsewhere, path);
        assert_eq!(
            read_settings.keyword_files,
            [
                KeywordFileSetting {
                    path: at("FastTagger/lists/nature.txt"),
                    active: true
                },
                KeywordFileSetting {
                    path: at("Lists/places.txt"),
                    active: false
                },
                KeywordFileSetting {
                    path: at("Lists/gone.txt"),
                    active: true
                },
            ]
        );
        assert!(std::path::Path::new(&read_settings.keyword_files[0].path).is_file());
        assert_eq!(read_settings.repositories, [at("Photos")]);
        // The renamed field is new here, and the field that passes keywords on to it follows its new ID.
        assert_eq!(read_fields[2].label, "Tags");
        assert_eq!(read_fields[2].id, "tags");
        assert_eq!(read_fields[2].provenance, PROVENANCE);
        assert_eq!(read_fields[3].flat_field.as_deref(), Some("tags"));
        assert_eq!(read_fields[0].id, "title");
        assert_eq!(read_settings.slideshow.caption_fields, ["title", "tags"]);
    }

    /// An earlier version wrote "Keep a copy of each original after a write" with its old default, on,
    /// under another key (SPEC.md §8.8). That key leaves the setting as this computer has it; the
    /// current key gives the user's choice.
    #[test]
    fn the_copies_setting_of_an_earlier_version_is_not_read_and_the_current_one_is() {
        let stick = Stick::new();
        let fields = default_fields();
        let mut settings = settings(&stick);
        settings.keep_originals = false;
        write(&stick.file(), &fields, &settings).unwrap();
        let current = std::fs::read_to_string(stick.file()).unwrap();
        let earlier = current.replace(
            "<entry key=\"FastTagger.keepOriginalCopies\">false</entry>",
            "<entry key=\"FastTagger.keepOriginals\">true</entry>",
        );
        assert_ne!(earlier, current);
        std::fs::write(stick.file(), &earlier).unwrap();
        let engine = Engine::open(stick.data.path()).unwrap();
        assert!(!engine.settings().keep_originals, "off in a new installation");
        let (_, read_settings) = read(&engine, &stick.file()).unwrap();
        assert!(!read_settings.keep_originals);

        // The current key, on, is read as on.
        let chosen = earlier.replace(
            "<entry key=\"FastTagger.keepOriginals\">true</entry>",
            "<entry key=\"FastTagger.keepOriginalCopies\">true</entry>",
        );
        std::fs::write(stick.file(), &chosen).unwrap();
        let (_, read_settings) = read(&engine, &stick.file()).unwrap();
        assert!(read_settings.keep_originals);
    }

    #[test]
    fn a_file_that_cannot_be_used_says_why_and_a_path_elsewhere_stays_whole() {
        let stick = Stick::new();
        let engine = Engine::open(stick.data.path()).unwrap();
        std::fs::write(
            stick.file(),
            "<properties><entry key=\"Abbreviation.a\">b</entry></properties>",
        )
        .unwrap();
        let e = read(&engine, &stick.file()).unwrap_err();
        assert!(
            e.message.ends_with("cannot be used: it holds no field"),
            "{}",
            e.message
        );
        std::fs::write(stick.file(), "<properties><entry").unwrap();
        let e = read(&engine, &stick.file()).unwrap_err();
        assert!(
            e.message
                .contains("cannot be used: the settings file is not well-formed XML"),
            "{}",
            e.message
        );
        // A list on another volume is not relative; one that is relative to nothing either.
        assert_eq!(relative(Path::new("/a/b"), Path::new("c.txt")), None);
        assert_eq!(carried(Path::new("relative"), "/a/c.txt"), "/a/c.txt");
        assert_eq!(normal(Path::new("/a/b/../c/./d.txt")), Path::new("/a/c/d.txt"));
    }

    #[test]
    fn a_save_goes_into_the_file_first_and_one_it_cannot_write_saves_nothing() {
        let stick = Stick::new();
        let mut engine = Engine::open(stick.data.path()).unwrap();
        engine.keep_settings_in(Some(stick.file()));
        let mut settings = settings(&stick);
        engine
            .save_configuration(default_fields(), settings.clone(), "user")
            .unwrap();
        assert_eq!(read(&engine, &stick.file()).unwrap().1, settings);

        // The stick was pulled out: its folder is not there.
        let pulled = stick.stick.path().join("gone").join(FILE);
        engine.keep_settings_in(Some(pulled.clone()));
        settings.use_suggestions = true;
        let e = engine
            .save_configuration(default_fields(), settings.clone(), "user")
            .unwrap_err();
        assert!(
            e.message.starts_with(&format!(
                "The settings file next to the program, {}, could not be written: ",
                pulled.display()
            )),
            "{}",
            e.message
        );
        assert!(!engine.settings().use_suggestions, "nothing is in use");
        assert!(
            !Engine::open(stick.data.path()).unwrap().settings().use_suggestions,
            "nothing is saved"
        );

        // The store refuses, as when another FastTagger saved first: the file holds what that one saved.
        engine.keep_settings_in(Some(stick.file()));
        let mut other = Engine::open(stick.data.path()).unwrap();
        other
            .save_configuration(default_fields(), settings.clone(), "user")
            .unwrap();
        settings.use_abbreviations = true;
        let e = engine
            .save_configuration(default_fields(), settings.clone(), "user")
            .unwrap_err();
        assert_eq!(e.kind, crate::model::ErrorKind::Conflict, "{}", e.message);
        let (_, in_file) = read(&engine, &stick.file()).unwrap();
        assert!(!in_file.use_abbreviations && in_file.use_suggestions, "{in_file:?}");
    }

    #[test]
    fn the_file_is_next_to_the_program_or_next_to_its_app() {
        assert_eq!(
            file_beside(Path::new("/sticks/E/FastTagger/fasttagger")),
            Some(PathBuf::from("/sticks/E/FastTagger").join(FILE))
        );
        assert_eq!(
            file_beside(Path::new("/Volumes/STICK/FastTagger.app/Contents/MacOS/fasttagger")),
            Some(PathBuf::from("/Volumes/STICK").join(FILE))
        );
    }
}
