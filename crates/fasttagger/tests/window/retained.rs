//! Retained Originals (SPEC.md §8.8), in the light and in the dark look.

use super::settings::{in_both_looks, start_in};
use super::*;

impl Window {
    fn open_retained(&mut self) {
        self.click("Menu");
        self.click("Retained Originals");
        assert_eq!(self.app().page(), Page::Retained);
        self.until("the list is there", |app| !app.retained().lines().is_empty());
    }

    /// The lines: name, detail, and whether "Remove" is there.
    fn retained_rows(&self) -> Vec<(String, String, bool)> {
        self.app()
            .retained()
            .lines()
            .iter()
            .map(|line| (line.name.clone(), line.detail.clone(), line.can_remove))
            .collect()
    }

    fn question(&self) -> String {
        self.app().retained().question().unwrap_or_default().to_string()
    }
}

/// The retained copies next to the photos of a folder, as they are on disk.
fn retained_files(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let originals = folder.join(".fasttagger").join("originals");
    for batch in std::fs::read_dir(originals).into_iter().flatten().flatten() {
        for copy in std::fs::read_dir(batch.path()).into_iter().flatten().flatten() {
            files.push(copy.path());
        }
    }
    files.sort();
    files
}

/// What is retained is shown per folder with its batches, photos and bytes; a removal is asked for, and
/// then only what can go goes. What the Recovery view needs stays, and so does a copy without a record.
#[test]
fn retained_originals_are_shown_by_folder_and_batch_and_are_removed_only_after_a_question() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        let (other_photos, other_first) = tagged_folder();
        let second = photos.path().join("IMG_00002.jpg");
        let third = photos.path().join("IMG_00003.jpg");
        // An earlier run wrote a photo of another folder, then two photos of this one, then was
        // interrupted at the third, which another program saved afterwards.
        {
            let mut engine = Engine::open(data.path()).unwrap();
            for files in [&[&other_first][..], &[&first, &second][..]] {
                for file in files {
                    stage_elsewhere(&engine, file, "+++glacier");
                }
                let report = engine.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
                assert_eq!(
                    report.count(|o| matches!(o, FileOutcome::Committed { .. })),
                    files.len()
                );
            }
            stage_elsewhere(&engine, &third, "+++glacier");
            engine.set_fault(Some(Box::new(|step| match step {
                Step::BeforeReplace => Err(Error::internal("stopped by the test")),
                _ => Ok(()),
            })));
            let report = engine.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
            assert!(matches!(report.files[0].1, FileOutcome::NeedsRecovery { .. }));
        }
        std::fs::write(&third, b"saved by another program").unwrap();
        let recorded = retained_files(photos.path());
        assert_eq!(recorded.len(), 3);
        // And a copy that no record knows.
        let stray = recorded[0].with_file_name("0123456789abcdef0123456789abcdef.jpg");
        std::fs::write(&stray, b"a version of something").unwrap();
        let on_disk = || [&first, &second, &third].map(|photo| std::fs::read(photo).unwrap());
        let before = on_disk();

        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.until("what can be restored is known", |app| {
            app.can_restore_last() && app.restorable_photos() > 0
        });
        window.open_retained();
        let here = photos.path().to_string_lossy().into_owned();
        let elsewhere = other_photos.path().to_string_lossy().into_owned();
        let stray_name = stray
            .strip_prefix(photos.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let no_record = (
            "Without a record".to_string(),
            "1 copy: FastTagger does not know what it belongs to, and never removes it".to_string(),
            false,
        );
        let rows = window.retained_rows();
        assert_eq!(rows.len(), 7, "{rows:?}");
        assert_eq!(
            rows[0],
            (here.clone(), "3 originals of 3 photos, in 2 batches".to_string(), true)
        );
        assert_eq!(
            (rows[1].1.as_str(), rows[1].2),
            (
                "1 original: IMG_00003.jpg; 1 needed by what waits under Recovery",
                false
            )
        );
        assert_eq!(
            (rows[2].1.as_str(), rows[2].2),
            ("2 originals: IMG_00001.jpg and 1 more", true)
        );
        assert!(rows[2].0.starts_with("Write, "), "{rows:?}");
        assert_eq!(rows[3], no_record);
        assert_eq!(rows[4], (stray_name, String::new(), false));
        assert_eq!(rows[5].0, "Other folders");
        assert_eq!(
            rows[6],
            (
                elsewhere.clone(),
                "1 original of 1 photo, in 1 batch".to_string(),
                false
            )
        );
        let lines = window.app().retained().lines();
        assert!(lines[..5].iter().all(|line| !line.size.is_empty()), "{lines:?}");
        assert_eq!(lines[4].size, "22 bytes");
        assert!(
            window.says("3 originals of 3 photos, in 2 batches"),
            "the rows are read out"
        );
        window.all_are_named("Retained Originals");

        // "Remove" asks. "Keep them" removes nothing, and neither does Esc.
        let remove_all = format!("Remove: {here}");
        window.click(&remove_all);
        let question = window.question();
        assert!(question.starts_with("Remove 2 originals ("), "{question}");
        assert!(
            question.ends_with("1 original is needed by what waits under Recovery and will stay."),
            "{question}"
        );
        assert!(window.says(&question));
        window.all_are_named("the question");
        window.click("Keep them");
        assert_eq!(window.question(), "");
        window.click(&remove_all);
        window.key(Key::Escape);
        assert_eq!((window.app().page(), window.question().as_str()), (Page::Retained, ""));
        window.turn_for(Duration::from_millis(200));
        assert_eq!(retained_files(photos.path()).len(), 4);
        // A question that is left is not asked any more either.
        window.click(&remove_all);
        window.key_with(Modifiers::COMMAND, Key::Comma);
        assert_eq!(window.app().page(), Page::Settings);
        window.click("Back to the photos");
        window.open_retained();
        assert_eq!(window.question(), "");

        // Confirmed by the keyboard, the two originals go. Neither a photo, nor the original that the
        // Recovery view needs, nor the copy without a record, nor anything in the other folder is
        // touched.
        window.click(&remove_all);
        window
            .harness
            .get_by_role_and_label(Role::Button, "Remove them")
            .focus();
        window.harness.step();
        window.key(Key::Enter);
        window.until("they are removed", |app| {
            !app.retained().is_removing() && app.retained().lines().len() == 6
        });
        let note = window.app().retained().note().to_string();
        assert!(note.starts_with("2 originals removed; "), "{note}");
        assert_eq!(window.app().write_status(), note);
        assert!(!window.app().is_writing());
        let rows = window.retained_rows();
        assert_eq!(rows[0], (here, "1 original of 1 photo, in 1 batch".to_string(), false));
        assert_eq!(rows[2], no_record);
        let left = retained_files(photos.path());
        assert_eq!(left.len(), 2);
        assert!(left.contains(&stray));
        assert_eq!(std::fs::read(&stray).unwrap(), b"a version of something");
        assert_eq!(retained_files(other_photos.path()).len(), 1);
        assert_eq!(on_disk(), before);
        // Nothing offers to restore what is gone, also for the photo that is still selected.
        window.until("nothing is offered", |app| {
            !app.can_restore_last() && app.restorable_photos() == 0
        });

        // The other folder is opened from the page, and its original is removed from there.
        let written = std::fs::read(&other_first).unwrap();
        window.click(&format!("Open: {elsewhere}"));
        window.until("the page is about the other folder", |app| {
            let lines = app.retained().lines();
            lines
                .first()
                .is_some_and(|line| line.name == elsewhere && line.can_remove)
        });
        assert_eq!(window.app().page(), Page::Retained);
        window.click(&format!("Remove: {elsewhere}"));
        window.click("Remove them");
        window.until("it is removed", |app| {
            let lines = app.retained().lines();
            lines
                .first()
                .is_some_and(|line| line.detail == "nothing is retained here")
        });
        assert!(retained_files(other_photos.path()).is_empty());
        assert_eq!(std::fs::read(&other_first).unwrap(), written);
        assert_eq!(retained_files(photos.path()), left);
        window.click("Back to the photos");
        window.until("the photos are there", App::is_read);
        assert_eq!(window.app().folders(), [other_photos.path().to_path_buf()]);
    });
}

