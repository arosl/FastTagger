//! The menu of photos and the keys of the window, with commands that FPT's menu does not have: Show in
//! folder, Open with the default program, Copy path, copying and pasting keywords, and the list of the keys
//! that F1 opens. Every scenario runs in the light and in the dark look. The desktop of the window is the
//! test's: no file manager and no other program is started.

use super::settings::{in_both_looks, start_in};
use super::*;
use eframe::egui::{OutputCommand, Theme};
use fasttagger::desktop::Desktop;
use fasttagger::menu_bar::{Bar, Item as MenuItem};
use fasttagger::reveal::Request;
use fasttagger_core::model::EditAction;
use std::cell::RefCell;
use std::rc::Rc;

/// What the system was asked for.
type Asked = Rc<RefCell<Vec<Request>>>;

/// A desktop that answers every request with `answer`, at once, and keeps the requests.
fn desktop(answer: fn(&Request) -> Result<(), String>) -> (Desktop, Asked) {
    let asked: Asked = Rc::default();
    let keep = asked.clone();
    let desktop = Desktop {
        copy: Rc::new(|_| Ok(())),
        drag: None,
        hand: Rc::new(move |request, done| {
            done(answer(&request));
            keep.borrow_mut().push(request);
            Ok(())
        }),
    };
    (desktop, asked)
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

impl Window {
    fn menu_at(&mut self, name: &str) {
        let label = self.cell_says(name);
        assert!(!label.is_empty(), "the photo {name} is not on screen");
        self.harness
            .get_by_role_and_label(Role::ListBoxOption, &label)
            .click_secondary();
        for _ in 0..4 {
            self.harness.step();
        }
        assert!(self.app().is_filing(), "the menu is open");
    }

    /// A line of the menu of a photo.
    fn menu_command(&mut self, name: &str, command: &str) {
        self.menu_at(name);
        self.click(command);
        assert!(!self.app().is_filing(), "the menu is closed");
    }

    fn until_status(&mut self, status: &str) {
        let wanted = status.to_string();
        self.until(status, move |app| app.write_status() == wanted);
    }
}

#[test]
fn a_photo_is_shown_in_its_folder_opened_with_its_program_and_its_path_copied_and_nothing_starts_unasked() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        let (desktop, asked) = desktop(|request| match request {
            Request::ShowInFolder { .. } => Ok(()),
            Request::Open(_) => Err("no program is set for this type of file".to_string()),
        });
        window.harness.state_mut().set_desktop(desktop);
        window.open(photos.path());
        let all: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();
        let bytes: Vec<Vec<u8>> = all.iter().map(|path| read(path)).collect();
        window.select("IMG_00002.jpg");
        window.turn_for(Duration::from_millis(30));
        assert!(asked.borrow().is_empty(), "nothing is asked for unasked");

        window.menu_at("IMG_00002.jpg");
        window.all_are_named("the menu of a photo");
        for line in [
            "Show in folder",
            "Open with the default program",
            "Copy path",
            "Copy keywords",
        ] {
            assert!(window.enabled(line), "{line}");
        }
        assert!(!window.enabled("Paste keywords"), "nothing was copied");
        window.click("Show in folder");
        window.until_status("IMG_00002.jpg is shown in its folder.");
        assert_eq!(
            *asked.borrow(),
            [Request::ShowInFolder {
                folder: photos.path().to_path_buf(),
                photos: vec![all[1].clone()],
            }]
        );

        // Of several selected photos, the one that was right-clicked comes first, with the others of its
        // folder; its program opens the one photo.
        window.key(Key::Escape);
        window.key_with(Modifiers::COMMAND, Key::A);
        window.until("all are read", |app| app.selection().len() == 3 && app.is_read());
        window.menu_command("IMG_00003.jpg", "Show in folder");
        // The request holds all three. On Linux the plan marks the focused one alone, because GNOME Files opens
        // one window for each photo of a call; so the status line names it alone.
        window.until_status(if cfg!(any(windows, target_os = "macos")) {
            "3 photos are shown in their folder."
        } else {
            "IMG_00003.jpg is shown in its folder."
        });
        assert_eq!(
            asked.borrow()[1],
            Request::ShowInFolder {
                folder: photos.path().to_path_buf(),
                photos: vec![all[2].clone(), all[0].clone(), all[1].clone()],
            }
        );
        window.menu_command("IMG_00001.jpg", "Open with the default program");
        window.until_status("Not opened: no program is set for this type of file.");
        assert_eq!(asked.borrow()[2], Request::Open(all[0].clone()));

        // The keys do the same, at the photo that the keyboard is on; Ctrl-Shift-O is not Ctrl-O.
        window.key(Key::End);
        window.until("one is selected", |app| app.selection() == [2]);
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::O);
        assert!(window.app().larger_view().is_none(), "Ctrl-Shift-O is not Ctrl-O");
        assert_eq!(asked.borrow().last(), Some(&Request::Open(all[2].clone())));
        window.key_with(Modifiers::COMMAND, Key::R);
        assert_eq!(
            asked.borrow().last(),
            Some(&Request::ShowInFolder {
                folder: photos.path().to_path_buf(),
                photos: vec![all[2].clone()],
            })
        );
        assert_eq!(asked.borrow().len(), 5);

        // Copy path: one path per line, as text.
        window.menu_command("IMG_00003.jpg", "Copy path");
        assert_eq!(window.app().copied_text(), all[2].to_string_lossy());
        assert_eq!(window.app().write_status(), "The path of IMG_00003.jpg was copied.");
        window.key_with(Modifiers::COMMAND, Key::A);
        window.until("all are read", |app| app.selection().len() == 3 && app.is_read());
        // One frame with the press, so that its output is the one that is looked at.
        window.harness.event(Event::Key {
            key: Key::P,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        });
        window.harness.step();
        let lines: Vec<String> = all.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        let commands = &window.harness.output().platform_output.commands;
        let copied = commands.iter().find_map(|command| match command {
            OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
        assert_eq!(
            copied,
            Some(lines.join("\n")),
            "the clipboard of the system is given the paths"
        );
        assert_eq!(window.app().write_status(), "The paths of 3 photos were copied.");
        assert_eq!(asked.borrow().len(), 5, "copying starts nothing");
        for (path, bytes) in all.iter().zip(&bytes) {
            assert_eq!(&read(path), bytes, "the photos are as they were");
        }
        assert_eq!(window.app().pending_count(), 0);
    });
}

