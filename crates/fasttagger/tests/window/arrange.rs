//! Several folders, merged and in groups, and Sort and Thumbnails (FPT's features, SPEC.md §3.2), in
//! the light and in the dark look.

use super::*;
use eframe::egui::Theme;
use fasttagger_core::sort::{Arrangement, Level, SortBy};

/// Runs a scenario in both looks, each with a data folder of its own.
fn in_both_looks(scenario: impl Fn(&Path, Theme)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        let data = tempfile::tempdir().unwrap();
        scenario(data.path(), theme);
    }
}

/// A window that has this look. It is chosen in the menu: the harness puts its own in the place of the
/// one that was kept.
fn start_in(theme: Theme, data: &Path, picker: FolderPicker) -> Window {
    let mut window = start_with(data, picker, no_file(), None);
    window.harness.step();
    window.click("Menu");
    let name = match theme {
        Theme::Light => "Light",
        Theme::Dark => "Dark",
    };
    window.click_role(Role::RadioButton, name, Modifiers::NONE);
    window.key(Key::Escape);
    assert_eq!(window.harness.ctx.theme(), theme);
    window
}

/// The folders that the dialog for several answers with.
fn picks_several(folders: &[PathBuf]) -> FolderPicker {
    let folders = folders.to_vec();
    Box::new(move |request, done| {
        assert!(request.several);
        done(folders.clone());
    })
}

fn by_keywords() -> Arrangement {
    Arrangement {
        first: Level {
            by: SortBy::Field("keywords".to_string()),
            promote: String::new(),
        },
        ..Arrangement::default()
    }
}

/// Makes the folder `name` in `root` with photos of these names and keywords.
fn photo_folder(root: &Path, name: &str, photos: &[(&str, &str)]) -> PathBuf {
    let folder = root.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    for (seed, (photo, keyword)) in (1..).zip(photos) {
        let keywords: &[&str] = if keyword.is_empty() { &[] } else { &[keyword] };
        put_photo(&folder, &format!("{photo}.jpg"), seed, keywords);
    }
    folder
}

impl Window {
    fn paths(&self) -> Vec<PathBuf> {
        self.app().entries().iter().map(|entry| entry.path.clone()).collect()
    }

    /// Waits until the photos are in this order (their names without the extension).
    fn ordered(&mut self, order: &[&str]) {
        let wanted: Vec<String> = order.iter().map(|name| format!("{name}.jpg")).collect();
        self.until(&format!("{order:?}"), move |app| {
            app.entries()
                .iter()
                .map(|entry| entry.name.as_str())
                .eq(wanted.iter().map(String::as_str))
        });
        // Every place of the grid follows: what a screen reader finds is in that order.
        self.harness.step();
        let cells: Vec<String> = self.cells().into_iter().map(|(label, _)| label).collect();
        for (cell, name) in cells.iter().zip(order) {
            assert!(
                cell.starts_with(&format!("{name}.jpg")),
                "{cell} is at the place of {name}"
            );
        }
    }

    /// Chooses a line of a box that unfolds.
    fn unfold(&mut self, name: &str, line: &str) {
        self.click_role(Role::ComboBox, name, Modifiers::NONE);
        self.click(line);
        let chosen = self.harness.get_by_role_and_label(Role::ComboBox, name);
        assert_eq!(chosen.accesskit_node().value().as_deref(), Some(line), "{name}");
    }

    fn open_arrange(&mut self) {
        self.click("Menu");
        self.click("Sort and Thumbnails…");
        assert_eq!(self.app().page(), Page::Arrange);
    }

    fn use_it(&mut self) {
        self.click("Use this arrangement");
        assert_eq!(self.app().page(), Page::Browse);
    }

    fn open_several(&mut self) {
        let folder = {
            let mut buttons = self.harness.query_all_by_role(Role::Button);
            let named = buttons.find_map(|node| node.accesskit_node().label().filter(|l| l.starts_with("Folder: ")));
            named.expect("the button of the folder is there")
        };
        self.click(&folder);
        self.click("Several Folders…");
        assert_eq!(self.app().page(), Page::Several);
    }

    /// The names of the groups on screen, from the top.
    fn groups(&self) -> Vec<String> {
        self.harness
            .query_all_by_role(Role::Label)
            .filter_map(|node| node.accesskit_node().value())
            .filter_map(|label| label.strip_prefix("Folder: ").map(str::to_string))
            .collect()
    }

    /// Replaces what an entry box holds.
    fn fill(&mut self, label: &str, text: &str) {
        self.click_role(Role::TextInput, label, Modifiers::NONE);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.key(Key::Delete);
        if !text.is_empty() {
            self.text(text);
        }
        assert_eq!(self.box_holds(label), text);
    }

    /// Takes a keyword out of what the selected photo holds.
    fn untick_value(&mut self, value: &str) {
        self.click(&format!("Remove {value}"));
    }

    fn focus(&mut self, role: Role, label: &str) {
        self.harness.get_by_role_and_label(role, label).focus();
        self.harness.step();
        self.harness.step();
    }

    /// Waits until the label under a photo is this, and a screen reader finds it.
    fn until_label(&mut self, name: &str, label: &str) {
        let (photo, wanted) = (name.to_string(), label.to_string());
        self.until(&format!("the label of {name} is {label:?}"), move |app| {
            let at = app.entries().iter().position(|entry| entry.name == photo);
            at.is_some_and(|at| app.label(at) == wanted)
        });
        let said = self.cell_says(name);
        for line in label.lines().filter(|line| !line.is_empty()) {
            assert!(said.contains(line), "{said} does not say {line}");
        }
    }
}

