//! The Classic workflows in the core (SPEC.md §3.2, §3.6, §17.1, §17.4): several
//! selected photos with `***multiple_values***`, append and remove per photo, the hierarchical
//! field and its flat field, abbreviations, settings, the keyword lists as live files, the
//! chooser, edits of pending changes, and View All Metadata. A real backend (the product's here, the
//! oracle in `oracle_backend.rs`), synthetic JPEGs and invented keyword lists.

mod common;

use common::{Lab, iptc, profiles, xmp};
use fasttagger_core::commit::FileOutcome;
use fasttagger_core::engine::{KeywordFileSetting, LibraryState, MetadataRow, SelectionView, Settings, StageRequest};
use fasttagger_core::jpeg::{self, SegmentClass};
use fasttagger_core::keywords::{Chooser, Options};
use fasttagger_core::model::{ConflictCode, EditAction, FieldValue, Reason, RefusalCode};
use fasttagger_core::plan::{self, PlanState};
use fasttagger_core::store::StagedOperation;
use fasttagger_core::table::{CellEdit, CellEntry, CellOutcome, FieldTable};
use std::path::{Path, PathBuf};

fn committed(outcome: &FileOutcome) -> bool {
    matches!(outcome, FileOutcome::Committed { .. })
}

fn select(lab: &Lab, photos: &[&Path]) -> SelectionView {
    let photos: Vec<PathBuf> = photos.iter().map(|photo| photo.to_path_buf()).collect();
    lab.engine
        .view_selection(&photos, &|| false, &mut |_| {})
        .unwrap()
        .expect("nobody stopped the view")
}

fn shown<'a>(view: &'a SelectionView, field_id: &str) -> &'a fasttagger_core::engine::SelectionField {
    view.fields
        .iter()
        .find(|field| field.field_id == field_id)
        .unwrap_or_else(|| unreachable!("no field {field_id}"))
}

fn stage(lab: &Lab, photos: &[&Path], field_id: &str, text: &str) -> fasttagger_core::engine::StageReport {
    lab.engine
        .stage(&StageRequest {
            files: photos.iter().map(|photo| photo.to_path_buf()).collect(),
            field_id: field_id.to_string(),
            text: text.to_string(),
        })
        .unwrap()
}

fn write_all(lab: &Lab) {
    let report = lab.write();
    assert!(
        report.files.iter().all(|(_, outcome)| committed(outcome)),
        "{:?}",
        report.files
    );
}

fn discard_all(lab: &Lab) {
    let ids: Vec<String> = lab.engine.pending().unwrap().into_iter().map(|op| op.id).collect();
    lab.engine.discard(&ids).unwrap();
}

/// Whether a test of writes can run in the place for photos. Where a volume refuses every write by its folder
/// check (macOS exFAT through FSKit), it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("CLASSIC")
}

#[test]
fn a_selection_shows_the_common_value_or_multiple_values() {
    let lab = Lab::new();
    let ab = lab.photo("ab.jpg", vec![xmp(&["a", "b"])]);
    let ab2 = lab.photo("ab2.jpg", vec![xmp(&["a", "b"]), iptc(&["a", "b"])]);
    let ba = lab.photo("ba.jpg", vec![xmp(&["b", "a"])]);
    let none = lab.photo("none.jpg", vec![]);

    // The same value in every photo is shown as it is.
    let same = select(&lab, &[&ab, &ab2]);
    let keywords = shown(&same, "keywords");
    assert_eq!((keywords.text.as_str(), keywords.mixed), ("a; b;", false));
    assert_eq!(keywords.common, ["a", "b"]);
    assert_eq!((same.count, same.read_only.len(), same.unreadable.len()), (2, 0, 0));
    assert_eq!(shown(&same, "title").text, "", "missing everywhere is not mixed");
    assert!(keywords.staged_text.is_none());

    // The same items in another order are different values (FPT, "Special note 1").
    let order = select(&lab, &[&ab, &ba]);
    let keywords = shown(&order, "keywords");
    assert_eq!((keywords.text.as_str(), keywords.mixed), (plan::MULTIPLE_VALUES, true));
    assert_eq!(keywords.common, ["a", "b"], "what every photo holds, for the chooser");
    // Mixed is not empty: a photo without keywords next to one with keywords.
    let partly = select(&lab, &[&ab, &none]);
    assert_eq!(shown(&partly, "keywords").text, plan::MULTIPLE_VALUES);
    assert!(shown(&partly, "keywords").common.is_empty());

    // The marker is a display state: it can never be staged as a value.
    let refused = lab.engine.stage(&StageRequest {
        files: vec![ab.clone(), ba.clone()],
        field_id: "keywords".to_string(),
        text: plan::MULTIPLE_VALUES.to_string(),
    });
    assert!(refused.is_err());
    assert!(lab.engine.pending().unwrap().is_empty());

    // Photos that cannot be read or edited are named, and the others are shown.
    std::fs::write(lab.photos().join("ba.xmp"), b"<x:xmpmeta/>").unwrap();
    let gone = lab.photos().join("gone.jpg");
    let mixed = select(&lab, &[&ab, &ba, &gone]);
    assert_eq!(mixed.count, 2);
    assert_eq!(mixed.unreadable.len(), 1);
    assert_eq!(mixed.read_only.len(), 1);
    assert_eq!(mixed.read_only[0].1.code, RefusalCode::AssociatedSidecar);

    // A view that the selection has moved on from is given up, and progress is counted.
    let photos = vec![ab.clone(), ab2.clone(), none.clone()];
    assert!(
        lab.engine
            .view_selection(&photos, &|| true, &mut |_| {})
            .unwrap()
            .is_none()
    );
    let mut steps = Vec::new();
    lab.engine
        .view_selection(&photos, &|| false, &mut |done| steps.push(done))
        .unwrap();
    assert_eq!(steps, [1, 2, 3]);
}

#[test]
fn append_remove_and_replace_work_on_each_photo_of_a_selection() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let ab = lab.photo("ab.jpg", vec![xmp(&["a", "b"])]);
    let ba = lab.photo("ba.jpg", vec![xmp(&["b", "a"]), iptc(&["b", "a"])]);
    let none = lab.photo("none.jpg", vec![]);
    let all = [ab.as_path(), ba.as_path(), none.as_path()];

    // +++ appends to each photo's own value.
    let report = stage(&lab, &all, "keywords", "+++new; a");
    assert_eq!((report.staged.len(), report.unchanged.len()), (3, 0));
    assert!(
        report
            .staged
            .iter()
            .all(|op| op.action_id == report.staged[0].action_id),
        "one action"
    );
    let view = select(&lab, &all);
    let keywords = shown(&view, "keywords");
    assert_eq!(keywords.text, plan::MULTIPLE_VALUES, "on disk they still differ");
    assert_eq!(keywords.staged_text.as_deref(), Some(plan::MULTIPLE_VALUES));
    assert_eq!(keywords.common, ["a", "new"]);
    write_all(&lab);
    assert_eq!(lab.keywords(&ab), "a; b; new;");
    assert_eq!(lab.keywords(&ba), "b; a; new;");
    assert_eq!(lab.keywords(&none), "new; a;");

    // --- removes from each photo; a photo that does not hold the keyword is not written.
    let report = stage(&lab, &all, "keywords", "---b");
    assert_eq!((report.staged.len(), report.unchanged.len()), (2, 1));
    write_all(&lab);
    assert_eq!(lab.keywords(&ab), "a; new;");
    assert_eq!(lab.keywords(&ba), "a; new;");
    assert_eq!(lab.keywords(&none), "new; a;");
    // Two of them now agree; the third holds the same keywords in another order.
    assert_eq!(shown(&select(&lab, &[&ab, &ba]), "keywords").text, "a; new;");
    assert_eq!(shown(&select(&lab, &all), "keywords").text, plan::MULTIPLE_VALUES);

    // A value without a prefix replaces the field in every photo.
    let report = stage(&lab, &all, "keywords", "x; y");
    assert_eq!(report.staged.len(), 3);
    let staged = select(&lab, &all);
    assert_eq!(shown(&staged, "keywords").staged_text.as_deref(), Some("x; y;"));
    assert!(!shown(&staged, "keywords").mixed);
    write_all(&lab);
    assert_eq!(shown(&select(&lab, &all), "keywords").text, "x; y;");

    // An emptied field clears it, on an explicit Change only.
    stage(&lab, &all, "keywords", "");
    write_all(&lab);
    assert_eq!(shown(&select(&lab, &all), "keywords").text, "");

    // A text field: the same per photo.
    stage(&lab, &[&ab], "title", "One");
    stage(&lab, &all, "title", "+++more");
    write_all(&lab);
    assert_eq!(lab.field(&ab, "title"), "One more");
    assert_eq!(lab.field(&none, "title"), "more");
    assert_eq!(shown(&select(&lab, &all), "title").text, plan::MULTIPLE_VALUES);
}

#[test]
fn two_actions_with_the_same_value_follow_the_fields_own_rule() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("twice.jpg", vec![xmp(&["a"])]);
    // A keyword list holds a keyword once: the second append changes nothing and stages nothing.
    assert_eq!(stage(&lab, &[&photo], "keywords", "+++x").staged.len(), 1);
    let again = stage(&lab, &[&photo], "keywords", "+++x");
    assert_eq!((again.staged.len(), again.unchanged.len()), (0, 1));
    // A text is appended to as often as it is asked.
    assert_eq!(stage(&lab, &[&photo], "title", "+++x").staged.len(), 1);
    assert_eq!(stage(&lab, &[&photo], "title", "+++x").staged.len(), 1);
    let ops = lab.engine.pending().unwrap();
    assert_eq!(ops.len(), 3);
    let mut ids: Vec<&str> = ops.iter().map(|op| op.id.as_str()).collect();
    ids.dedup();
    assert_eq!(ids.len(), 3, "every action has its own operation");
    // Replaying the stored operations is idempotent.
    assert_eq!(lab.engine.store().stage(&ops).unwrap(), 0);
    assert_eq!(lab.engine.pending().unwrap(), ops);
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "a; x;");
    assert_eq!(lab.field(&photo, "title"), "x x");
}

#[test]
fn the_hierarchical_field_also_fills_its_flat_field() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("places.jpg", vec![xmp(&["holiday"])]);
    // FPT's example: the paths go to the hierarchical field, each keyword to the flat field.
    let report = stage(
        &lab,
        &[&photo],
        "hierarchical-keywords",
        "USA; USA|California; USA|California|La Jolla",
    );
    let fields: Vec<&str> = report.staged.iter().map(|op| op.field_id.as_str()).collect();
    assert_eq!(fields, ["hierarchical-keywords", "keywords"]);
    assert_eq!(
        report.staged[0].action_id, report.staged[1].action_id,
        "one user action"
    );
    assert_eq!(
        report.staged[1].action,
        EditAction::Append(vec![
            "USA".to_string(),
            "California".to_string(),
            "La Jolla".to_string()
        ])
    );
    // Both are pending, so both can be reviewed; the photo is as it was.
    let view = lab.engine.view(&photo).unwrap();
    assert_eq!(view.text("keywords"), "holiday;");
    assert_eq!(
        view.field("keywords").unwrap().staged_text.as_deref(),
        Some("holiday; USA; California; La Jolla;")
    );
    write_all(&lab);
    assert_eq!(
        lab.field(&photo, "hierarchical-keywords"),
        "USA; USA|California; USA|California|La Jolla;"
    );
    assert_eq!(
        lab.keywords(&photo),
        "holiday; USA; California; La Jolla;",
        "the flat keyword that was there stays"
    );

    // Keywords that the flat field already holds are not staged again.
    let report = stage(&lab, &[&photo], "hierarchical-keywords", "+++USA|Texas");
    let staged: Vec<(&str, &EditAction)> = report
        .staged
        .iter()
        .map(|op| (op.field_id.as_str(), &op.action))
        .collect();
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[1].0, "keywords");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "holiday; USA; California; La Jolla; Texas;");
    // Taking a path out, or clearing the hierarchy, takes its keywords out of the flat field, in a
    // row of its own. A keyword that a path that stays holds, or that comes from no path, stays
    // (SPEC.md §7.3).
    let removed = stage(&lab, &[&photo], "hierarchical-keywords", "---USA|Texas");
    assert_eq!(
        rows_of(&removed, &photo),
        ["hierarchical ---USA|Texas", "flat ---Texas"]
    );
    assert_eq!(
        removed.staged[0].action_id, removed.staged[1].action_id,
        "one user action"
    );
    let cleared = stage(&lab, &[&photo], "hierarchical-keywords", "");
    assert_eq!(
        rows_of(&cleared, &photo),
        ["hierarchical ", "flat ---USA; California; La Jolla"]
    );
    write_all(&lab);
    assert_eq!(lab.field(&photo, "hierarchical-keywords"), "");
    assert_eq!(lab.keywords(&photo), "holiday;");
}

/// What one action staged for one photo in the pair of keyword fields, as Pending Changes shows it.
fn rows_of(report: &fasttagger_core::engine::StageReport, photo: &Path) -> Vec<String> {
    let of_photo = report.staged.iter().filter(|op| Path::new(&op.path) == photo);
    let row = |op: &StagedOperation| {
        let field = match op.field_id.as_str() {
            "keywords" => "flat",
            _ => "hierarchical",
        };
        format!("{field} {}", plan::entry_text(&op.action))
    };
    of_photo.map(row).collect()
}

/// Photos with these paths and flat keywords in the pair of keyword fields.
fn with_paths(lab: &Lab, photos: &[(&str, &str, &str)]) -> Vec<PathBuf> {
    let made = photos.iter().map(|(name, paths, flat)| {
        let photo = lab.photo(name, vec![]);
        stage(lab, &[&photo], "hierarchical-keywords", paths);
        stage(lab, &[&photo], "keywords", flat);
        photo
    });
    let made = made.collect();
    write_all(lab);
    made
}