#[test]
fn a_request_that_cannot_be_begun_says_why() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    let desktop = Desktop {
        copy: Rc::new(|_| Ok(())),
        drag: None,
        hand: Rc::new(|_, _| Err("no thread can be started".to_string())),
    };
    window.harness.state_mut().set_desktop(desktop);
    window.open(photos.path());
    window.select("IMG_00001.jpg");
    window.key_with(Modifiers::COMMAND, Key::R);
    assert_eq!(
        window.app().write_status(),
        "Not shown in a folder: no thread can be started."
    );
}

#[test]
fn keywords_are_copied_from_a_photo_and_pasted_onto_others_as_a_staged_change() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        let (desktop, asked) = desktop(|_| Ok(()));
        window.harness.state_mut().set_desktop(desktop);
        window.choose_for("keywords");
        window.open(photos.path());
        let all: Vec<PathBuf> = window.app().entries().iter().map(|entry| entry.path.clone()).collect();
        let bytes: Vec<Vec<u8>> = all.iter().map(|path| read(path)).collect();

        // A photo without keywords has nothing to copy.
        window.select("IMG_00003.jpg");
        window.menu_command("IMG_00003.jpg", "Copy keywords");
        window.until_status("IMG_00003.jpg has no keywords to copy.");
        assert_eq!(window.app().copied_keywords(), None);

        // The focused photo's keywords, by the menu: of several selected, the one that was right-clicked.
        window.key_with(Modifiers::COMMAND, Key::A);
        window.until("all are read", |app| app.selection().len() == 3 && app.is_read());
        window.menu_command("IMG_00001.jpg", "Copy keywords");
        window.until_status("1 keyword of IMG_00001.jpg was copied: river");
        assert_eq!(window.app().copied_keywords(), Some(&["river".to_string()][..]));
        assert_eq!(window.app().copied_text(), "river");

        // Pasted onto the selected photos: staged, not written. The one that holds it already is unchanged.
        window.menu_at("IMG_00002.jpg");
        assert!(window.enabled("Paste keywords"));
        window.click("Paste keywords");
        window.until_status("The keywords were staged for 2 photos, not written.");
        window.until("they are pending", |app| app.pending_count() == 2 && app.is_read());
        let mut pending: Vec<(PathBuf, String, EditAction)> = Engine::open(data.path())
            .unwrap()
            .pending()
            .unwrap()
            .into_iter()
            .map(|operation| (PathBuf::from(operation.path), operation.field_id, operation.action))
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0));
        let added = EditAction::Append(vec!["river".to_string()]);
        assert_eq!(
            pending,
            [
                (all[1].clone(), "keywords".to_string(), added.clone()),
                (all[2].clone(), "keywords".to_string(), added),
            ]
        );
        assert_eq!(window.cell_says("IMG_00002.jpg"), "IMG_00002.jpg, staged, not written");
        for (path, bytes) in all.iter().zip(&bytes) {
            assert_eq!(&read(path), bytes, "nothing is written");
        }

        // What is typed and not staged is staged first, and is copied with the rest.
        window.select("IMG_00002.jpg");
        window.type_keywords(" lake");
        assert_eq!(window.box_holds("Keywords that are in no list"), "river; lake");
        // The entry box has the keyboard, and takes Ctrl-Shift-C itself.
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::C);
        assert_eq!(window.app().pending_count(), 2);
        window.menu_command("IMG_00002.jpg", "Copy keywords");
        window.until("they are copied", |app| {
            app.copied_keywords().is_some_and(|keywords| keywords.len() == 2)
        });
        let mut copied = window.app().copied_keywords().unwrap().to_vec();
        copied.sort();
        assert_eq!(copied, ["lake", "river"]);

        // Ctrl-Shift-V pastes; on photos that hold them already, nothing is staged.
        window.until("it is read", App::is_read);
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::V);
        window.until_status("Nothing was staged: the photos hold these keywords already.");
        window.click_photo("IMG_00001.jpg", Modifiers::NONE);
        window.until("it is read", App::is_read);
        // The photo is marked before the window says that it is staged: with the answer
        // held, what came before it marks the cell, and the status line does not say "staged" yet.
        let before = window.app().pending_count();
        window
            .hold
            .arm_at(|seen| matches!(seen, Seen::Worker(Evt::KeywordsPasted(_))));
        window.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::V);
        window.until_held("the answer is held");
        window.until("the photo is marked", move |app| app.pending_count() == before + 1);
        assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
        assert_eq!(window.app().write_status(), "Pasting the keywords…");
        window.hold.release();
        window.until_status("The keywords were staged for 1 photo, not written.");
        window.until("it is read", App::is_read);
        assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
        assert!(asked.borrow().is_empty(), "copying and pasting start nothing");
        assert_eq!(window.write(), "3 photos written.");
    });
}

