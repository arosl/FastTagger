//! What was not staged in the window: an agent's changes in Pending Changes (SPEC.md §16).
//! That an agent's program stages through the server is in `tests/agent.rs`.

use super::*;
use fasttagger_core::store::StagedBy;

#[test]
fn what_an_agent_stages_is_shown_as_such_and_a_person_writes_it() {
    let data = tempfile::tempdir().unwrap();
    use_list(data.path(), "mine\n", Options::default());
    let (photos, photo) = tagged_folder();
    let before = std::fs::read(&photo).unwrap();
    let mut window = start(data.path());
    window.choose_for("keywords");
    window.open(photos.path());
    let mut agent = Engine::open(data.path()).unwrap();
    agent.set_staged_by(StagedBy::Agent("claude-code".to_string()));
    stage_elsewhere(&agent, &photo, "+++glacier");
    // The window that runs shows it, and the photo is as it was.
    window.until("it is shown", |app| {
        app.pending_count() == 1 && app.held() == ["river", "glacier"]
    });
    assert!(window.cell_says("IMG_00001.jpg").contains("staged"));
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    // What the person stages is beside it, and only the agent's says who staged it.
    window.select("IMG_00002.jpg");
    window.tick("mine");
    window.stage(2);
    window.open_pending(2);
    let by = |window: &Window| -> Vec<(String, String)> {
        let rows = window.app().pending_rows().into_iter();
        rows.map(|row| (row.change, row.by)).collect()
    };
    let agents = ("+++glacier".to_string(), "an agent (claude-code)".to_string());
    assert!(by(&window).contains(&agents), "{:?}", by(&window));
    assert_eq!(by(&window).iter().filter(|(_, by)| !by.is_empty()).count(), 1);
    let row = "IMG_00001.jpg: Keywords: +++glacier, staged by an agent (claude-code)";
    assert!(window.has(Role::ListBoxOption, row));
    assert!(window.says("1 change was not staged in the window"));
    window.all_are_named("Pending Changes with an agent's");
    window.click("Sort by Staged by");
    assert_eq!(by(&window)[1], agents);
    window.click_role(Role::ListBoxOption, row, Modifiers::NONE);
    assert!(window.says("Staged by an agent (claude-code)."));

    // The agent takes back what it staged, and nothing of the person's.
    let pending = agent.pending().unwrap();
    let ids: Vec<String> = pending.iter().map(|op| op.id.clone()).collect();
    let report = agent.discard(&ids).unwrap();
    assert_eq!((report.discarded, report.not_discarded.len()), (1, 1));
    window.until("one is left", |app| app.pending_rows().len() == 1);
    assert!(!window.says("not staged in the window"));
    assert!(!window.has(Role::Button, "Sort by Staged by"));

    // What a person corrects is the person's from then on.
    stage_elsewhere(&agent, &photo, "+++lake");
    window.until("the agent's second", |app| app.pending_rows().len() == 2);
    let row = "IMG_00001.jpg: Keywords: +++lake, staged by an agent (claude-code)";
    window.click_role(Role::ListBoxOption, row, Modifiers::NONE);
    window.go_into("The change of the selected row");
    window.text("; fjord");
    window.key(Key::Enter);
    window.until("it is corrected", |app| {
        let mut rows = app.pending_rows().into_iter();
        rows.any(|row| row.change == "+++lake; fjord" && row.by.is_empty())
    });
    window.key(Key::Escape);
    assert_eq!(std::fs::read(&photo).unwrap(), before);
    assert_eq!(window.write(), "2 photos written.");
    let held: Vec<String> = on_disk(photos.path()).into_iter().map(|(_, held)| held).collect();
    assert_eq!(held, ["river; lake; fjord;", "mine;", ""]);
}

/// What another FastTagger (an agent, a second window) does among the photos without a record in the
/// store, a photo put back from a replace's copy and leftovers removed, is shown in the open window's
/// Recovery view without a user action there.
#[test]
fn a_put_back_and_a_clean_up_elsewhere_leave_the_recovery_view() {
    let data = tempfile::tempdir().unwrap();
    let (photos, photo) = tagged_folder();
    let original = std::fs::read(&photo).unwrap();
    let copy = photos
        .path()
        .join("IMG_00001.jpg.fasttagger-api-0123456789abcdef0123456789abcdef");
    std::fs::rename(&photo, &copy).unwrap();
    let staging = photos.path().join(".fasttagger").join("staging").join("left over");
    std::fs::create_dir_all(&staging).unwrap();
    let mut window = start(data.path());
    window.open(photos.path());
    let put_back = "Restore from the copy: IMG_00001.jpg";
    let clean_up = "Remove leftover working files";
    window.until("it is said", |app| {
        app.notices().iter().any(|notice| notice.about == About::Recovery)
    });
    window.click("Recovery");
    assert_eq!(window.app().page(), Page::Recovery);
    assert!(window.has(Role::Button, put_back) && window.has(Role::Button, clean_up));

    // Another FastTagger on the same store puts the photo back ...
    let agent = Engine::open(data.path()).unwrap();
    agent.recover_api_backup(&copy).unwrap();
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    window.until_view("the put-back is not offered any more", |window| {
        !window.has(Role::Button, put_back)
    });
    assert!(window.has(Role::Button, clean_up));
    // ... and removes the leftovers.
    assert_eq!(agent.clean_staging(photos.path()).unwrap(), 1);
    assert!(!staging.exists());
    window.until_view("nothing is offered", |window| !window.has(Role::Button, clean_up));
    window.until("nothing is said", |app| {
        app.notices().iter().all(|notice| notice.about != About::Recovery)
    });
    assert!(!window.says("leftover working files") && !window.says("waits for your decision"));
}
