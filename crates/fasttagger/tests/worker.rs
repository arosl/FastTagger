//! The window's worker under a window that browses (SPEC.md §17.6, safety under load: bounded
//! queues; verification keeps progressing under continuous browsing): the real worker, the
//! product's metadata backend, synthetic photos.
//!
//! The worker calls its `notify` function on its own thread, so a test that keeps that call waiting
//! holds the worker at exactly this event. Every order of events here is decided that way: nothing
//! depends on the speed or the load of the host.

use fasttagger::worker::{Cmd, Evt, Stager, Worker, WorkerConfig};
use fasttagger_core::commit::FileOutcome;
use fasttagger_core::engine::{Engine, PHOTOS_IN_FLIGHT, Settings, StageRequest};
use fasttagger_core::model::EditAction;
use fasttagger_core::plan::Turn;
use fasttagger_core::sort::{Arrangement, Level, SortBy};
use fasttagger_core::store::Store;
use fasttagger_core::thumbs::{self, ThumbKey, ThumbnailService};
use fasttagger_core::{ErrorKind, synth};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

/// Only a test that fails waits this long.
const WAIT: Duration = Duration::from_secs(60);

/// A worker that stops at chosen events until the test lets it go on.
struct Held {
    // Dropped first: a worker that a failed test still holds goes on, and can end.
    go_on: Sender<()>,
    worker: Worker,
    events: Receiver<Evt>,
}

impl Held {
    fn start(data: &Path, hold_at: impl Fn(&Evt) -> bool + Send + 'static) -> Held {
        let (seen, events) = mpsc::channel();
        let (go_on, gate) = mpsc::channel();
        let config = WorkerConfig {
            data_dir: data.to_path_buf(),
            fpt_folder: None,
            home_trash: None,
            settings_file: None,
        };
        let worker = Worker::start(config, move |evt| {
            let hold = hold_at(&evt);
            let _ = seen.send(evt);
            if hold {
                let _ = gate.recv_timeout(WAIT);
            }
        })
        .expect("the worker starts");
        Held { go_on, worker, events }
    }

    /// Lets the worker go on from the event it is held at.
    fn go_on(&self) {
        self.go_on.send(()).expect("the worker runs");
    }

    /// The next event that answers a command. The indicators around the panel are left out.
    fn answer(&self) -> Evt {
        loop {
            match self.events.recv_timeout(WAIT).expect("the worker goes on") {
                Evt::Engine(result) => assert!(result.is_ok(), "{result:?}"),
                Evt::Recovered(_)
                | Evt::Status(_)
                | Evt::RecentFolders(_)
                | Evt::Arrangement { .. }
                | Evt::Suggestions(..) => {}
                evt => return evt,
            }
        }
    }
}

/// A window that browses: each call selects other photos, as a user does who holds an arrow key or
/// selects everything, and sends what the window sends for it.
struct Browser<'a> {
    worker: &'a Worker,
    photos: &'a [PathBuf],
    generation: u64,
}

impl Browser<'_> {
    fn select(&mut self, times: usize) {
        for _ in 0..times {
            self.generation += 1;
            let at = usize::try_from(self.generation).unwrap() % (self.photos.len() + 1);
            let photos = match self.photos.get(at) {
                Some(photo) => vec![photo.clone()],
                None => self.photos.to_vec(),
            };
            let view = Cmd::View {
                generation: self.generation,
                photos,
            };
            self.worker.send(view).expect("the queue has room for a selection");
        }
    }
}