#[test]
fn f1_lists_the_keys_and_nothing_under_the_list_takes_them() {
    in_both_looks(|theme: Theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, _) = tagged_folder();
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.select("IMG_00001.jpg");

        window.key(Key::F1);
        assert!(window.app().keys_open());
        let show_in_folder = fasttagger::keys::SHOW_IN_FOLDER.name();
        let open_default = fasttagger::keys::OPEN_DEFAULT.name();
        for text in [
            "Keyboard shortcuts",
            "Show in folder",
            show_in_folder.as_str(),
            open_default.as_str(),
            "Delete",
            "Shift-F10",
        ] {
            assert!(window.says(text), "the list says {text}");
        }
        window.all_are_named("the list of the keys");
        // The keys under it do nothing.
        window.key_with(Modifiers::COMMAND, Key::O);
        window.key(Key::ArrowRight);
        assert!(window.app().larger_view().is_none());
        assert_eq!(window.app().selection(), [0]);
        assert!(window.app().keys_open());
        window.key(Key::Escape);
        assert!(!window.app().keys_open());
        assert_eq!(window.app().page(), Page::Browse);
        // The keyboard is with the photos again.
        window.key(Key::ArrowRight);
        assert_eq!(window.app().selection(), [1]);

        // F1 closes it too, and it is in the menu.
        window.key(Key::F1);
        assert!(window.app().keys_open());
        window.key(Key::F1);
        assert!(!window.app().keys_open());
        window.click("Menu");
        window.click("Keyboard shortcuts");
        assert!(window.app().keys_open());
        window.click("Close");
        assert!(!window.app().keys_open());
        // Over the larger view, too.
        window.key_with(Modifiers::COMMAND, Key::O);
        assert!(window.app().larger_view().is_some());
        window.key(Key::F1);
        assert!(window.app().keys_open());
        window.key(Key::Escape);
        assert!(!window.app().keys_open());
        assert!(window.app().larger_view().is_some(), "Esc closed only the list");
    });
}