#[test]
fn several_folders_are_shown_merged_or_in_groups_and_are_tagged_and_written_together() {
    in_both_looks(|data, theme| {
        use_list(data, "together\n", Options::default());
        let place = tempfile::tempdir().unwrap();
        let root = place.path();
        let a = photo_folder(root, "a", &[("p1", ""), ("p3", "")]);
        let inner = photo_folder(&a, "inner", &[("p10", "")]);
        let b = photo_folder(root, "b", &[("p2", ""), ("p3", "")]);
        let empty = photo_folder(root, "empty", &[]);
        let photos = [
            a.join("p1.jpg"),
            a.join("p3.jpg"),
            inner.join("p10.jpg"),
            b.join("p2.jpg"),
            b.join("p3.jpg"),
        ];
        let read = |photo: &PathBuf| std::fs::read(photo).unwrap();
        let originals: Vec<Vec<u8>> = photos.iter().map(read).collect();
        let picker = picks_several(&[empty.clone(), b.clone(), inner.clone()]);
        let mut window = start_in(theme, data, picker);
        window.choose_for("keywords");
        window.open(&a);

        // The page begins with what is open. Nothing is opened before it is asked for.
        window.open_several();
        window.all_are_named("Several Folders");
        assert_eq!(window.app().several(), std::slice::from_ref(&a));
        let all = [&a, &inner, &b, &empty].map(Clone::clone);
        window.click("Add Folders…");
        window.until("they are added", |app| app.several().len() == 4);
        assert_eq!(
            window.app().several(),
            all,
            "by name, a folder before the ones in it, each once"
        );
        window.click(&format!("Remove {}", b.to_string_lossy()));
        assert_eq!(window.app().several().len(), 3);
        window.click("Clear");
        assert!(window.app().several().is_empty() && window.says("No folder is chosen."));
        assert!(!window.enabled("Open these folders"), "there is nothing to open");
        window.click("Add Folders…");
        window.until("they are added", |app| app.several().len() == 3);
        window.click("Back to the photos");
        assert_eq!(window.app().folders(), std::slice::from_ref(&a));
        window.open_several();
        assert_eq!(
            window.app().several(),
            std::slice::from_ref(&a),
            "what was not opened is not kept"
        );
        window.click("Add Folders…");
        window.until("they are added", |app| app.several().len() == 4);
        window.click("Open these folders");
        window.until("they are open", |app| app.entries().len() == 5 && app.is_read());
        assert_eq!(window.app().page(), Page::Browse);
        assert_eq!(window.app().folder_status(), "5 photos in 4 folders");
        // There is nothing around several folders.
        for label in ["Previous folder", "Next folder", "Up one folder"] {
            assert!(!window.has(Role::Button, label), "{label}");
        }
        // Merged: by name, and one name in the order of the folders.
        let merged = [0, 3, 1, 4, 2].map(|at: usize| photos[at].clone());
        assert_eq!(window.paths(), merged);
        assert!(window.groups().is_empty());

        // Three photos of two folders are selected and something is ticked. In groups the same photos
        // are selected, and what is ticked stays ticked.
        window.key_with(Modifiers::SHIFT, Key::ArrowRight);
        window.key_with(Modifiers::SHIFT, Key::ArrowRight);
        window.until("they are read", |app| app.selection().len() == 3 && app.is_read());
        window.tick("together");
        let ticked = (vec!["together".to_string()], vec![]);
        assert_eq!(window.app().difference(), ticked);
        window.tick("Grouped by folder");
        let grouped = photos.clone();
        window.until("they are in groups", move |app| {
            app.entries().iter().map(|entry| &entry.path).eq(grouped.iter())
        });
        assert_eq!(
            window.groups(),
            ["a", "inner", "b"],
            "a folder without photos has no group"
        );
        assert_eq!(window.app().selection(), [0, 1, 3]);
        assert_eq!(window.app().pending_count(), 0);
        assert_eq!(window.app().difference(), ticked);
        // Also when the photos are read again, which another FastTagger may cause at any time.
        let other = Engine::open(data).unwrap();
        stage_elsewhere(&other, &photos[4], "elsewhere");
        window.until("it is seen", |app| app.pending_count() == 1 && app.is_read());
        window.turn_for(Duration::from_millis(100));
        assert_eq!(window.app().difference(), ticked);
        let op = other.pending().unwrap().remove(0);
        other.discard(&[op.id]).unwrap();
        drop(other);
        window.until("it is gone", |app| app.pending_count() == 0 && app.is_read());
        assert_eq!(window.app().difference(), ticked);
        window.stage(3);
        // A heading is not a photo: a click on it selects nothing.
        window.click_role(Role::Label, "Folder: inner", Modifiers::NONE);
        assert_eq!(window.app().selection(), [0, 1, 3]);
        assert_eq!(window.write(), "3 photos written.");
        for (photo, original) in photos.iter().zip(&originals) {
            let now = read(photo);
            let tagged = now.windows(8).any(|part| part == b"together");
            assert_eq!(tagged, merged[..3].contains(photo), "{photo:?}");
            assert_eq!(now != *original, tagged, "{photo:?}");
        }

        // A photo that comes into one of the folders is shown in its group.
        put_photo(&inner, "p11.jpg", 60, &[]);
        let new = inner.join("p11.jpg");
        window.until("it is listed", |app| {
            app.entries().get(3).is_some_and(|entry| entry.path == new)
        });
        // What was opened together is one entry of the recent folders, and is in groups again.
        window.open(&b);
        assert!(window.has(Role::Button, "Next folder"));
        window.until("it is recent", |app| app.folders().len() == 1 && app.is_read());
        window.click("Folder: b");
        let path = |folder: &PathBuf| folder.to_string_lossy().into_owned();
        let label = format!("a+3: {}", all.iter().map(path).collect::<Vec<_>>().join("; "));
        window.click(&label);
        window.until("all are open again", |app| app.entries().len() == 6 && app.is_read());
        assert_eq!(window.groups(), ["a", "inner", "b"], "still in groups");
        // One of them is gone: the others are there, and the window says which is not.
        std::fs::rename(&b, root.join("away")).unwrap();
        window.click("Folder: a +3");
        window.click(&label);
        window.until("it is said", |app| app.folder_status().contains("cannot be read"));
        assert!(window.app().folder_status().contains(&path(&b)));
        assert_eq!(window.app().entries().len(), 6, "what was listed stays");
    });
}

/// "Open Image Folder…" asks the dialog for several folders: one chosen opens as always, two
/// unrelated ones open together as from the page "Several Folders", without the folders in them
/// (SPEC.md §3.2).
#[test]
fn open_image_folder_takes_several_unrelated_folders_and_opens_them_together() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "together\n", Options::default());
    // Unrelated: neither is in the other, and their parents differ.
    let place = tempfile::tempdir().unwrap();
    let x = photo_folder(&place.path().join("one"), "x", &[("p1", ""), ("p3", "")]);
    let inside = photo_folder(&x, "inside", &[("p9", "")]);
    let y = photo_folder(&place.path().join("two"), "y", &[("p2", "")]);
    let photos = [x.join("p1.jpg"), x.join("p3.jpg"), y.join("p2.jpg")];
    let read = |photo: &PathBuf| std::fs::read(photo).unwrap();
    let originals: Vec<Vec<u8>> = photos.iter().map(read).collect();
    let untouched = read(&inside.join("p9.jpg"));
    // The dialog answers with one folder first, then with two.
    let asked = Arc::new(Mutex::new(Vec::new()));
    let answers = Arc::new(Mutex::new(vec![vec![y.clone(), x.clone()], vec![x.clone()]]));
    let picker: FolderPicker = {
        let asked = asked.clone();
        Box::new(move |request, done| {
            asked.lock().unwrap().push(request);
            done(answers.lock().unwrap().pop().unwrap_or_default());
        })
    };
    let mut window = start_with(data.path(), picker, no_file(), None);
    window.choose_for("keywords");

    // One folder: as always, with the folders around it and one entry in the recent folders.
    window.click("Open Image Folder…");
    window.until("it is open", |app| app.entries().len() == 2 && app.is_read());
    assert_eq!(window.app().folders(), std::slice::from_ref(&x));
    window.until_enabled("Up one folder");
    assert!(window.has(Role::Button, "Next folder"));
    window.until("it is recent", |app| app.recent().first() == Some(&vec![x.clone()]));

    // Two folders: together, merged, without the folders around them or in them.
    window.click("Folder: x");
    window.click("Open Image Folder…");
    window.until("they are open", |app| app.entries().len() == 3 && app.is_read());
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        for request in asked.iter() {
            assert!(request.several, "the dialog may give several folders");
            assert_eq!(request.title, Some("Open Image Folders"));
        }
        assert_eq!(asked[1].start.as_ref(), Some(&x), "it begins in what is open");
    }
    assert_eq!(
        window.app().folders(),
        [x.clone(), y.clone()],
        "in the order of their groups"
    );
    assert_eq!(window.app().folder_status(), "3 photos in 2 folders");
    for label in ["Previous folder", "Next folder", "Up one folder"] {
        assert!(!window.has(Role::Button, label), "{label}");
    }
    let merged = [0, 2, 1].map(|at: usize| photos[at].clone());
    assert_eq!(window.paths(), merged);
    assert!(window.groups().is_empty());

    // Photos of both are tagged, shown in groups, and written together.
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    window.until("they are read", |app| app.selection().len() == 3 && app.is_read());
    window.tick("together");
    window.tick("Grouped by folder");
    let grouped = photos.clone();
    window.until("they are in groups", move |app| {
        app.entries().iter().map(|entry| &entry.path).eq(grouped.iter())
    });
    assert_eq!(window.groups(), ["x", "y"]);
    assert_eq!(window.app().selection(), [0, 1, 2]);
    window.stage(3);
    assert_eq!(window.write(), "3 photos written.");
    for (photo, original) in photos.iter().zip(&originals) {
        let now = read(photo);
        assert!(now.windows(8).any(|part| part == b"together"), "{photo:?}");
        assert_ne!(now, *original, "{photo:?}");
    }
    assert_eq!(read(&inside.join("p9.jpg")), untouched, "a folder inside is not opened");

    // The pair is one entry of the recent folders.
    let pair = vec![x.clone(), y.clone()];
    window.until("the pair is recent", move |app| app.recent().first() == Some(&pair));
    assert_eq!(
        window.app().recent().len(),
        2,
        "one entry for the pair, one for the folder before"
    );
}

impl Window {
    /// Waits until the tree has read every folder that it unfolded.
    fn until_tree_read(&mut self) {
        self.until("the tree is read", |app| app.tree_state().1 == 0);
    }
}