#[test]
fn a_write_ends_with_every_photo_written_while_the_window_browses_the_whole_time() {
    // As many photos as a write has in flight at once: all of them begin with the write.
    const PHOTOS: usize = PHOTOS_IN_FLIGHT;
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let photos = synth::write_folder(folder.path(), u32::try_from(PHOTOS).unwrap(), 2).unwrap();
    let originals: Vec<Vec<u8>> = photos.iter().map(|photo| std::fs::read(photo).unwrap()).collect();
    let written = || {
        let now = photos.iter().map(|photo| std::fs::read(photo).unwrap());
        now.zip(&originals).filter(|(now, original)| now != *original).count()
    };
    // While the worker is held after a photo, the photos in flight beside it end by themselves, and no
    // other one begins. The files are looked at once each photo's write is committed (its retained
    // original is recorded): on Windows a photo that is being replaced has no name for a moment.
    let journal = Store::open(data.path()).unwrap();
    let all_committed = || {
        let since = std::time::Instant::now();
        let committed = |photo: &PathBuf| journal.last_write_backup(photo.to_str().unwrap()).unwrap().is_some();
        while !photos.iter().all(committed) {
            assert!(since.elapsed() < WAIT, "the photos in flight end");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    {
        // The writes keep their copies, whose records say that each photo is committed (SPEC.md §8.8).
        let mut engine = Engine::open(data.path()).unwrap();
        let settings = Settings {
            keep_originals: true,
            ..engine.settings().clone()
        };
        engine
            .save_configuration(engine.fields().to_vec(), settings, "user")
            .unwrap();
        let request = StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "+++browsed".to_string(),
        };
        assert_eq!(engine.stage(&request).unwrap().staged.len(), PHOTOS);
    }

    // The worker stops at the answer of a selection and after every photo of the write.
    let held = Held::start(data.path(), |evt| {
        matches!(evt, Evt::View { .. } | Evt::Progress { .. })
    });
    let mut browser = Browser {
        worker: &held.worker,
        photos: &photos,
        generation: 0,
    };
    let (picture, pictures) = mpsc::channel();
    let thumbnails = ThumbnailService::start(2, 1 << 20, None, move |thumb| {
        let _ = picture.send(thumb);
    })
    .unwrap();

    // The write is asked for between selections: there are some before it and some after it in the
    // queue.
    browser.select(1);
    let first = held.answer();
    assert!(matches!(first, Evt::View { generation: 1, .. }), "{first:?}");
    browser.select(20);
    held.worker.send(Cmd::Write).unwrap();
    browser.select(20);
    assert_eq!(written(), 0);
    held.go_on();

    // After every photo, more selections arrive before the next one starts, and the pictures of the
    // folder are shown while the worker is inside the write. The next answer is the next photo all
    // the same: the selections are neither before it nor do they end the write.
    for done in 1..=PHOTOS {
        let answer = held.answer();
        assert!(
            matches!(answer, Evt::Progress { done: now } if now == done),
            "after {done} photos: {answer:?}"
        );
        // Every photo is complete on disk once the photos in flight have ended: the one that is done,
        // and those beside it, which the worker started with it.
        all_committed();
        assert_eq!(written(), PHOTOS, "after {done}");
        browser.select(20);
        let entries = thumbs::list_folder(folder.path()).unwrap().entries;
        let wanted: Vec<(usize, ThumbKey)> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let key = ThumbKey {
                    path: entry.path.clone(),
                    revision: entry.revision.unwrap(),
                    edge: 64,
                };
                (index, key)
            })
            .collect();
        assert_eq!(wanted.len(), PHOTOS);
        thumbnails.request(browser.generation, wanted);
        for _ in 0..PHOTOS {
            let thumb = pictures.recv_timeout(WAIT).expect("the pictures are shown");
            assert!(thumb.picture.is_ok(), "{:?}", thumb.picture.err());
        }
        held.go_on();
    }

    // Every photo was verified and committed, none was left for later.
    let report = match held.answer() {
        Evt::Written(result) => result.unwrap(),
        other => unreachable!("the write answers: {other:?}"),
    };
    assert_eq!(report.files.len(), PHOTOS);
    assert!(
        report
            .files
            .iter()
            .all(|(_, outcome)| matches!(outcome, FileOutcome::Committed { .. })),
        "{report:?}"
    );
    assert!(report.not_started.is_empty(), "{report:?}");

    // The window gets one answer more: that of its latest selection, as the photos are now.
    match held.answer() {
        Evt::View { generation, result, .. } => {
            assert_eq!(generation, browser.generation, "an older selection was given up");
            let view = result.unwrap();
            let keywords = view.fields.iter().find(|field| field.field_id == "keywords").unwrap();
            assert!(keywords.text.contains("browsed"), "{}", keywords.text);
        }
        other => unreachable!("the latest selection is read: {other:?}"),
    }
    held.go_on();

    // An engine of its own reads the same from the files, and nothing is pending.
    drop(held);
    let engine = Engine::open(data.path()).unwrap();
    assert!(engine.recover().unwrap().is_empty(), "no transaction was left open");
    assert!(engine.pending().unwrap().is_empty());
    for photo in &photos {
        let keywords = engine.view(photo).unwrap().text("keywords");
        assert!(keywords.ends_with("browsed;"), "{keywords}");
    }
}