/// SPEC.md §8.8, §9.4: the photos that a Windows replace kept and that are still there have one line.
/// They are removed when that is asked for and confirmed; one without a record never is.
#[test]
fn the_photos_that_a_windows_replace_left_have_a_line_and_go_only_with_a_record() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        // An earlier run ended right after it had committed a write. On Windows the photo that the
        // replace kept is still there.
        {
            let mut engine = Engine::open(data.path()).unwrap();
            stage_elsewhere(&engine, &first, "+++glacier");
            engine.set_fault(Some(Box::new(|step| match step {
                Step::CommittedRecorded => Err(Error::internal("stopped by the test")),
                _ => Ok(()),
            })));
            engine.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
        }
        let written = std::fs::read(&first).unwrap();
        let aside = || -> Vec<String> {
            let mut names = names_in(photos.path());
            names.retain(|name| name.contains(".fasttagger-api-"));
            names
        };
        let kept = aside();
        assert_eq!(kept.len(), usize::from(cfg!(windows)), "{kept:?}");
        // And one that no record knows.
        let stray_name = "IMG_00002.jpg.fasttagger-api-0123456789abcdef0123456789abcdef";
        let stray = photos.path().join(stray_name);
        std::fs::write(&stray, b"a version of something").unwrap();

        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.open_retained();
        let line = |window: &Window| {
            let rows = window.retained_rows();
            rows.into_iter().find(|(name, _, _)| name == "Replaced photos")
        };
        let ending = "left next to the photos by a write on Windows; 1 without a record, never removed";
        let row = |count: &str, can_remove| {
            let detail = format!("{count} {ending}");
            Some(("Replaced photos".to_string(), detail, can_remove))
        };
        if cfg!(windows) {
            assert_eq!(line(&window), row("2 replaced photos", true));
            window.click("Remove: Replaced photos");
            let question = window.question();
            assert!(
                question.starts_with("Remove 1 replaced photo (") && question.ends_with("1 replaced photo will stay."),
                "{question}"
            );
            window.click("Keep them");
            window.turn_for(Duration::from_millis(200));
            assert!(photos.path().join(&kept[0]).exists());
            window.click("Remove: Replaced photos");
            window.click("Remove them");
            window.until("it is removed", |app| {
                !app.retained().is_removing() && app.retained().note().starts_with("1 replaced photo removed; ")
            });
            window.until("the list is new", |app| {
                let lines = app.retained().lines();
                lines
                    .iter()
                    .any(|line| line.name == "Replaced photos" && !line.can_remove)
            });
        }
        // Away from Windows the line also says why such a file stays.
        let left = line(&window).map(|(name, detail, can_remove)| {
            let why = ". FastTagger removes them only from a local disk with NTFS or exFAT of a computer with Windows, and this computer does not run Windows";
            (name, detail.strip_suffix(why).map_or(detail.clone(), str::to_string), can_remove)
        });
        assert_eq!(left, row("1 replaced photo", false));
        assert_eq!(
            line(&window).is_some_and(|(_, detail, _)| detail.ends_with("does not run Windows")),
            !cfg!(windows)
        );
        assert!(!window.has(Role::Button, "Remove: Replaced photos"));
        assert_eq!(aside(), [stray_name]);
        assert_eq!(std::fs::read(&stray).unwrap(), b"a version of something");
        assert_eq!(std::fs::read(&first).unwrap(), written);
        assert_eq!(retained_files(photos.path()).len(), 1);
        window.click("Back to the photos");
    });
}

