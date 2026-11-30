//! The file commands, as FPT has them (SPEC.md §3.2): rename, copy and move to a
//! folder, delete to the trash, the photos for other programs. Every scenario runs in the light and in
//! the dark look.

use super::*;
use eframe::egui::{Pos2, Theme};
use fasttagger::desktop::Desktop;
use fasttagger_core::files::{FileDone, FileOperation};
use std::cell::RefCell;
use std::rc::Rc;

fn in_both_looks(scenario: impl Fn(Theme)) {
    for theme in [Theme::Light, Theme::Dark] {
        eprintln!("the look: {theme:?}");
        scenario(theme);
    }
}

/// A window in this look.
fn start_in_look(theme: Theme, data: &Path, pick_folder: FolderPicker) -> Window {
    let mut window = start_with(data, pick_folder, no_file(), None);
    window.harness.step();
    window.click("Menu");
    let look = if theme == Theme::Light { "Light" } else { "Dark" };
    window.click_role(Role::RadioButton, look, Modifiers::NONE);
    window.key(Key::Escape);
    assert_eq!(window.harness.ctx.theme(), theme);
    window
}

/// What the store holds as pending: the photo and the field.
fn pending_changes(data: &Path) -> Vec<(PathBuf, String)> {
    let mut pending: Vec<(PathBuf, String)> = Engine::open(data)
        .unwrap()
        .pending()
        .unwrap()
        .into_iter()
        .map(|operation| (PathBuf::from(operation.path), operation.field_id))
        .collect();
    pending.sort();
    pending
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

/// What a desktop was asked for, and its answers.
#[derive(Default)]
struct Asked {
    copied: RefCell<Vec<Vec<PathBuf>>>,
    dragged: RefCell<Vec<Vec<PathBuf>>>,
}

impl Window {
    fn names(&self) -> Vec<String> {
        self.app().entries().iter().map(|entry| entry.name.clone()).collect()
    }

    fn until_names(&mut self, wanted: &[&str]) {
        let wanted: Vec<String> = wanted.iter().map(|name| (*name).to_string()).collect();
        self.until("the photos", move |app| {
            app.entries().iter().map(|entry| &entry.name).eq(wanted.iter()) && app.is_read()
        });
    }

    /// The photo, by its name, as a node of the grid.
    fn photo_at(&self, name: &str) -> Pos2 {
        let label = self.cell_says(name);
        assert!(!label.is_empty(), "the photo {name} is not on screen");
        self.harness
            .get_by_role_and_label(Role::ListBoxOption, &label)
            .rect()
            .center()
    }

    fn right_click_photo(&mut self, name: &str) {
        let label = self.cell_says(name);
        assert!(!label.is_empty(), "the photo {name} is not on screen");
        self.harness
            .get_by_role_and_label(Role::ListBoxOption, &label)
            .click_secondary();
        for _ in 0..4 {
            self.harness.step();
        }
    }

    /// A right click on a photo opens the menu, and a line of it is chosen.
    fn photo_command(&mut self, photo: &str, command: &str) {
        self.right_click_photo(photo);
        assert!(self.app().is_filing(), "the menu is open");
        self.click(command);
    }

    /// Waits until a file command has ended and its question is closed. The status line.
    fn filed(&mut self) -> String {
        // Without a selected photo nothing is read.
        self.until("the command ended", |app| {
            !app.is_filing() && !app.is_writing() && (app.is_read() || app.selection().is_empty())
        });
        self.app().write_status().to_string()
    }

    /// Waits until a photo says this of itself: the marks come with the worker's next indicators.
    fn until_cell(&mut self, name: &str, says: &str) {
        let since = Instant::now();
        while self.cell_says(name) != says {
            assert!(since.elapsed() < WAIT, "{name} says {:?}", self.cell_says(name));
            self.turn_for(Duration::from_millis(5));
        }
    }

    /// Waits until a question says why it did not take what was typed.
    fn until_files_note(&mut self, part: &'static str) {
        self.until(part, move |app| app.files_note().contains(part));
        assert!(self.says(part), "the question says it");
    }

    /// Every photo selected, from the keyboard of the grid.
    fn select_every(&mut self, count: usize) {
        self.key(Key::Escape);
        self.key_with(Modifiers::COMMAND, Key::A);
        self.until("all are selected and read", move |app| {
            app.selection().len() == count && app.is_read()
        });
    }

    /// Types keywords that are in no list and stages them.
    fn stage_keywords(&mut self, text: &str, pending: usize) {
        self.type_keywords(text);
        self.stage(pending);
    }
}

#[test]
fn a_photo_is_renamed_from_the_menu_and_with_f2_stays_selected_and_its_pending_change_goes_along() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.choose_for("keywords");
        window.open(photos.path());
        let original = read(&photos.path().join("IMG_00002.jpg"));

        // Typed and not staged: it is staged first, and goes along.
        window.select("IMG_00002.jpg");
        window.type_keywords("typed");
        window.photo_command("IMG_00002.jpg", "Rename…");
        assert_eq!(window.app().files_title(), "Rename IMG_00002.jpg");
        assert_eq!(window.box_holds("New name"), "IMG_00002");
        assert!(window.says(".jpg"), "the extension stays");
        window.all_are_named("the question of a new name");
        window.until("what was typed is staged", |app| app.pending_count() == 1);
        // Nothing under the question is reached through it, and Esc gives it up.
        window.key(Key::ArrowLeft);
        window.key_with(Modifiers::COMMAND, Key::O);
        assert_eq!(window.app().selection(), [1]);
        assert_eq!(window.app().page(), Page::Browse);
        window.key(Key::Escape);
        assert!(!window.app().is_filing());
        assert_eq!(window.names(), ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"]);

        // F2 begins it too, and the name is selected: what is typed takes its place. A name that is taken
        // is asked for again, with the reason and what was typed.
        window.key(Key::F2);
        assert!(window.app().is_filing());
        assert_eq!(window.focused(), "New name");
        window.text("IMG_00001");
        assert_eq!(window.box_holds("New name"), "IMG_00001");
        window.key(Key::Enter);
        window.until_files_note("already");
        assert_eq!(window.box_holds("New name"), "IMG_00001");
        window.type_into("New name", "zoo: 1");
        window.key(Key::Enter);
        window.until_files_note("character :");
        window.type_into("New name", "zoo 1");
        window.click("Rename");
        assert_eq!(window.filed(), "1 photo was renamed.");
        window.until_names(&["IMG_00001.jpg", "IMG_00003.jpg", "zoo 1.jpg"]);
        // It is selected still, with what is staged for it, and the pending change is of its new path.
        let renamed = photos.path().join("zoo 1.jpg");
        assert_eq!(window.app().selection(), [2]);
        window.until("its staged change is shown", |app| {
            app.is_read() && app.pending_count() == 1
        });
        window.until_cell("zoo 1.jpg", "zoo 1.jpg, staged, not written");
        assert_eq!(read(&renamed), original, "a rename changes nothing in the photo");
        assert!(!photos.path().join("IMG_00002.jpg").exists());
        assert_eq!(
            pending_changes(data.path()),
            [(renamed.clone(), "keywords".to_string())]
        );
        window.until("its picture is there", |app| app.has_picture(2));
        assert_eq!(window.write(), "1 photo written.");
        assert_ne!(read(&renamed), original);

        // Several, one after the other, as in FPT; giving up the second leaves the first renamed.
        window.click_photo("IMG_00001.jpg", Modifiers::NONE);
        window.click_photo("IMG_00003.jpg", Modifiers::COMMAND);
        window.until("both are read", |app| app.selection() == [0, 1] && app.is_read());
        window.photo_command("IMG_00003.jpg", "Rename…");
        assert_eq!(window.app().files_title(), "Rename IMG_00001.jpg (1 of 2)");
        window.text("a");
        window.key(Key::Enter);
        window.until("the second is asked for", |app| {
            app.files_title() == "Rename IMG_00003.jpg (2 of 2)"
        });
        window.until_names(&["a.jpg", "IMG_00003.jpg", "zoo 1.jpg"]);
        assert_eq!(window.app().selection(), [0, 1]);
        assert_eq!(window.box_holds("New name"), "IMG_00003");
        window.click("Cancel");
        assert!(!window.app().is_filing());
        assert_eq!(window.names(), ["a.jpg", "IMG_00003.jpg", "zoo 1.jpg"]);
        assert!(photos.path().join("a.jpg").exists());

        // The photo that was written is restored under its new name.
        window.select("zoo 1.jpg");
        window.until("it can be restored", App::can_restore_last);
        window.click("Menu");
        window.click("Restore last write");
        window.until("it is restored", |app| !app.is_writing() && app.is_read());
        assert_eq!(read(&renamed), original);
    });
}