#[test]
fn the_queue_holds_256_commands_and_the_next_one_is_refused_at_once() {
    const QUEUE: usize = 256;
    let data = tempfile::tempdir().unwrap();
    // The worker is held before it takes its first command.
    let held = Held::start(data.path(), |evt| matches!(evt, Evt::Engine(_)));
    let engine = held.events.recv_timeout(WAIT).unwrap();
    assert!(matches!(engine, Evt::Engine(Ok(_))), "{engine:?}");

    // Each command is told from the others by the name of the list that it asks about.
    let ask = |name: String| held.worker.send(Cmd::CheckKeywordFiles { paths: vec![name] });
    for number in 0..QUEUE {
        ask(number.to_string()).expect("the queue has room");
    }
    // Nobody lets the worker go on before this returns: a call that waited for room would wait
    // until the hold runs out, and would then be accepted.
    for _ in 0..2 {
        let refused = ask("refused".to_string()).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Busy, "{refused:?}");
        assert_eq!(refused.message, "FastTagger is busy; try again in a moment");
    }

    // A selection is not refused, and only the latest one waits, after the commands before it.
    for generation in 1..=2 {
        let photos = vec![data.path().join("no photo.jpg")];
        let view = Cmd::View { generation, photos };
        held.worker.send(view).expect("a selection is never refused");
    }
    // Nor is a folder that the window shows, and it takes no room.
    for folder in [data.path().join("one"), data.path().join("two")] {
        let folders = vec![folder];
        let before = Vec::new();
        held.worker
            .send(Cmd::OpenFolders { folders, before })
            .expect("never refused");
    }
    assert_eq!(ask("refused".to_string()).unwrap_err().kind, ErrorKind::Busy);

    // What was accepted is answered, all of it and in its order, and what was refused is not.
    held.go_on();
    let answered = || match held.answer() {
        Evt::KeywordFilesChecked(lists) => lists.into_iter().map(|(name, _)| name).collect::<Vec<_>>(),
        other => unreachable!("the answer to a check: {other:?}"),
    };
    for number in 0..QUEUE {
        assert_eq!(answered(), [number.to_string()]);
    }
    let latest = held.answer();
    assert!(matches!(latest, Evt::View { generation: 2, .. }), "{latest:?}");
    ask("again".to_string()).expect("there is room again");
    assert_eq!(answered(), ["again"]);
}

#[test]
fn a_command_is_about_the_folder_that_was_open_when_it_was_sent() {
    let data = tempfile::tempdir().unwrap();
    let folders: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let held = Held::start(data.path(), |evt| matches!(evt, Evt::Engine(_)));
    let engine = held.events.recv_timeout(WAIT).unwrap();
    assert!(matches!(engine, Evt::Engine(Ok(_))), "{engine:?}");

    let open = |at: &[usize]| {
        let folders = at.iter().map(|at| folders[*at].path().to_path_buf()).collect();
        let before = Vec::new();
        held.worker.send(Cmd::OpenFolders { folders, before }).unwrap();
    };
    open(&[0]);
    open(&[1]);
    held.worker.send(Cmd::Retained).unwrap();
    open(&[2, 0]);
    held.worker.send(Cmd::Retained).unwrap();
    held.go_on();
    for open in [vec![1], vec![2, 0]] {
        match held.answer() {
            Evt::Retained(Ok(view)) => {
                let here: Vec<&Path> = view.here.iter().map(|here| Path::new(&here.folder)).collect();
                let expected: Vec<&Path> = open.iter().map(|at| folders[*at].path()).collect();
                assert_eq!(here, expected);
            }
            other => unreachable!("what is retained: {other:?}"),
        }
    }
}