/// The page "Several Folders" holds a tree of folders with boxes, as FPT's folder dialog does after
/// "Select multiple image folders": folders under different parents are ticked in one place and opened
/// together, in no more clicks than FPT takes (SPEC.md §3.2). A ticked folder does not tick the folders
/// in it.
#[test]
fn folders_under_different_parents_are_ticked_in_the_tree_and_opened_together() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "together\n", Options::default());
    let place = tempfile::tempdir().unwrap();
    let root = place.path().join("disk");
    let loren = photo_folder(&root, "Photos/2026/Loren", &[("p1", ""), ("p3", "")]);
    let other = photo_folder(&root, "Photos/2026/Other", &[("p7", "")]);
    let sarai = photo_folder(&root, "Archive/Sarai", &[("p2", "")]);
    let inside = photo_folder(&sarai, "inside", &[("p9", "")]);
    std::fs::create_dir(root.join("Archive/.hidden")).unwrap();
    std::fs::write(root.join("Archive/notes.txt"), b"no folder").unwrap();
    let photos = [loren.join("p1.jpg"), loren.join("p3.jpg"), sarai.join("p2.jpg")];
    let read = |photo: &PathBuf| std::fs::read(photo).unwrap();
    let originals: Vec<Vec<u8>> = photos.iter().map(read).collect();
    let kept = [other.join("p7.jpg"), inside.join("p9.jpg")].map(|photo| (read(&photo), photo));
    let picker: FolderPicker = Box::new(|_, _| panic!("the tree needs no dialog of the system"));
    let mut window = start_with(data.path(), picker, no_file(), None);
    window.harness.state_mut().begin_tree_at(std::slice::from_ref(&root));
    window.choose_for("keywords");
    window.open(&other);

    // One click opens the tree. It begins with what is open, unfolded down to it, as FPT's does.
    let mut clicks = 0;
    window.click("Several Folders");
    clicks += 1;
    assert_eq!(window.app().page(), Page::Several);
    assert_eq!(window.app().several(), std::slice::from_ref(&other));
    window.until_tree_read();
    let folder = |parts: &[&str]| parts.iter().fold(root.clone(), |path, part| path.join(part));
    assert_eq!(
        window.app().tree_state().0,
        [root.clone(), folder(&["Photos"]), folder(&["Photos", "2026"])]
    );
    window.all_are_named("the tree of Several Folders");
    assert!(window.ticked("Other") && !window.ticked("Loren"));
    assert!(window.has(Role::CheckBox, "Archive") && !window.has(Role::CheckBox, "Sarai"));

    // Loren and Sarai, under different parents, in place of what is open.
    window.tick("Other");
    window.tick("Loren");
    window.click("Unfold Archive");
    window.until_tree_read();
    window.tick("Sarai");
    clicks += 4;
    assert_eq!(
        window.app().several(),
        [sarai.clone(), loren.clone()],
        "in the order of their groups"
    );
    assert!(window.ticked("Sarai") && window.ticked("Loren") && !window.ticked("Other"));
    // Hidden folders and files are not in the tree; the folders in a ticked folder are not ticked.
    assert!(!window.has(Role::CheckBox, ".hidden") && !window.has(Role::CheckBox, "notes.txt"));
    window.click("Unfold Sarai");
    window.until_tree_read();
    assert!(window.has(Role::CheckBox, "inside") && !window.ticked("inside"));
    window.click("Fold Sarai");
    assert!(!window.has(Role::CheckBox, "inside"));
    // A tick and its undoing leave the choice as it was.
    window.tick("Other");
    window.tick("Other");
    assert_eq!(window.app().several(), [sarai.clone(), loren.clone()]);

    window.click("Open these folders");
    clicks += 1;
    window.until("they are open", |app| app.entries().len() == 3 && app.is_read());
    // FPT 4.3 on Linux, "Select multiple image folders" ticked, the folder Other open: the folder button,
    // a click on the box of Other, on Loren's, on the sign of Archive, on Sarai's, and OK: 6 clicks.
    const FPT_CLICKS: usize = 6;
    assert!(clicks <= FPT_CLICKS, "{clicks} clicks, FPT takes {FPT_CLICKS}");
    assert_eq!(window.app().page(), Page::Browse);
    assert_eq!(window.app().folders(), [sarai.clone(), loren.clone()]);
    assert_eq!(window.app().folder_status(), "3 photos in 2 folders");

    // Photos of both are tagged and written together; the folders that were not ticked stay as they were.
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    window.key_with(Modifiers::SHIFT, Key::ArrowRight);
    window.until("they are read", |app| app.selection().len() == 3 && app.is_read());
    window.tick("together");
    window.stage(3);
    assert_eq!(window.write(), "3 photos written.");
    for (photo, original) in photos.iter().zip(&originals) {
        let now = read(photo);
        assert!(now.windows(8).any(|part| part == b"together"), "{photo:?}");
        assert_ne!(now, *original, "{photo:?}");
    }
    for (original, photo) in &kept {
        assert_eq!(read(photo), *original, "{photo:?} was not ticked");
    }

    // The same pair again: two clicks, as FPT's list of the current folder takes.
    let pair = vec![sarai.clone(), loren.clone()];
    let recent = pair.clone();
    window.until("the pair is recent", move |app| app.recent().first() == Some(&recent));
    window.open(&other);
    window.click("Folder: Other");
    let path = |folder: &PathBuf| folder.to_string_lossy().into_owned();
    window.click(&format!(
        "Sarai+1: {}",
        pair.iter().map(path).collect::<Vec<_>>().join("; ")
    ));
    window.until("the pair is open again", |app| {
        app.entries().len() == 3 && app.is_read()
    });
    assert_eq!(window.app().folders(), pair);
}