/// The pair of keyword fields of a photo on disk.
fn pair(lab: &Lab, photo: &Path) -> (String, String) {
    (lab.field(photo, "hierarchical-keywords"), lab.keywords(photo))
}

fn pair_of(paths: &str, flat: &str) -> (String, String) {
    (paths.to_string(), flat.to_string())
}

#[test]
fn a_removed_path_takes_its_keywords_out_of_the_flat_field_photo_by_photo() {
    if !writes_here() {
        return;
    }
    // SPEC.md §7.3, the flat field when a path goes: `---`, a replace, an emptied field.
    let photos: &[(&str, &str, &str)] = &[
        ("last.jpg", "USA|Texas", "holiday; USA; Texas"),
        ("other.jpg", "USA|Texas; USA|Utah", "USA; Texas; Utah; holiday"),
        ("none.jpg", "Peru|Lima", "Texas; Peru; Lima"),
        ("short.jpg", "USA; USA|Texas", "USA; holiday"),
    ];
    let cases: &[(&str, [(&str, &str); 4])] = &[
        (
            "---USA|Texas",
            [
                ("", "holiday;"),
                ("USA|Utah;", "USA; Utah; holiday;"),
                // The path was not there: the same word as a flat keyword stays.
                ("Peru|Lima;", "Texas; Peru; Lima;"),
                ("USA;", "USA; holiday;"),
            ],
        ),
        (
            "USA|Utah; Peru",
            [
                ("USA|Utah; Peru;", "holiday; USA; Utah; Peru;"),
                ("USA|Utah; Peru;", "USA; Utah; holiday; Peru;"),
                ("USA|Utah; Peru;", "Texas; Peru; USA; Utah;"),
                ("USA|Utah; Peru;", "USA; holiday; Utah; Peru;"),
            ],
        ),
        (
            "",
            [("", "holiday;"), ("", "holiday;"), ("", "Texas;"), ("", "holiday;")],
        ),
    ];
    for (entry, expected) in cases {
        // All photos together, and each of them alone.
        let lab = Lab::new();
        let made = with_paths(&lab, photos);
        let all: Vec<&Path> = made.iter().map(PathBuf::as_path).collect();
        let report = stage(&lab, &all, "hierarchical-keywords", entry);
        assert!(report.not_staged.is_empty(), "{entry}: {:?}", report.not_staged);
        write_all(&lab);
        for (photo, (paths, flat)) in made.iter().zip(expected) {
            assert_eq!(pair(&lab, photo), pair_of(paths, flat), "{entry}: {}", photo.display());
        }
        for (photo, (paths, flat)) in photos.iter().zip(expected) {
            let lab = Lab::new();
            let made = with_paths(&lab, &[*photo]);
            stage(&lab, &[&made[0]], "hierarchical-keywords", entry);
            write_all(&lab);
            assert_eq!(pair(&lab, &made[0]), pair_of(paths, flat), "{entry}: {photo:?} alone");
        }
    }
}

#[test]
fn an_unticked_keyword_leaves_the_flat_field_too() {
    if !writes_here() {
        return;
    }
    // SPEC.md §7.3, in the chooser: photos that agree (one, or several) and photos that differ.
    let mut lab = Lab::new();
    let list = lab.dir.path().join("list.txt");
    std::fs::write(&list, "USA\n Texas\n Utah\nPeru\n").unwrap();
    let fields = lab.engine.fields().to_vec();
    lab.engine
        .save_configuration(fields, settings_with(&[(&list, true)]), "user")
        .unwrap();
    let made = with_paths(
        &lab,
        &[
            ("a.jpg", "USA; USA|Texas", "holiday; USA; Texas"),
            ("b.jpg", "USA; USA|Texas", "Texas; USA"),
            ("c.jpg", "USA; USA|Texas; Peru", "Peru; USA; Texas"),
        ],
    );
    let untick_texas = |photos: &[PathBuf]| {
        let (report, mixed) = choose(&lab, photos, "hierarchical-keywords", &["Texas"]);
        assert!(report.not_staged.is_empty(), "{:?}", report.not_staged);
        (report, mixed)
    };
    // Several photos that differ: only the difference is staged.
    let (report, mixed) = untick_texas(&made);
    assert!(mixed);
    for photo in &made {
        assert_eq!(rows_of(&report, photo), ["hierarchical ---USA|Texas", "flat ---Texas"]);
    }
    discard_all(&lab);
    // Several that agree.
    let (report, mixed) = untick_texas(&made[..2]);
    assert!(!mixed);
    assert_eq!(rows_of(&report, &made[0]), ["hierarchical USA;", "flat ---Texas"]);
    // One.
    let (report, _) = untick_texas(&made[2..]);
    assert_eq!(rows_of(&report, &made[2]), ["hierarchical USA; Peru;", "flat ---Texas"]);
    write_all(&lab);
    assert_eq!(pair(&lab, &made[0]), pair_of("USA;", "holiday; USA;"));
    assert_eq!(pair(&lab, &made[1]), pair_of("USA;", "USA;"));
    assert_eq!(pair(&lab, &made[2]), pair_of("USA; Peru;", "Peru; USA;"));
    // An untouched chooser changes nothing: only what the user touches changes (SPEC.md §7.3).
    let (report, _) = choose(&lab, &made[..1], "hierarchical-keywords", &[]);
    assert_eq!((report.staged.len(), report.unchanged.len()), (0, 1));
}

/// Opens the chooser for these photos, toggles these keywords and stages the change, as the window
/// does. Also whether the photos differed.
fn choose(
    lab: &Lab,
    photos: &[PathBuf],
    field_id: &str,
    keywords: &[&str],
) -> (fasttagger_core::engine::StageReport, bool) {
    let now = lab.engine.library();
    let library = &now.library;
    let selected: Vec<&Path> = photos.iter().map(PathBuf::as_path).collect();
    let view = select(lab, &selected);
    let field = shown(&view, field_id);
    let hierarchical = field_id == "hierarchical-keywords";
    let mut chooser = Chooser::open(library, &field.common, hierarchical, lab.engine.settings().chooser);
    for keyword in keywords {
        let node = library.nodes.iter().position(|node| node.text == *keyword).unwrap();
        chooser.toggle(library, node);
    }
    let actions = chooser.actions(library, &field.common, field.mixed);
    let staged = lab
        .engine
        .stage_actions(photos, field_id, &actions, &library.fingerprint);
    (staged.unwrap(), field.mixed)
}

#[test]
fn groups_of_photos_are_tagged_from_the_list_one_after_the_other() {
    if !writes_here() {
        return;
    }
    // The users' work (the FPT features in use, SPEC.md §3.2): select the photos that need a
    // keyword, tick it, Change, the next group, and one Write at the end.
    let mut lab = Lab::new();
    let list = lab.dir.path().join("list.txt");
    std::fs::write(&list, "nature\n jungle\n cenote\nbird\n").unwrap();
    let fields = lab.engine.fields().to_vec();
    lab.engine
        .save_configuration(fields, settings_with(&[(&list, true)]), "user")
        .unwrap();
    for field_id in ["hierarchical-keywords", "keywords"] {
        let name = |n: usize| format!("{field_id}-{n}.jpg");
        let photos: Vec<PathBuf> = (0..4)
            .map(|n| match n {
                0 => lab.photo(&name(n), vec![]),
                _ => lab.photo(&name(n), vec![xmp(&["trip", &format!("day {n}")])]),
            })
            .collect();
        let before: Vec<Vec<u8>> = photos.iter().map(|photo| std::fs::read(photo).unwrap()).collect();
        for (group, keyword) in [(0..3, "jungle"), (1..4, "cenote"), (3..4, "bird"), (0..1, "bird")] {
            let (report, _) = choose(&lab, &photos[group], field_id, &[keyword]);
            assert!(report.not_staged.is_empty() && report.unchanged.is_empty());
        }
        let now: Vec<Vec<u8>> = photos.iter().map(|photo| std::fs::read(photo).unwrap()).collect();
        assert!(now == before, "nothing is written before Write");
        let written = lab.write();
        assert_eq!(written.files.len(), 4);
        assert!(written.files.iter().all(|(_, outcome)| committed(outcome)));
        let flat: Vec<String> = photos.iter().map(|photo| lab.keywords(photo)).collect();
        assert_eq!(
            flat,
            [
                "nature; jungle; bird;",
                "trip; day 1; nature; jungle; cenote;",
                "trip; day 2; nature; jungle; cenote;",
                // The chooser of the flat field puts what is in no list last for one photo, and for
                // several that agree, as in FPT.
                match field_id {
                    "keywords" => "nature; cenote; bird; trip; day 3;",
                    _ => "trip; day 3; nature; cenote; bird;",
                },
            ]
        );
        let paths: Vec<String> = photos
            .iter()
            .map(|photo| lab.field(photo, "hierarchical-keywords"))
            .collect();
        let expected = match field_id {
            "keywords" => [""; 4],
            _ => [
                "nature; nature|jungle; bird;",
                "nature; nature|jungle; nature|cenote;",
                "nature; nature|jungle; nature|cenote;",
                "nature; nature|cenote; bird;",
            ],
        };
        assert_eq!(paths, expected);
    }
}

#[test]
fn a_path_that_was_only_staged_leaves_the_photos_own_keyword() {
    // SPEC.md §7.3: flat keywords that come from no path stay.
    let lab = Lab::new();
    let photo = lab.photo("own.jpg", vec![xmp(&["USA", "holiday"])]);
    stage(&lab, &[&photo], "hierarchical-keywords", "+++USA|Texas");
    stage(&lab, &[&photo], "hierarchical-keywords", "---USA|Texas");
    assert_eq!(
        lab.engine.view(&photo).unwrap().text("keywords"),
        "USA; holiday;",
        "as on disk"
    );
    let review = lab.engine.review().unwrap();
    assert_eq!(review.plans[0].state, PlanState::NoOp, "{:?}", review.plans[0].changes);
}

#[test]
fn an_edited_row_of_a_path_takes_its_flat_row_along() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let made = with_paths(
        &lab,
        &[
            ("a.jpg", "USA|Texas; USA|Utah", "USA; Texas; Utah"),
            ("b.jpg", "USA|Texas; USA|Utah", "USA; Texas; Utah"),
        ],
    );
    let report = stage(&lab, &[&made[0], &made[1]], "hierarchical-keywords", "---USA|Texas");
    assert_eq!(report.staged.len(), 4);
    // The wrong path was typed: the flat keyword of the first one must not go with the new one.
    let edited = lab.engine.replace_pending(&report.staged[0].id, "---USA|Utah").unwrap();
    assert_eq!(rows_of(&edited, &made[0]), ["hierarchical ---USA|Utah", "flat ---Utah"]);
    assert_eq!(lab.engine.pending_count().unwrap(), 4, "the other photo's rows stay");
    // A flat row that was edited itself is the user's own, and stays.
    let own = lab.engine.replace_pending(&edited.staged[1].id, "---USA").unwrap();
    assert_eq!(rows_of(&own, &made[0]), ["flat ---USA"]);
    let again = lab
        .engine
        .replace_pending(&edited.staged[0].id, "---USA|Texas")
        .unwrap();
    assert_eq!(
        rows_of(&again, &made[0]),
        ["hierarchical ---USA|Texas", "flat ---Texas"]
    );
    write_all(&lab);
    assert_eq!(pair(&lab, &made[0]), pair_of("USA|Utah;", "Utah;"));
    assert_eq!(pair(&lab, &made[1]), pair_of("USA|Utah;", "USA; Utah;"));
}

#[test]
fn another_hierarchical_field_of_the_photo_keeps_its_keywords_in_the_flat_field() {
    if !writes_here() {
        return;
    }
    // SPEC.md §7.3: a flat keyword goes only when no path that stays in the photo holds it.
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let mut second = fields.iter().find(|f| f.flat_field.is_some()).unwrap().clone();
    second.id = "creators".to_string();
    second.label = "Creators".to_string();
    second.tags = vec!["XMP-dc:Creator".to_string()];
    fields.push(second);
    lab.engine
        .save_configuration(fields, Settings::default(), "user")
        .unwrap();
    let photo = lab.photo("two.jpg", vec![]);
    stage(&lab, &[&photo], "hierarchical-keywords", "people|Ann|garden");
    stage(&lab, &[&photo], "creators", "people|Ann");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "people; Ann; garden;");
    stage(&lab, &[&photo], "hierarchical-keywords", "");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "people; Ann;");
    stage(&lab, &[&photo], "creators", "---people|Ann");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "");
}

#[test]
fn append_and_remove_keep_what_only_one_tag_of_a_field_holds() {
    if !writes_here() {
        return;
    }
    // SPEC.md §3.6: the first tag is shown and all are written, and `+++` and `---` apply to each
    // tag's own list, with one and several photos.
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let keywords = fields.iter_mut().find(|field| field.id == "keywords").unwrap();
    keywords.tags = vec!["IPTC:Keywords".to_string(), "XMP-dc:Subject".to_string()];
    lab.engine
        .save_configuration(fields, Settings::default(), "user")
        .unwrap();
    let both = |photo: &Path| -> [String; 2] {
        let rows = lab.engine.all_metadata(photo).unwrap();
        ["Keywords", "Subject"].map(|tag| {
            let row = rows.iter().find(|row| row.tag == tag);
            row.map_or(String::new(), |row| row.value.clone())
        })
    };
    let made = || {
        [
            lab.photo("differ.jpg", vec![iptc(&["a", "x"]), xmp(&["x", "b"])]),
            lab.photo("xmp.jpg", vec![xmp(&["b", "x"])]),
            lab.photo("iptc.jpg", vec![iptc(&["a", "x"])]),
            lab.photo("second.jpg", vec![iptc(&["a"]), xmp(&["x"])]),
        ]
    };
    let cases: &[(&str, [[&str; 2]; 4])] = &[
        (
            "+++new",
            [
                ["a; x; new", "x; b; new"],
                ["new", "b; x; new"],
                ["a; x; new", "new"],
                ["a; new", "x; new"],
            ],
        ),
        ("---x", [["a", "b"], ["", "b"], ["a", ""], ["a", ""]]),
        ("z; y", [["z; y", "z; y"]; 4]),
        ("", [["", ""]; 4]),
    ];
    for (entry, expected) in cases {
        let photos = made();
        let all: Vec<&Path> = photos.iter().map(PathBuf::as_path).collect();
        let report = stage(&lab, &all, "keywords", entry);
        // An emptied field that shows nothing already is no change, as before.
        let unchanged = if entry.is_empty() { 1 } else { 0 };
        assert_eq!(report.unchanged.len(), unchanged, "{entry}");
        write_all(&lab);
        for (photo, expected) in photos.iter().zip(expected) {
            if entry.is_empty() && photo.ends_with("xmp.jpg") {
                assert_eq!(both(photo), ["", "b; x"]);
                continue;
            }
            assert_eq!(both(photo), *expected, "{entry}: {}", photo.display());
        }
        // Each photo alone.
        let alone = made();
        for photo in &alone {
            stage(&lab, &[photo], "keywords", entry);
            lab.write();
        }
        for (one, of_all) in alone.iter().zip(&photos) {
            assert_eq!(both(one), both(of_all), "{entry}");
        }
    }
}