/// The picture of a photo can be asked for under its old name after the rename, while the window still
/// lists it so (the revisions came late, or the decoders were slow): that fails, as the file is not
/// there. The failure is of the old name: under the new one the picture is asked for again.
#[test]
fn a_picture_that_failed_under_the_old_name_is_asked_for_again_under_the_new_one() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    // The decoders are slow: none reads the first photo until it has been renamed. (Where the folder
    // gives the revisions with the names, on Windows, its pictures are asked for as soon as it is listed;
    // elsewhere when the revisions come.)
    window.pictures.shut_at(
        |seen| matches!(seen, Seen::Picture(key) if key.path.file_name().is_some_and(|name| name == "IMG_00001.jpg")),
    );
    // The indexer lists the folder again only after the rename.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Folder(FolderEvent::Revisions { .. })));
    window.open(photos.path());
    window.until_held("the indexer has read the revisions");
    assert!(!window.app().has_picture(0));
    window.photo_command("IMG_00001.jpg", "Rename…");
    window.type_into("New name", "zoo 1");
    window.click("Rename");
    assert_eq!(window.filed(), "1 photo was renamed.");
    assert!(photos.path().join("zoo 1.jpg").exists());
    // The revisions come, and the pictures are asked for under the names of the listing, which the
    // indexer has not listed again yet.
    window
        .hold
        .move_to(|seen| matches!(seen, Seen::Folder(FolderEvent::Changed { .. })));
    let gate = window.pictures.clone();
    window.until("a decoder starts on the old name", move |_| gate.waiting() > 0);
    window.pictures.open();
    window.until("the old name cannot be shown", |app| {
        app.picture_failure(0).is_some() && app.has_picture(1) && app.has_picture(2)
    });
    window.until_held("the indexer has listed the folder again");
    window.hold.release();
    window.until_names(&["IMG_00002.jpg", "IMG_00003.jpg", "zoo 1.jpg"]);
    assert_eq!(window.app().picture_failure(2), None, "what failed under the old name");
    window.until("its picture is there", |app| app.has_picture(2));
    assert_eq!(window.app().picture_failure(2), None);
    assert_eq!(window.cell_says("zoo 1.jpg"), "zoo 1.jpg");
}