/// A folder of the tree that cannot be read says why in its place, and the rest of the tree is used as
/// before. Without places of its own, the tree begins at the home folder of the system.
#[cfg(unix)]
#[test]
fn a_folder_of_the_tree_that_cannot_be_read_says_why() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let closed = place.path().join("closed");
    std::fs::create_dir_all(closed.join("in it")).unwrap();
    let open = photo_folder(place.path(), "open", &[("p1", "")]);
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&closed).is_ok() {
        // The superuser reads every folder: there is nothing to see.
        eprintln!("NOT_RUN: this user reads a folder without permissions");
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let mut window = start_with(data.path(), picks_several(&[]), no_file(), None);
    window.click("Several Folders");
    window.until_view("the places are there", |window| window.has(Role::CheckBox, "Home"));
    window.harness.state_mut().begin_tree_at(&[place.path().to_path_buf()]);
    window.click("Back to the photos");
    window.click("Several Folders");
    let name = place.path().file_name().unwrap().to_string_lossy().into_owned();
    window.click(&format!("Unfold {name}"));
    window.until_tree_read();
    window.click("Unfold closed");
    window.until_tree_read();
    assert!(
        window.says("Cannot be read: "),
        "the reason is in the place of its folders"
    );
    window.tick("open");
    assert_eq!(window.app().several(), std::slice::from_ref(&open));
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn ten_thousand_photos_in_twenty_folders_are_shown_in_groups_and_merged() {
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let folders: Vec<PathBuf> = (1..=20).map(|n| place.path().join(format!("f{n}"))).collect();
    let photo = synth::jpeg(&synth::JpegSpec::default()).unwrap();
    for folder in &folders {
        std::fs::create_dir(folder).unwrap();
        for n in 0..500 {
            std::fs::write(folder.join(format!("IMG_{n:03}.jpg")), &photo).unwrap();
        }
    }
    let mut window = start_with(data.path(), picks_several(&folders), no_file(), None);
    window.open_several();
    window.click("Add Folders…");
    window.until("they are added", |app| app.several().len() == 20);
    window.click("Open these folders");
    window.until("they are listed", |app| app.entries().len() == 10_000 && app.is_read());
    window.until("pictures come", |app| app.has_picture(5));
    // Merged: the first twenty are the first photo of each folder.
    for (entry, folder) in window.app().entries().iter().zip(&folders) {
        assert_eq!(entry.path, folder.join("IMG_000.jpg"));
    }
    // In groups; the photo that is selected stays the same one.
    for _ in 0..6 {
        window.key(Key::ArrowRight);
    }
    assert_eq!(
        window.paths()[window.app().selection()[0]],
        folders[6].join("IMG_000.jpg")
    );
    window.tick("Grouped by folder");
    let second = folders[0].join("IMG_001.jpg");
    window.until("in groups", move |app| app.entries()[1].path == second);
    assert_eq!(window.app().selection(), [3_000]);
    window.harness.step();
    let on_screen = window.cells().into_iter().any(|(_, selected)| selected);
    assert!(on_screen, "the selected photo came into view");
    // The keys go through the whole list, and only what is on screen is decoded.
    window.click_photo("IMG_000.jpg", Modifiers::NONE);
    window.key(Key::End);
    assert_eq!(window.app().selection(), [9_999]);
    window.until("the last picture", |app| app.has_picture(9_999));
    let shown = window.app().pictures_shown();
    assert!(shown < 600, "{shown} pictures are kept");
    assert!(window.cells().len() <= 80, "only the rows on screen exist");
    let columns = window.app().grid_shape().0;
    window.key(Key::ArrowUp);
    assert_eq!(window.app().selection(), [9_999 - columns]);
    window.key(Key::Home);
    assert_eq!(window.app().selection(), [0]);
    // Down into the second group: 500 photos and their heading are before it.
    for _ in 0..501usize.div_ceil(columns) {
        window.key(Key::ArrowDown);
    }
    let at = window.app().selection()[0];
    assert!((500..520).contains(&at), "{at}");
    window.tick("Grouped by folder");
    let second = folders[1].join("IMG_000.jpg");
    window.until("merged", move |app| app.entries()[1].path == second);
    assert_eq!(
        window.paths()[window.app().selection()[0]],
        folders[1].join(format!("IMG_{:03}.jpg", at - 500))
    );
}

/// FPT's sort by the file name or by fields, on two levels, with promoted terms (SPEC.md §3.2).
#[test]
fn the_photos_are_sorted_by_fields_and_terms_and_none_moves_while_it_is_tagged() {
    in_both_looks(|data, theme| {
        use_list(data, "zulu\nyak\n", Options::default());
        let place = tempfile::tempdir().unwrap();
        let photos = photo_folder(
            place.path(),
            "photos",
            &[
                ("a", "Zebra"),
                ("b", "10 dogs"),
                ("c", "apple"),
                ("d", "9 dogs"),
                ("e", ""),
            ],
        );
        let mut window = start_in(theme, data, no_folder());
        window.choose_for("keywords");
        window.open(&photos);
        window.ordered(&["a", "b", "c", "d", "e"]);
        assert_eq!(window.app().sort_status(), "");

        // By a field, ascending: without regard to case, numbers as numbers, what has none first.
        // Nothing happens before it is used.
        window.open_arrange();
        window.all_are_named("Sort and Thumbnails");
        window.unfold("Sort by", "Keywords");
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
        window.turn_for(Duration::from_millis(100));
        window.ordered(&["a", "b", "c", "d", "e"]);
        window.open_arrange();
        let by = window.harness.get_by_role_and_label(Role::ComboBox, "Sort by");
        assert_eq!(
            by.accesskit_node().value().as_deref(),
            Some("File name"),
            "what was not used is not kept"
        );
        window.unfold("Sort by", "Keywords");
        window.use_it();
        window.ordered(&["e", "d", "b", "c", "a"]);
        assert_eq!(window.app().sort_status(), "Sorted by Keywords");
        assert!(window.says("5 photos · Sorted by Keywords"));
        // Nothing was selected by hand yet: the first photo is.
        assert_eq!((window.app().selection(), window.name()), (vec![0], "e.jpg".into()));
        window.until("the pictures are there", |app| app.pictures_shown() == 5);

        // A photo that comes is put in its place. The selected photo stays selected, and what is
        // ticked for it stays ticked.
        window.select("c.jpg");
        window.tick("zulu");
        put_photo(&photos, "f.jpg", 60, &["banana"]);
        window.ordered(&["e", "d", "b", "c", "f", "a"]);
        assert_eq!((window.app().selection(), window.name()), (vec![3], "c.jpg".into()));
        assert_eq!(window.app().difference().0, ["zulu"]);
        assert_eq!(window.app().pending_count(), 0);

        // An edit moves no photo, staged or written, until the user asks for it: then what is staged
        // counts.
        window.untick_value("apple");
        window.stage(1);
        window.turn_for(Duration::from_millis(300));
        window.ordered(&["e", "d", "b", "c", "f", "a"]);
        assert_eq!(window.write(), "1 photo written.");
        window.turn_for(Duration::from_millis(600));
        window.ordered(&["e", "d", "b", "c", "f", "a"]);
        window.tick("yak");
        window.untick_value("zulu");
        window.stage(1);
        window.open_arrange();
        window.use_it();
        window.ordered(&["e", "d", "b", "f", "c", "a"]);
        assert_eq!((window.app().selection(), window.name()), (vec![4], "c.jpg".into()));

        // Terms bring photos to the top, also where the order is descending; a second level decides
        // where the first does not.
        window.open_arrange();
        window.fill("Promote", "zebra dogs^2 [fish]");
        window.tick("Ascending");
        window.use_it();
        // "9 dogs" has the term nearer to its start.
        window.ordered(&["d", "b", "a", "c", "f", "e"]);
        assert_eq!(
            window.app().sort_status(),
            "Sorted by Keywords, descending; there is no keyword list \"fish\""
        );
        window.open_arrange();
        window.unfold("Sort by", "Title");
        window.fill("Promote", "");
        window.unfold("Then by", "Keywords");
        window.tick("Ascending");
        window.use_it();
        window.ordered(&["e", "d", "b", "f", "c", "a"]);
        assert_eq!(window.app().sort_status(), "Sorted by Title, Keywords");
        // Without the second level the names decide.
        window.open_arrange();
        window.unfold("Then by", "Nothing else");
        let second = window
            .harness
            .get_by_role_and_label(Role::TextInput, "Promote in the second level");
        assert!(second.accesskit_node().is_disabled());
        window.use_it();
        window.ordered(&["a", "b", "c", "d", "e", "f"]);
        window.open_arrange();
        window.unfold("Then by", "Keywords");
        window.use_it();
        window.ordered(&["e", "d", "b", "f", "c", "a"]);

        // The next start arranges the photos the same way.
        drop(window);
        let mut window = start_in(theme, data, no_folder());
        window.open(&photos);
        window.ordered(&["e", "d", "b", "f", "c", "a"]);
        window.until("its first photo is read", App::is_read);
        assert_eq!(window.name(), "e.jpg");
        // By the file name in the other direction, and as it was at the start.
        window.open_arrange();
        window.click("The arrangement of a new installation");
        window.tick("Ascending");
        window.fill("Promote", "c.J");
        window.key(Key::Enter);
        assert_eq!(window.app().page(), Page::Browse, "Enter uses it");
        window.ordered(&["c", "f", "e", "d", "b", "a"]);
        window.open_arrange();
        window.click("The arrangement of a new installation");
        window.use_it();
        window.ordered(&["a", "b", "c", "d", "e", "f"]);
        assert_eq!(window.app().sort_status(), "");
    });
}

/// The page by the keyboard alone.
#[test]
fn an_arrangement_is_chosen_by_the_keyboard() {
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let photos = photo_folder(place.path(), "photos", &[("a", "zebra"), ("b", "apple")]);
    let mut window = start(data.path());
    window.open(&photos);
    window.open_arrange();
    let focused = |window: &Window| -> String {
        let root = window.harness.root();
        let node = root
            .children_recursive()
            .find(|node| node.accesskit_node().is_focused());
        node.and_then(|node| node.accesskit_node().label()).unwrap_or_default()
    };
    let tab_to = |window: &mut Window, label: &str| {
        for _ in 0..40 {
            window.key(Key::Tab);
            if focused(window) == label {
                return;
            }
        }
        panic!("Tab does not come to {label}");
    };
    tab_to(&mut window, "Sort by");
    window.key(Key::Enter);
    tab_to(&mut window, "Keywords");
    window.key(Key::Enter);
    tab_to(&mut window, "Ascending");
    window.key(Key::Space);
    tab_to(&mut window, "Label Keywords");
    window.key(Key::Space);
    tab_to(&mut window, "Use this arrangement");
    window.key(Key::Enter);
    assert_eq!(window.app().page(), Page::Browse);
    window.ordered(&["a", "b"]);
    window.until("they are sorted", |app| {
        app.sort_status() == "Sorted by Keywords, descending"
    });
    window.until_label("b.jpg", "apple;");
}

/// FPT's size of the thumbnails and their labels from metadata (SPEC.md §3.2).
#[test]
fn labels_show_the_chosen_fields_with_what_is_staged_and_the_photos_have_the_chosen_size() {
    in_both_looks(|data, theme| {
        use_list(data, "geyser\n", Options::default());
        let place = tempfile::tempdir().unwrap();
        let photos = photo_folder(place.path(), "photos", &[("b", "lake")]);
        // Larger than the largest size.
        let large = synth::JpegSpec {
            width: 1600,
            height: 1200,
            segments: vec![
                synth::xmp_segment(&synth::xmp_packet(&["river"])).unwrap(),
                synth::iptc_segment(&["river"]).unwrap(),
            ],
            ..synth::JpegSpec::default()
        };
        let first = photos.join("a.jpg");
        std::fs::write(&first, synth::jpeg(&large).unwrap()).unwrap();
        let mut window = start_in(theme, data, no_folder());
        window.choose_for("keywords");
        window.open(&photos);
        window.until("the pictures are there", |app| app.pictures_shown() == 2);
        assert_eq!((window.app().label(0), window.app().label(1)), ("", ""));
        assert_eq!(window.cell_says("a.jpg"), "a.jpg");
        let cell_height = |window: &Window, name: &str| {
            let label = window.cell_says(name);
            let cell = window.harness.get_by_role_and_label(Role::ListBoxOption, &label);
            cell.rect().height()
        };
        let height = cell_height(&window, "a.jpg");

        window.open_arrange();
        // In the order of the fields, whichever is ticked first.
        window.tick("Label Keywords");
        window.tick("Label Title");
        window.use_it();
        // A line for each field, empty where there is no value.
        window.until_label("a.jpg", "\nriver;");
        window.until_label("b.jpg", "\nlake;");
        assert!(cell_height(&window, "a.jpg") > height + 20.0);
        assert_eq!(window.app().sort_status(), "", "labels sort nothing");

        // The label follows what is staged, before anything is written, and goes back with it.
        let bytes = std::fs::read(&first).unwrap();
        window.tick("geyser");
        window.stage(1);
        window.until_label("a.jpg", "\ngeyser; river;");
        assert_eq!(std::fs::read(&first).unwrap(), bytes);
        // What another FastTagger stages, too.
        let other = Engine::open(data).unwrap();
        let request = StageRequest {
            files: vec![first.clone()],
            field_id: "title".to_string(),
            text: "At the river".to_string(),
        };
        assert_eq!(other.stage(&request).unwrap().staged.len(), 1);
        window.until_label("a.jpg", "At the river\ngeyser; river;");
        window.until("it is counted", |app| app.pending_count() == 2);
        window.open_pending(2);
        window.click("Delete all changes");
        window.until("they are gone", |app| app.pending_count() == 0);
        window.key(Key::Escape);
        window.until_label("a.jpg", "\nriver;");
        // And what another program wrote.
        put_photo(&photos, "b.jpg", 2, &["geyser"]);
        window.until_label("b.jpg", "\ngeyser;");
        // A field that is not there any more is no label.
        let mut other = Engine::open(data).unwrap();
        let mut fields = other.fields().to_vec();
        fields.retain(|field| field.id != "title");
        let settings = other.settings().clone();
        other.save_configuration(fields, settings, "user").unwrap();
        window.until_label("a.jpg", "river;");
        drop(other);

        // The sizes: the cells follow, the selected photo stays. The slider and the page have one size,
        // which the next start has too.
        window.select("b.jpg");
        let columns = window.app().grid_shape().0;
        let sliders = |window: &Window, name: &str| {
            let node = window.harness.get_by_role_and_label(Role::Slider, name);
            node.accesskit_node().numeric_value()
        };
        assert_eq!(sliders(&window, "The size of the photos"), Some(192.0));
        let mut seen = Vec::new();
        for (key, size) in [(Key::End, 640), (Key::Home, 64), (Key::End, 640), (Key::ArrowLeft, 576)] {
            window.open_arrange();
            let slider = "Thumbnail size";
            window.focus(Role::Slider, slider);
            match key {
                Key::Home => (0..13).for_each(|_| window.key(Key::ArrowLeft)),
                Key::End => (0..13).for_each(|_| window.key(Key::ArrowRight)),
                _ => window.key(key),
            }
            assert_eq!(sliders(&window, slider), Some(f64::from(size)));
            window.use_it();
            assert_eq!(
                sliders(&window, "The size of the photos"),
                Some(f64::from(size)),
                "the slider has it"
            );
            window.until("the pictures are there", |app| app.has_picture(0) && app.has_picture(1));
            assert_eq!(window.app().selection(), [1]);
            seen.push(window.app().grid_shape().0);
        }
        assert!(seen[0] < columns && columns < seen[1], "{seen:?} {columns}");
        // The picture is not smaller than its place.
        window.until("the large picture is there", |app| {
            app.picture_width(0).is_some_and(|wide| wide >= 576)
        });
        // The slider works at once.
        window.focus(Role::Slider, "The size of the photos");
        for _ in 0..3 {
            window.key(Key::ArrowLeft);
        }
        assert_eq!(window.app().arrangement().thumbnail_size, 384);
        assert_eq!(window.app().selection(), [1]);
        window.until("it is kept", |_| {
            Engine::open(data).unwrap().arrangement().thumbnail_size == 384
        });
        drop(window);
        let mut window = start_in(theme, data, no_folder());
        window.open(&photos);
        window.until_label("a.jpg", "river;");
        assert_eq!(sliders(&window, "The size of the photos"), Some(384.0));
    });
}

/// The photos are put in order when nothing is ticked for them.
#[test]
fn the_order_waits_while_a_photo_is_tagged() {
    in_both_looks(|data, theme| {
        use_list(data, "glacier\n", Options::default());
        let place = tempfile::tempdir().unwrap();
        let photos = photo_folder(place.path(), "photos", &[("a", "zebra"), ("b", "yak"), ("c", "apple")]);
        let engine = Engine::open(data).unwrap();
        engine.save_arrangement(&by_keywords()).unwrap();
        drop(engine);
        for ends_with in ["Cancel", "Change"] {
            let mut window = start_in(theme, data, no_folder());
            window.choose_for("keywords");
            window.until("the engine is ready", App::is_ready);
            // The folder is listed and its first photo is read; the values for the order are not.
            let hold = window.hold.clone();
            window.harness.state_mut().open_folder(&photos);
            window.until("it is listed", |app| app.entries().len() == 3);
            window.click_photo("b.jpg", Modifiers::NONE);
            window.until("the photo is read", App::is_read);
            // Whether the order was there before the tick is not decided: it is asked for again, held.
            hold.arm();
            window.open_arrange();
            window.tick("Ascending");
            window.use_it();
            assert!(hold.reached());
            let before = window.paths();
            window.until("the panel is there", |app| app.is_read());
            window.tick("glacier");
            hold.release();
            window.until("the values are there", |app| {
                app.sort_status() == "Sorted by Keywords, descending"
            });
            window.turn_for(Duration::from_millis(100));
            assert_eq!(window.paths(), before, "no photo moves");
            assert_eq!(window.app().difference().0, ["glacier"]);
            window.click(ends_with);
            window.ordered(&["a", "b", "c"]);
            assert_eq!((window.app().selection(), window.name()), (vec![1], "b.jpg".into()));
            window.until("it is settled", |app| !app.is_staging() && app.is_read());
            // Ascending again for the next round.
            window.open_arrange();
            window.tick("Ascending");
            window.use_it();
            window.until("it is kept", |_| Engine::open(data).unwrap().arrangement().ascending);
        }
        // The edit was staged for the photo that was selected.
        let staged = Engine::open(data).unwrap().pending().unwrap();
        assert!(staged.iter().all(|op| op.path.ends_with("b.jpg")) && !staged.is_empty());
    });
}

/// The larger view goes through the photos by their places.
#[test]
fn the_order_waits_while_the_larger_view_is_open() {
    in_both_looks(|data, theme| {
        let place = tempfile::tempdir().unwrap();
        let photos = photo_folder(place.path(), "photos", &[("a", "zebra"), ("b", "yak"), ("c", "apple")]);
        let mut window = start_in(theme, data, no_folder());
        window.until("the engine is ready", App::is_ready);
        window.open(&photos);
        window.select("b.jpg");
        // The values are there only when the view is open.
        let hold = window.hold.clone();
        hold.arm();
        window.open_arrange();
        window.unfold("Sort by", "Keywords");
        window.use_it();
        assert!(hold.reached());
        window.key_with(Modifiers::COMMAND, Key::O);
        let viewed = |app: &App| app.larger_view().map(|view| view.name);
        window.until("it is open", move |app| viewed(app).as_deref() == Some("b.jpg"));
        hold.release();
        window.until("the values are there", |app| app.sort_status() == "Sorted by Keywords");
        window.turn_for(Duration::from_millis(100));
        let names: Vec<_> = window.app().entries().iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["a.jpg", "b.jpg", "c.jpg"], "no photo moves");
        // The next photo is the one that was next.
        window.key(Key::ArrowRight);
        assert_eq!(viewed(window.app()).as_deref(), Some("c.jpg"));
        window.key(Key::Escape);
        window.ordered(&["c", "b", "a"]);
        assert_eq!(viewed(window.app()), None);
    });
}