#[test]
fn an_untouched_entry_adds_nothing_to_the_flat_field_of_a_path_that_the_photo_held() {
    if !writes_here() {
        return;
    }
    // SPEC.md §3.7 "No-ops are skipped"; §7.3: only what the user touches changes, and the flat
    // field follows the paths.
    let lab = Lab::new();
    let photo = lab.photo("held.jpg", vec![xmp(&["holiday"])]);
    stage(&lab, &[&photo], "hierarchical-keywords", "USA|California");
    write_all(&lab);
    // The flat field loses a keyword of the path that the photo holds.
    stage(&lab, &[&photo], "keywords", "---California");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "holiday; USA;");

    // The same value again (an untouched chooser, or a typed replace that repeats the path).
    let report = stage(&lab, &[&photo], "hierarchical-keywords", "USA|California");
    assert!(report.staged.is_empty(), "{:?}", report.staged);
    assert_eq!(report.unchanged.len(), 1);
    // `+++` of a held path is a no-op too.
    let report = stage(&lab, &[&photo], "hierarchical-keywords", "+++USA|California");
    assert!(report.staged.is_empty(), "{:?}", report.staged);
    assert_eq!(lab.engine.pending_count().unwrap(), 0);

    // One new tick: only the keywords of the new path come in.
    let report = stage(&lab, &[&photo], "hierarchical-keywords", "USA|California; USA|Texas");
    let flat: Vec<&EditAction> = report
        .staged
        .iter()
        .filter(|op| op.field_id == "keywords")
        .map(|op| &op.action)
        .collect();
    assert_eq!(
        flat,
        [&EditAction::Append(vec!["USA".to_string(), "Texas".to_string()])]
    );
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "holiday; USA; Texas;");
    assert_eq!(lab.field(&photo, "hierarchical-keywords"), "USA|California; USA|Texas;");
}

#[test]
fn the_flat_field_is_completed_for_each_photo_of_a_selection_by_its_own_paths() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let has = lab.photo("has.jpg", vec![]);
    let lacks = lab.photo("lacks.jpg", vec![]);
    stage(&lab, &[&has], "hierarchical-keywords", "Peru|Lima");
    write_all(&lab);
    stage(&lab, &[&has], "keywords", "---Lima");
    write_all(&lab);
    assert_eq!(lab.keywords(&has), "Peru;");

    // Both photos get the entry as a replace. `has` held the path already, `lacks` did not.
    let report = stage(&lab, &[&has, &lacks], "hierarchical-keywords", "Peru|Lima");
    assert_eq!(report.unchanged.len(), 1, "the photo that held the path is a no-op");
    write_all(&lab);
    assert_eq!(lab.keywords(&has), "Peru;");
    assert_eq!(lab.keywords(&lacks), "Peru; Lima;");
}

#[test]
fn abbreviations_expand_whole_words_when_an_entry_is_staged() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let photo = lab.photo("abbr.jpg", vec![]);
    let table = vec![
        ("a".to_string(), "apple;".to_string()),
        ("b".to_string(), "banana;".to_string()),
        ("nyc".to_string(), "New York City".to_string()),
    ];
    let fields = lab.engine.fields().to_vec();
    let settings = Settings {
        abbreviations: table.clone(),
        use_abbreviations: true,
        ..Settings::default()
    };
    lab.engine
        .save_configuration(fields.clone(), settings.clone(), "user")
        .unwrap();

    // FPT: "a b c" may expand; "abc" does not.
    stage(&lab, &[&photo], "keywords", "a b abc");
    stage(&lab, &[&photo], "city", "nyc");
    stage(&lab, &[&photo], "title", "+++nyc at night, nycx");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "apple; banana; abc;");
    assert_eq!(lab.field(&photo, "city"), "New York City");
    assert_eq!(lab.field(&photo, "title"), "New York City at night, nycx");

    // Switched off, nothing expands: "a b" is one keyword.
    let off = Settings {
        use_abbreviations: false,
        ..settings
    };
    lab.engine.save_configuration(fields, off, "user").unwrap();
    stage(&lab, &[&photo], "keywords", "a b");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "a b;");
    // The pure rule, with the cases the guide does not show.
    let expand = |text: &str| plan::expand_abbreviations(text, &table);
    assert_eq!(expand("  ---a"), "  ---apple;");
    assert_eq!(expand("a;"), "a;", "a semicolon is not white space");
    assert_eq!(expand("nyc\ta"), "New York City\tapple;");
    assert_eq!(expand("A"), "A", "matching is exact");
    assert_eq!(expand(""), "");
}

#[test]
fn saved_fields_survive_a_restart_and_a_changed_field_needs_a_review() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let photo = lab.photo("fields.jpg", vec![xmp(&["old"])]);
    assert_eq!(
        lab.engine.fields().len(),
        8,
        "a new installation has the default fields"
    );
    stage(&lab, &[&photo], "keywords", "+++staged before");

    // FPT's own example of a field with two tags, saved as the user's.
    let mut fields = lab.engine.fields().to_vec();
    let keywords = fields.iter_mut().find(|field| field.id == "keywords").unwrap();
    keywords.tags = vec!["IPTC:Keywords".to_string(), "XMP-dc:Subject".to_string()];
    keywords.provenance = "user".to_string();
    fields.retain(|field| field.id != "country");
    lab.engine
        .save_configuration(fields.clone(), Settings::default(), "user")
        .unwrap();

    let lab = lab.restart();
    assert_eq!(lab.engine.fields(), fields.as_slice());
    assert_eq!(lab.engine.view(&photo).unwrap().fields.len(), 7);
    // The edit that was staged for the old tags is still there, and is not written blindly.
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    let review = lab.engine.review().unwrap();
    assert!(
        matches!(&review.plans[0].state, PlanState::Conflict(c) if c.code == ConflictCode::FieldDefinitionChanged),
        "{:?}",
        review.plans[0].state
    );
    let outcome = lab.write().files.remove(0).1;
    assert!(matches!(&outcome, FileOutcome::Conflict(c) if c.code == ConflictCode::FieldDefinitionChanged));
    assert_eq!(lab.keywords(&photo), "", "the first tag is shown: there is no IPTC yet");
    // Reviewed and staged again, it is written to both tags.
    discard_all(&lab);
    stage(&lab, &[&photo], "keywords", "old; staged again");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "old; staged again;");
    let rows = lab.engine.all_metadata(&photo).unwrap();
    let values: Vec<(&str, &str)> = rows
        .iter()
        .filter(|row| row.tag == "Keywords" || row.tag == "Subject")
        .map(|row| (row.group.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(
        values,
        [("IPTC", "old; staged again"), ("XMP:XMP-dc", "old; staged again")]
    );
}

fn settings_with(files: &[(&Path, bool)]) -> Settings {
    Settings {
        keyword_files: files
            .iter()
            .map(|(path, active)| KeywordFileSetting {
                path: path.to_string_lossy().into_owned(),
                active: *active,
            })
            .collect(),
        chooser: Options {
            parents: true,
            ..Options::default()
        },
        ..Settings::default()
    }
}

#[test]
fn the_keyword_lists_are_live_files_and_never_change_what_is_staged() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let lists = lab.dir.path().join("lists");
    std::fs::create_dir(&lists).unwrap();
    let (nature, places, off) = (
        lists.join("nature.txt"),
        lists.join("places.txt"),
        lists.join("off.txt"),
    );
    std::fs::write(&nature, "nature\n geyser\n lake\n").unwrap();
    std::fs::write(&places, "Norway\n Telemark\n").unwrap();
    std::fs::write(&off, "never read\n").unwrap();
    let fields = lab.engine.fields().to_vec();
    lab.engine
        .save_configuration(
            fields,
            settings_with(&[(&nature, true), (&places, true), (&off, false)]),
            "user",
        )
        .unwrap();

    let first = lab.engine.library();
    assert_eq!(first.state, LibraryState::Valid);
    let names: Vec<&str> = first.library.nodes.iter().map(|node| node.text.as_str()).collect();
    assert_eq!(
        names,
        ["nature", "geyser", "lake", "Norway", "Telemark"],
        "active files only, in order"
    );
    let original = (std::fs::read(&nature).unwrap(), std::fs::read(&places).unwrap());

    // A choice is staged: its values are resolved now.
    let photo = lab.photo("live.jpg", vec![xmp(&["lake", "my own"])]);
    let mut chooser = Chooser::open(
        &first.library,
        &["lake".to_string(), "my own".to_string()],
        false,
        lab.engine.settings().chooser,
    );
    let geyser = first
        .library
        .nodes
        .iter()
        .position(|node| node.text == "geyser")
        .unwrap();
    chooser.toggle(&first.library, geyser);
    let values = chooser.values(&first.library);
    assert_eq!(values, ["lake", "nature", "geyser", "my own"]);
    let action = EditAction::Set(FieldValue::List(values));
    let staged = lab
        .engine
        .stage_actions(
            std::slice::from_ref(&photo),
            "keywords",
            std::slice::from_ref(&action),
            &first.library.fingerprint,
        )
        .unwrap();
    assert_eq!(staged.staged.len(), 1);
    assert_eq!(
        staged.staged[0].library_fingerprint.as_deref(),
        Some(first.library.fingerprint.as_str())
    );
    let pending = lab.engine.pending().unwrap();

    // The file is edited while the chooser is open: the lists follow, and the old choice
    // cannot be staged any more.
    std::fs::write(&nature, "nature\n geyser\n lake\n waterfall\n").unwrap();
    let second = lab.engine.library();
    assert_eq!(second.state, LibraryState::Valid);
    assert_ne!(second.library.fingerprint, first.library.fingerprint);
    assert!(second.library.nodes.iter().any(|node| node.text == "waterfall"));
    let late = lab.engine.stage_actions(
        std::slice::from_ref(&photo),
        "keywords",
        &[action],
        &first.library.fingerprint,
    );
    assert!(late.unwrap_err().message.contains("keyword lists changed"));
    // What was staged before the edit is exactly what it was.
    assert_eq!(lab.engine.pending().unwrap(), pending);

    // A file that cannot be read: the last good lists stay for display, and nothing new can be
    // staged from them.
    std::fs::remove_file(&places).unwrap();
    let stale = lab.engine.library();
    assert!(
        matches!(&stale.state, LibraryState::Stale(reason) if reason.contains("places.txt")),
        "{:?}",
        stale.state
    );
    assert_eq!(stale.library.fingerprint, second.library.fingerprint);
    let refused = lab.engine.stage_actions(
        std::slice::from_ref(&photo),
        "keywords",
        &[EditAction::Append(vec!["waterfall".to_string()])],
        &stale.library.fingerprint,
    );
    assert!(refused.is_err());

    // A restart with the file still missing: no lists at all, and the staged edit is written
    // as it was staged.
    let lab = lab.restart();
    let invalid = lab.engine.library();
    assert!(matches!(&invalid.state, LibraryState::Invalid(reason) if reason.contains("places.txt")));
    assert!(invalid.library.nodes.is_empty());
    assert_eq!(lab.engine.pending().unwrap(), pending);
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "lake; nature; geyser; my own;");

    // The file is back: valid again. FastTagger never wrote to a list file.
    std::fs::write(&places, &original.1).unwrap();
    assert_eq!(lab.engine.library().state, LibraryState::Valid);
    assert_eq!(std::fs::read(&places).unwrap(), original.1);
    assert_eq!(std::fs::read(&off).unwrap(), b"never read\n");
    let _ = original.0;
}

#[test]
fn a_choice_for_photos_that_differ_changes_only_what_was_ticked() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let list = lab.dir.path().join("list.txt");
    std::fs::write(&list, "fruit\n apple\n pear\ncolour\n red\n").unwrap();
    let fields = lab.engine.fields().to_vec();
    lab.engine
        .save_configuration(fields, settings_with(&[(&list, true)]), "user")
        .unwrap();
    let one = lab.photo("one.jpg", vec![xmp(&["apple", "red", "only in one"])]);
    let two = lab.photo("two.jpg", vec![xmp(&["red", "apple", "only in two"])]);

    let view = select(&lab, &[&one, &two]);
    let keywords = shown(&view, "keywords");
    assert!(keywords.mixed);
    assert_eq!(keywords.common, ["apple", "red"]);
    // The chooser opens on what both photos hold. The user unticks "red" and ticks "pear".
    let now = lab.engine.library();
    let library = &now.library;
    let node = |text: &str| library.nodes.iter().position(|node| node.text == text).unwrap();
    let mut chooser = Chooser::open(library, &keywords.common, false, lab.engine.settings().chooser);
    chooser.toggle(library, node("red"));
    chooser.toggle(library, node("pear"));
    let after = chooser.values(library);
    assert_eq!(after, ["apple", "fruit", "pear"]);
    // For photos that differ, the difference is staged: what was added and what was taken out.
    let added: Vec<String> = after
        .iter()
        .filter(|value| !keywords.common.contains(value))
        .cloned()
        .collect();
    let removed: Vec<String> = keywords
        .common
        .iter()
        .filter(|value| !after.contains(value))
        .cloned()
        .collect();
    let actions = [EditAction::Append(added), EditAction::Remove(removed)];
    let report = lab
        .engine
        .stage_actions(&[one.clone(), two.clone()], "keywords", &actions, &library.fingerprint)
        .unwrap();
    assert_eq!(report.staged.len(), 4, "two operations for each photo, one user action");
    write_all(&lab);
    assert_eq!(lab.keywords(&one), "apple; only in one; fruit; pear;");
    assert_eq!(lab.keywords(&two), "apple; only in two; fruit; pear;");
}

