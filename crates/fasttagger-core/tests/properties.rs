//! Property tests (SPEC.md §17.1): rules that must hold for any keyword list, value and action,
//! tried on generated cases. The generator is seeded with a constant, so every run on every
//! machine tries the same cases, and a failure names its case number.
//!
//! - expansion is deterministic;
//! - replaying the same operation ID is idempotent;
//! - two separate user actions with the same value follow the field's semantics;
//! - staged results do not change when keyword files change;
//! - changing a field definition invalidates plans without losing intent;
//! - an external change produces a conflict.

mod common;

use common::{Lab, Random, xmp};
use fasttagger_core::commit::FileOutcome;
use fasttagger_core::engine::{KeywordFileSetting, Settings, StageRequest};
use fasttagger_core::keywords::{self, Chooser, Library, Options};
use fasttagger_core::model::{ConflictCode, EditAction, FieldValue};
use fasttagger_core::plan::{self, PlanState, TagKind};
use std::collections::BTreeSet;
use std::path::Path;

/// Whether a test of writes can run in the place for photos. Where a volume refuses every write by its folder
/// check (macOS exFAT through FSKit), it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("PROPERTIES")
}

/// Invented names, with what real lists have: other scripts, spaces, hyphens, one letter.
const WORDS: [&str; 16] = [
    "nature",
    "geyser",
    "lake",
    "Zürich",
    "名前",
    "São Paulo",
    "a b",
    "city",
    "bird",
    "owl",
    "tree",
    "oak",
    "x",
    "North-East",
    "Æbleskiver",
    "fjord",
];

/// A keyword list file as a user might have written it: keywords, categories and synonyms at
/// random depths. Some of its lines are mistakes (a synonym with nothing above it, a jump of
/// two levels, a name with a separator); the rules must hold for such a file too.
fn library_text(random: &mut Random) -> String {
    let mut text = String::new();
    let mut depth: usize = 0;
    for _ in 0..3 + random.below(24) {
        depth = match random.below(4) {
            0 => depth + 1,
            1 => depth,
            2 => depth.saturating_sub(1),
            _ => random.below(3),
        };
        if random.chance(3) {
            depth += 2;
        }
        let word = if random.chance(4) {
            format!("{}|{}", random.pick(&WORDS), random.pick(&WORDS))
        } else {
            (*random.pick(&WORDS)).to_string()
        };
        let indent = if random.chance(30) { "\t" } else { " " }.repeat(depth);
        let line = match random.below(100) {
            0..=69 => word,
            70..=84 => format!("[{word}]"),
            _ => format!("{{{word}}}"),
        };
        text.push_str(&format!(
            "{indent}{line}{}",
            if random.chance(10) { "\r\n" } else { "\n" }
        ));
    }
    text
}

fn all_options() -> Vec<Options> {
    (0..8)
        .map(|bits| Options {
            parents: bits & 1 != 0,
            categories: bits & 2 != 0,
            synonyms: bits & 4 != 0,
        })
        .collect()
}

fn has_duplicates(items: &[String]) -> bool {
    items.iter().collect::<BTreeSet<_>>().len() != items.len()
}