/// What a search found is in no folder that is followed, and is sorted all the same.
#[test]
fn the_photos_that_a_search_found_are_sorted_and_labelled_too() {
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let x = photo_folder(place.path(), "x", &[("p1", "dog"), ("p2", "ant dog")]);
    photo_folder(place.path(), "y", &[("q1", "bee dog"), ("q2", "cat")]);
    let mut engine = Engine::open(data.path()).unwrap();
    engine
        .save_arrangement(&Arrangement {
            labels: vec!["keywords".to_string()],
            ..by_keywords()
        })
        .unwrap();
    let settings = Settings {
        repositories: vec![place.path().to_string_lossy().into_owned()],
        ..Settings::default()
    };
    let fields = engine.fields().to_vec();
    engine.save_configuration(fields, settings, "user").unwrap();
    drop(engine);
    let mut window = start(data.path());
    window.open(&x);
    window.ordered(&["p2", "p1"]);
    window.click("Search Metadata");
    window.click("Update Index");
    window.until("the index is there", |app| {
        app.searching().update_note().contains("4 photos") && !app.searching().is_updating()
    });
    window.type_into("Search Keywords", "dog");
    window.key(Key::Enter);
    window.until("they are found", |app| {
        app.searching().note().contains("3 photos found")
    });
    window.click("View the Photos");
    window.until("they are shown", |app| {
        app.page() == Page::Browse && app.entries().len() == 3
    });
    window.ordered(&["p2", "q1", "p1"]);
    assert_eq!(window.app().sort_status(), "Sorted by Keywords");
    window.until_label("q1.jpg", "bee dog;");
    // They are in no groups, and there is nothing to group.
    assert!(!window.has(Role::CheckBox, "Grouped by folder") && window.groups().is_empty());
    // A folder takes their place.
    window.open(&x);
    window.ordered(&["p2", "p1"]);
}