/// SPEC.md §17.1 "a restart with a stale library": the application starts again and a keyword list
/// of its settings is gone. There are no lists to choose from, and what was chosen and staged
/// before is values, which need no list.
/// FPT's MultiTagger, its matrix of boxes and its Save Lists (SPEC.md §3.2): what it asks of the
/// engine.
#[test]
fn the_multitagger_stages_ticks_and_keeps_its_lists_in_a_file() {
    if !writes_here() {
        return;
    }
    use fasttagger_core::multitag::{Column, FILE, project, toggle};
    let mut lab = Lab::new();
    // A list value is no typed text: no abbreviation is expanded in it.
    let settings = Settings {
        abbreviations: vec![("a".to_string(), "expanded".to_string())],
        use_abbreviations: true,
        ..Settings::default()
    };
    let fields = lab.engine.fields().to_vec();
    lab.engine.save_configuration(fields, settings, "user").unwrap();
    let first = lab.photo("first.jpg", vec![xmp(&["a", "b"]), iptc(&["a", "b"])]);
    let second = lab.photo("second.jpg", vec![xmp(&["b"])]);
    let list = |tag: &str, category: &str, values: &[&str]| Column {
        tag: tag.to_string(),
        category: category.to_string(),
        values: values.iter().map(|value| value.to_string()).collect(),
    };
    let columns = [
        list("MWG:KEYWORDS", "letters", &["a", "b"]),
        list("XMP:XMP-LR:HIERARCHICALSUBJECT", "places", &["USA|California"]),
    ];
    let photos = [first.clone(), second.clone()];
    let mut view = select(&lab, &[&first, &second]);
    assert_eq!(shown(&view, "keywords").common, ["b"]);
    assert_eq!(shown(&view, "keywords").held, ["a", "b"]);

    // Held by one: the click adds it to the other. Then held by all: it goes from both.
    for (value, expected) in [("a", ["a; b;", "b; a;"]), ("b", ["a;", "a;"])] {
        let action = toggle(&columns, 0, value, &view.fields).unwrap();
        let report = lab.engine.stage_tick(&photos, "keywords", &action).unwrap();
        assert_eq!(report.not_staged, []);
        let field = view
            .fields
            .iter_mut()
            .find(|field| field.field_id == "keywords")
            .unwrap();
        project(field, &action);
        let staged = photos.each_ref().map(|photo| {
            let view = lab.engine.view(photo).unwrap();
            let field = view.fields.iter().find(|field| field.field_id == "keywords").unwrap();
            field.staged_text.clone().unwrap_or_else(|| field.text.clone())
        });
        assert_eq!(staged, expected.map(str::to_string), "{value}");
        // What the matrix shows before it reads the photos again is what it shows after.
        let read = select(&lab, &[&first, &second]);
        let sorted = |view: &SelectionView| {
            let (mut common, mut held) = (
                shown(view, "keywords").common.clone(),
                shown(view, "keywords").held.clone(),
            );
            common.sort();
            held.sort();
            (common, held)
        };
        assert_eq!(sorted(&view), sorted(&read));
    }
    // A path takes its keywords along into the flat field.
    let action = toggle(&columns, 1, "USA|California", &view.fields).unwrap();
    let report = lab
        .engine
        .stage_tick(&photos[1..], "hierarchical-keywords", &action)
        .unwrap();
    assert_eq!(report.staged.len(), 2);
    write_all(&lab);
    assert_eq!(lab.keywords(&first), "a;");
    assert_eq!(lab.keywords(&second), "a; USA; California;");

    // What no entry may hold, no tick may.
    let marker = EditAction::Append(vec![plan::MULTIPLE_VALUES.to_string()]);
    assert!(lab.engine.stage_tick(&photos, "keywords", &marker).is_err());
    assert!(lab.engine.stage_tick(&photos, "no-field", &action).is_err());
    assert!(lab.engine.pending().unwrap().is_empty());

    // The lists: none, saved into FastTagger's own file, then another file. It is remembered.
    let none = lab.engine.multi_lists().unwrap();
    assert_eq!((none.columns.len(), none.sha256.as_ref()), (0, None));
    assert_eq!(none.path, lab.data_dir().join(FILE));
    let saved = lab.engine.save_multi_lists(&none.path, None, &columns).unwrap();
    assert_eq!(lab.engine.multi_lists().unwrap(), saved);
    let elsewhere = lab.photos().join("lists.txt");
    std::fs::write(&elsewhere, "keyword\n").unwrap();
    assert!(lab.engine.use_multi_lists(&elsewhere).is_err());
    assert_eq!(another_engine(&lab).multi_lists().unwrap(), saved);
    std::fs::write(&elsewhere, "[MWG:KEYWORDS]\n [other]\n").unwrap();
    let used = lab.engine.use_multi_lists(&elsewhere).unwrap();
    assert_eq!(another_engine(&lab).multi_lists().unwrap(), used);
    // While the chosen file is away, no other lists take its place.
    std::fs::rename(&elsewhere, lab.photos().join("away.txt")).unwrap();
    assert!(lab.engine.multi_lists().unwrap_err().message.contains("is not there"));
}

#[test]
fn a_restart_with_a_keyword_list_that_is_gone_keeps_what_is_staged() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let list = lab.dir.path().join("list.txt");
    std::fs::write(&list, "nature\n geyser\n").unwrap();
    let fields = lab.engine.fields().to_vec();
    lab.engine
        .save_configuration(fields, settings_with(&[(&list, true)]), "user")
        .unwrap();
    let photo = lab.photo("p.jpg", vec![xmp(&["old"])]);
    let lists = lab.engine.library();
    assert_eq!(lists.state, LibraryState::Valid);
    let geyser = lists
        .library
        .nodes
        .iter()
        .position(|node| node.text == "geyser")
        .unwrap();
    let options = lab.engine.settings().chooser;
    let mut chooser = Chooser::open(&lists.library, &["old".to_string()], false, options);
    chooser.toggle(&lists.library, geyser);
    let chosen = EditAction::Set(FieldValue::List(chooser.values(&lists.library)));
    lab.engine
        .stage_actions(
            std::slice::from_ref(&photo),
            "keywords",
            std::slice::from_ref(&chosen),
            &lists.library.fingerprint,
        )
        .unwrap();
    let staged = lab.engine.pending().unwrap();
    assert_eq!(staged.len(), 1);

    std::fs::remove_file(&list).unwrap();
    let lab = lab.restart();
    // After a restart there are no last good lists to show.
    let now = lab.engine.library();
    assert!(matches!(now.state, LibraryState::Invalid(_)), "{:?}", now.state);
    assert!(now.library.nodes.is_empty());
    // Nothing can be chosen while the lists are invalid.
    let refused = lab.engine.stage_actions(
        std::slice::from_ref(&photo),
        "keywords",
        &[EditAction::Append(vec!["from nowhere".to_string()])],
        &now.library.fingerprint,
    );
    assert!(refused.unwrap_err().message.contains("keyword lists changed"));
    // What was staged is as it was, and it is written as it was chosen.
    assert_eq!(lab.engine.pending().unwrap(), staged);
    assert!(committed(&lab.write().files[0].1));
    // (The keyword that is in no list comes after the chosen ones, as in FPT's order: SPEC.md §3.5.)
    assert_eq!(lab.keywords(&photo), "nature; geyser; old;");
    // With the file back, the lists are valid again.
    std::fs::write(&list, "nature\n geyser\n").unwrap();
    assert_eq!(lab.engine.library().state, LibraryState::Valid);
}

#[test]
fn a_pending_change_is_edited_and_deleted_by_its_id() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let one = lab.photo("one.jpg", vec![xmp(&["a"])]);
    let two = lab.photo("two.jpg", vec![xmp(&["a"])]);
    let staged = stage(&lab, &[&one, &two], "keywords", "+++tpyo");
    let (first, second) = (staged.staged[0].clone(), staged.staged[1].clone());

    // The value of one row is corrected: a new operation takes its place, the other row stays.
    let edited = lab.engine.replace_pending(&first.id, "+++typo").unwrap();
    assert_eq!(edited.staged.len(), 1);
    assert_ne!(edited.staged[0].id, first.id);
    let pending = lab.engine.pending().unwrap();
    let ids: Vec<&str> = pending.iter().map(|op| op.id.as_str()).collect();
    assert_eq!(ids, [second.id.as_str(), edited.staged[0].id.as_str()]);
    // An entry that is refused leaves the row as it was.
    assert!(lab.engine.replace_pending(&second.id, plan::MULTIPLE_VALUES).is_err());
    assert_eq!(lab.engine.pending().unwrap(), pending);
    // An entry that changes nothing in the photo removes the row.
    let nothing = lab.engine.replace_pending(&second.id, "a").unwrap();
    assert_eq!((nothing.staged.len(), nothing.unchanged.len()), (0, 1));
    assert_eq!(lab.engine.pending().unwrap().len(), 1);
    // A row that is gone cannot be edited.
    assert!(lab.engine.replace_pending(&first.id, "+++x").is_err());

    // The review of what is left: one photo will change, with its before and after.
    let review = lab.engine.review().unwrap();
    assert_eq!((review.impact.will_change, review.impact.no_op), (1, 0));
    let change = &review.plans[0].changes[0];
    assert_eq!(
        (plan::display(&change.before), plan::display(&change.after)),
        ("a;".to_string(), "a; typo;".to_string())
    );
    let effects = &review.plans[0].footprint.effects;
    let before: Vec<(String, Option<&[String]>)> = effects
        .iter()
        .map(|effect| (effect.tag.to_string(), effect.before.as_deref()))
        .collect();
    let old = ["a".to_string()];
    assert_eq!(
        before,
        [
            ("IPTC:Keywords".to_string(), None),
            ("XMP-dc:Subject".to_string(), Some(&old[..]))
        ]
    );
    write_all(&lab);
    assert_eq!(lab.keywords(&one), "a; typo;");
    assert_eq!(lab.keywords(&two), "a;");
}

/// FPT's autokeywords.txt is an import source (SPEC.md §1.6): its keywords are added to FastTagger's
/// own file when the user chooses so, and the file itself is only read.
#[test]
fn the_keywords_that_fpt_suggested_are_imported_when_they_are_chosen() {
    use fasttagger_core::import::{self, ImportChoice};
    let mut lab = Lab::new();
    let (exports, fpt) = (lab.dir.path().join("exports"), lab.dir.path().join("fpt"));
    std::fs::create_dir(&exports).unwrap();
    std::fs::create_dir(&fpt).unwrap();
    let export = exports.join("export.xml");
    std::fs::write(&export, "<properties><entry key=\"colour\">blue</entry></properties>").unwrap();
    let preview = import::preview(&export, Some(&fpt)).unwrap();
    assert!(preview.suggestions.is_empty() && !preview.suggested().suggestions);

    let autokeywords = fpt.join("autokeywords.txt");
    std::fs::write(&autokeywords, "Apple\napple pie\r\nwith; semicolon\n").unwrap();
    let before = std::fs::read(&autokeywords).unwrap();
    let preview = import::preview(&export, Some(&fpt)).unwrap();
    assert_eq!(preview.suggestions, ["Apple", "apple pie"]);
    assert_eq!(preview.suggestions_file, autokeywords.to_string_lossy());
    assert!(preview.fpt_files.is_empty(), "{:?}", preview.fpt_files);

    // Not chosen: nothing is suggested, and the report names the file as not used.
    let none = ImportChoice::default();
    let report = import::apply(&mut lab.engine, &preview, &none).unwrap();
    assert!(lab.engine.suggestions().unwrap().is_empty());
    assert_eq!(report.fpt_files, [preview.suggestions_file.as_str()]);
    assert!(report.text().contains("Suggested keywords: 0"));

    let known = vec!["Apple".to_string(), "otter".to_string()];
    lab.engine.add_suggestions(&known).unwrap();
    let choice = preview.suggested();
    assert!(choice.suggestions);
    let changes = import::changes(&lab.engine, &preview, &choice).unwrap();
    assert!(
        changes.lines[0].contains("1 of FastPhotoTagger's are added"),
        "{:?}",
        changes.lines
    );
    assert_eq!(lab.engine.suggestions().unwrap().len(), 2, "nothing is changed yet");
    let report = import::apply(&mut lab.engine, &preview, &choice).unwrap();
    assert!(report.text().contains("Suggested keywords: 2"), "{}", report.text());
    assert!(report.fpt_files.is_empty());
    let file = std::fs::read_to_string(lab.engine.suggestions_file()).unwrap();
    assert_eq!(file, "Apple\notter\napple pie\n");
    // Once more adds nothing.
    let changes = import::changes(&lab.engine, &preview, &choice).unwrap();
    assert!(changes.lines[0].starts_with("Nothing would change"));
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    assert_eq!(std::fs::read_to_string(lab.engine.suggestions_file()).unwrap(), file);
    assert_eq!(std::fs::read(&autokeywords).unwrap(), before, "FPT's file is only read");

    // When they cannot be added, nothing of the import is applied.
    let reports = lab.engine.import_report().unwrap();
    std::fs::write(lab.engine.suggestions_file(), b"caf\xe9\n").unwrap();
    assert!(import::apply(&mut lab.engine, &preview, &choice).is_err());
    assert_eq!(lab.engine.import_report().unwrap(), reports);
}