/// The lines of a window test's source that name Ctrl as a key that is held. The command shortcuts
/// of the application are Cmd on a Mac and Ctrl elsewhere (SPEC.md §3.8, keys.rs), so a test presses
/// `Modifiers::COMMAND` (the egui harness) or `"command"` (the MCP server's `press_key`), which both mean the
/// platform's key. A hard-coded Ctrl passes on Linux and Windows and does nothing on a Mac.
/// A key that really is Ctrl on every platform says so, with `real-ctrl:` and the reason in a comment on its
/// own line.
fn hard_coded_ctrl(source: &str) -> Vec<usize> {
    // Built from parts, so that this file does not contain what it looks for.
    let patterns = [
        ["\"ct", "rl\""].concat(),
        ["\"con", "trol\""].concat(),
        ["Modifiers::", "CT", "RL"].concat(),
        ["ct", "rl: ", "true"].concat(),
    ];
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter(|(_, line)| !line.contains("real-ctrl:"))
        .filter(|(_, line)| patterns.iter().any(|pattern| line.contains(pattern.as_str())))
        .map(|(number, _)| number + 1)
        .collect()
}

fn rust_files(folder: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// No window test presses or names a command shortcut with a hard-coded Ctrl: the check runs on
/// every platform, so that the next test that does cannot pass on Linux and fail on a Mac.
#[test]
fn window_tests_take_the_platforms_command_key_and_never_a_hard_coded_ctrl() {
    // The control: what the tests of before had in them is found, what they have now is not, and a key that
    // names itself is let through.
    let old = ["window.press(\"A\", &[", "\"ctrl\"", "]);"].concat();
    assert_eq!(hard_coded_ctrl(&old), [1]);
    let held = ["let held = Modifiers::", "CTRL", ";"].concat();
    assert_eq!(hard_coded_ctrl(&held), [1]);
    assert!(hard_coded_ctrl("window.press(\"A\", &[\"command\"]);").is_empty());
    assert!(hard_coded_ctrl("window.key_with(Modifiers::COMMAND, Key::A);").is_empty());
    let named = [
        "// real-ctrl: reason\n",
        &old,
        " // real-ctrl: a Ctrl click on every system",
    ]
    .concat();
    assert!(hard_coded_ctrl(&named).is_empty());

    // Cargo tells a test where its package is when it runs it; a test program that was built on another
    // machine is told the same way by what runs it (tools/wintest.ps1). Without that, it is where it was built.
    let package = std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            std::path::PathBuf::from,
        );
    let tests = package.join("tests");
    let mut files = Vec::new();
    rust_files(&tests, &mut files);
    assert!(files.len() > 10, "the window tests are not found in {tests:?}");
    let mut found = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for line in hard_coded_ctrl(&source) {
            found.push(format!("{}:{line}", file.strip_prefix(&tests).unwrap().display()));
        }
    }
    assert!(
        found.is_empty(),
        "a window test names Ctrl where the platform's command key is meant (use Modifiers::COMMAND or \"command\"; \
         a key that is Ctrl everywhere says `real-ctrl:` in a comment on its line): {found:?}"
    );
}