/// Several folders with the sort (SPEC.md §3.2): merged, the photos are organized only by the sorting;
/// grouped, first by their folder.
#[test]
fn photos_of_several_folders_are_sorted_together_when_merged_and_folder_by_folder_in_groups() {
    in_both_looks(|data, theme| {
        use_list(data, "half\n", Options::default());
        let place = tempfile::tempdir().unwrap();
        let x = photo_folder(place.path(), "x", &[("p1", "zebra"), ("p2", "apple")]);
        let y = photo_folder(place.path(), "y", &[("q1", "yak"), ("q2", "banana")]);
        let engine = Engine::open(data).unwrap();
        engine.save_arrangement(&by_keywords()).unwrap();
        drop(engine);
        let mut window = start_in(theme, data, picks_several(std::slice::from_ref(&y)));
        window.choose_for("keywords");
        window.open(&x);
        window.ordered(&["p2", "p1"]);
        window.open_several();
        window.click("Add Folders…");
        window.until("it is added", |app| app.several().len() == 2);
        window.click("Open these folders");
        window.ordered(&["p2", "q2", "q1", "p1"]);
        window.select("q1.jpg");
        window.tick("half");
        window.tick("Grouped by folder");
        window.ordered(&["p2", "p1", "q2", "q1"]);
        let place_of = |window: &Window, role: Role, label: &str| {
            let rect = window.harness.get_by_role_and_label(role, label).rect();
            (rect.top() as i32, rect.left() as i32)
        };
        let order = [
            (Role::Label, "Folder: x"),
            (Role::ListBoxOption, "p2.jpg"),
            (Role::ListBoxOption, "p1.jpg"),
            (Role::Label, "Folder: y"),
            (Role::ListBoxOption, "q2.jpg"),
            (Role::ListBoxOption, "q1.jpg"),
        ];
        let places: Vec<(i32, i32)> = order
            .iter()
            .map(|(role, label)| place_of(&window, *role, label))
            // A heading fills its cell, a photo leaves a margin.
            .map(|(top, left)| (top / 10, left))
            .collect();
        assert!(places.is_sorted(), "{places:?}");
        assert_eq!((window.app().selection(), window.name()), (vec![3], "q1.jpg".into()));
        // A photo that comes has its place in its group.
        put_photo(&y, "a.jpg", 99, &["camel"]);
        window.ordered(&["p2", "p1", "q2", "a", "q1"]);
        assert_eq!(window.app().difference().0, ["half"]);
        window.click("Cancel");
        // Another order, in the groups and merged again.
        window.open_arrange();
        window.tick("Ascending");
        window.use_it();
        window.ordered(&["p1", "p2", "q1", "a", "q2"]);
        window.tick("Grouped by folder");
        window.ordered(&["p1", "q1", "a", "q2", "p2"]);
        window.tick("Grouped by folder");
        window.ordered(&["p1", "p2", "q1", "a", "q2"]);
        window.open_arrange();
        window.click("The arrangement of a new installation");
        window.use_it();
        window.ordered(&["p1", "p2", "a", "q1", "q2"]);
    });
}