/// The keywords to suggest are those of every field for keywords, flat and hierarchical, and of no
/// other list.
#[test]
fn the_keywords_of_a_photo_are_those_of_its_keyword_fields() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("photo.jpg", vec![xmp(&["Apple", "green apple"])]);
    assert_eq!(lab.engine.keywords_in(&photo).unwrap(), ["Apple", "green apple"]);
    stage(&lab, &[&photo], "hierarchical-keywords", "+++fruit|pear");
    stage(&lab, &[&photo], "creator", "Somebody");
    assert_eq!(
        lab.engine.keywords_in(&photo).unwrap(),
        ["Apple", "green apple"],
        "what is staged and not written is not used yet"
    );
    let cancel = std::sync::atomic::AtomicBool::new(false);
    lab.engine.write(&cancel, &mut |_, _| {}).unwrap();
    let mut keywords = lab.engine.keywords_in(&photo).unwrap();
    keywords.sort();
    assert_eq!(keywords, ["Apple", "fruit", "fruit|pear", "green apple", "pear"]);
    assert!(lab.engine.keywords_in(&lab.dir.path().join("gone.jpg")).is_err());
}

#[test]
fn an_import_activates_only_what_was_chosen_and_keeps_the_rest_as_a_report() {
    use fasttagger_core::import::{self, ImportChoice};
    let mut lab = Lab::installed();
    let fpt = lab.dir.path().join("fpt");
    std::fs::create_dir(&fpt).unwrap();
    let list = fpt.join("places.txt");
    std::fs::write(&list, "Norway\n Telemark\n").unwrap();
    // An export in the structure of FPT's (a Java properties file, SPEC.md §3.5), with invented
    // labels and values.
    let export = fpt.join("export.xml");
    let xml = "<properties>\
               <entry key=\"1.Keypath\">places.txt</entry>\
               <entry key=\"1.KeypathN\">1places.txt</entry>\
               <entry key=\"2.Keypath\">gone.txt</entry>\
               <entry key=\"2.KeypathN\">1gone.txt</entry>\
               <entry key=\"11.Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1</entry>\
               <entry key=\"12.Metadata.Odd\">Custom:Thing||0</entry>\
               <entry key=\"13.Metadata.Unused\">XMP-dc:Title||1</entry>\
               <entry key=\"Abbreviation.gy\">Geyser;</entry>\
               <entry key=\"Abbreviation.two words\">x</entry>\
               <entry key=\"Abbreviation.yst\">Yellowstone;</entry>\
               <entry key=\"colour\">blue</entry>\
               </properties>";
    std::fs::write(&export, xml).unwrap();
    let photo = lab.photo("staged.jpg", vec![xmp(&["a"])]);
    stage(&lab, &[&photo], "keywords", "+++staged before the import");
    let pending = lab.engine.pending().unwrap();
    let fields = lab.engine.fields().to_vec();

    let preview = import::preview(&export, None).unwrap();
    let found = list.to_string_lossy().into_owned();
    let missing = fpt.join("gone.txt").to_string_lossy().into_owned();
    let chosen = |key: &str, label: &str| (format!("properties/{key}"), label.to_string());
    let abbreviation = |short: &str| format!("properties/Abbreviation.{short}");
    // A file that is not there cannot be activated, a label that a field already has cannot be
    // used again, and what is no abbreviation cannot become one. Then nothing at all is applied.
    for refused in [
        ImportChoice {
            keyword_files: vec![found.clone(), missing],
            ..ImportChoice::default()
        },
        ImportChoice {
            keyword_files: vec![found.clone()],
            fields: vec![chosen("11.Metadata.Words", "keywords")],
            ..ImportChoice::default()
        },
        ImportChoice {
            fields: vec![chosen("colour", "Not a field")],
            ..ImportChoice::default()
        },
        ImportChoice {
            keyword_files: vec![found.clone()],
            abbreviations: vec![abbreviation("gy"), abbreviation("two words")],
            ..ImportChoice::default()
        },
        ImportChoice {
            abbreviations: vec!["properties/colour".to_string()],
            ..ImportChoice::default()
        },
    ] {
        assert!(import::apply(&mut lab.engine, &preview, &refused).is_err());
        assert_eq!(*lab.engine.settings(), Settings::default());
        assert_eq!(lab.engine.fields(), fields.as_slice());
        assert!(lab.engine.import_report().unwrap().is_none());
    }

    let choice = ImportChoice {
        keyword_files: vec![found.clone()],
        fields: vec![
            chosen("11.Metadata.Words", "Both keywords"),
            chosen("12.Metadata.Odd", " Odd "),
        ],
        abbreviations: vec![abbreviation("gy")],
        ..ImportChoice::default()
    };
    let report = import::apply(&mut lab.engine, &preview, &choice).unwrap();
    let origin = format!("import:{}", report.id);
    assert_eq!(report.activated.len(), 1);
    assert_eq!(
        (report.activated[0].path.as_str(), report.activated[0].written.as_str()),
        (found.as_str(), "places.txt")
    );
    // The fields are added with the import as their origin. The one whose tags FastTagger cannot
    // write is there too, read-only.
    let added = &lab.engine.fields()[fields.len()..];
    assert_eq!(added.len(), 2);
    assert_eq!(
        (
            added[0].id.as_str(),
            added[0].label.as_str(),
            added[0].provenance.as_str()
        ),
        ("both-keywords", "Both keywords", origin.as_str())
    );
    assert_eq!(added[0].tags, ["IPTC:Keywords", "XMP-dc:Subject"]);
    assert!(added[0].writable().is_ok() && added[0].multiline);
    assert_eq!(
        (added[0].legacy_size.as_deref(), added[0].legacy_db),
        (Some("large"), Some(true))
    );
    assert_eq!(added[1].label, "Odd");
    assert!(added[1].writable().is_err() && !added[1].multiline);
    assert_eq!(
        (added[1].legacy_size.as_deref(), added[1].legacy_db),
        (Some(""), Some(false))
    );
    assert!(report.fields[0].read_only.is_empty());
    assert!(report.fields[1].read_only.contains("no verified write footprint"));
    // Everything that is not in use is in the report.
    let keys: Vec<&str> = report.inactive.iter().map(|entry| entry.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "properties/2.Keypath",
            "properties/2.KeypathN",
            "properties/13.Metadata.Unused",
            "properties/Abbreviation.two words",
            "properties/Abbreviation.yst",
            "properties/colour"
        ]
    );
    // The comparison has FPT's settings next to FastTagger's, the ones that are not used too.
    let compared = |what: &str| {
        let row = report.compared.iter().find(|row| row.what == what).unwrap();
        (row.legacy.as_str(), row.now.as_str(), row.note.as_str())
    };
    assert_eq!(report.compared.len(), 8);
    assert_eq!(
        compared("Field Words"),
        (
            "IPTC:Keywords, XMP-dc:Subject; size large; in FPT's database",
            "Both keywords: IPTC:Keywords, XMP-dc:Subject; a large entry box",
            "FPT's size and database flag are kept with the field."
        )
    );
    assert!(compared("Field Odd").1.ends_with("read-only"));
    assert!(compared("Field Odd").2.contains("no verified write footprint"));
    assert_eq!(compared("Field Unused").1, "not used");
    assert_eq!(compared("Abbreviation gy"), ("Geyser;", "Geyser;", ""));
    assert_eq!(
        compared("Abbreviation two words"),
        ("x", "not used", "it is not one word")
    );
    assert_eq!(compared("Abbreviation yst"), ("Yellowstone;", "not used", ""));
    let text = report.text();
    assert!(text.contains("properties/colour = blue"), "{text}");
    assert!(text.contains("FastTagger: Both keywords: IPTC:Keywords, XMP-dc:Subject"));
    assert!(text.contains("FastPhotoTagger: places.txt (active)"));
    // The abbreviation is in use, and switched on.
    assert_eq!(
        lab.engine.settings().abbreviations,
        [("gy".to_string(), "Geyser;".to_string())]
    );
    assert!(lab.engine.settings().use_abbreviations);
    // The list is in use; the fields that were there and what was staged are as they were.
    assert_eq!(lab.engine.library().state, LibraryState::Valid);
    assert_eq!(lab.engine.library().library.nodes.len(), 2);
    assert_eq!(&lab.engine.fields()[..fields.len()], fields.as_slice());
    assert_eq!(lab.engine.pending().unwrap(), pending);
    assert_eq!(
        std::fs::read_to_string(&export).unwrap(),
        xml,
        "the export is only read"
    );

    // The same import again adds nothing twice. Its report survives a restart; what it did not
    // change keeps the origin of the import that changed it.
    let again = import::apply(&mut lab.engine, &preview, &choice).unwrap();
    assert_eq!(lab.engine.settings().keyword_files.len(), 1);
    assert_eq!(lab.engine.fields().len(), fields.len() + 2);
    let mut lab = lab.restart();
    assert_eq!(lab.engine.settings().keyword_files.len(), 1);
    assert_eq!(lab.engine.fields().len(), fields.len() + 2);
    let (saved, provenance) = lab.engine.import_report().unwrap().unwrap();
    assert_eq!(provenance, format!("import:{}", again.id));
    assert_eq!(saved["sha256"], preview.sha256.as_str());
    assert_eq!(saved["inactive"][5]["value"], "blue");
    assert_eq!(lab.engine.settings().abbreviations.len(), 1);
    for key in ["settings", "fields"] {
        let (_, saved_by) = lab.engine.store().setting(key).unwrap().unwrap();
        assert_eq!(saved_by, origin, "{key}");
    }

    // An expansion that the user changed since is FPT's again only when the user says so, after
    // seeing it.
    let mut own = lab.engine.settings().clone();
    own.abbreviations = vec![
        ("gy".to_string(), "Old Faithful;".to_string()),
        ("own".to_string(), "Mine;".to_string()),
    ];
    let set = lab.engine.fields().to_vec();
    lab.engine.save_configuration(set, own, "user").unwrap();
    let shown = import::changes(&lab.engine, &preview, &choice).unwrap().lines;
    assert!(shown.contains(&"  goes: gy → Old Faithful;".to_string()), "{shown:?}");
    assert!(shown.contains(&"  new: gy → Geyser;".to_string()), "{shown:?}");
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    let pair = |short: &str, long: &str| (short.to_string(), long.to_string());
    assert_eq!(
        lab.engine.settings().abbreviations,
        [pair("gy", "Geyser;"), pair("own", "Mine;")]
    );

    // "Use only these": the imported lists, fields and abbreviations take the place of the ones
    // that are set.
    let only = ImportChoice {
        keyword_files: vec![found],
        replace: true,
        fields: vec![chosen("13.Metadata.Unused", "Only field")],
        replace_fields: true,
        abbreviations: vec![abbreviation("yst")],
        replace_abbreviations: true,
        suggestions: false,
        slideshow: false,
    };
    let replaced = import::apply(&mut lab.engine, &preview, &only).unwrap();
    assert!(replaced.replaced && replaced.replaced_fields && replaced.replaced_abbreviations);
    assert_eq!(lab.engine.settings().abbreviations, [pair("yst", "Yellowstone;")]);
    assert_eq!(lab.engine.settings().keyword_files.len(), 1);
    let labels: Vec<&str> = lab.engine.fields().iter().map(|field| field.label.as_str()).collect();
    assert_eq!(labels, ["Only field"]);
    // The edit that was staged for a field that is gone is not lost and not written: it waits
    // for a review.
    assert_eq!(lab.engine.pending().unwrap(), pending);
    let review = lab.engine.review().unwrap();
    assert!(
        matches!(&review.plans[0].state, PlanState::Conflict(_)),
        "{:?}",
        review.plans[0].state
    );
}

/// SPEC.md §3.10: the imported fields replace the new-install defaults
/// after the user has seen what will change and confirmed it; a cancel changes nothing.
#[test]
fn imported_fields_replace_the_defaults_only_after_the_changes_were_shown_and_confirmed() {
    use fasttagger_core::import::{self, ImportChoice};
    let lab = Lab::new();
    let export = lab.dir.path().join("export.xml");
    std::fs::write(
        &export,
        "<properties>\
         <entry key=\"2.Metadata.Words\">IPTC:Keywords XMP-dc:Subject||1</entry>\
         <entry key=\"1.Metadata.Title\">XMP:XMP-dc:Title||1</entry>\
         </properties>",
    )
    .unwrap();
    let photo = lab.photo("staged.jpg", vec![xmp(&["a"])]);
    stage(&lab, &[&photo], "keywords", "+++staged before the import");
    let (fields, pending) = (lab.engine.fields().to_vec(), lab.engine.pending().unwrap());
    let preview = import::preview(&export, None).unwrap();
    let choice = ImportChoice {
        fields: vec![
            ("properties/1.Metadata.Title".to_string(), "Title".to_string()),
            ("properties/2.Metadata.Words".to_string(), "Words".to_string()),
        ],
        replace_fields: true,
        ..ImportChoice::default()
    };

    // Showing the changes (and then cancelling) changes nothing, not even the store.
    let import::Changes { lines, compared } = import::changes(&lab.engine, &preview, &choice).unwrap();
    assert_eq!(compared.len(), 2);
    assert_eq!(compared[0].now, "Title: XMP:XMP-dc:Title; a one-line entry box");
    assert_eq!(
        lines[0],
        format!(
            "The fields that are set ({}) are replaced by the fields of the export (2).",
            fields.len()
        )
    );
    assert!(
        lines.contains(&"  goes: Caption: XMP:XMP-dc:Description; a large entry box".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"  new: Words: IPTC:Keywords, XMP-dc:Subject".to_string()),
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line.contains("wait for your review")));
    // A field that has the same label and tags again is not a change.
    assert!(!lines.iter().any(|line| line.contains("Title")), "{lines:?}");
    assert_eq!(lab.engine.fields(), fields.as_slice());
    assert!(lab.engine.import_report().unwrap().is_none());
    let lab = lab.restart();
    assert_eq!(lab.engine.fields(), fields.as_slice());
    assert_eq!(lab.engine.pending().unwrap(), pending);
    let mut lab = lab;

    // A choice that apply would refuse is refused when the changes are asked for.
    let clash = ImportChoice {
        fields: vec![
            ("properties/1.Metadata.Title".to_string(), "Same".to_string()),
            ("properties/2.Metadata.Words".to_string(), "same".to_string()),
        ],
        replace_fields: true,
        ..ImportChoice::default()
    };
    assert!(import::changes(&lab.engine, &preview, &clash).is_err());

    // Confirming applies exactly what was shown.
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    let labels: Vec<&str> = lab.engine.fields().iter().map(|field| field.label.as_str()).collect();
    assert_eq!(labels, ["Title", "Words"]);
    assert_eq!(lab.engine.pending().unwrap(), pending);
    // Nothing is left to change afterwards.
    let again = import::changes(&lab.engine, &preview, &choice).unwrap();
    assert!(again.lines[0].starts_with("Nothing would change"), "{again:?}");
}