#[test]
fn expansion_is_deterministic_for_any_list_choice_and_options() {
    let mut random = Random(0x5eed_0001);
    let mut expansions = 0;
    for case in 0..400 {
        let text = library_text(&mut random);
        let library = Library::build(&[keywords::parse("list.txt", text.as_bytes())]);
        // The same bytes compile to the same lists.
        let again = Library::build(&[keywords::parse("list.txt", text.as_bytes())]);
        assert_eq!(library.fingerprint, again.fingerprint, "case {case}:\n{text}");
        assert_eq!(library.nodes.len(), again.nodes.len());

        let choosable: Vec<usize> = (0..library.nodes.len())
            .filter(|node| library.can_choose(*node))
            .collect();
        let chosen: Vec<usize> = choosable.iter().copied().filter(|_| random.chance(40)).collect();
        for options in all_options() {
            let expansion = keywords::expand(&library, &chosen, options);
            // The same choice gives the same values, in whatever order the boxes were ticked,
            // and from the lists compiled a second time.
            assert_eq!(expansion, keywords::expand(&library, &chosen, options), "case {case}");
            assert_eq!(
                expansion,
                keywords::expand(&library, &random.shuffled(&chosen), options),
                "case {case} {options:?}:\n{text}"
            );
            assert_eq!(expansion, keywords::expand(&again, &chosen, options), "case {case}");
            // No value is written twice, and a choice of nothing writes nothing.
            assert!(!has_duplicates(&expansion.flat), "case {case} {options:?}:\n{text}");
            assert!(!has_duplicates(&expansion.hierarchical), "case {case}:\n{text}");
            assert_eq!(chosen.is_empty(), expansion.flat.is_empty(), "case {case} {options:?}");
            assert_eq!(chosen.is_empty(), expansion.hierarchical.is_empty(), "case {case}");
            // No value holds what would break a list or a path apart when it is written.
            assert!(expansion.flat.iter().all(|value| !value.contains([';', '|', '\n'])));
            assert!(expansion.hierarchical.iter().all(|value| !value.contains([';', '\n'])));
            expansions += 1;

            // Opening the chooser on what a field holds and pressing "Change" keeps every
            // value, whatever the options are now, and adds none: only what the user touches
            // changes (SPEC.md §7.3).
            for (held, hierarchical) in [(&expansion.flat, false), (&expansion.hierarchical, true)] {
                let mut values = held.clone();
                values.push("in no list at all".to_string());
                for now in [options, *random.pick(&all_options())] {
                    let kept = Chooser::open(&library, &values, hierarchical, now).values(&library);
                    assert_eq!(
                        kept.iter().collect::<BTreeSet<_>>(),
                        values.iter().collect::<BTreeSet<_>>(),
                        "case {case} {options:?} then {now:?}, hierarchical {hierarchical}:\n{text}"
                    );
                    assert!(!has_duplicates(&kept), "case {case}");
                }
            }
        }
    }
    assert_eq!(expansions, 3200);
}

/// Some list items. An entry never holds the same item twice: typing it twice is one item
/// (as in FPT, a replace writes an exact duplicate once; SPEC.md §3.6).
fn items(random: &mut Random, most: usize) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for _ in 0..random.below(most + 1) {
        let item = (*random.pick(&WORDS)).to_string();
        if !items.contains(&item) {
            items.push(item);
        }
    }
    items
}

#[test]
fn the_same_action_twice_follows_the_rule_of_the_field() {
    let mut random = Random(0x5eed_0002);
    let (list, text) = (default_field("keywords"), default_field("title"));
    let apply = |action: &EditAction, value: &FieldValue, kind| {
        let field = if kind == TagKind::List { &list } else { &text };
        plan::apply(action, value, field).unwrap()
    };
    for case in 0..2000 {
        // A list field: what is there, and what the user enters.
        let held = items(&mut random, 5);
        let current = if held.is_empty() {
            FieldValue::Missing
        } else {
            FieldValue::List(held.clone())
        };
        let entered = items(&mut random, 3);
        for action in [
            EditAction::Append(entered.clone()),
            EditAction::Remove(entered.clone()),
            EditAction::Set(FieldValue::List(entered.clone())),
            EditAction::Clear,
        ] {
            let once = apply(&action, &current, TagKind::List);
            let twice = apply(&action, &once, TagKind::List);
            // In a list, saying the same thing again changes nothing more.
            assert_eq!(once, twice, "case {case}: {action:?} on {current:?}");
            // An empty list is no value at all, never a tag with nothing in it.
            assert_ne!(once, FieldValue::List(Vec::new()), "case {case}");
            match &action {
                // Appending keeps what was there, in its order, and adds what is new once.
                EditAction::Append(_) => {
                    let FieldValue::List(result) = &once else {
                        assert!(held.is_empty() && entered.is_empty(), "case {case}");
                        continue;
                    };
                    assert!(held.iter().all(|item| result.contains(item)), "case {case}");
                    assert!(entered.iter().all(|item| result.contains(item)), "case {case}");
                    assert!(!has_duplicates(result), "case {case}: {result:?}");
                    assert!(result.iter().all(|item| held.contains(item) || entered.contains(item)));
                }
                // Removing takes exactly the named items away, wherever they are.
                EditAction::Remove(_) => {
                    let left: Vec<String> = held.iter().filter(|item| !entered.contains(item)).cloned().collect();
                    let expected = if left.is_empty() {
                        FieldValue::Missing
                    } else {
                        FieldValue::List(left)
                    };
                    assert_eq!(once, expected, "case {case}");
                }
                _ => {}
            }
        }

        // A text field: an appended text is appended each time it is asked for.
        let text = FieldValue::Text((*random.pick(&WORDS)).to_string());
        let addition = (*random.pick(&WORDS)).to_string();
        let append = EditAction::Append(vec![addition.clone()]);
        let once = apply(&append, &text, TagKind::Text);
        let twice = apply(&append, &once, TagKind::Text);
        let FieldValue::Text(start) = &text else { unreachable!() };
        assert_eq!(once, FieldValue::Text(format!("{start} {addition}")), "case {case}");
        assert_eq!(
            twice,
            FieldValue::Text(format!("{start} {addition} {addition}")),
            "case {case}"
        );
        // A replacement is the same however often it is made.
        let set = EditAction::Set(FieldValue::Text(addition.clone()));
        assert_eq!(apply(&set, &once, TagKind::Text), apply(&set, &text, TagKind::Text));

        // What is shown for an action is what a user would type to get it again.
        for (action, kind) in [
            (EditAction::Append(entered.clone()), TagKind::List),
            (EditAction::Remove(entered.clone()), TagKind::List),
            (EditAction::Set(FieldValue::List(entered.clone())), TagKind::List),
            (append.clone(), TagKind::Text),
            (set.clone(), TagKind::Text),
        ] {
            if matches!(&action, EditAction::Append(items) | EditAction::Remove(items) if items.is_empty()) {
                continue;
            }
            let typed = plan::entry_text(&action);
            let read_back = plan::parse_entry(&typed, kind).unwrap();
            let same = |action: &EditAction| apply(action, &current_for(kind, &current, &text), kind);
            assert_eq!(same(&read_back), same(&action), "case {case}: {typed:?}");
        }
    }
}