#[test]
fn photos_are_copied_and_moved_to_a_folder_nothing_is_overwritten_and_a_refusal_says_why() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let target = tempfile::tempdir().unwrap();
        let chosen = target.path().to_path_buf();
        let picker: FolderPicker = Box::new(move |request, done| {
            assert!(!request.several);
            done(vec![chosen.clone()]);
        });
        let mut window = start_in_look(theme, data.path(), picker);
        window.choose_for("keywords");
        window.open(photos.path());
        let bytes: Vec<Vec<u8>> = window.app().entries().iter().map(|entry| read(&entry.path)).collect();

        // A right click on a photo that is not selected selects it: the menu is about that one.
        window.right_click_photo("IMG_00003.jpg");
        assert_eq!(window.app().selection(), [2]);
        assert_eq!(window.app().files_title(), "IMG_00003.jpg");
        window.all_are_named("the menu of a photo");
        // A click beside the menu closes it, and does nothing else.
        let beside = window.photo_at("IMG_00001.jpg");
        window.harness.hover_at(beside);
        window.harness.drag_at(beside);
        window.harness.drop_at(beside);
        window.turn_for(Duration::from_millis(30));
        assert!(!window.app().is_filing());
        assert_eq!(window.app().selection(), [2]);

        window.photo_command("IMG_00003.jpg", "Copy to…");
        assert_eq!(window.app().files_title(), "Copy IMG_00003.jpg to this folder");
        // A folder that is none is asked for again, with the reason.
        window.type_into("Folder", "/no such folder");
        window.key(Key::Enter);
        window.until("the reason", |app| !app.files_note().is_empty());
        assert!(window.app().is_filing());
        window.click("Choose…");
        let target_text = target.path().to_string_lossy().into_owned();
        assert_eq!(window.box_holds("Folder"), target_text);
        assert_eq!(window.app().files_note(), "");
        window.all_are_named("the question of a folder");
        window.click("Copy");
        assert_eq!(window.filed(), "1 photo was copied.");
        assert_eq!(read(&target.path().join("IMG_00003.jpg")), bytes[2]);
        assert_eq!(window.names().len(), 3);

        // All of them into the folder where one is already: it stays, the others go. The folder is the
        // one that was used last, and what is staged goes with the photos.
        window.select_every(3);
        window.stage_keywords("+++glacier", 3);
        window.photo_command("IMG_00002.jpg", "Move to…");
        assert_eq!(window.box_holds("Folder"), target_text);
        window.click("Move");
        assert_eq!(
            window.filed(),
            "2 photos were moved. 1 photo was not: see the result per photo."
        );
        window.until_names(&["IMG_00003.jpg"]);
        assert_eq!(window.app().selection(), [0]);
        for (index, name) in ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"].iter().enumerate() {
            assert_eq!(read(&target.path().join(name)), bytes[index], "{name}");
        }
        assert_eq!(
            read(&photos.path().join("IMG_00003.jpg")),
            bytes[2],
            "nothing was overwritten"
        );
        let mut wanted = vec![
            (target.path().join("IMG_00001.jpg"), "keywords".to_string()),
            (target.path().join("IMG_00002.jpg"), "keywords".to_string()),
            (photos.path().join("IMG_00003.jpg"), "keywords".to_string()),
        ];
        wanted.sort();
        assert_eq!(
            pending_changes(data.path()),
            wanted,
            "the pending changes are where the photos are"
        );
        window.click("Result per photo");
        assert!(window.says("Result of the move (3 photos)"));
        let results = window.app().results();
        assert_eq!((results[0].outcome, results[0].ok), ("Moved", true));
        assert_eq!((results[2].outcome, results[2].ok), ("Refused", false));
        window.all_are_named("the result of a move");
        window.click("Back to the photos");

        // Written where they are now.
        assert_eq!(window.write(), "3 photos written.");
        window.open(target.path());
        window.until_names(&["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"]);
        let elsewhere = tempfile::tempdir().unwrap();
        let reader = Engine::open(elsewhere.path()).unwrap();
        let view = reader.view(&target.path().join("IMG_00001.jpg")).unwrap();
        assert!(view.text("keywords").contains("glacier"));
    });
}

