//! The slideshow of 10,000 selected photos (SPEC.md §3.2): it opens at once, asks the worker for the
//! captions of the slides around the one that is shown and of no other, and Ctrl-F and the Fast Tagger go
//! through the same 10,000 photos. It is a program of its own: the folder is large, and the window tests
//! of `window.rs` would feel it beside them.

use eframe::egui::{Key, Modifiers, TexturesDelta};
use egui_kittest::{Harness, TestRenderer};
use fasttagger::app::{App, AppConfig, Page, Seen};
use fasttagger::worker::{Evt, WorkerConfig};
use fasttagger_core::engine::{Engine, Settings, SlideshowSettings};
use fasttagger_core::synth;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Only a test that fails waits this long.
const WAIT: Duration = Duration::from_secs(300);
const COUNT: usize = 10_000;

struct NoRenderer;

impl TestRenderer for NoRenderer {
    fn handle_delta(&mut self, delta: &mut TexturesDelta) {
        delta.clear();
    }
}

fn until(harness: &mut Harness<'_, App>, what: &str, done: impl Fn(&App) -> bool) {
    let since = Instant::now();
    loop {
        harness.step();
        if done(harness.state()) {
            return;
        }
        assert!(
            since.elapsed() < WAIT,
            "{what}: {} {:?} {:?}",
            harness.state().folder_status(),
            harness.state().slideshow(),
            harness.state().fast_tagger()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn until_slide(harness: &mut Harness<'_, App>, name: &str, position: &str) {
    until(harness, &format!("{name} at {position}"), |app| {
        app.slideshow()
            .is_some_and(|show| show.name == name && show.position == position && show.caption.is_some())
            && app.larger_view().is_some_and(|view| view.size.is_some())
    });
}

fn key(harness: &mut Harness<'_, App>, modifiers: Modifiers, key: Key) {
    harness.key_press_modifiers(modifiers, key);
    harness.step();
    harness.step();
}

#[test]
fn a_slideshow_of_ten_thousand_photos_reads_the_captions_of_the_slides_around_the_one_shown_only() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    synth::write_folder(photos.path(), u32::try_from(COUNT).unwrap(), 0).unwrap();
    {
        // It waits on each slide: the keys move it.
        let mut engine = Engine::open(data.path()).unwrap();
        let settings = Settings {
            slideshow: SlideshowSettings {
                auto_start: false,
                ..SlideshowSettings::default()
            },
            ..engine.settings().clone()
        };
        let fields = engine.fields().to_vec();
        engine.save_configuration(fields, settings, "user").unwrap();
    }
    // How many captions the worker has read.
    let captions = Arc::new(AtomicUsize::new(0));
    let counted = captions.clone();
    let config = AppConfig {
        worker: WorkerConfig {
            data_dir: data.path().to_path_buf(),
            fpt_folder: None,
            home_trash: None,
            settings_file: None,
        },
        pick_folder: Box::new(|_, done| done(Vec::new())),
        pick_file: Box::new(|_, done| done(None)),
        initial_folder: Some(photos.path().to_path_buf()),
        #[cfg(feature = "ui-test")]
        photo_root: None,
        watch: Some(Arc::new(move |seen| {
            if let Seen::Worker(Evt::Captions { captions, .. }) = seen {
                counted.fetch_add(captions.len(), Ordering::Relaxed);
            }
        })),
    };
    let mut harness = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_max_steps(64)
        .allow_missing_glyphs()
        .renderer(NoRenderer)
        .build_eframe(|created| App::new(config, &created.egui_ctx).expect("the window is made"));
    until(&mut harness, "the folder is open", |app| app.entries().len() == COUNT);
    until(&mut harness, "a photo is selected", |app| !app.selection().is_empty());
    key(&mut harness, Modifiers::COMMAND, Key::A);
    assert_eq!(harness.state().selection().len(), COUNT);

    // Space: the slideshow is there in the frame of the key.
    harness.key_press(Key::Space);
    harness.step();
    let show = harness.state().slideshow().expect("the slideshow is open");
    assert_eq!(show.position, "1 of 10000");
    until_slide(&mut harness, "IMG_00001.jpg", "1 of 10000");
    for n in 2..=6 {
        key(&mut harness, Modifiers::NONE, Key::ArrowRight);
        until_slide(&mut harness, &format!("IMG_{n:05}.jpg"), &format!("{n} of 10000"));
    }
    // Each step asks for the slide after the next one at most.
    let read = captions.load(Ordering::Relaxed);
    assert!((6..=8).contains(&read), "{read} captions were read");

    // Ctrl-F: the Fast Tagger goes through the 10,000 slides from this one, and back.
    key(&mut harness, Modifiers::COMMAND, Key::F);
    until(&mut harness, "the Fast Tagger is at the slide", |app| {
        app.page() == Page::FastTagger
            && app
                .fast_tagger()
                .is_some_and(|fast| fast.name == "IMG_00006.jpg" && fast.position == "6 of 10000")
    });
    key(&mut harness, Modifiers::NONE, Key::Escape);
    // Back at the slide, whose caption is read again: it may have been tagged.
    until_slide(&mut harness, "IMG_00006.jpg", "6 of 10000");
    key(&mut harness, Modifiers::NONE, Key::Escape);
    until(&mut harness, "it ended", |app| app.slideshow().is_none());
    assert_eq!(harness.state().selection().len(), COUNT, "the selection is as it was");
    let read = captions.load(Ordering::Relaxed);
    assert!(read <= 12, "{read} captions were read");
}