fn default_field(id: &str) -> plan::FieldDefinition {
    let mut fields = plan::default_fields().into_iter();
    fields.find(|field| field.id == id).unwrap()
}

fn current_for(kind: TagKind, list: &FieldValue, text: &FieldValue) -> FieldValue {
    match kind {
        TagKind::List => list.clone(),
        TagKind::Text => text.clone(),
    }
}

fn written(report: &fasttagger_core::engine::WriteReport) -> usize {
    report.count(|outcome| matches!(outcome, FileOutcome::Committed { .. }))
}

#[test]
fn replaying_staged_operations_changes_nothing() {
    if !writes_here() {
        return;
    }
    let mut random = Random(0x5eed_0003);
    for case in 0..4 {
        let lab = Lab::new();
        let photos: Vec<_> = (0..3)
            .map(|n| lab.photo(&format!("p{n}.jpg"), vec![xmp(&["old"])]))
            .collect();
        for photo in &photos {
            let entry = format!("+++{}", random.pick(&WORDS));
            let field = *random.pick(&["title", "city", "keywords"]);
            lab.stage_field(photo, field, &entry);
        }
        let staged = lab.engine.pending().unwrap();
        assert_eq!(staged.len(), 3, "case {case}");
        // The same operations arrive again (a retry after a lost answer), in any order and
        // any number of times: they are the operations that are there already.
        for _ in 0..3 {
            let replay: Vec<_> = random.shuffled(&staged).into_iter().take(1 + random.below(3)).collect();
            assert_eq!(lab.engine.store().stage(&replay).unwrap(), 0, "case {case}");
            assert_eq!(lab.engine.pending().unwrap(), staged, "case {case}");
        }
        // Each is written once, and a replay after the write stages nothing again.
        let expected: Vec<String> = staged.iter().map(|op| plan::display(&op.expected)).collect();
        assert_eq!(written(&lab.write()), 3);
        assert_eq!(lab.engine.store().stage(&staged).unwrap(), 0, "case {case}");
        assert!(lab.engine.pending().unwrap().is_empty());
        for (op, expected) in staged.iter().zip(&expected) {
            assert_eq!(&lab.field(Path::new(&op.path), &op.field_id), expected, "case {case}");
        }
    }
}