/// The order needs a value of every photo. The worker reads them while it has nothing else to do.
#[test]
fn ten_thousand_photos_are_sorted_by_a_field_while_the_user_goes_on() {
    const COUNT: usize = 10_000;
    let data = tempfile::tempdir().unwrap();
    // The photo has the same place in the order with it.
    let meanwhile = format!("no {} meanwhile", 5 * 7919 % COUNT);
    use_list(data.path(), &format!("{meanwhile}\n"), Options::default());
    let photos = tempfile::tempdir().unwrap();
    for i in 0..COUNT {
        // Each value once, in another order than the names.
        let value = i * 7919 % COUNT;
        let spec = synth::JpegSpec {
            width: 8,
            height: 8,
            seed: 1,
            segments: vec![synth::xmp_segment(&synth::xmp_packet(&[&format!("no {value}")])).unwrap()],
            ..synth::JpegSpec::default()
        };
        let name = format!("IMG_{i:05}.jpg");
        std::fs::write(photos.path().join(name), synth::jpeg(&spec).unwrap()).unwrap();
    }
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    assert_eq!(window.app().entries().len(), COUNT);
    window.open_arrange();
    window.unfold("Sort by", "Keywords");
    window.tick("Label Keywords");
    // The worker is held at the first part of its answer: the reading is not done whatever the machine.
    let hold = window.hold.clone();
    hold.arm();
    window.use_it();
    assert!(window.app().sort_status().starts_with("Reading for the sorting"));
    assert!(hold.reached());
    let started = Instant::now();
    hold.release();

    // Meanwhile the user selects photos and tags them: each is served before the reading goes on.
    for step in 1..=5 {
        window.key(Key::ArrowRight);
        let name = format!("IMG_{step:05}.jpg");
        window.until("the photo is read", App::is_read);
        assert_eq!(window.name(), name);
        if step == 1 {
            // The photo was served before the others were read.
            let status = window.app().sort_status();
            assert!(status.starts_with("Reading for the sorting"), "{status}");
        }
    }
    window.tick(&meanwhile);
    window.stage(1);
    let done = |app: &App| app.sort_status() == "Sorted by Keywords";
    window.until("they are sorted", done);
    println!("10,000 photos were read and sorted in {:?}", started.elapsed());
    window.until("they are in order", |app| {
        app.entries()[0].name == "IMG_00000.jpg" && app.entries()[1].name != "IMG_00001.jpg"
    });
    for (place, entry) in window.app().entries().iter().enumerate().step_by(97) {
        let number: usize = entry.name[4..9].parse().unwrap();
        assert_eq!(number * 7919 % COUNT, place, "{}", entry.name);
    }
    // The photo that was tagged is still selected, and on screen.
    assert_eq!(window.app().selection(), [5 * 7919 % COUNT]);
    window.turn_for(Duration::from_millis(100));
    window.until_label("IMG_00005.jpg", &format!("{meanwhile}; no {};", 5 * 7919 % COUNT));

    // Another order.
    window.open_arrange();
    window.tick("Ascending");
    window.use_it();
    window.until("descending", |app| {
        app.sort_status() == "Sorted by Keywords, descending"
    });
    let at = COUNT - 1 - 5 * 7919 % COUNT;
    window.until("the order is there", move |app| app.selection() == [at]);

    // A photo that comes in front of all others leaves the screen at the photos that it shows.
    window.turn_for(Duration::from_millis(100));
    let top = |window: &Window| {
        let label = window.cell_says("IMG_00005.jpg");
        let cell = window.harness.get_by_role_and_label(Role::ListBoxOption, &label);
        cell.rect().top()
    };
    let before = top(&window);
    let row = at / window.app().grid_shape().0;
    put_photo(photos.path(), "new.jpg", 80, &["zz"]);
    window.until("it is in its place", |app| app.entries()[0].name == "new.jpg");
    window.turn_for(Duration::from_millis(100));
    assert_eq!(window.app().selection(), [at + 1]);
    let moved = (at + 1) / window.app().grid_shape().0 - row;
    if moved == 0 {
        assert!((top(&window) - before).abs() < 1.0, "{before}, then {}", top(&window));
    } else {
        assert!(!window.cell_says("IMG_00005.jpg").is_empty());
    }
}

/// Makes the folder `name` in `root` with photos of these names, dates taken (a date and its fraction of a
/// second, in EXIF) and times of their files (seconds since 1970).
/// A photo's name, its date taken with the fraction of a second, and the time of its file.
type Dated<'a> = (&'a str, Option<(&'a str, &'a str)>, u64);

fn dated_folder(root: &Path, name: &str, photos: &[Dated]) -> PathBuf {
    let folder = root.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    for (seed, (photo, taken, seconds)) in (1..).zip(photos) {
        let exif = taken.map(|(date, fraction)| {
            let texts = [
                (synth::DATE_TIME_ORIGINAL, date),
                (synth::SUB_SEC_TIME_ORIGINAL, fraction),
            ];
            synth::exif_texts_segment(&texts).unwrap()
        });
        let spec = synth::JpegSpec {
            width: 160,
            height: 120,
            seed,
            segments: exif.into_iter().collect(),
            ..synth::JpegSpec::default()
        };
        let path = folder.join(format!("{photo}.jpg"));
        std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(*seconds))
            .unwrap();
    }
    folder
}

/// Four photos whose names, dates taken and dates of their files are in three different orders.
fn four_dated(root: &Path) -> PathBuf {
    dated_folder(
        root,
        "dated",
        &[
            ("a", Some(("2024:05:01 10:00:00", "")), 1_300_000_000),
            ("b", Some(("2023:01:01 08:00:00", "")), 1_100_000_000),
            ("c", None, 1_200_000_000),
            ("d", Some(("2024:05:01 10:00:00", "5")), 1_400_000_000),
        ],
    )
}

/// The button of the order: by the name, the date taken or the date of the file, in either
/// direction, and kept for the next start; the larger view and the Fast Tagger go in the order that is shown.
#[test]
fn the_photos_are_sorted_by_date_with_the_button_of_the_order() {
    in_both_looks(|data, theme| {
        let place = tempfile::tempdir().unwrap();
        let photos = four_dated(place.path());
        let mut window = start_in(theme, data, no_folder());
        window.until("the engine is ready", App::is_ready);
        window.open(&photos);
        window.ordered(&["a", "b", "c", "d"]);
        assert_eq!(window.app().sorted_by(), "Name");

        // By the date taken: a fraction of a second decides, and a photo without a date comes last.
        window.click("Sort: Name, ascending");
        window.click_role(Role::RadioButton, "Date taken", Modifiers::NONE);
        window.ordered(&["b", "a", "d", "c"]);
        assert_eq!(window.app().sort_status(), "Sorted by Date taken");
        // Descending, the photo without a date stays last.
        window.click("Sort: Date taken, ascending");
        window.click_role(Role::RadioButton, "Descending", Modifiers::NONE);
        window.ordered(&["d", "a", "b", "c"]);
        assert_eq!(window.app().sort_status(), "Sorted by Date taken, descending");
        assert!(window.says("4 photos · Sorted by Date taken, descending"));

        // The larger view goes from photo to photo in this order.
        window.select("a.jpg");
        window.key_with(Modifiers::COMMAND, Key::O);
        let viewed = |app: &App| app.larger_view().map(|view| view.name);
        window.until("it is open", move |app| viewed(app).as_deref() == Some("a.jpg"));
        window.key(Key::ArrowRight);
        assert_eq!(viewed(window.app()).as_deref(), Some("b.jpg"));
        window.key(Key::ArrowRight);
        assert_eq!(viewed(window.app()).as_deref(), Some("c.jpg"));
        window.key(Key::ArrowLeft);
        window.key(Key::ArrowLeft);
        window.key(Key::ArrowLeft);
        assert_eq!(viewed(window.app()).as_deref(), Some("d.jpg"));
        window.key(Key::Escape);
        window.until("it is closed", move |app| viewed(app).is_none());
        // And so does the Fast Tagger.
        window.select("a.jpg");
        window.key_with(Modifiers::COMMAND, Key::T);
        let tagging = |app: &App| app.fast_tagger().filter(|fast| fast.can_edit);
        window.until("the photo can be tagged", move |app| tagging(app).is_some());
        let fast = tagging(window.app()).unwrap();
        assert_eq!((fast.name.as_str(), fast.position.as_str()), ("a.jpg", "2 of 4"));
        window.click("Next");
        window.until("the next photo", move |app| {
            tagging(app).is_some_and(|fast| fast.name == "b.jpg" && fast.position == "3 of 4")
        });
        window.click("Next");
        window.until("the last photo", move |app| {
            tagging(app).is_some_and(|fast| fast.name == "c.jpg")
        });
        window.key(Key::Escape);
        window.until("it is closed", |app| app.page() == Page::Browse);
        window.ordered(&["d", "a", "b", "c"]);

        // By the date of the file; the direction stays.
        window.click("Sort: Date taken, descending");
        window.click_role(Role::RadioButton, "Date changed", Modifiers::NONE);
        window.ordered(&["d", "a", "c", "b"]);
        assert_eq!(window.app().sort_status(), "Sorted by Date changed, descending");

        // More… is the page, which has the same choice; a date has no terms. The date taken can be a label.
        window.click("Sort: Date changed, descending");
        window.click("More…");
        assert_eq!(window.app().page(), Page::Arrange);
        let by = window.harness.get_by_role_and_label(Role::ComboBox, "Sort by");
        assert_eq!(by.accesskit_node().value().as_deref(), Some("Date changed"));
        let promote = window.harness.get_by_role_and_label(Role::TextInput, "Promote");
        assert!(promote.accesskit_node().is_disabled());
        window.unfold("Then by", "Date taken");
        window.tick("Label Date taken");
        window.use_it();
        window.until_label("d.jpg", "2024-05-01 10:00:00.5");
        window.until_label("b.jpg", "2023-01-01 08:00:00");
        assert_eq!(
            window.app().sort_status(),
            "Sorted by Date changed, Date taken, descending"
        );

        // The next start arranges them the same way.
        drop(window);
        let mut window = start_in(theme, data, no_folder());
        window.open(&photos);
        window.ordered(&["d", "a", "c", "b"]);
        assert!(window.has(Role::Button, "Sort: Date changed, descending"));
        window.until_label("a.jpg", "2024-05-01 10:00:00");
        // Back to the names: the second level stays, as on the page.
        window.click("Sort: Date changed, descending");
        window.click_role(Role::RadioButton, "Ascending", Modifiers::NONE);
        window.click("Sort: Date changed, ascending");
        window.click_role(Role::RadioButton, "Name", Modifiers::NONE);
        window.ordered(&["a", "b", "c", "d"]);
        let arrangement = window.app().arrangement().clone();
        assert_eq!(arrangement.second.map(|level| level.by), Some(SortBy::DateTaken));
        assert_eq!(window.app().sort_status(), "Sorted by File name, Date taken");
    });
}