/// FPT's pair of a hierarchical and a flat keyword tag becomes the field that the hierarchical
/// field fills (FPT's `hierkey.` key, and the copy to the flat field; SPEC.md §3.10, §7.3), when the
/// import has both.
#[test]
fn an_imported_pair_connects_the_imported_fields() {
    if !writes_here() {
        return;
    }
    use fasttagger_core::import::{self, ImportChoice};
    let mut lab = Lab::new();
    let export = lab.dir.path().join("export.xml");
    let write = |flat: &str| {
        let xml = format!(
            "<properties>\
             <entry key=\"hierkey.XMP:XMP-LR:HierarchicalSubject\">{flat}</entry>\
             <entry key=\"1.Metadata.Words\">MWG:Keywords||1</entry>\
             <entry key=\"2.Metadata.Tree\">XMP:XMP-LR:HierarchicalSubject||0</entry>\
             <entry key=\"3.Metadata.Title\">XMP-dc:Title||0</entry>\
             </properties>"
        );
        std::fs::write(&export, xml).unwrap();
        import::preview(&export, None).unwrap()
    };
    let choice = |labels: &[(&str, &str)]| ImportChoice {
        fields: labels
            .iter()
            .map(|(key, label)| (format!("properties/{key}"), label.to_string()))
            .collect(),
        replace_fields: true,
        ..ImportChoice::default()
    };
    let all = choice(&[
        ("1.Metadata.Words", "My words"),
        ("2.Metadata.Tree", "Tree"),
        ("3.Metadata.Title", "Title"),
    ]);
    let pair = |lab: &Lab, preview: &import::ImportPreview, choice: &ImportChoice| {
        let changes = import::changes(&lab.engine, preview, choice).unwrap();
        changes
            .compared
            .into_iter()
            .find(|row| row.what.starts_with("Hierarchical"))
            .unwrap()
    };

    // A pair whose flat tag no field has, or only a field for a text, is kept and not used, and
    // the comparison says why.
    for flat in ["XMP-dc:Subject", "XMP-dc:Title"] {
        let row = pair(&lab, &write(flat), &all);
        assert_eq!(row.now, "not used");
        assert!(
            row.note.contains(&format!("no field for a list has the tag {flat}")),
            "{row:?}"
        );
    }
    let preview = write("mwg:keywords");
    let without = choice(&[("1.Metadata.Words", "My words")]);
    assert!(
        pair(&lab, &preview, &without)
            .note
            .contains("no imported field has the tag")
    );

    let row = pair(&lab, &preview, &all);
    assert_eq!(row.now, "the keywords of Tree also go to My words");
    let report = import::apply(&mut lab.engine, &preview, &all).unwrap();
    assert!(report.inactive.is_empty(), "{:?}", report.inactive);
    let tree = &lab.engine.fields()[1];
    assert_eq!(
        (tree.label.as_str(), tree.flat_field.as_deref()),
        ("Tree", Some("my-words"))
    );
    // It works as the default pair does.
    let photo = lab.photo("pair.jpg", vec![xmp(&["old"])]);
    stage(&lab, &[&photo], "tree", "+++Norway|Telemark;");
    write_all(&lab);
    assert_eq!(lab.field(&photo, "my-words"), "old; Norway; Telemark;");

    // Added to fields that are there already, it leaves what the user has set.
    let mut fields = lab.engine.fields().to_vec();
    fields[1].flat_field = None;
    fields[1].provenance = "user".to_string();
    let settings = lab.engine.settings().clone();
    lab.engine.save_configuration(fields, settings, "user").unwrap();
    let added = ImportChoice {
        replace_fields: false,
        ..all
    };
    assert_eq!(pair(&lab, &preview, &added).now, "not used");
    let shown = import::changes(&lab.engine, &preview, &added).unwrap().lines;
    assert!(shown[0].starts_with("Nothing would change"), "{shown:?}");
}

/// FPT's Slideshow group (its slideshow settings, a box of its Import Settings; SPEC.md §3.10): the
/// caption's tags become the fields that have them, the rest the same values; what FastTagger
/// cannot take is listed as not used. The exports have the keys and the forms that FPT 4.3 wrote
/// and read in a black-box run, with invented values.
#[test]
fn an_imported_slideshow_takes_the_fields_with_its_tags_and_fpts_values() {
    use fasttagger_core::engine::{CaptionPlace, SlideshowSettings};
    use fasttagger_core::import::{self, ImportChoice};
    let mut lab = Lab::new();
    let export = lab.dir.path().join("export.xml");
    let preview = |entries: &[(&str, &str)]| {
        let xml: String = entries
            .iter()
            .map(|(key, value)| format!("<entry key=\"Slideshow.{key}\">{value}</entry>"))
            .collect();
        std::fs::write(&export, format!("<properties>{xml}</properties>")).unwrap();
        import::preview(&export, None).unwrap()
    };
    let show = |lab: &Lab| lab.engine.settings().slideshow.clone();
    let defaults = SlideshowSettings::default();
    assert_eq!(show(&lab), defaults);

    // As FPT's panel writes it: the first ticked tag in `metadata`, the others in `metaother`.
    let changed = preview(&[
        ("metaother", "XMP:Description,IPTC:Keywords,Custom:Nothing"),
        ("metadata", "XMP:Title"),
        ("auto", "true"),
        ("controls", "false"),
        ("fontsize", "24"),
        ("overlaid", "true"),
        // The largest of FPT 4.3's list.
        ("size", "90"),
        ("location", "right"),
        // As in a new FastTagger.
        ("time", "4"),
        ("colour", "blue"),
    ]);
    assert!(changed.problems.is_empty(), "{:?}", changed.problems);
    assert_eq!(changed.slideshow.len(), 8, "the two of the caption are one");
    assert_eq!(
        changed.slideshow[0].legacy,
        "XMP:Title, XMP:Description, IPTC:Keywords, Custom:Nothing"
    );
    let choice = changed.suggested();
    assert!(choice.slideshow, "what FastTagger can use is ticked");
    // Not chosen, nothing of it is used.
    let none = import::changes(&lab.engine, &changed, &ImportChoice::default()).unwrap();
    let rows: Vec<&str> = none.compared.iter().map(|row| row.now.as_str()).collect();
    assert_eq!(rows, ["not used"; 8]);
    assert!(!none.lines.iter().any(|line| line == "Slideshow:"), "{:?}", none.lines);

    let shown = import::changes(&lab.engine, &changed, &choice).unwrap();
    for line in [
        "Slideshow:",
        "  Metadata Tag for caption: Caption → Title, Caption",
        "  Caption size as % of window: 30 % → 90 %",
        "  Caption location: below → right",
        "  Overlay caption: beside the photo → over the photo",
        "  Caption font size: 14 points → 24 points",
        "  Auto start slideshow: waits on the first photo → plays from the start",
        "  Show slideshow controls: buttons at the bottom → no buttons",
    ] {
        assert!(
            shown.lines.iter().any(|shown| shown == line),
            "{line} is not in {:?}",
            shown.lines
        );
    }
    // What does not change is not said.
    assert!(!shown.lines.iter().any(|line| line.contains("Slide view time")));
    assert_eq!(show(&lab), defaults, "nothing is in use before it is applied");
    let report = import::apply(&mut lab.engine, &changed, &choice).unwrap();
    assert_eq!(report.compared, shown.compared, "what was shown is what was done");
    let lab = lab.restart();
    assert_eq!(
        show(&lab),
        SlideshowSettings {
            // In the order of the fields; the tags that no field has are left out.
            caption_fields: vec!["title".to_string(), "caption".to_string()],
            caption_share: 90,
            caption_place: CaptionPlace::Right,
            overlay: true,
            font_size: 24,
            seconds: 4,
            auto_start: true,
            controls: false,
        }
    );
    assert_eq!(report.slideshow, 8);
    let caption = &report.compared[0];
    assert_eq!(
        (caption.what.as_str(), caption.now.as_str()),
        ("Slideshow: Metadata Tag for caption", "Title, Caption")
    );
    assert!(
        caption
            .note
            .contains("No field has the tag IPTC:Keywords, Custom:Nothing"),
        "{}",
        caption.note
    );
    // The setting that FastTagger does not know is kept, the used ones are not.
    let kept: Vec<&str> = report.inactive.iter().map(|entry| entry.key.as_str()).collect();
    assert_eq!(kept, ["properties/Slideshow.colour"]);
    assert!(report.text().contains("  Slideshow settings: 8"));

    // FPT's default caption "Caption" is no tag: FPT shows nothing for it, and the caption stays.
    // Values that FastTagger cannot take are problems; FPT reads `yes` as no.
    let mut lab = lab;
    let odd = preview(&[
        ("metadata", "Caption"),
        ("metaother", ""),
        ("size", "95"),
        ("location", "middle"),
        ("fontsize", "100"),
        ("time", "0"),
        ("auto", "yes"),
        ("controls", "TRUE"),
    ]);
    assert_eq!(odd.problems.len(), 4, "{:?}", odd.problems);
    assert!(odd.problems.iter().any(|problem| problem
        == "the slideshow setting Caption size as % of window is \"95\", and FastTagger takes 5 to 90; it is not used"));
    let before = show(&lab);
    let report = import::apply(&mut lab.engine, &odd, &odd.suggested()).unwrap();
    assert_eq!(report.slideshow, 2);
    assert_eq!(
        show(&lab),
        SlideshowSettings {
            auto_start: false,
            controls: true,
            ..before.clone()
        }
    );
    let rows: Vec<(&str, &str)> = report
        .compared
        .iter()
        .map(|row| (row.now.as_str(), row.note.as_str()))
        .collect();
    assert_eq!(
        rows[0],
        (
            "not used",
            "No field has the tag Caption, so FPT shows nothing for it; the caption stays as it is."
        )
    );
    assert_eq!(
        rows[1],
        ("not used", "FastTagger cannot use it: FastTagger takes 5 to 90.")
    );

    // The place "none" is a slideshow without caption; nothing ticked is one too.
    for entries in [
        [("metadata", "XMP:Title"), ("location", "none")],
        [("metadata", ""), ("location", "above")],
    ] {
        let mut settings = lab.engine.settings().clone();
        settings.slideshow = SlideshowSettings::default();
        let fields = lab.engine.fields().to_vec();
        lab.engine.save_configuration(fields, settings, "test").unwrap();
        let without = preview(&entries);
        import::apply(&mut lab.engine, &without, &without.suggested()).unwrap();
        let place = if entries[1].1 == "above" {
            CaptionPlace::Above
        } else {
            CaptionPlace::Below
        };
        assert_eq!(
            (show(&lab).caption_fields, show(&lab).caption_place),
            (Vec::<String>::new(), place),
            "{entries:?}"
        );
    }
}