#[test]
fn photos_are_deleted_to_the_trash_after_a_question_and_one_with_a_pending_change_stays() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        let contents: Vec<_> = names_in(photos.path())
            .iter()
            .map(|name| read(&photos.path().join(name)))
            .collect();
        let in_real_trash = real_trash::holding(photos.path(), &contents);
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.choose_for("keywords");
        window.open(photos.path());
        let original = read(&first);
        window.stage_keywords("+++glacier", 1);
        window.select_every(3);
        window.key(Key::Delete);
        assert!(window.app().is_filing());
        assert_eq!(window.app().files_title(), "Move these 3 photos to the trash?");
        for name in ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"] {
            assert!(window.says(name), "the question names {name}");
        }
        window.all_are_named("the question before a deletion");
        // Nothing happens until it is confirmed.
        window.key(Key::Escape);
        assert!(!window.app().is_filing());
        window.turn_for(Duration::from_millis(200));
        assert_eq!(window.names().len(), 3);
        window.photo_command("IMG_00002.jpg", "Delete…");
        window.click("Move to the trash");
        assert_eq!(
            window.filed(),
            "2 photos were moved to the trash. 1 photo was not: see the result per photo."
        );
        window.until_names(&["IMG_00001.jpg"]);
        assert_eq!(read(&first), original);
        let refused = window.app().results().iter().find(|row| !row.ok).unwrap();
        assert!(refused.path.ends_with("IMG_00001.jpg"));
        assert!(refused.reason.contains("pending changes"), "{}", refused.reason);
        // The window tests have a trash of their own.
        assert!(data.path().join("Trash/files/IMG_00002.jpg").exists());
        assert!(data.path().join("Trash/info/IMG_00003.jpg.trashinfo").exists());

        // Without its pending change it goes too, and the window shows an empty folder.
        window.open_pending(1);
        window.click("Delete all changes");
        window.until("nothing is pending", |app| app.pending_count() == 0);
        window.click("Back to the photos");
        window.photo_command("IMG_00001.jpg", "Delete…");
        assert_eq!(window.app().files_title(), "Move this photo to the trash?");
        window.click("Move to the trash");
        assert_eq!(window.filed(), "1 photo was moved to the trash.");
        window.until("the folder is empty", |app| app.entries().is_empty());
        assert!(
            window.says("No photos in this folder"),
            "{}",
            window.app().folder_status()
        );
        // All three are in the test's own trash, and none in the user's.
        for name in ["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"] {
            assert!(data.path().join("Trash/files").join(name).exists(), "{name}");
        }
        real_trash::assert_untouched(photos.path(), &contents, in_real_trash);
    });
}

