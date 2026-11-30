//! The memory budgets of the larger photo view (SPEC.md §11.2). It is a program of its own: the memory of the
//! process is measured, and it decodes for most of a minute, which the window tests of `window.rs` would
//! feel if it ran beside them.

use eframe::egui::{Event, Key, Modifiers, TexturesDelta};
use egui_kittest::{Harness, TestRenderer};
use fasttagger::app::{App, AppConfig};
use fasttagger::photo::PHOTO_MEMORY;
use fasttagger::worker::WorkerConfig;
use fasttagger_core::synth;
use std::time::{Duration, Instant};

/// Only a test that fails waits this long.
const WAIT: Duration = Duration::from_secs(90);
const COUNT: usize = 50;

/// Draws nothing. The toolkit's own keeps every picture that the window ever showed, for a renderer that
/// never comes.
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
            "{what}: {} {:?}",
            harness.state().folder_status(),
            harness.state().larger_view()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn until_viewed(harness: &mut Harness<'_, App>, name: &str) {
    until(harness, name, |app| {
        app.larger_view()
            .is_some_and(|view| view.name == name && view.size.is_some() && view.note.is_empty())
    });
}

/// The bytes of the pictures of the view that are in the window: not the fonts, and not the grid's.
fn textures(harness: &Harness<'_, App>) -> usize {
    let manager = harness.ctx.tex_manager();
    let manager = manager.read();
    manager
        .allocated()
        .filter(|(_, meta)| meta.name.ends_with(".jpg") && meta.size[0].max(meta.size[1]) > 640)
        .map(|(_, meta)| meta.bytes_used())
        .sum()
}

/// What the process holds in memory, in bytes (Linux).
fn resident() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kilobytes: u64 = line.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kilobytes * 1024)
}

/// What the view remembers stays within its budget, and what is in the window is one picture, however
/// many photos were looked at.
#[test]
fn the_larger_view_goes_through_fifty_large_photos_within_its_memory_budget() {
    let data = tempfile::tempdir().unwrap();
    let photos = tempfile::tempdir().unwrap();
    let spec = synth::JpegSpec {
        width: 5200,
        height: 3900,
        ..synth::JpegSpec::default()
    };
    let bytes = synth::jpeg(&spec).unwrap();
    for i in 1..=COUNT {
        std::fs::write(photos.path().join(format!("IMG_{i:05}.jpg")), &bytes).unwrap();
    }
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
        watch: None,
    };
    let mut harness = Harness::builder()
        .with_size([1400.0, 900.0])
        .with_max_steps(64)
        .allow_missing_glyphs()
        .renderer(NoRenderer)
        .build_eframe(|created| App::new(config, &created.egui_ctx).expect("the window is made"));
    harness.input_mut().max_texture_side = Some(4096);
    until(&mut harness, "the folder is open", |app| app.entries().len() == COUNT);
    harness.key_press_modifiers(Modifiers::COMMAND, Key::O);
    until_viewed(&mut harness, "IMG_00001.jpg");
    let size = |harness: &Harness<'_, App>| harness.state().larger_view().and_then(|view| view.size);
    assert_eq!(size(&harness), Some((2560, 1920)));
    let start = resident();
    let mut most = 0;
    for i in 2..=COUNT {
        harness.key_press(Key::ArrowRight);
        until_viewed(&mut harness, &format!("IMG_{i:05}.jpg"));
        let stats = harness.state().larger_view_stats();
        assert!(stats.memory_bytes <= PHOTO_MEMORY, "{stats:?}");
        let held = textures(&harness);
        assert!(
            (1..=2560 * 1920 * 4).contains(&held),
            "one picture is in the window: {held}"
        );
        most = most.max(resident().unwrap_or(0));
    }
    let stats = harness.state().larger_view_stats();
    assert!(stats.memory_pictures >= 2, "{stats:?}");
    assert!(
        (50..=53).contains(&stats.decoded),
        "each photo is decoded once: {stats:?}"
    );
    // 50 pictures of this size are 737 MB, and 983 MB as textures.
    if let Some(start) = start {
        let grown = most.saturating_sub(start);
        println!("the larger view grew by {} MB over {COUNT} photos", grown / 1_000_000);
        assert!(grown < PHOTO_MEMORY + 250_000_000, "it grew by {grown} bytes");
    }
    // Zoomed, the squares on screen are all that there is of the picture a second time, at each level.
    harness.event(Event::Text("+".to_string()));
    until(&mut harness, "it is zoomed", |app| {
        app.larger_view()
            .is_some_and(|view| view.full.is_some_and(|(_, _, squares)| squares > 0))
    });
    assert_eq!(size(&harness), Some((5200, 3900)));
    let mut level = String::new();
    for _ in 0..60 {
        harness.step();
        let view = harness.state().larger_view().expect("it is open");
        level.clone_from(&view.zoom);
        let squares = view.full.map_or(0, |(_, _, squares)| squares);
        assert!((1..=12).contains(&squares), "{view:?}");
        // The picture to fit, and the squares.
        assert!(textures(&harness) <= (2560 * 1920 + 12 * 1024 * 1024) * 4, "{view:?}");
        if level == "800 %" {
            break;
        }
        harness.event(Event::Text("+".to_string()));
    }
    assert_eq!(level, "800 %");
    let stats = harness.state().larger_view_stats();
    assert!(stats.memory_bytes <= PHOTO_MEMORY, "{stats:?}");
    harness.key_press(Key::Escape);
    until(&mut harness, "it is closed", |app| app.larger_view().is_none());
    harness.step();
    assert_eq!(textures(&harness), 0, "nothing of it stays in the window");
}