/// Folders that the window showed and left while the worker was busy are still recent folders, in
/// the order in which they were shown, as in FPT's list of recent folders (SPEC.md §3.2), and not only
/// the one that took their place in the queue.
#[test]
fn folders_left_before_the_worker_took_them_are_recent_folders_in_their_order() {
    let data = tempfile::tempdir().unwrap();
    let held = Held::start(data.path(), |evt| matches!(evt, Evt::Engine(_) | Evt::Retained(_)));
    let engine = held.events.recv_timeout(WAIT).unwrap();
    assert!(matches!(engine, Evt::Engine(Ok(_))), "{engine:?}");
    let folder = |name: &str| data.path().join(name);
    let open = |folders: Vec<PathBuf>| {
        let before = Vec::new();
        held.worker.send(Cmd::OpenFolders { folders, before }).unwrap();
    };
    let recent = || loop {
        match held.events.recv_timeout(WAIT).expect("the worker goes on") {
            Evt::RecentFolders(recent) => return recent,
            Evt::Engine(result) => assert!(result.is_ok(), "{result:?}"),
            _ => {}
        }
    };

    // While the engine starts: a folder twice, one that could not be read, two at once.
    let [a, b, c, d] = ["a", "b", "c", "d"].map(folder);
    for folders in [
        vec![a.clone()],
        vec![b.clone()],
        Vec::new(),
        vec![c.clone(), a.clone()],
        vec![b.clone()],
        vec![d.clone()],
    ] {
        open(folders);
    }
    held.go_on();
    assert_eq!(recent(), [vec![d], vec![b], vec![c, a.clone()], vec![a]]);

    // While the worker answers another command (the folder is not there: that is all it answers):
    // more folders than are kept.
    held.worker.send(Cmd::Retained).unwrap();
    let retained = held.answer();
    assert!(matches!(retained, Evt::Retained(_)), "{retained:?}");
    let many: Vec<PathBuf> = (0..12).map(|at| folder(&format!("many {at}"))).collect();
    for at in &many {
        open(vec![at.clone()]);
    }
    held.go_on();
    let latest: Vec<Vec<PathBuf>> = many.iter().rev().take(10).map(|at| vec![at.clone()]).collect();
    assert_eq!(recent(), latest);
}

#[test]
fn the_self_test_names_the_app_and_its_backend_and_passes_beside_an_open_engine() {
    let data = tempfile::tempdir().unwrap();
    let held = Held::start(data.path(), |_| false);
    held.worker.send(Cmd::SelfTest).unwrap();
    match held.answer() {
        Evt::SelfTested(report) => {
            assert!(report.passed(), "{:?}", report.checks);
            assert_eq!(report.app_version, env!("CARGO_PKG_VERSION"));
            assert_eq!(report.backend.name, "FastTagger native");
            assert_eq!(report.backend.version, env!("CARGO_PKG_VERSION"));
        }
        other => unreachable!("the self-test: {other:?}"),
    }
}

/// The labels and the order of the grid (SPEC.md §3.2) need a value of many photos. Every other
/// command comes before the reading goes on, and a new question takes the place of the old one.
#[test]
fn values_are_read_while_no_command_waits_and_only_for_the_latest_question() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let photos: Vec<(usize, PathBuf)> = synth::write_folder(folder.path(), 300, 1)
        .unwrap()
        .into_iter()
        .enumerate()
        .collect();
    let held = Held::start(data.path(), |evt| matches!(evt, Evt::Values { generation: 1, .. }));
    let arrangement = Arrangement {
        labels: vec!["keywords".to_string()],
        first: Level {
            by: SortBy::Field("keywords".to_string()),
            promote: "[no such list] synthetic^2".to_string(),
        },
        ..Arrangement::default()
    };
    let read = |generation, photos: &[(usize, PathBuf)]| Cmd::ReadValues {
        generation,
        arrangement: arrangement.clone(),
        photos: photos.to_vec(),
    };
    held.worker.send(read(1, &photos)).unwrap();
    let Evt::Values { generation: 1, .. } = held.answer() else {
        unreachable!("the first part of the values");
    };
    // It waits for no room in the queue, as little as a view does.
    for _ in 0..256 {
        held.worker.send(Cmd::Pending).unwrap();
    }
    held.worker.send(read(2, &photos[..3])).unwrap();
    held.worker.send(read(3, &photos[..2])).unwrap();
    held.go_on();
    for _ in 0..256 {
        let Evt::Pending(Ok(_)) = held.answer() else {
            unreachable!("the commands come first");
        };
    }
    let Evt::Values {
        generation: 3,
        values,
        left: 0,
        unknown_lists,
    } = held.answer()
    else {
        unreachable!("the values that were asked for last");
    };
    assert_eq!(unknown_lists, ["no such list"]);
    let labels: Vec<(usize, &str)> = values.iter().map(|photo| (photo.index, photo.label.as_str())).collect();
    assert_eq!(labels, [(0, "synthetic; serial 1;"), (1, "synthetic; serial 2;")]);
    assert_eq!(values[0].key.cmp_as(&values[1].key, true), std::cmp::Ordering::Less);
}