#[test]
fn two_separate_actions_with_the_same_value_follow_the_fields_semantics() {
    if !writes_here() {
        return;
    }
    let mut random = Random(0x5eed_0004);
    for case in 0..6 {
        let lab = Lab::new();
        let photo = lab.photo("p.jpg", vec![xmp(&["old"])]);
        let word = *random.pick(&WORDS);
        let (field, kind) = *random.pick(&[
            ("keywords", TagKind::List),
            ("title", TagKind::Text),
            ("city", TagKind::Text),
        ]);
        let entry = format!("{}{word}", random.pick(&["+++", "---", ""]));
        let action = plan::parse_entry(&entry, kind).unwrap();
        let before = match lab.field(&photo, field).as_str() {
            "" => FieldValue::Missing,
            _ if kind == TagKind::Text => unreachable!("the photo has no text"),
            _ => FieldValue::List(vec!["old".to_string()]),
        };
        // The user makes the same entry twice, as two actions.
        let first = lab.stage_field(&photo, field, &entry);
        let second = lab.stage_field(&photo, field, &entry);
        let definition = default_field(field);
        let once = plan::apply(&action, &before, &definition).unwrap();
        let twice = plan::apply(&action, &once, &definition).unwrap();
        // An entry that changes nothing is not staged at all; one that does is its own
        // operation, applied to what the first one leaves.
        assert_eq!(first.staged.len(), usize::from(once != before), "case {case}: {entry}");
        assert_eq!(second.staged.len(), usize::from(twice != once), "case {case}: {entry}");
        lab.write();
        assert_eq!(
            lab.field(&photo, field),
            plan::display(&twice),
            "case {case}: {entry} twice on {field}"
        );
    }
}

#[test]
fn staged_results_do_not_change_when_keyword_files_change() {
    if !writes_here() {
        return;
    }
    let mut random = Random(0x5eed_0005);
    let mut cases = 0;
    while cases < 5 {
        let text = library_text(&mut random);
        let mut lab = Lab::new();
        let list = lab.dir.path().join("list.txt");
        std::fs::write(&list, &text).unwrap();
        let options = *random.pick(&all_options());
        let settings = Settings {
            keyword_files: vec![KeywordFileSetting {
                path: list.to_string_lossy().into_owned(),
                active: true,
            }],
            chooser: options,
            ..Settings::default()
        };
        let fields = lab.engine.fields().to_vec();
        lab.engine.save_configuration(fields, settings, "user").unwrap();
        let library = lab.engine.library().library;
        let choosable: Vec<usize> = (0..library.nodes.len())
            .filter(|node| library.can_choose(*node))
            .collect();
        if choosable.is_empty() {
            continue;
        }
        cases += 1;
        // The user ticks some keywords for a photo and presses Change.
        let photo = lab.photo("p.jpg", vec![xmp(&["old"])]);
        let mut chooser = Chooser::open(&library, &["old".to_string()], false, options);
        for _ in 0..1 + random.below(3) {
            chooser.toggle(&library, *random.pick(&choosable));
        }
        let chosen = chooser.values(&library);
        let action = EditAction::Set(FieldValue::List(chosen));
        lab.engine
            .stage_actions(
                std::slice::from_ref(&photo),
                "keywords",
                std::slice::from_ref(&action),
                &library.fingerprint,
            )
            .unwrap();
        let staged = lab.engine.pending().unwrap();

        // Then the list file is rewritten, emptied or removed.
        match random.below(3) {
            0 => std::fs::write(&list, library_text(&mut random)).unwrap(),
            1 => std::fs::write(&list, "").unwrap(),
            _ => std::fs::remove_file(&list).unwrap(),
        }
        let _ = lab.engine.library();
        // What is staged is what it was, and it is written as it was staged: values, not
        // references into a list.
        assert_eq!(lab.engine.pending().unwrap(), staged, "case {cases}:\n{text}");
        let expected: Vec<String> = staged.iter().map(|op| plan::display(&op.expected)).collect();
        let report = lab.write();
        assert_eq!(
            written(&report),
            usize::from(!staged.is_empty()),
            "case {cases}:\n{text}"
        );
        for (op, expected) in staged.iter().zip(&expected) {
            assert_eq!(&lab.field(&photo, &op.field_id), expected, "case {cases}:\n{text}");
        }
    }
}