#[test]
fn a_folder_that_is_opened_while_the_queue_is_full_is_the_workers_folder_too() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\n", Options::default());
    let (photos, _) = tagged_folder();
    let (others, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("glacier");
    window.stage(2);
    assert_eq!(window.write(), "1 photo written.");
    assert_eq!(retained_files(photos.path()).len(), 1);

    window.fill_queue();
    window.harness.state_mut().open_folder(others.path());
    let wanted = others.path().to_path_buf();
    window.until("the other folder is shown", move |app| {
        app.entries()
            .first()
            .is_some_and(|entry| entry.path.starts_with(&wanted))
    });
    // The page is refused its list, with the reason, and a removal could not be asked for.
    window.click("Menu");
    window.click("Retained Originals");
    assert!(window.says("FastTagger is busy; try again in a moment"));
    assert!(window.app().retained().lines().is_empty());
    window.hold.release();
    window.until("the worker went through what waited", App::is_read);
    window.key(Key::Escape);

    // For the worker too, the folder of the retained original is another one now.
    window.open_retained();
    let lines = window.app().retained().lines();
    assert_eq!(lines[0].name, others.path().to_string_lossy());
    assert!(lines.iter().any(|line| line.can_open), "{lines:?}");
    assert!(window.enabled(&format!("Open: {}", photos.path().display())));
}

#[test]
fn a_removal_that_the_full_queue_refused_says_so_and_removes_nothing() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "glacier\n", Options::default());
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.tick("glacier");
    window.stage(2);
    assert_eq!(window.write(), "1 photo written.");
    window.open_retained();
    let remove = format!("Remove: {}", photos.path().display());
    window.click(&remove);
    window.fill_queue();
    window.click("Remove them");
    assert!(!window.app().is_writing() && !window.app().retained().is_removing());
    assert_eq!(window.question(), "");
    assert!(window.says("FastTagger is busy; try again in a moment"));
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    assert_eq!(retained_files(photos.path()).len(), 1);
    window.click(&remove);
    window.click("Remove them");
    window.until("it is removed", |app| {
        app.retained().note().starts_with("1 original removed; ")
    });
    assert!(retained_files(photos.path()).is_empty());
}