/// The Information box asks for the focused photo each time the keyboard moves: what was
/// asked for a photo that was left is given up, and the question is never refused for a full queue.
#[test]
fn the_facts_of_photos_that_were_left_are_not_read() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let photos = synth::write_folder(folder.path(), 30, 1).unwrap();
    let held = Held::start(data.path(), |evt| matches!(evt, Evt::Facts { generation: 1, .. }));
    let facts = |generation: u64, photo: &PathBuf| Cmd::Facts {
        generation,
        photo: photo.clone(),
    };
    held.worker.send(facts(1, &photos[0])).unwrap();
    let Evt::Facts { generation: 1, .. } = held.answer() else {
        unreachable!("the facts of the first photo");
    };
    for _ in 0..256 {
        held.worker.send(Cmd::Pending).unwrap();
    }
    // The keyboard goes through the photos while the worker is busy.
    for (at, photo) in photos.iter().enumerate().skip(1) {
        held.worker.send(facts(at as u64 + 1, photo)).unwrap();
    }
    held.go_on();
    for _ in 0..256 {
        let Evt::Pending(Ok(_)) = held.answer() else {
            unreachable!("the commands come first");
        };
    }
    let Evt::Facts {
        generation: 30,
        photo,
        result,
    } = held.answer()
    else {
        unreachable!("only the facts that were asked for last");
    };
    assert_eq!(photo, photos[29]);
    let facts = result.unwrap();
    let keywords = facts.fields.iter().find(|field| field.field_id == "keywords").unwrap();
    assert_eq!(keywords.text, "synthetic; serial 30;");
    assert_eq!(
        (
            facts.about.format,
            facts.about.pixels.map(|pixels| (pixels.stored, pixels.shown))
        ),
        ("JPEG", Some(((64, 48), (64, 48))))
    );
    held.worker.send(Cmd::Pending).unwrap();
    let Evt::Pending(_) = held.answer() else {
        unreachable!("no other facts were read");
    };
}

/// An arrangement by file names needs no engine and reads no photo.
/// The keywords of a folder's photos are suggested, as FPT's are (SPEC.md §3.2), and the window sends them a few
/// at a time. While more of them come, the worker keeps what it found: each telling reads the whole
/// file of suggestions, and a telling after each few photos would read it as often as the folder has
/// batches (measured). The last batch tells everything.
#[test]
fn the_keywords_of_a_folder_sent_in_batches_are_suggested_when_the_last_batch_is_read() {
    const BATCHES: usize = 8;
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    // Each photo has a keyword of its own ("serial N"), so every batch finds something new.
    let photos = synth::write_folder(folder.path(), 2 * BATCHES as u32, 1).unwrap();
    let held = Held::start(data.path(), |_| false);
    let told = |events: &mut Vec<Vec<String>>| loop {
        match held.events.recv_timeout(WAIT).expect("the worker goes on") {
            Evt::Suggestions(Some(known), problem) => {
                assert_eq!(problem, "");
                events.push(known.keywords().map(str::to_string).collect());
            }
            Evt::Suggestions(None, _) => panic!("suggestions are on by default"),
            Evt::KeywordsCollected => return,
            Evt::Engine(result) => assert!(result.is_ok(), "{result:?}"),
            _ => {}
        }
    };
    let mut tellings = Vec::new();
    let started = std::time::Instant::now();
    for (at, batch) in photos.chunks(2).enumerate() {
        let more = at + 1 < BATCHES;
        let cmd = Cmd::CollectKeywords {
            photos: batch.to_vec(),
            more,
        };
        held.worker.send(cmd).unwrap();
        told(&mut tellings);
        if at + 2 == BATCHES {
            // A worker that is very slow here may tell once each 5 seconds (worker.rs TELL_EVERY),
            // and once at the start.
            let allowed = 2 + started.elapsed().as_secs() as usize / 5;
            assert!(
                tellings.len() <= allowed,
                "{} tellings for {} batches with more to come, in {:?}",
                tellings.len(),
                BATCHES - 1,
                started.elapsed()
            );
        }
    }
    let last = tellings.last().expect("the last batch tells");
    for i in 1..=2 * BATCHES {
        let serial = format!("serial {i}");
        assert!(last.contains(&serial), "{serial:?} is not suggested: {last:?}");
    }
    let file = Engine::open(data.path()).unwrap().suggestions().unwrap();
    assert_eq!(file.len(), last.len(), "the file holds what was told");

    // Folders that are left before their last batch: an empty last one tells what was kept.
    let other = tempfile::tempdir().unwrap();
    let extra: Vec<PathBuf> = synth::write_folder(other.path(), 30, 1).unwrap().split_off(2 * BATCHES);
    held.worker
        .send(Cmd::CollectKeywords {
            photos: extra.clone(),
            more: true,
        })
        .unwrap();
    told(&mut tellings);
    held.worker
        .send(Cmd::CollectKeywords {
            photos: Vec::new(),
            more: false,
        })
        .unwrap();
    told(&mut tellings);
    let last = tellings.last().unwrap();
    assert!(last.contains(&"serial 30".to_string()), "{last:?}");
}