#[test]
fn a_changed_field_definition_invalidates_the_plan_and_keeps_the_intent() {
    if !writes_here() {
        return;
    }
    let mut random = Random(0x5eed_0006);
    // Other tags that a text field or a list field could be given.
    let texts = ["XMP-photoshop:Headline", "IPTC:Headline", "XMP-dc:Description"];
    let lists = ["XMP-dc:Subject", "IPTC:Keywords", "XMP-dc:Creator"];
    for case in 0..6 {
        let mut lab = Lab::new();
        let photo = lab.photo("p.jpg", vec![xmp(&["old"])]);
        let original = std::fs::read(&photo).unwrap();
        let (field, others) = *random.pick(&[("city", &texts), ("keywords", &lists), ("country", &texts)]);
        lab.stage_field(&photo, field, &format!("+++{}", random.pick(&WORDS)));
        let staged = lab.engine.pending().unwrap();
        assert_eq!(staged.len(), 1, "case {case}");
        let saved = lab.engine.fields().to_vec();
        let at = saved.iter().position(|definition| definition.id == field).unwrap();
        let state = |lab: &Lab| lab.engine.review().unwrap().plans[0].state.clone();
        assert_eq!(state(&lab), PlanState::Change);

        // Writing the same tags in other letters is no change of the definition.
        let mut respelled = saved.clone();
        respelled[at].tags = respelled[at].tags.iter().map(|tag| tag.to_uppercase()).collect();
        respelled[at].label = "Another label".to_string();
        lab.engine
            .save_configuration(respelled, Settings::default(), "user")
            .unwrap();
        assert_eq!(state(&lab), PlanState::Change, "case {case}");

        // Other tags, one more tag, or no field of that ID any more: the staged edit was made
        // for something else. It is not written, and it is not lost.
        let mut changed = saved.clone();
        match random.below(3) {
            0 => changed[at].tags = vec![(*random.pick(others)).to_string()],
            1 => changed[at].tags.push((*random.pick(others)).to_string()),
            _ => {
                changed.remove(at);
                // A field that passed its keywords on to the removed one does so no longer.
                for definition in &mut changed {
                    if definition.flat_field.as_deref() == Some(field) {
                        definition.flat_field = None;
                    }
                }
            }
        }
        lab.engine
            .save_configuration(changed, Settings::default(), "user")
            .unwrap();
        assert!(
            matches!(state(&lab), PlanState::Conflict(conflict) if conflict.code == ConflictCode::FieldDefinitionChanged),
            "case {case}: {:?}",
            state(&lab)
        );
        let report = lab.write();
        assert_eq!(written(&report), 0, "case {case}");
        assert_eq!(std::fs::read(&photo).unwrap(), original, "case {case}");
        assert_eq!(lab.engine.pending().unwrap(), staged, "case {case}: the intent is kept");

        // With the definition it was staged for, the same staged edit is written.
        let expected = plan::display(&staged[0].expected);
        lab.engine
            .save_configuration(saved, Settings::default(), "user")
            .unwrap();
        assert_eq!(written(&lab.write()), 1, "case {case}");
        assert_eq!(lab.field(&photo, field), expected, "case {case}");
    }
}