/// Export Settings (FPT's settings export, in the format of FPT's; SPEC.md §3.2): what one
/// FastTagger exports, another takes over through the import, with its preview.
#[test]
fn exported_settings_are_taken_over_by_another_fasttagger_through_the_import() {
    use fasttagger_core::import::{self, ImportChoice};
    use fasttagger_core::plan::FieldDefinition;
    let mut colleague = Lab::new();
    let lists = colleague.dir.path().join("lists");
    std::fs::create_dir(&lists).unwrap();
    let (used, unused) = (lists.join("places & more.txt"), lists.join("old.txt"));
    std::fs::write(&used, "Norway\n Telemark\n").unwrap();
    std::fs::write(&unused, "Spain\n").unwrap();
    let mut fields = colleague.engine.fields().to_vec();
    fields[0].label = "Title \"main\" <&>".to_string();
    fields.push(FieldDefinition {
        id: "ort-stadt".to_string(),
        label: "Ort, Stadt".to_string(),
        tags: vec!["XMP-photoshop:City".to_string(), "IPTC:City".to_string()],
        multiline: true,
        legacy_size: Some("none".to_string()),
        legacy_db: Some(false),
        flat_field: None,
        provenance: "user".to_string(),
    });
    // A field of its own tag, for the slideshow's caption: the import gives a tag to every field
    // that has it, so a tag that the default fields have would bring those along.
    fields.push(FieldDefinition {
        id: "quelle".to_string(),
        label: "Quelle".to_string(),
        tags: vec!["XMP-dc:Source".to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "user".to_string(),
    });
    let mut settings = colleague.engine.settings().clone();
    let path = |file: &Path| file.to_string_lossy().into_owned();
    settings.keyword_files = vec![
        KeywordFileSetting {
            path: path(&used),
            active: true,
        },
        KeywordFileSetting {
            path: path(&unused),
            active: false,
        },
    ];
    settings.abbreviations = vec![
        ("gy".to_string(), "Geyser field; ".to_string()),
        ("tab".to_string(), "one\ttwo;".to_string()),
    ];
    settings.use_abbreviations = true;
    // The caption has two fields, named here in the other order than the fields have.
    settings.slideshow = fasttagger_core::engine::SlideshowSettings {
        caption_fields: vec!["quelle".to_string(), fields[0].id.clone()],
        caption_share: 20,
        caption_place: fasttagger_core::engine::CaptionPlace::Right,
        overlay: false,
        font_size: 24,
        seconds: 7,
        auto_start: false,
        controls: true,
    };
    colleague
        .engine
        .save_configuration(fields.clone(), settings.clone(), "user")
        .unwrap();

    // A file that is there is replaced, and nothing else is left next to it.
    let out = colleague.dir.path().join("shared");
    std::fs::create_dir(&out).unwrap();
    let file = out.join("settings.xml");
    std::fs::write(&file, "an older file").unwrap();
    import::export(&colleague.engine, &file).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("<?xml"), "{text}");
    assert!(
        text.contains("<entry key=\"3000000.Metadata.Title &quot;main&quot; &lt;&amp;&gt;\">"),
        "{text}"
    );
    assert!(
        text.contains("<entry key=\"3000008.Metadata.Ort, Stadt\">XMP-photoshop:City IPTC:City|large|0</entry>"),
        "{text}"
    );
    assert!(
        text.contains("<entry key=\"2000001.KeypathN\">0old.txt</entry>"),
        "{text}"
    );
    assert!(
        text.contains("<entry key=\"Abbreviation.tab\">one&#9;two;</entry>"),
        "{text}"
    );
    // The slideshow group as FPT writes it: the first tag of the first caption field, the first
    // tags of the others joined by commas, and FPT's words and numbers.
    let entry = |name: &str, value: &str| format!("<entry key=\"Slideshow.{name}\">{value}</entry>");
    for (name, value) in [
        ("metadata", fields[0].tags[0].as_str()),
        ("metaother", "XMP-dc:Source"),
        ("size", "20"),
        ("location", "right"),
        ("overlaid", "false"),
        ("fontsize", "24"),
        ("time", "7"),
        ("auto", "false"),
        ("controls", "true"),
    ] {
        assert!(text.contains(&entry(name, value)), "{name} {value} in {text}");
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);

    // The other FastTagger sees what the file holds, and takes it over as it is proposed.
    let mut lab = Lab::new();
    let preview = import::preview(&file, None).unwrap();
    assert!(preview.problems.is_empty(), "{:?}", preview.problems);
    let actives: Vec<Option<bool>> = preview.keyword_files.iter().map(|list| list.active).collect();
    assert_eq!(actives, [Some(true), Some(false)]);
    let choice: ImportChoice = preview.suggested();
    import::apply(&mut lab.engine, &preview, &choice).unwrap();
    let shape = |fields: &[FieldDefinition]| -> Vec<(String, Vec<String>, bool, Option<String>)> {
        let label = |id: &str| fields.iter().find(|field| field.id == id).unwrap().label.clone();
        fields
            .iter()
            .map(|field| {
                let flat = field.flat_field.as_deref().map(label);
                (field.label.clone(), field.tags.clone(), field.multiline, flat)
            })
            .collect()
    };
    assert_eq!(shape(lab.engine.fields()), shape(&fields));
    let taken = lab.engine.settings();
    assert_eq!(taken.abbreviations, settings.abbreviations);
    assert!(taken.use_abbreviations);
    // The slideshow's settings are taken over with it: the caption's fields in the order of the
    // fields, and the rest as it was.
    assert!(choice.slideshow, "the group is offered and ticked");
    let label = |id: &str| {
        lab.engine
            .fields()
            .iter()
            .find(|field| field.id == id)
            .unwrap()
            .label
            .clone()
    };
    let caption: Vec<String> = taken.slideshow.caption_fields.iter().map(|id| label(id)).collect();
    assert_eq!(caption, [fields[0].label.clone(), "Quelle".to_string()]);
    let (mine, theirs) = (&settings.slideshow, &taken.slideshow);
    assert_eq!(
        (
            theirs.caption_share,
            theirs.caption_place,
            theirs.overlay,
            theirs.font_size,
            theirs.seconds,
            theirs.auto_start,
            theirs.controls
        ),
        (
            mine.caption_share,
            mine.caption_place,
            mine.overlay,
            mine.font_size,
            mine.seconds,
            mine.auto_start,
            mine.controls
        )
    );
    // The list that was not active is offered and not ticked.
    assert_eq!(
        taken.keyword_files,
        [KeywordFileSetting {
            path: path(&used),
            active: true
        }]
    );
    // Taken over once more, it changes nothing.
    let again = import::changes(&lab.engine, &preview, &choice).unwrap().lines;
    assert!(again[0].starts_with("Nothing would change"), "{again:?}");

    // A caption without fields is FPT's place `none` with no tag, and is read back as it was.
    let mut settings = colleague.engine.settings().clone();
    settings.slideshow.caption_fields.clear();
    let bare = import::export_text(&fields, &settings).unwrap();
    for (name, value) in [("metadata", ""), ("metaother", ""), ("location", "none")] {
        assert!(bare.contains(&entry(name, value)), "{name} in {bare}");
    }
    std::fs::write(&file, &bare).unwrap();
    let bare_preview = import::preview(&file, None).unwrap();
    import::apply(&mut lab.engine, &bare_preview, &bare_preview.suggested()).unwrap();
    assert!(lab.engine.settings().slideshow.caption_fields.is_empty());
    std::fs::write(&file, &text).unwrap();

    // What a settings file cannot hold is refused, and the file that is there stays as it was.
    settings
        .abbreviations
        .push(("bell".to_string(), "ring\u{7}".to_string()));
    let fields = colleague.engine.fields().to_vec();
    colleague.engine.save_configuration(fields, settings, "user").unwrap();
    let refused = import::export(&colleague.engine, &file).unwrap_err();
    assert!(refused.message.contains("control character"), "{}", refused.message);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
}

fn inspect(lab: &Lab, photos: &[PathBuf], field_id: &str) -> FieldTable {
    lab.engine
        .inspect(photos, field_id, &|| false, &mut |_| {})
        .unwrap()
        .expect("nobody stopped the table")
}

/// A changed cell of a table that shows what the photo holds now.
fn cell(lab: &Lab, photo: &Path, field_id: &str, entry: CellEntry) -> CellEdit {
    let table = inspect(lab, &[photo.to_path_buf()], field_id);
    CellEdit {
        photo: photo.to_path_buf(),
        field_id: field_id.to_string(),
        shown: table.cells[0].value.clone(),
        entry,
    }
}

fn items(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn inspect_reads_one_field_of_many_photos_with_what_is_staged() {
    let lab = Lab::new();
    let photos = vec![
        lab.photo("ab.jpg", vec![xmp(&["a", "b"])]),
        lab.photo("none.jpg", vec![]),
        lab.photo("beside.jpg", vec![xmp(&["c"])]),
        lab.photos().join("gone.jpg"),
    ];
    std::fs::write(lab.photos().join("beside.xmp"), b"<x:xmpmeta/>").unwrap();
    stage(&lab, &[&photos[1]], "keywords", "staged");

    // Without a field to show, the first one that holds keywords.
    for field_id in ["", "keywords", "no such field"] {
        let table = inspect(&lab, &photos, field_id);
        assert_eq!(table.fields[table.shown.unwrap()].field_id, "keywords");
        assert_eq!(table.cells.len(), 4);
        assert_eq!(table.cells[0].value, FieldValue::List(items(&["a", "b"])));
        assert_eq!(table.cells[1].value, FieldValue::List(items(&["staged"])));
        let staged: Vec<bool> = table.cells.iter().map(|cell| cell.staged).collect();
        assert_eq!(staged, [false, true, false, false]);
        let editable: Vec<bool> = table.cells.iter().map(|cell| cell.read_only.is_none()).collect();
        assert_eq!(editable, [true, true, false, false], "a sidecar, and no photo");
        assert!(table.cells[3].unreadable);
        assert!(matches!(table.cells[3].value, FieldValue::Unsupported(_)));
    }

    // Every field can be shown, and only those for keywords can be edited.
    let table = inspect(&lab, &photos, "title");
    assert!(table.cells.iter().all(|cell| cell.read_only.is_some()));
    let editable: Vec<&str> = table
        .fields
        .iter()
        .filter(|field| field.read_only.is_none())
        .map(|field| field.field_id.as_str())
        .collect();
    assert_eq!(editable, ["keywords", "hierarchical-keywords"]);

    // A table that the window has left is given up, and progress is counted.
    let mut steps = Vec::new();
    lab.engine
        .inspect(&photos, "", &|| false, &mut |done| steps.push(done))
        .unwrap();
    assert_eq!(steps, [1, 2, 3, 4]);
    assert!(
        lab.engine
            .inspect(&photos, "", &|| true, &mut |_| {})
            .unwrap()
            .is_none()
    );
}

#[test]
fn changed_cells_are_staged_one_by_one_and_only_where_the_photo_holds_what_was_shown() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let typed = lab.photo("typed.jpg", vec![xmp(&["a"])]);
    let added = lab.photo("added.jpg", vec![xmp(&["a"])]);
    let copied = lab.photo("copied.jpg", vec![xmp(&["a"])]);
    let emptied = lab.photo("emptied.jpg", vec![xmp(&["a"])]);
    let same = lab.photo("same.jpg", vec![xmp(&["a"])]);
    let marker = lab.photo("marker.jpg", vec![xmp(&["a"])]);
    let moved = lab.photo("moved.jpg", vec![xmp(&["a"])]);
    let title = lab.photo("title.jpg", vec![]);
    let text = |text: &str| CellEntry::Typed(text.to_string());
    let mut edits = vec![
        cell(&lab, &typed, "keywords", text("x; y")),
        cell(&lab, &added, "keywords", text("+++z")),
        // As it is, also where it would be another entry when it is typed.
        cell(&lab, &copied, "keywords", CellEntry::Copied(items(&["+++b", "c;d"]))),
        cell(&lab, &emptied, "keywords", CellEntry::Copied(Vec::new())),
        cell(&lab, &same, "keywords", CellEntry::Replaced(items(&["a"]))),
        cell(&lab, &marker, "keywords", text(plan::MULTIPLE_VALUES)),
        cell(&lab, &moved, "keywords", text("lost")),
        cell(&lab, &title, "title", text("a title")),
        cell(&lab, &lab.photos().join("gone.jpg"), "keywords", text("x")),
    ];
    edits.push(edits[0].clone());
    // The edit of another FastTagger, or of the panel, after the table was read.
    stage(&lab, &[&moved], "keywords", "+++meanwhile");

    let outcomes = lab.engine.stage_cells(&edits);
    let staged: Vec<bool> = outcomes.iter().map(|o| *o == CellOutcome::Staged).collect();
    assert_eq!(
        staged,
        [true, true, true, true, false, false, false, false, false, false],
        "{outcomes:?}"
    );
    assert_eq!(outcomes[4], CellOutcome::Unchanged);
    let why = |at: usize| match &outcomes[at] {
        CellOutcome::NotStaged(why) => why.clone(),
        other => unreachable!("{other:?}"),
    };
    assert!(matches!(why(5), Reason::Refused(refusal) if refusal.code == RefusalCode::InvalidValue));
    assert!(matches!(why(6), Reason::Conflict(conflict) if conflict.code == ConflictCode::SourceChanged));
    assert!(matches!(why(7), Reason::Refused(refusal) if refusal.code == RefusalCode::UnverifiedMapping));

    // Staged is not written.
    assert_eq!(lab.keywords(&typed), "a;");
    write_all(&lab);
    assert_eq!(lab.keywords(&typed), "x; y;");
    assert_eq!(lab.keywords(&added), "a; z;");
    let held = inspect(&lab, std::slice::from_ref(&copied), "keywords");
    assert_eq!(held.cells[0].value, FieldValue::List(items(&["+++b", "c;d"])));
    assert_eq!(lab.keywords(&emptied), "");
    assert_eq!(lab.keywords(&same), "a;");
    assert_eq!(lab.keywords(&moved), "a; meanwhile;");
    assert_eq!(lab.field(&title, "title"), "");
}

#[test]
fn a_table_expands_abbreviations_in_what_is_typed_and_in_nothing_else() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let settings = Settings {
        abbreviations: vec![("ny".to_string(), "New York".to_string())],
        use_abbreviations: true,
        ..Settings::default()
    };
    let fields = lab.engine.fields().to_vec();
    lab.engine.save_configuration(fields, settings, "user").unwrap();
    let typed = lab.photo("typed.jpg", vec![xmp(&["a"])]);
    let copied = lab.photo("copied.jpg", vec![xmp(&["a"])]);
    let outcomes = lab.engine.stage_cells(&[
        cell(&lab, &typed, "keywords", CellEntry::Typed("ny".to_string())),
        cell(&lab, &copied, "keywords", CellEntry::Copied(items(&["ny"]))),
    ]);
    assert_eq!(outcomes, [CellOutcome::Staged, CellOutcome::Staged]);
    write_all(&lab);
    assert_eq!(lab.keywords(&typed), "New York;");
    assert_eq!(lab.keywords(&copied), "ny;");
}

#[test]
fn a_replacement_keeps_what_only_the_other_tag_of_a_field_holds() {
    if !writes_here() {
        return;
    }
    // As `+++` and `---` do (SPEC.md §3.6): the table shows the first tag only.
    let mut lab = Lab::new();
    let mut fields = lab.engine.fields().to_vec();
    let keywords = fields.iter_mut().find(|field| field.id == "keywords").unwrap();
    keywords.tags = vec!["IPTC:Keywords".to_string(), "XMP-dc:Subject".to_string()];
    lab.engine
        .save_configuration(fields, Settings::default(), "user")
        .unwrap();
    let differ = lab.photo("differ.jpg", vec![iptc(&["dog", "x"]), xmp(&["x", "dog", "only here"])]);
    let alike = lab.photo("alike.jpg", vec![iptc(&["dog", "x"]), xmp(&["dog", "x"])]);
    let replaced = |photo: &Path| cell(&lab, photo, "keywords", CellEntry::Replaced(items(&["cat", "x"])));
    let outcomes = lab.engine.stage_cells(&[replaced(&differ), replaced(&alike)]);
    assert_eq!(outcomes, [CellOutcome::Staged, CellOutcome::Staged]);
    write_all(&lab);
    let both = |photo: &Path| -> [String; 2] {
        let rows = lab.engine.all_metadata(photo).unwrap();
        ["Keywords", "Subject"].map(|tag| {
            let row = rows.iter().find(|row| row.tag == tag);
            row.map_or(String::new(), |row| row.value.clone())
        })
    };
    assert_eq!(both(&differ), ["x; cat", "x; only here; cat"]);
    assert_eq!(both(&alike), ["cat; x", "cat; x"], "where the keyword was");
}