/// The button of the order by the keyboard alone.
#[test]
fn the_order_is_chosen_by_the_keyboard_with_its_button() {
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let photos = four_dated(place.path());
    let mut window = start(data.path());
    window.open(&photos);
    window.until("the arrangement is known", |app| app.sorted_by() == "Name");
    let focused = |window: &Window| -> String {
        let root = window.harness.root();
        let node = root
            .children_recursive()
            .find(|node| node.accesskit_node().is_focused());
        node.and_then(|node| node.accesskit_node().label()).unwrap_or_default()
    };
    let tab_to = |window: &mut Window, label: &str| {
        let mut seen = Vec::new();
        for _ in 0..40 {
            window.key(Key::Tab);
            seen.push(focused(window));
            if focused(window) == label {
                return;
            }
        }
        panic!("Tab does not come to {label}: {seen:?}");
    };
    tab_to(&mut window, "Sort: Name, ascending");
    window.key(Key::Enter);
    tab_to(&mut window, "Date taken");
    window.key(Key::Space);
    window.ordered(&["b", "a", "d", "c"]);
    tab_to(&mut window, "Sort: Date taken, ascending");
    window.key(Key::Enter);
    tab_to(&mut window, "Descending");
    window.key(Key::Enter);
    window.ordered(&["d", "a", "b", "c"]);
    tab_to(&mut window, "Sort: Date taken, descending");
    window.key(Key::Enter);
    tab_to(&mut window, "More…");
    window.key(Key::Enter);
    assert_eq!(window.app().page(), Page::Arrange);
}

/// 10,000 photos by the date taken and by the date of the file, chosen with the button: read from
/// the head of each photo while the user goes on, as for a field (about 1.1 s for that was measured, in a
/// debug build on Linux).
#[test]
fn ten_thousand_photos_are_sorted_by_their_dates() {
    const COUNT: usize = 10_000;
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    for i in 0..COUNT {
        // Each date once, in another order than the names; the files in the order opposite to the names.
        let value = i * 7919 % COUNT;
        let date = format!(
            "2020:01:01 {:02}:{:02}:{:02}",
            value / 3600,
            value / 60 % 60,
            value % 60
        );
        let texts = [(synth::DATE_TIME_ORIGINAL, date.as_str())];
        let spec = synth::JpegSpec {
            width: 8,
            height: 8,
            seed: 1,
            segments: vec![synth::exif_texts_segment(&texts).unwrap()],
            ..synth::JpegSpec::default()
        };
        let path = photos.path().join(format!("IMG_{i:05}.jpg"));
        std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(2_000_000_000 - i as u64))
            .unwrap();
    }
    let mut window = start(data.path());
    window.open(photos.path());
    assert_eq!(window.app().entries().len(), COUNT);
    window.until("the arrangement is known", |app| app.sorted_by() == "Name");
    // The worker is held at the first part of its answer: the reading is not done whatever the machine.
    let hold = window.hold.clone();
    hold.arm();
    window.click("Sort: Name, ascending");
    window.click_role(Role::RadioButton, "Date taken", Modifiers::NONE);
    assert!(window.app().sort_status().starts_with("Reading for the sorting"));
    assert!(hold.reached());
    let started = Instant::now();
    hold.release();
    // Meanwhile the user goes from photo to photo, and each is served before the reading goes on.
    for step in 1..=3 {
        window.key(Key::ArrowRight);
        window.until("the photo is read", App::is_read);
        assert_eq!(window.name(), format!("IMG_{step:05}.jpg"));
    }
    window.until("they are sorted", |app| app.sort_status() == "Sorted by Date taken");
    println!(
        "10,000 photos were read and sorted by the date taken in {:?}",
        started.elapsed()
    );
    window.until("they are in order", |app| app.entries()[1].name != "IMG_00001.jpg");
    for (place, entry) in window.app().entries().iter().enumerate().step_by(97) {
        let number: usize = entry.name[4..9].parse().unwrap();
        assert_eq!(number * 7919 % COUNT, place, "{}", entry.name);
    }
    assert_eq!(window.name(), "IMG_00003.jpg", "the selected photo stays selected");

    // By the date of the files: the last name first.
    let started = Instant::now();
    window.click("Sort: Date taken, ascending");
    window.click_role(Role::RadioButton, "Date changed", Modifiers::NONE);
    window.until("they are sorted", |app| app.sort_status() == "Sorted by Date changed");
    window.until("they are in order", |app| app.entries()[0].name == "IMG_09999.jpg");
    println!(
        "10,000 photos were sorted by the date of the file in {:?}",
        started.elapsed()
    );
    for (place, entry) in window.app().entries().iter().enumerate().step_by(97) {
        assert_eq!(entry.name, format!("IMG_{:05}.jpg", COUNT - 1 - place));
    }
}

/// Several folders by the date taken: merged, the photos are in one order of dates, and a photo without
/// one is last; in groups, each folder by itself.
#[test]
fn photos_of_several_folders_are_sorted_by_the_date_taken_merged_and_in_groups() {
    let data = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    let x = dated_folder(
        place.path(),
        "x",
        &[
            ("p1", Some(("2024:03:01 12:00:00", "")), 1_000_000_000),
            ("p2", None, 1_000_000_000),
            ("p3", Some(("2022:03:01 12:00:00", "")), 1_000_000_000),
        ],
    );
    let y = dated_folder(
        place.path(),
        "y",
        &[
            ("q1", Some(("2023:03:01 12:00:00", "")), 1_000_000_000),
            ("q2", Some(("2025:03:01 12:00:00", "")), 1_000_000_000),
        ],
    );
    let engine = Engine::open(data.path()).unwrap();
    let by_date = Arrangement {
        first: Level {
            by: SortBy::DateTaken,
            promote: String::new(),
        },
        ..Arrangement::default()
    };
    engine.save_arrangement(&by_date).unwrap();
    drop(engine);
    let mut window = start_with(data.path(), picks_several(std::slice::from_ref(&y)), no_file(), None);
    window.open(&x);
    window.ordered(&["p3", "p1", "p2"]);
    window.open_several();
    window.click("Add Folders…");
    window.until("it is added", |app| app.several().len() == 2);
    window.click("Open these folders");
    window.ordered(&["p3", "q1", "p1", "q2", "p2"]);
    window.tick("Grouped by folder");
    window.ordered(&["p3", "p1", "p2", "q1", "q2"]);
    window.click("Sort: Date taken, ascending");
    window.click_role(Role::RadioButton, "Descending", Modifiers::NONE);
    window.ordered(&["p1", "p3", "p2", "q2", "q1"]);
    window.tick("Grouped by folder");
    window.ordered(&["q2", "p1", "q1", "p3", "p2"]);
}