/// The lines that can be clicked in what `open` opens: the elements that it added, by their names.
fn lines_of(window: &mut Window, open: impl FnOnce(&mut Window)) -> Vec<String> {
    // Each element by the id that the screen reader is given.
    let clickable = |window: &Window| -> Vec<(String, String)> {
        let nodes = window.harness.root().children_recursive();
        let nodes = nodes.map(|node| node.accesskit_node());
        let nodes = nodes.filter(|node| {
            matches!(
                node.role(),
                Role::Button | Role::CheckBox | Role::RadioButton | Role::MenuItem
            ) && !node.is_disabled()
        });
        nodes
            .map(|node| (format!("{:?}", node.id()), node.label().unwrap_or_default()))
            .collect()
    };
    let before: std::collections::HashSet<_> = clickable(window).into_iter().map(|(id, _)| id).collect();
    open(window);
    let lines: Vec<String> = clickable(window)
        .into_iter()
        .filter(|(id, _)| !before.contains(id))
        .map(|(_, label)| label)
        .collect();
    window.key(Key::Escape);
    window.turn_for(Duration::from_millis(20));
    lines
}

/// Clicks the button whose name begins so: the folder button and the button of the order name what they hold.
fn click_named_from(window: &mut Window, start: &str) {
    {
        let mut found = window.harness.query_all_by_label_contains(start);
        let button = found.find(|node| {
            node.accesskit_node()
                .label()
                .is_some_and(|label| label.starts_with(start))
        });
        assert!(button.is_some(), "there is a button {start}…");
        button.unwrap().click();
    }
    for _ in 0..4 {
        window.harness.step();
    }
}

fn menu_item(bar: &Bar, label: &str) -> MenuItem {
    let found = bar.items().into_iter().find(|item| item.label == label).cloned();
    assert!(found.is_some(), "the menu bar has {label:?}");
    found.unwrap()
}

/// Chooses an item of the menu bar as macOS reports it, and gives the window what it gives.
fn choose(window: &mut Window, label: &str, by_key: bool) -> usize {
    let id = menu_item(&window.app().menu_bar(), label).id();
    let events = window.harness.state_mut().choose_in_menu_bar(&id, by_key);
    let given = events.len();
    for event in events {
        window.harness.event(event);
    }
    for _ in 0..4 {
        window.harness.step();
    }
    given
}