#[test]
fn selected_photos_go_onto_the_clipboard_and_are_dragged_out_and_a_click_still_selects() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let asked = Rc::new(Asked::default());
        let (copying, dragging) = (asked.clone(), asked.clone());
        let desktop = Desktop {
            copy: Rc::new(move |files| {
                copying.copied.borrow_mut().push(files.to_vec());
                match files.len() {
                    3 => Err("the clipboard is closed".to_string()),
                    _ => Ok(()),
                }
            }),
            drag: Some(Rc::new(move |files| {
                dragging.dragged.borrow_mut().push(files.to_vec());
                Ok(())
            })),
            hand: Rc::new(|_, _| Err("nothing is started in this test".to_string())),
        };
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.harness.state_mut().set_desktop(desktop);
        window.open(photos.path());
        let all: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();

        // Ctrl-C in the grid takes the photos; in an entry box it takes text, as ever.
        window.select("IMG_00002.jpg");
        window.key_with(Modifiers::COMMAND, Key::C);
        assert_eq!(*asked.copied.borrow(), [vec![all[1].clone()]]);
        assert!(window.app().write_status().contains("can be pasted"));
        window.go_into("Keywords that are in no list");
        window.key_with(Modifiers::COMMAND, Key::C);
        assert_eq!(asked.copied.borrow().len(), 1);
        window.photo_command("IMG_00002.jpg", "Copy for another program");
        assert!(!window.app().is_filing());
        assert_eq!(asked.copied.borrow().len(), 2);
        window.select_every(3);
        window.key_with(Modifiers::COMMAND, Key::C);
        assert_eq!(window.app().write_status(), "Not copied: the clipboard is closed");

        // A drag that begins on one of several selected photos takes all of them, and they stay selected.
        let far = Pos2::new(700.0, 820.0);
        let drag = |window: &mut Window, from: Pos2| {
            window.harness.hover_at(from);
            window.harness.drag_at(from);
            window.harness.step();
            window.harness.hover_at(from + eframe::egui::vec2(4.0, 3.0));
            window.harness.step();
            window.harness.hover_at(far);
            window.harness.step();
            window.harness.drop_at(far);
            window.turn_for(Duration::from_millis(20));
        };
        let from = window.photo_at("IMG_00002.jpg");
        drag(&mut window, from);
        assert_eq!(*asked.dragged.borrow(), std::slice::from_ref(&all));
        assert_eq!(window.app().selection(), [0, 1, 2]);
        // A press on one that is not selected selects it first, as a click does.
        window.click_photo("IMG_00001.jpg", Modifiers::NONE);
        assert_eq!(window.app().selection(), [0]);
        let from = window.photo_at("IMG_00003.jpg");
        drag(&mut window, from);
        assert_eq!(asked.dragged.borrow().last().unwrap(), &[all[2].clone()]);
        assert_eq!(window.app().selection(), [2]);
        // With Ctrl or Shift the photos are selected, and nothing is dragged.
        let before = asked.dragged.borrow().len();
        window.click_photo("IMG_00001.jpg", Modifiers::COMMAND);
        assert_eq!(window.app().selection(), [0, 2]);
        // A click on one of several selected photos selects it alone, as before.
        window.click_photo("IMG_00001.jpg", Modifiers::NONE);
        assert_eq!(window.app().selection(), [0]);
        assert_eq!(asked.dragged.borrow().len(), before);
        for (path, wanted) in all.iter().zip(["IMG_00001.jpg", "IMG_00002.jpg", "IMG_00003.jpg"]) {
            assert!(path.ends_with(wanted) && path.exists(), "the photos stay");
        }
    });
}