#[test]
fn without_an_engine_photos_are_arranged_by_their_names() {
    let place = tempfile::tempdir().unwrap();
    // A file where the data folder would be.
    let data = place.path().join("data");
    std::fs::write(&data, b"not a folder").unwrap();
    let (seen, events) = mpsc::channel();
    let config = WorkerConfig {
        data_dir: data,
        fpt_folder: None,
        home_trash: None,
        settings_file: None,
    };
    let worker = Worker::start(config, move |evt| {
        let _ = seen.send(evt);
    })
    .unwrap();
    let next = || events.recv_timeout(WAIT).expect("the worker goes on");
    assert!(matches!(next(), Evt::Engine(Err(_))));
    let Evt::Arrangement { arrangement, fields } = next() else {
        unreachable!("the arrangement of a new installation");
    };
    assert_eq!((&arrangement, fields.len()), (&Arrangement::default(), 0));
    let photos = ["b.jpg", "a.jpg"].into_iter().map(PathBuf::from).enumerate().collect();
    let cmd = Cmd::ReadValues {
        generation: 1,
        arrangement,
        photos,
    };
    worker.send(cmd).unwrap();
    let Evt::Values { values, left: 0, .. } = next() else {
        unreachable!("the values");
    };
    assert_eq!(values[1].key.cmp_as(&values[0].key, true), std::cmp::Ordering::Less);
    worker.send(Cmd::SaveArrangement(Arrangement::default())).unwrap();
    assert!(matches!(next(), Evt::ArrangementNotKept(_)));

    // By the date of the files: the file system is asked, and what is not there has no
    // date and comes last in both directions. Without an engine no date taken is read.
    let put = |name: &str, seconds: u64| {
        let path = place.path().join(name);
        std::fs::write(&path, b"no photo").unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
        path
    };
    let photos: Vec<(usize, PathBuf)> = [
        put("a.jpg", 2_000_000_000),
        place.path().join("gone.jpg"),
        put("z.jpg", 1_000_000_000),
    ]
    .into_iter()
    .enumerate()
    .collect();
    let by_date = Arrangement {
        first: Level {
            by: SortBy::FileDate,
            promote: String::new(),
        },
        date_label: true,
        ..Arrangement::default()
    };
    for ascending in [true, false] {
        let cmd = Cmd::ReadValues {
            generation: 2,
            arrangement: Arrangement {
                ascending,
                ..by_date.clone()
            },
            photos: photos.clone(),
        };
        worker.send(cmd).unwrap();
        let Evt::Values {
            mut values, left: 0, ..
        } = next()
        else {
            unreachable!("the values");
        };
        assert!(values.iter().all(|photo| photo.label.is_empty()));
        values.sort_by(|a, b| a.key.cmp_as(&b.key, ascending));
        let order: Vec<usize> = values.iter().map(|photo| photo.index).collect();
        assert_eq!(order, if ascending { [2, 0, 1] } else { [0, 2, 1] });
    }
}

/// With a data folder that cannot be used there is no engine, and the Information box's reading of a
/// photo says what cannot be done once, not twice (SPEC.md §11.3).
#[test]
fn a_photo_that_cannot_be_read_without_an_engine_says_so_once() {
    let scratch = tempfile::tempdir().unwrap();
    // A file where the data folder should be: the folder cannot be made.
    let data = scratch.path().join("state");
    std::fs::write(&data, b"not a folder").unwrap();
    let (seen, events) = mpsc::channel();
    let config = WorkerConfig {
        data_dir: data,
        fpt_folder: None,
        home_trash: None,
        settings_file: None,
    };
    let worker = Worker::start(config, move |evt| {
        let _ = seen.send(evt);
    })
    .expect("the worker starts");
    worker
        .send(Cmd::Facts {
            generation: 1,
            photo: scratch.path().join("a.jpg"),
        })
        .unwrap();
    loop {
        if let Evt::Facts { result, .. } = events.recv_timeout(WAIT).expect("the worker answers") {
            let message = result.unwrap_err().message;
            assert_eq!(message.matches("The photo cannot be read").count(), 1, "{message}");
            break;
        }
    }
}