/// Every line of the window's own menus is an item of the menu bar of macOS (SPEC.md §12.2), and the items
/// do what the lines and the keys do. The bar is made on every system; macOS alone shows it.
#[test]
fn every_line_of_the_window_menus_is_in_the_menu_bar_and_does_what_it_does() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "Nature\n\triver\n\tlake\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    let (desktop, asked) = desktop(|_| Ok(()));
    window.harness.state_mut().set_desktop(desktop);
    window.choose_for("keywords");
    window.open(photos.path());
    window.select("IMG_00001.jpg");
    window.until("the order is known", |app| menu_item(&app.menu_bar(), "Name").enabled);
    assert!(
        !window.app().has_menu_bar(),
        "only macOS has a menu bar, and only the program installs it"
    );

    let mut lines = Vec::new();
    lines.extend(lines_of(&mut window, |window| window.click("Menu")));
    lines.extend(lines_of(&mut window, |window| click_named_from(window, "Folder: ")));
    lines.extend(lines_of(&mut window, |window| click_named_from(window, "Sort: ")));
    lines.extend(lines_of(&mut window, |window| {
        window.click("Options of the keyword lists")
    }));
    lines.extend(lines_of(&mut window, |window| window.menu_at("IMG_00001.jpg")));
    // The control: the lines were found, of each menu.
    for line in [
        "Command Builder",
        "Open Image Folder…",
        "Descending",
        "Include {Synonyms}",
        "list.txt",
        "Rotate left",
    ] {
        assert!(lines.iter().any(|found| found == line), "{line} is found in {lines:?}");
    }
    let bar = window.app().menu_bar();
    let labels: Vec<&str> = bar.items().iter().map(|item| item.label.as_str()).collect();
    for line in &lines {
        // The menu of the order's last line opens the page that the bar names.
        let line = if line == "More…" {
            "Sort and Thumbnails…"
        } else {
            line.as_str()
        };
        assert!(
            labels.contains(&line),
            "{line:?} of the window's menus is in the menu bar"
        );
    }

    // Enabled states follow the window: nothing is pending, nothing is copied.
    assert!(!menu_item(&bar, "Write Changed Metadata").enabled);
    assert!(!menu_item(&bar, "Paste keywords").enabled);
    assert!(menu_item(&bar, "Show in folder").enabled);

    // A click on a command of the photos is about the selected photos, as in the menu of a photo.
    assert_eq!(choose(&mut window, "Show in folder", false), 0, "it runs");
    window.until_status("IMG_00001.jpg is shown in its folder.");
    assert_eq!(asked.borrow().len(), 1);
    assert_eq!(choose(&mut window, "Copy keywords", false), 0);
    window.until_status("1 keyword of IMG_00001.jpg was copied: river");
    window.select("IMG_00002.jpg");
    assert!(menu_item(&window.app().menu_bar(), "Paste keywords").enabled);
    choose(&mut window, "Paste keywords", false);
    window.until("it is pending", |app| app.pending_count() == 1 && app.is_read());
    assert!(menu_item(&window.app().menu_bar(), "Write Changed Metadata").enabled);

    // Its keys give the window the key press: the photos have the keyboard and take it.
    assert_eq!(choose(&mut window, "Show in folder", true), 2, "a press and a release");
    window.until("it is asked for", |_| asked.borrow().len() == 2);

    // An item that is off is not done.
    choose(&mut window, "Several Folders…", false);
    assert_eq!(window.app().page(), Page::Several);
    assert!(!menu_item(&window.app().menu_bar(), "Show in folder").enabled);
    assert_eq!(choose(&mut window, "Show in folder", true), 0);
    window.key(Key::Escape);
    assert_eq!(window.app().page(), Page::Browse);

    // The keys of everywhere, by a key and by a click: the larger view opens, and closes.
    window.select("IMG_00003.jpg");
    assert_eq!(choose(&mut window, "Larger view", true), 2);
    assert!(window.app().larger_view().is_some());
    assert_eq!(choose(&mut window, "Larger view", false), 2);
    assert!(window.app().larger_view().is_none());

    // Checks follow the window.
    choose(&mut window, "Dark", false);
    assert_eq!(menu_item(&window.app().menu_bar(), "Dark").checked, Some(true));
    assert_eq!(menu_item(&window.app().menu_bar(), "Light").checked, Some(false));
    choose(&mut window, "Descending", false);
    assert!(!window.app().arrangement().ascending);
    assert_eq!(menu_item(&window.app().menu_bar(), "Descending").checked, Some(true));
}