#[test]
fn a_change_from_outside_is_a_conflict_and_only_a_change_is() {
    if !writes_here() {
        return;
    }
    let mut random = Random(0x5eed_0007);
    for case in 0..8 {
        let lab = Lab::new();
        let photo = lab.photo("p.jpg", vec![xmp(&["old"])]);
        let original = std::fs::read(&photo).unwrap();
        lab.stage_field(&photo, "keywords", &format!("+++{}", random.pick(&WORDS)));
        let staged = lab.engine.pending().unwrap();

        // Another program does something to the photo before the write.
        let kind = random.below(5);
        let theirs = match kind {
            // It saves the photo with other metadata, or as another picture.
            0 => fasttagger_core::synth::jpeg(&fasttagger_core::synth::JpegSpec {
                width: 96,
                height: 64,
                segments: vec![xmp(&["old", "theirs"])],
                ..Default::default()
            })
            .unwrap(),
            1 => fasttagger_core::synth::jpeg(&fasttagger_core::synth::JpegSpec {
                width: 96,
                height: 64,
                seed: 77,
                segments: vec![xmp(&["old"])],
                ..Default::default()
            })
            .unwrap(),
            // It changes one byte and keeps the size.
            2 => {
                let mut bytes = original.clone();
                let at = bytes.len() - 3 - random.below(8);
                bytes[at] ^= 0x01;
                bytes
            }
            // It saves the same bytes again (a copy back, a touch): the photo did not change.
            _ => original.clone(),
        };
        std::fs::write(&photo, &theirs).unwrap();
        let changed = theirs != original;

        let mut report = lab.write();
        let outcome = report.files.remove(0).1;
        if changed {
            assert!(
                matches!(&outcome, FileOutcome::Conflict(conflict) if conflict.code == ConflictCode::SourceChanged),
                "case {case} (kind {kind}): {outcome:?}"
            );
            // Their version is untouched, and the staged edit is still there to review.
            assert_eq!(std::fs::read(&photo).unwrap(), theirs, "case {case}");
            assert_eq!(lab.engine.pending().unwrap(), staged, "case {case}");
        } else {
            assert!(
                matches!(outcome, FileOutcome::Committed { .. }),
                "case {case}: {outcome:?}"
            );
            assert_eq!(lab.field(&photo, "keywords"), plan::display(&staged[0].expected));
        }
    }
}