#[test]
fn cells_of_a_path_field_and_of_its_flat_field_are_staged_together() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    let photo = lab.photo("pair.jpg", vec![xmp(&["a"])]);
    let text = |text: &str| CellEntry::Typed(text.to_string());
    // Both cells showed the photo as it was: the paths come after the keywords that they add to.
    let edits = [
        cell(&lab, &photo, "hierarchical-keywords", text("USA|La Jolla")),
        cell(&lab, &photo, "keywords", text("own")),
    ];
    let outcomes = lab.engine.stage_cells(&edits);
    assert_eq!(outcomes, [CellOutcome::Staged, CellOutcome::Staged]);
    write_all(&lab);
    assert_eq!(lab.field(&photo, "hierarchical-keywords"), "USA|La Jolla;");
    assert_eq!(lab.keywords(&photo), "own; USA; La Jolla;");
}

#[test]
fn compare_shows_the_fields_with_what_is_staged_and_the_tags_as_they_are_on_disk() {
    let lab = Lab::new();
    let photos = [
        lab.photo("one.jpg", vec![xmp(&["a"]), iptc(&["a"])]),
        lab.photo("two.jpg", vec![xmp(&["b"])]),
        lab.photos().join("gone.jpg"),
    ];
    stage(&lab, &[&photos[1]], "keywords", "staged");
    let comparison = lab.engine.compare(&photos).unwrap();
    assert_eq!(comparison.fields.len(), lab.engine.fields().len());
    let (field, cells) = comparison
        .fields
        .iter()
        .find(|(field, _)| field.field_id == "keywords")
        .unwrap();
    assert!(field.read_only.is_none());
    assert_eq!(cells.len(), 3);
    assert_eq!(cells[0].value, FieldValue::List(items(&["a"])));
    assert_eq!(cells[1].value, FieldValue::List(items(&["staged"])));
    assert!(cells[1].staged && cells[2].unreadable);

    let tag = |group: &str, tag: &str| {
        let row = comparison.tags.iter().find(|row| row.group == group && row.tag == tag);
        row.map(|row| row.values.clone())
    };
    let text = |text: &str| Some(text.to_string());
    assert_eq!(tag("XMP:XMP-dc", "Subject"), Some(vec![text("a"), text("b"), None]));
    assert_eq!(tag("IPTC", "Keywords"), Some(vec![text("a"), None, None]));
    let order: Vec<(String, String)> = comparison
        .tags
        .iter()
        .map(|row| (row.group.to_lowercase(), row.tag.to_lowercase()))
        .collect();
    assert!(order.is_sorted(), "{order:?}");
    // A tag that a photo holds twice is two rows, and nothing is left out.
    for (column, photo) in photos.iter().enumerate().take(2) {
        let shown = comparison
            .tags
            .iter()
            .filter(|row| row.values[column].is_some())
            .count();
        assert_eq!(shown, lab.engine.all_metadata(photo).unwrap().len());
    }
}

#[test]
fn view_all_metadata_shows_what_is_on_disk() {
    let lab = Lab::new();
    let photo = lab.photo("all.jpg", vec![xmp(&["one", "two"]), iptc(&["one", "two"])]);
    stage(&lab, &[&photo], "keywords", "+++staged only");
    let rows = lab.engine.all_metadata(&photo).unwrap();
    let find = |group: &str, tag: &str| {
        rows.iter()
            .find(|row| row.group == group && row.tag == tag)
            .map(|row| row.value.as_str())
    };
    assert_eq!(find("XMP:XMP-dc", "Subject"), Some("one; two"));
    assert_eq!(find("IPTC", "Keywords"), Some("one; two"));
    if common::NATIVE {
        // What is not decoded is there with its kind and its size (SPEC.md §3.3).
        assert_eq!(find("File:JPEG", "JFIF"), Some("(present, not decoded, 14 bytes)"));
    } else {
        assert!(find("File", "FileType").is_some() || rows.iter().any(|row| row.tag == "FileType"));
    }
    assert!(
        rows.iter().all(|row| !row.value.contains("staged only")),
        "pending changes are not in it"
    );
    assert!(lab.engine.all_metadata(&lab.photos().join("missing.jpg")).is_err());
}

/// SPEC.md §3.3: the standard EXIF, IPTC and XMP tags as they are stored; every other structure of
/// the file by its kind and its size, present and not decoded, never as empty and never left out; and
/// what could not be read, with the reason.
#[test]
fn view_all_metadata_names_every_structure_and_shows_none_as_empty() {
    if !common::NATIVE {
        return;
    }
    let lab = Lab::new();
    let rows_of = |profile: &str| -> Vec<MetadataRow> {
        let photo = lab.photos().join(format!("{}.jpg", profile.trim_end_matches(".jpg")));
        std::fs::write(&photo, profiles::named(profile)).unwrap();
        lab.engine.all_metadata(&photo).unwrap()
    };
    let value = |profile: &str, group: &str, tag: &str| -> String {
        let rows = rows_of(profile);
        let row = rows.iter().find(|row| row.group == group && row.tag == tag);
        row.map(|row| row.value.clone())
            .unwrap_or_else(|| unreachable!("{profile}: no {group} {tag} in {rows:#?}"))
    };
    let starts = |profile: &str, group: &str, tag: &str, start: &str| {
        let value = value(profile, group, tag);
        assert!(value.starts_with(start), "{profile} {group} {tag}: {value}");
    };
    // Decoded, as they are stored: no date and no number in another form.
    assert_eq!(
        value("xmp-formats", "XMP:XMP-xmp", "CreateDate"),
        "2024-01-02T03:04:05.67+01:00"
    );
    assert_eq!(value("xmp-formats", "XMP:XMP-exif", "ExposureTime"), "1/250");
    starts("exif-thumbnail", "EXIF:IFD1", "ThumbnailImage", "(binary data, ");
    // Not decoded, with kind and size.
    starts(
        "exif-maker-note",
        "EXIF:ExifIFD",
        "MakerNote",
        "(maker note, not decoded, ",
    );
    starts("colour-profile", "File:JPEG", "ICC_Profile", "(present, not decoded, ");
    starts("preview.jpg", "File:JPEG", "MPF", "(present, not decoded, ");
    starts(
        "preview.jpg",
        "File:JPEG",
        "DataAfterTheImage",
        "(present, not decoded, ",
    );
    starts("gopro", "File:JPEG", "GoPro", "(present, not decoded, ");
    starts(
        "text-segments",
        "File:JPEG",
        "Comment",
        "(present, not decoded, 9 bytes)",
    );
    let resources = rows_of("photoshop-resources");
    let resources = resources.iter().filter(|row| row.group == "Photoshop");
    assert_eq!(resources.filter(|row| row.value.contains("not decoded")).count(), 2);
    // What could not be read, and why. The reader's own words are FastTagger's.
    starts("xmp-cut-off", "XMP", "NotDecoded", "(present, not decoded, ");
    starts("exif-damaged", "EXIF", "NotDecoded", "(present, not decoded, ");
    starts(
        "exif-damaged",
        "FastTagger",
        "Warning",
        "The EXIF data could not be read",
    );
    // Of every photo that is read: each segment is accounted for, and each row says something.
    let mut seen = 0;
    for profile in profiles::all() {
        let structure = jpeg::inspect(&profile.bytes);
        let photo = lab.photos().join("one.jpg");
        std::fs::write(&photo, &profile.bytes).unwrap();
        lab.engine.forget_folder(&lab.photos());
        let Ok(rows) = lab.engine.all_metadata(&photo) else {
            continue;
        };
        seen += 1;
        for row in &rows {
            assert!(
                !row.group.is_empty() && !row.tag.is_empty(),
                "{}: {row:?}",
                profile.name
            );
            assert!(!row.group.contains("ExifTool"), "{}: {row:?}", profile.name);
        }
        let group = |start: &str| rows.iter().any(|row| row.group.starts_with(start));
        let listed = |tag: &str| rows.iter().any(|row| row.group == "File:JPEG" && row.tag == tag);
        for segment in &structure.segments {
            let there = match segment.class {
                SegmentClass::Decoding => true,
                SegmentClass::Jfif => listed("JFIF"),
                SegmentClass::Jfxx => listed("JFXX"),
                SegmentClass::Adobe => listed("Adobe"),
                SegmentClass::Exif => group("EXIF") || group("FastTagger"),
                SegmentClass::Xmp | SegmentClass::ExtendedXmp => group("XMP"),
                SegmentClass::Icc => listed("ICC_Profile"),
                SegmentClass::Mpf => listed("MPF"),
                SegmentClass::PhotoshopIrb => group("Photoshop") || group("IPTC"),
                SegmentClass::Jumbf => listed("JUMBF"),
                SegmentClass::PictureInfo => listed("APP12"),
                SegmentClass::Ducky => listed("Ducky"),
                SegmentClass::GoPro => listed("GoPro"),
                SegmentClass::Comment => listed("Comment"),
                SegmentClass::Zeros | SegmentClass::SamsungCamera | SegmentClass::Bound | SegmentClass::UnknownApp => {
                    rows.iter()
                        .any(|row| row.group == "File:JPEG" && row.value.contains("present, not decoded"))
                }
                SegmentClass::Stray => listed("BytesBetweenSegments"),
                // Part of the marker behind them.
                SegmentClass::Fill => true,
            };
            assert!(there, "{}: {:?} is left out of {rows:#?}", profile.name, segment.class);
        }
        if structure.trailer_length > 0 {
            assert!(listed("DataAfterTheImage"), "{}: {rows:#?}", profile.name);
        }
    }
    assert!(seen > 80, "{seen} profiles were read");
}

/// A second FastTagger on the data folder of the lab (SPEC.md §1.5).
fn another_engine(lab: &Lab) -> fasttagger_core::engine::Engine {
    common::engine(&lab.data_dir())
}

#[test]
fn fields_and_settings_that_another_engine_saved_are_read_again() {
    if !writes_here() {
        return;
    }
    let mut lab = Lab::new();
    let mut other = another_engine(&lab);
    let photo = lab.photo("again.jpg", vec![]);
    let table = vec![("nyc".to_string(), "New York City".to_string())];
    let mut fields = other.fields().to_vec();
    fields[1].label = "Renamed by the other".to_string();
    let settings = Settings {
        abbreviations: table.clone(),
        use_abbreviations: true,
        ..Settings::default()
    };
    // Nothing was saved yet: there is nothing to read again.
    assert!(!lab.engine.refresh_configuration().unwrap());
    other
        .save_configuration(fields.clone(), settings.clone(), "user")
        .unwrap();
    assert_ne!(lab.engine.fields(), fields.as_slice(), "not before it looks");

    assert!(lab.engine.refresh_configuration().unwrap());
    assert_eq!(lab.engine.fields(), fields.as_slice());
    assert_eq!(lab.engine.settings(), &settings);
    assert_eq!(lab.engine.configuration_revision(), other.configuration_revision());
    // Looking again finds nothing new.
    assert!(!lab.engine.refresh_configuration().unwrap());

    // What the engine does with the photos follows the fields and the settings in use.
    stage(&lab, &[&photo], "keywords", "nyc");
    write_all(&lab);
    assert_eq!(lab.keywords(&photo), "New York City;");
}

#[test]
fn saving_what_was_read_before_another_engine_saved_is_refused() {
    let mut lab = Lab::installed();
    let mut other = another_engine(&lab);
    let read_before = lab.engine.configuration_revision().clone();
    let mine = Settings {
        use_abbreviations: true,
        ..Settings::default()
    };
    let theirs = Settings {
        abbreviations: vec![("a".to_string(), "apple;".to_string())],
        ..Settings::default()
    };
    let fields = lab.engine.fields().to_vec();
    other
        .save_configuration(fields.clone(), theirs.clone(), "user")
        .unwrap();

    // This engine has not looked yet: its copy is out of date, and nothing is saved.
    let refused = lab
        .engine
        .save_configuration(fields.clone(), mine.clone(), "user")
        .unwrap_err();
    assert_eq!(refused.kind, fasttagger_core::ErrorKind::Conflict, "{refused:?}");
    let report = serde_json::json!({"imported": true});
    let refused = lab
        .engine
        .save_import(fields.clone(), mine.clone(), report, "import:test")
        .unwrap_err();
    assert_eq!(refused.kind, fasttagger_core::ErrorKind::Conflict, "{refused:?}");
    assert!(
        lab.engine.import_report().unwrap().is_none(),
        "nothing of the import is kept"
    );
    assert_eq!(
        lab.engine.settings(),
        &Settings::default(),
        "the engine still uses what it read"
    );
    let stored = another_engine(&lab);
    assert_eq!(stored.settings(), &theirs, "what the other saved is as it was");
    assert_eq!(stored.configuration_revision(), other.configuration_revision());
    assert_ne!(stored.configuration_revision(), &read_before);

    // After it read what is saved, its own change is saved over it.
    assert!(lab.engine.refresh_configuration().unwrap());
    lab.engine.save_configuration(fields, mine.clone(), "user").unwrap();
    assert_eq!(another_engine(&lab).settings(), &mine);
    // And now the other one's copy is the old one.
    let again = other
        .save_configuration(other.fields().to_vec(), theirs, "user")
        .unwrap_err();
    assert_eq!(again.kind, fasttagger_core::ErrorKind::Conflict, "{again:?}");
}