#[test]
fn a_photo_that_is_moved_from_one_open_folder_to_another_stays_selected() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let place = tempfile::tempdir().unwrap();
        let (a, b) = (place.path().join("a"), place.path().join("b"));
        for (folder, photos) in [(&a, &["p1.jpg", "p3.jpg"][..]), (&b, &["p2.jpg"])] {
            std::fs::create_dir(folder).unwrap();
            for (seed, photo) in (1..).zip(photos) {
                put_photo(folder, photo, seed, &[]);
            }
        }
        let both = vec![a.clone(), b.clone()];
        let picker: FolderPicker = Box::new(move |_, done| done(both.clone()));
        let mut window = start_in_look(theme, data.path(), picker);
        window.choose_for("keywords");
        window.open(&a);
        let folder = {
            let mut buttons = window.harness.query_all_by_role(Role::Button);
            let named = buttons.find_map(|node| node.accesskit_node().label().filter(|l| l.starts_with("Folder: ")));
            named.expect("the button of the folder is there")
        };
        window.click(&folder);
        window.click("Several Folders…");
        window.click("Add Folders…");
        window.until("they are added", |app| app.several().len() == 2);
        window.click("Open these folders");
        window.until_names(&["p1.jpg", "p2.jpg", "p3.jpg"]);
        window.select("p3.jpg");
        window.stage_keywords("glacier", 1);
        window.photo_command("p3.jpg", "Move to…");
        window.type_into("Folder", b.to_str().unwrap());
        window.click("Move");
        assert_eq!(window.filed(), "1 photo was moved.");
        // It is in the other folder, and still selected with what is staged for it.
        let there = b.join("p3.jpg");
        let wanted = there.clone();
        window.until("it is in the other folder", move |app| {
            app.entries().iter().any(|entry| entry.path == wanted)
        });
        window.until_names(&["p1.jpg", "p2.jpg", "p3.jpg"]);
        assert_eq!(window.app().selection(), [2]);
        window.until_cell("p3.jpg", "p3.jpg, staged, not written");
        assert_eq!(pending_changes(data.path()), [(there, "keywords".to_string())]);
    });
}