/// SPEC.md §17.5: malformed and hostile JPEGs, keyword lists and settings files. Whatever
/// the bytes are, the readers answer with a result. None of them may take the process down, and a
/// damaged JPEG is never offered for editing as if it were sound.
#[test]
fn damaged_and_hostile_bytes_are_answered_never_crashed_on() {
    use fasttagger_core::synth::{Coding, JpegSpec};
    use fasttagger_core::{import, jpeg, synth, thumbs};
    let mut random = Random(0x5eed_0008);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("damaged.jpg");
    let thumbnail = synth::jpeg(&JpegSpec {
        width: 160,
        height: 120,
        ..JpegSpec::default()
    })
    .unwrap();
    let mut sound: Vec<Vec<u8>> = [Coding::Baseline, Coding::BaselineMultiScan, Coding::Progressive]
        .into_iter()
        .map(|coding| {
            synth::jpeg(&JpegSpec {
                width: 96,
                height: 64,
                coding,
                restart_interval: 4,
                segments: vec![
                    synth::exif_segment(6, Some(&thumbnail)).unwrap(),
                    xmp(&["old"]),
                    synth::iptc_segment(&["old"]).unwrap(),
                ],
                ..JpegSpec::default()
            })
            .unwrap()
        })
        .collect();
    // A file with everything that the inspector follows after the end of the image: an index
    // of two further images, a phone's trailer, a maker note and an action camera's segment.
    let further = |seed: u32| {
        synth::jpeg(&JpegSpec {
            width: 32,
            height: 24,
            seed,
            jfif: false,
            ..JpegSpec::default()
        })
        .unwrap()
    };
    let many = JpegSpec {
        width: 96,
        height: 64,
        segments: vec![
            synth::exif_maker_note_segment(b"a camera's private notes").unwrap(),
            xmp(&["old"]),
            synth::gopro_segment("Photo Global Settings").unwrap(),
        ],
        trailer: synth::samsung_trailer(&[(0x0a01, "Image_UTC_Data", b"1700000000000")]),
        ..JpegSpec::default()
    };
    sound.push(synth::multi_picture(&many, 2, &[further(2), further(3)], false).unwrap());
    assert!(sound.iter().all(|bytes| jpeg::inspect(bytes).refusal().is_none()));
    let mut refused = 0;
    for case in 0..600 {
        let mut bytes = random.pick(&sound).clone();
        match random.below(5) {
            // Cut off anywhere.
            0 => bytes.truncate(random.below(bytes.len())),
            // Some bytes changed anywhere: lengths, markers, tables, entropy data.
            1 => {
                for _ in 0..1 + random.below(8) {
                    let at = random.below(bytes.len());
                    bytes[at] = random.next() as u8;
                }
            }
            // A piece taken out, or put in twice.
            2 => {
                let from = random.below(bytes.len());
                let to = (from + random.below(400)).min(bytes.len());
                bytes.drain(from..to);
            }
            3 => {
                let from = random.below(bytes.len());
                let to = (from + random.below(400)).min(bytes.len());
                let piece = bytes[from..to].to_vec();
                bytes.splice(from..from, piece);
            }
            // Bytes of nothing at all.
            _ => bytes = (0..random.below(2000)).map(|_| random.next() as u8).collect(),
        }
        // The inspector reads any bytes, and its answer about them is always the same.
        let structure = jpeg::inspect(&bytes);
        assert_eq!(structure, jpeg::inspect(&bytes), "case {case}");
        refused += usize::from(structure.refusal().is_some());
        if structure.refusal().is_none() {
            // What the inspector accepts holds together: the parts after the image lie back to back
            // up to the end of the file, and what is not known is announced with an edit; so is an
            // index of further images that does not lead exactly to its images. Each entry that is
            // followed leads to a whole image.
            let announced = structure.risks_for(&[jpeg::Container::Xmp]);
            let mut at = 0;
            for item in &structure.trailer {
                if item.kind == jpeg::TrailerKind::Unknown {
                    assert!(announced.contains(&jpeg::Risk::DataBehind(item.length)), "case {case}");
                }
                assert_eq!(item.offset, at, "case {case}");
                at += item.length;
            }
            assert_eq!(at, structure.trailer_length, "case {case}");
            let is_followed = |entry: &jpeg::MpEntry| entry.item.is_some();
            let not_followed = structure.has(jpeg::SegmentClass::Mpf)
                && (structure.mpf.is_empty() || !structure.mpf.iter().skip(1).all(is_followed));
            assert_eq!(
                not_followed,
                announced.iter().any(|r| matches!(r, jpeg::Risk::IndexNotFollowed(_))),
                "case {case}"
            );
            if !not_followed {
                for image in common::listed_images(&bytes) {
                    assert!(
                        image.starts_with(&[0xff, 0xd8]) && image.ends_with(&[0xff, 0xd9]),
                        "case {case}: an entry of the index leads to something that is not an image"
                    );
                }
            }
        }
        // The picture reader gives a picture or a reason.
        std::fs::write(&file, &bytes).unwrap();
        for edge in [160, 1280] {
            if let Ok(picture) = thumbs::picture(&file, edge) {
                assert_eq!(
                    picture.rgb.len(),
                    picture.width as usize * picture.height as usize * 3,
                    "case {case}"
                );
            }
        }
        // The same bytes as a keyword list and as a settings export: read, or refused.
        let list = keywords::parse("damaged.txt", &bytes);
        let library = Library::build(&[list]);
        let choosable: Vec<usize> = (0..library.nodes.len())
            .filter(|node| library.can_choose(*node))
            .collect();
        let expansion = keywords::expand(&library, &choosable, all_options()[7]);
        assert!(
            expansion
                .flat
                .iter()
                .all(|value| !value.contains([';', '|', '\n', '\r', '\0'])),
            "case {case}: a value that would break a list was let through"
        );
        let _ = import::read_entries(&bytes);
        let as_xml = format!("<a b=\"{}\">{}</a>", case, String::from_utf8_lossy(&bytes));
        let _ = import::read_entries(as_xml.as_bytes());
    }
    // Most damage is noticed by the inspector. (A change inside the picture data is not: the
    // picture is then another picture, which an edit keeps as it is.)
    assert!(refused > 200, "only {refused} of 600 damaged files were refused");
}

/// The staging call that the tests above use through the lab, here to keep its request type in
/// view: one field, one entry, some photos.
#[test]
fn an_entry_for_several_photos_is_one_operation_per_photo() {
    let lab = Lab::new();
    let photos: Vec<_> = (0..4)
        .map(|n| lab.photo(&format!("p{n}.jpg"), vec![xmp(&["old"])]))
        .collect();
    let report = lab
        .engine
        .stage(&StageRequest {
            files: photos.clone(),
            field_id: "keywords".to_string(),
            text: "+++new".to_string(),
        })
        .unwrap();
    assert_eq!(report.staged.len(), 4);
    let ids: BTreeSet<&str> = report.staged.iter().map(|op| op.id.as_str()).collect();
    assert_eq!(ids.len(), 4, "every operation has its own ID");
    let actions: BTreeSet<&str> = report.staged.iter().map(|op| op.action_id.as_str()).collect();
    assert_eq!(actions.len(), 1, "one user action");
}
