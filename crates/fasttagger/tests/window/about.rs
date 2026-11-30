//! About, the licences and the self-test (SPEC.md §14.3, §18.4), in the light and in the dark look.

use super::settings::{in_both_looks, start_in};
use super::*;
use fasttagger_core::engine::CheckResult;

#[test]
fn about_names_the_backend_and_the_facts_of_the_store_and_shows_the_self_test() {
    in_both_looks(|theme| {
        let data = tempfile::tempdir().unwrap();
        let (photos, first) = tagged_folder();
        let original = std::fs::read(&first).unwrap();
        let mut window = start_in(theme, data.path(), no_file());
        window.open(photos.path());
        window.click("Menu");
        window.click("About FastTagger");
        assert_eq!(window.app().page(), Page::About);
        window.until("the facts are there", |app| app.about().facts().len() > 6);
        let facts = window.app().about().facts().to_vec();
        let starts = |start: &str| facts.iter().find(|fact| fact.starts_with(start)).map(String::as_str);
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(
            starts("Metadata backend:"),
            Some(format!("Metadata backend: FastTagger native {version}").as_str())
        );
        assert_eq!(
            starts("Rules for what a write may change:"),
            Some(
                format!(
                    "Rules for what a write may change: version {}.",
                    fasttagger_core::plan::FOOTPRINT_VERSION
                )
                .as_str()
            )
        );
        for gone in ["ExifTool", "Perl", "runtime", "process"] {
            assert!(!facts.iter().any(|fact| fact.contains(gone)), "{gone}: {facts:?}");
        }
        assert!(starts("Store: schema ").is_some());
        assert!(starts("Thumbnails: ").is_some());
        assert!(starts("No settings were imported").is_some());
        assert_eq!(
            starts("Retained originals"),
            Some("Retained originals, by the records: 0, 0 bytes. Folders with retained originals: 0.")
        );
        assert!(window.says(&format!("FastTagger {version}")));
        for fact in &facts {
            assert!(window.says(fact), "{fact}");
        }
        window.all_are_named("About");

        window.click("Run the self-test");
        window.until("the self-test ended", |app| {
            !app.about().is_running() && !app.about().note().is_empty()
        });
        let about = window.app().about();
        assert_eq!(about.note(), "The self-test passed.", "{:?}", about.checks());
        let checks: Vec<(&str, CheckResult)> = about
            .checks()
            .iter()
            .map(|check| (check.name.as_str(), check.result))
            .collect();
        assert_eq!(
            checks,
            [("store", CheckResult::Pass), ("write transaction", CheckResult::Pass)]
        );
        assert!(window.says("The self-test passed."));
        assert!(window.says("PASS"));
        assert!(window.says("write transaction"));
        // The self-test wrote in a folder of its own, which is gone again, and no photo.
        assert!(!names_in(data.path()).iter().any(|name| name.starts_with("selftest")));
        assert_eq!(std::fs::read(&first).unwrap(), original);

        // The licences (SPEC.md §18.4).
        assert!(window.says("under the MIT licence"));
        for named in ["egui", "Roboto", "THIRD_PARTY_LICENSES"] {
            assert!(window.says(named), "{named}");
        }
        window.key(Key::Escape);
        assert_eq!(window.app().page(), Page::Browse);
    });
}

/// What draws the native window is among the facts, and stays when the page is opened again.
#[test]
fn about_says_what_draws_the_window() {
    let data = tempfile::tempdir().unwrap();
    let mut window = start(data.path());
    let drawn = "The window is drawn with DirectX 12 (wgpu), because OpenGL (glow) could not be used: none.";
    window.harness.state_mut().drawn_with(drawn.to_string());
    for _ in 0..2 {
        window.click("Menu");
        window.click("About FastTagger");
        window.until("the facts are there", |app| app.about().facts().len() > 6);
        let facts = window.app().about().facts().to_vec();
        assert_eq!(facts.iter().filter(|fact| *fact == drawn).count(), 1, "{facts:?}");
        assert!(window.says(drawn));
        window.key(Key::Escape);
    }
    // Without a native window there is no such line.
    let other = tempfile::tempdir().unwrap();
    let mut plain = start(other.path());
    plain.click("Menu");
    plain.click("About FastTagger");
    plain.until("the facts are there", |app| app.about().facts().len() > 6);
    let facts = plain.app().about().facts().to_vec();
    assert!(!facts.iter().any(|fact| fact.contains("drawn")), "{facts:?}");
}

#[test]
fn about_says_that_the_worker_is_busy_and_the_self_test_can_be_run_afterwards() {
    let data = tempfile::tempdir().unwrap();
    let (photos, _) = tagged_folder();
    let mut window = start(data.path());
    window.open(photos.path());
    window.fill_queue();
    window.click("Menu");
    window.click("About FastTagger");
    assert_eq!(
        window.app().about().facts(),
        ["FastTagger is busy; try again in a moment"]
    );
    window.click("Run the self-test");
    assert!(!window.app().about().is_running());
    assert!(window.says("The self-test did not run: FastTagger is busy; try again in a moment"));
    window.hold.release();
    window.turn_for(Duration::from_millis(300));
    window.click("Run the self-test");
    // The page says that it runs, also when it was left and opened again.
    assert!(window.app().about().is_running() || window.says("The self-test passed."));
    window.until("the self-test ended", |app| {
        app.about().note() == "The self-test passed."
    });
}