#[test]
fn photos_that_a_search_found_are_renamed_moved_and_deleted_in_the_grid() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        for (seed, folder, name, keywords) in [
            (1, "a", "one.jpg", &["dog"][..]),
            (2, "b", "two.jpg", &["dog", "cat"]),
            (3, "b", "three.jpg", &["cat"]),
        ] {
            let folder = root.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            put_photo(&folder, name, seed, keywords);
        }
        {
            let mut engine = Engine::open(data.path()).unwrap();
            let settings = Settings {
                repositories: vec![root.path().to_string_lossy().into_owned()],
                ..Settings::default()
            };
            let fields = engine.fields().to_vec();
            engine.save_configuration(fields, settings, "user").unwrap();
        }
        let target = tempfile::tempdir().unwrap();
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.click("Search Metadata");
        window.click("Update Index");
        window.until("the index is made", |app| {
            app.searching().update_note().contains("The index holds 3 photos") && !app.searching().is_updating()
        });
        window.go_into("Search Keywords");
        window.text("dog");
        window.key(Key::Enter);
        window.until("they are found", |app| {
            app.searching().note().contains("2 photos found")
        });
        window.click("View the Photos");
        window.until_names(&["one.jpg", "two.jpg"]);

        // A renamed photo has its new name in the grid, and stays selected.
        window.select("one.jpg");
        window.photo_command("one.jpg", "Rename…");
        window.type_into("New name", "eins");
        window.click("Rename");
        assert_eq!(window.filed(), "1 photo was renamed.");
        window.until_names(&["eins.jpg", "two.jpg"]);
        assert_eq!(window.app().selection(), [0]);
        assert!(root.path().join("a/eins.jpg").exists());

        // A moved one is still one of them, where it is now.
        window.photo_command("eins.jpg", "Move to…");
        window.type_into("Folder", target.path().to_str().unwrap());
        window.click("Move");
        assert_eq!(window.filed(), "1 photo was moved.");
        let there = target.path().join("eins.jpg");
        let wanted = there.clone();
        window.until("it is where it is now", move |app| {
            app.entries().iter().any(|entry| entry.path == wanted)
        });
        window.until_names(&["eins.jpg", "two.jpg"]);
        assert!(there.exists());

        // One in the trash is none of them any more.
        window.photo_command("two.jpg", "Delete…");
        window.click("Move to the trash");
        assert_eq!(window.filed(), "1 photo was moved to the trash.");
        window.until_names(&["eins.jpg"]);
    });
}

/// A rename that was cut off after the photo had its new name, and before the records followed it.
#[test]
fn a_rename_that_was_interrupted_is_settled_at_the_start_and_the_window_says_so() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        {
            let mut engine = Engine::open(data.path()).unwrap();
            engine.set_fault(Some(Box::new(|at| match at {
                Step::MoveDone => Err(Error::internal("stopped by the test")),
                _ => Ok(()),
            })));
            let rename = FileOperation::Rename {
                photo: first.clone(),
                stem: "lake".to_string(),
            };
            let report = engine
                .file_operation(&rename, &AtomicBool::new(false), &mut |_| {})
                .unwrap();
            assert!(matches!(report.files[0].1, FileDone::Interrupted { .. }), "{report:?}");
        }
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.until("the note about it", |app| {
            app.notices().iter().any(|notice| notice.about == About::Moves)
        });
        assert!(window.says("Interrupted renames and moves were settled. IMG_00001.jpg:"));
        window.all_are_named("the note about interrupted moves");
        // It is under its new name, and can be renamed again.
        window.open(photos.path());
        window.until_names(&["IMG_00002.jpg", "IMG_00003.jpg", "lake.jpg"]);
        window.select("lake.jpg");
        window.key(Key::F2);
        window.text("river");
        window.key(Key::Enter);
        assert_eq!(window.filed(), "1 photo was renamed.");
        window.until_names(&["IMG_00002.jpg", "IMG_00003.jpg", "river.jpg"]);
    });
}

