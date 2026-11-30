//! The store fails while the window runs (SPEC.md §8.1 "Storage errors are shown", §17.5).
//! What the store refuses on its own is tested in the core; here it fails under a running window, while
//! photos are shown and a change is staged, and again in the middle of a Write.

use super::*;

/// Another program holds the store's write lock, as a second program on the same data folder or a backup
/// tool may. The store waits ten seconds for it and then fails ("database is locked"); what it reads goes
/// on, as it does with a lock in write-ahead logging.
struct Locked(rusqlite::Connection);

fn lock_store(data: &Path) -> Locked {
    let conn = rusqlite::Connection::open(data.join("fasttagger.sqlite3")).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    Locked(conn)
}

impl Locked {
    /// The store comes back: the other program lets it go without having changed anything.
    fn release(self) {
        self.0.execute_batch("ROLLBACK").unwrap();
    }
}

fn says_locked(text: &str) -> bool {
    text.contains("locked")
}

/// What the photos hold now, by name.
fn bytes_of(photos: &Path) -> Vec<(String, Vec<u8>)> {
    names_in(photos)
        .into_iter()
        .filter(|name| name.ends_with(".jpg"))
        .map(|name| {
            let bytes = std::fs::read(photos.join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

/// Every photo that is not what it was has the journal record of the write that changed it: a committed
/// transaction whose retained original is what was there before, and whose result is what is there now.
fn every_change_is_journaled(data: &Path, photos: &Path, before: &[(String, Vec<u8>)]) -> usize {
    let engine = Engine::open(data).unwrap();
    let mut changed = 0;
    for (name, was) in before {
        let photo = photos.join(name);
        let now = std::fs::read(&photo).unwrap();
        if now == *was {
            continue;
        }
        changed += 1;
        let path = photo.to_string_lossy().into_owned();
        let backup = engine.store().last_write_backup(&path).unwrap();
        assert!(backup.is_some(), "{name} changed without a journal record");
        let backup = backup.unwrap();
        let (was_hash, now_hash) = (sha256_file_of(was), sha256_file_of(&now));
        assert_eq!(
            backup.sha256, was_hash,
            "{name}: the retained original is what was there"
        );
        assert_eq!(backup.committed_sha256.as_deref(), Some(now_hash.as_str()), "{name}");
        let record = engine.store().transaction(&backup.transaction_id).unwrap().unwrap();
        assert_eq!(record.state, fasttagger_core::store::TxState::Committed, "{name}");
        assert_eq!(
            std::fs::read(&backup.backup_path).unwrap(),
            *was,
            "{name}: retained byte for byte"
        );
    }
    changed
}

fn sha256_file_of(bytes: &[u8]) -> String {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    sha256_file(file.path()).unwrap().0
}

#[test]
fn a_store_that_fails_under_a_running_window_is_reported_and_no_photo_changes_without_its_record() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "delta\n", Options::default());
    let (photos, _) = tagged_folder();
    for n in 4..=1 + PHOTOS_IN_FLIGHT {
        put_photo(
            photos.path(),
            &format!("IMG_{n:05}.jpg"),
            u32::try_from(n).unwrap(),
            &[],
        );
    }
    let before = bytes_of(photos.path());
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    window.select("IMG_00001.jpg");
    window.until("it is read", App::is_read);
    window.tick("delta");
    window.stage(1);
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");

    // --- The store fails while photos are shown and a change is staged: a second change is not staged.
    let locked = lock_store(data.path());
    window.select("IMG_00002.jpg");
    window.until("it is read", App::is_read);
    window.tick("delta");
    window.key_with(Modifiers::COMMAND, Key::S);
    window.until("the window says why it is not staged", |app| {
        app.notices()
            .iter()
            .any(|notice| notice.about == About::Staging && says_locked(&notice.text))
    });
    window.until("the answer is there", |app| !app.is_staging());
    assert_eq!(window.app().pending_count(), 1, "{:?}", window.app().notices());
    assert_eq!(window.cell_says("IMG_00001.jpg"), "IMG_00001.jpg, staged, not written");
    assert_eq!(window.cell_says("IMG_00002.jpg"), "IMG_00002.jpg");
    assert!(bytes_of(photos.path()) == before, "a photo was changed");

    // A Write while it fails writes nothing, and says why.
    let status = window.write();
    assert!(
        status.starts_with("Nothing was written") && says_locked(&status),
        "{status}"
    );
    assert!(bytes_of(photos.path()) == before, "a photo was changed");
    assert_eq!(window.app().pending_count(), 1);

    // --- The store comes back: the other changes are staged, one photo more than the Write has in
    // flight at once, and the Write starts.
    locked.release();
    let names: Vec<String> = (1..=1 + PHOTOS_IN_FLIGHT).map(|n| format!("IMG_{n:05}.jpg")).collect();
    for (at, name) in names.iter().enumerate().skip(1) {
        window.select(name);
        window.until("it is read", App::is_read);
        if !window.ticked("delta") {
            window.tick("delta");
        }
        window.stage(at + 1);
    }
    // The store fails again after the first photo of the Write. The photos in flight beside it go on
    // meanwhile; the last photo begins only when the window has taken this answer, after the failure.
    window
        .hold
        .arm_at(|seen| matches!(seen, Seen::Worker(Evt::Progress { done: 1 })));
    window.click("Write Changed Metadata");
    window.until_held("the first photo is written");
    let locked = lock_store(data.path());
    window.hold.release();
    window.until("the write ended", |app| !app.is_writing() && app.is_read());
    // The window says what became of each photo, and why the others were not written.
    let results = window.app().results().to_vec();
    assert_eq!(results.len(), names.len(), "{results:?}");
    let written: Vec<&Path> = results
        .iter()
        .filter(|result| result.ok)
        .map(|result| Path::new(&result.path))
        .collect();
    let status = window.app().write_status().to_string();
    let said = if written.len() == 1 {
        "1 photo written".to_string()
    } else {
        format!("{} photos written", written.len())
    };
    assert!(status.contains(&said) && says_locked(&status), "{status}");
    let named = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(written.iter().any(|path| named(path) == names[0]), "{results:?}");
    let last = results.last().unwrap();
    assert!(
        named(Path::new(&last.path)) == names[names.len() - 1] && !last.ok && says_locked(&last.reason),
        "the photo that began after the failure: {results:?}"
    );
    // The written photos are written; the last one, and any other that the failure stopped before its
    // replace, is as it was.
    let was = |path: &Path| before.iter().find(|(name, _)| *name == named(path)).unwrap().1.clone();
    for path in &written {
        assert!(
            std::fs::read(path).unwrap() != was(path),
            "{} was written",
            path.display()
        );
    }
    let unwritten = Path::new(&last.path);
    assert!(std::fs::read(unwritten).unwrap() == was(unwritten), "it is as it was");

    // --- After the store comes back, every photo that changed has its record. A photo in flight whose
    // journal the store refused after its replace is finished from what is on disk (SPEC.md §8.6), as
    // the next start would: here by an engine of its own, so that the start below finds nothing more.
    locked.release();
    let engine = Engine::open(data.path()).unwrap();
    let recovered = engine.recover().unwrap();
    drop(engine);
    for item in &recovered {
        let changed = std::fs::read(&item.path).unwrap() != was(Path::new(&item.path));
        let state = if changed {
            fasttagger_core::store::TxState::Committed
        } else {
            fasttagger_core::store::TxState::Failed
        };
        assert_eq!(item.state, state, "{recovered:?}");
    }
    let changed = every_change_is_journaled(data.path(), photos.path(), &before);
    assert!(changed >= written.len(), "{changed} changed, {} written", written.len());
    // The next start reconciles from what is on disk: nothing waits, the written photos are written,
    // and the other changes are still pending.
    drop(window);
    let mut window = start(data.path());
    window.open(photos.path());
    let left = names.len() - changed;
    window.until("what is pending is known", |app| app.pending_count() == left);
    window.turn_for(Duration::from_millis(200));
    assert!(
        !window
            .app()
            .notices()
            .iter()
            .any(|notice| notice.about == About::Recovery && !notice.text.is_empty()),
        "{:?}",
        window.app().notices()
    );
    assert_eq!(
        window.cell_says(&named(unwritten)),
        format!("{}, staged, not written", named(unwritten))
    );
    let engine = Engine::open(data.path()).unwrap();
    assert!(engine.recovery_items().unwrap().is_empty());
    assert!(engine.store().unsettled_transactions().unwrap().is_empty());
    drop(engine);
    // And they are written once the store can be written.
    let said = if left == 1 {
        "1 photo written.".to_string()
    } else {
        format!("{left} photos written.")
    };
    assert_eq!(window.write(), said);
    assert_eq!(
        every_change_is_journaled(data.path(), photos.path(), &before),
        names.len()
    );
}