/// Every answer to a command that stages comes after the indicators as they are with what it staged:
/// when the window says "staged", the cells of the photos are marked so already
/// (SPEC.md §3.7, §11.4). The other way round, the status line said "staged" while the cell did not.
#[test]
fn the_indicators_come_before_the_answer_to_every_command_that_stages() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let photos = synth::write_folder(folder.path(), 3, 0).unwrap();
    let (seen, events) = mpsc::channel();
    let config = WorkerConfig {
        data_dir: data.path().to_path_buf(),
        fpt_folder: None,
        home_trash: None,
        settings_file: None,
    };
    let worker = Worker::start(config, move |evt| {
        let _ = seen.send(evt);
    })
    .expect("the worker starts");
    let path = |at: usize| photos[at].to_string_lossy().into_owned();

    // Sends the command and returns its first answer, after it checked that the event just before
    // the answer is the indicators with `pending` operations, staged for `marked` photos.
    let answer = |cmd: Cmd, is_answer: fn(&Evt) -> bool, pending: usize, marked: &[usize]| -> Evt {
        let what = format!("{cmd:?}");
        worker.send(cmd).unwrap();
        let mut before = None;
        loop {
            let evt = events.recv_timeout(WAIT).expect("the worker answers");
            if is_answer(&evt) {
                let Some(Evt::Status(status)) = before else {
                    panic!("{what}: the answer comes after {before:?}, not after the indicators");
                };
                assert_eq!(status.pending, pending, "{what}");
                let mut paths = status.pending_paths.clone();
                paths.sort();
                let wanted: Vec<String> = marked.iter().map(|at| path(*at)).collect();
                assert_eq!(paths, wanted, "{what}");
                return evt;
            }
            before = Some(evt);
        }
    };
    let keywords = "keywords".to_string();

    answer(
        Cmd::Stage {
            from: Stager::FastTagger,
            photos: vec![photos[0].clone()],
            entries: vec![(keywords.clone(), "+++typed".to_string())],
        },
        |evt| matches!(evt, Evt::Staged { .. }),
        1,
        &[0],
    );
    answer(
        Cmd::StageTick {
            photos: vec![photos[1].clone()],
            field_id: keywords.clone(),
            action: EditAction::Append(vec!["ticked".to_string()]),
        },
        |evt| matches!(evt, Evt::Ticked(_)),
        2,
        &[0, 1],
    );
    answer(
        Cmd::PasteKeywords {
            photos: vec![photos[2].clone()],
            field_id: keywords.clone(),
            keywords: vec!["pasted".to_string()],
        },
        |evt| matches!(evt, Evt::KeywordsPasted(_)),
        3,
        &[0, 1, 2],
    );
    answer(
        Cmd::Rotate {
            photos: vec![photos[0].clone()],
            turn: Turn::Left,
        },
        |evt| matches!(evt, Evt::Rotated(..)),
        4,
        &[0, 1, 2],
    );
    // Reading the list stages nothing, and has no indicators of its own.
    worker.send(Cmd::Pending).unwrap();
    let operations = loop {
        if let Evt::Pending(result) = events.recv_timeout(WAIT).expect("the worker answers") {
            break result.unwrap();
        }
    };
    assert_eq!(operations.len(), 4);
    let pasted = operations.iter().find(|op| op.path == path(2)).unwrap().id.clone();
    let ticked = operations.iter().find(|op| op.path == path(1)).unwrap().id.clone();
    answer(
        Cmd::EditPending {
            operation_id: pasted,
            text: "+++corrected".to_string(),
        },
        |evt| matches!(evt, Evt::PendingEdited(_)),
        4,
        &[0, 1, 2],
    );
    answer(
        Cmd::Discard {
            operation_ids: vec![ticked],
        },
        |evt| matches!(evt, Evt::Discarded(_)),
        3,
        &[0, 2],
    );
}