#[test]
fn a_long_file_command_is_stopped_and_the_photos_that_were_not_begun_stay() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let photos = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        synth::write_folder(photos.path(), 400, 0).unwrap();
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.open(photos.path());
        window.select_every(400);
        // From the keyboard: Shift-F10 opens the menu at the photo that the keyboard is on.
        window.key_with(Modifiers::SHIFT, Key::F10);
        assert!(window.app().is_filing());
        assert_eq!(window.app().files_title(), "400 photos");
        // The first line is FPT's first, Rotate left.
        assert_eq!(window.focused(), "Rotate left", "the first line of the menu");
        window.click("Move to…");
        window.type_into("Folder", target.path().to_str().unwrap());
        // The worker is held when it has moved the first photo.
        window
            .hold
            .arm_at(|seen| matches!(seen, Seen::Worker(Evt::Progress { .. })));
        window.key(Key::Enter);
        window.until_held("the worker moves photos");
        assert!(window.app().is_filing() && window.app().is_writing());
        assert!(window.has(Role::Button, "Stop"));
        window.all_are_named("a running file command");
        // While it runs, nothing else is begun: the grid under it is not reached.
        let selection = window.app().selection();
        window.key(Key::Home);
        window.key(Key::F2);
        assert_eq!(window.app().selection(), selection);
        window.click("Stop");
        window.hold.release();
        assert_eq!(
            window.filed(),
            "1 photo was moved. Stopped: 399 photos were not started."
        );
        window.until("the moved one is gone", |app| app.entries().len() == 399);
        let photos_in = |folder: &Path| fasttagger_core::thumbs::list_folder(folder).unwrap().entries.len();
        assert_eq!((photos_in(photos.path()), photos_in(target.path())), (399, 1));
        let skipped = window
            .app()
            .results()
            .iter()
            .filter(|row| row.outcome == "Not started")
            .count();
        assert_eq!(skipped, 399);
    });
}

/// Rotate left and Rotate right (SPEC.md §3.2) are the first two lines of the menu, and
/// Ctrl-Shift-L and Ctrl-Shift-R: a turn is staged, the grid shows the photo turned at once, the file stays
/// as it is until Write, and after it the photo holds the orientation of the turns.
#[test]
fn a_photo_is_turned_from_the_menu_and_with_the_keys_and_written() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        let mut window = start_in_look(theme, data.path(), no_folder());
        window.open(photos.path());
        let original = read(&first);
        window.select("IMG_00001.jpg");
        window.until("its picture is there", |app| app.picture_size(0).is_some());
        assert_eq!(window.app().picture_size(0).map(|[w, h]| w > h), Some(true));

        window.photo_command("IMG_00001.jpg", "Rotate right");
        window.until("the turn is staged", |app| app.write_status() != "Turning…");
        assert_eq!(
            window.app().write_status(),
            "1 photo turned right: staged, not written."
        );
        window.until("one turn is pending", |app| app.pending_count() == 1);
        window.until("the photo is shown turned", |app| {
            app.picture_size(0).is_some_and(|[w, h]| h > w)
        });
        assert_eq!(
            pending_changes(data.path()),
            [(first.clone(), "~orientation".to_string())]
        );
        assert_eq!(read(&first), original, "a turn is staged, not written");

        // Two turns to the left with the keys: the photo is shown turned the other way.
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::L);
        window.until("two turns are pending", |app| app.pending_count() == 2);
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::L);
        window.until("three turns are pending", |app| app.pending_count() == 3);
        window.until("the photo is shown turned left", |app| {
            app.picture_size(0).is_some_and(|[w, h]| h > w)
        });
        assert_eq!(read(&first), original);

        assert_eq!(window.write(), "1 photo written.");
        let written = read(&first);
        let at = written.windows(6).position(|w| w == b"Exif\0\0").unwrap() + 6;
        assert_eq!(fasttagger_core::jpeg::exif_facts(&written[at..]).orientation, Some(8));
        window.until("the written photo is shown turned", |app| {
            app.picture_size(0).is_some_and(|[w, h]| h > w)
        });
    });
}
