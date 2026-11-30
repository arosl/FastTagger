//! The whole flow without a window, as a command or an MCP server drives it (SPEC.md §1.5,
//! §16). Every result goes through JSON text before it is looked at, every
//! ID that a call needs comes out of that JSON, and every request comes from JSON. Refusals are told
//! apart by their codes, never by their words.

mod common;

use common::{Lab, iptc, xmp};
use fasttagger_core::commit::Resolution;
use fasttagger_core::engine::{self, Configured, Engine, StageRequest};
use fasttagger_core::import::{self, ImportChoice, ImportPreview};
use fasttagger_core::keywords::{Chooser, Library, Options};
use fasttagger_core::model::EditAction;
use fasttagger_core::{Error, thumbs};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Whether a test of writes can run in the place for photos. Where a volume refuses every write by its folder
/// check (macOS exFAT through FSKit), it is reported `NOT_RUN` instead ([`common::writes_here`]).
fn writes_here() -> bool {
    common::writes_here("HEADLESS")
}

/// A result as a caller outside this process gets it: JSON text, read again.
fn out<T: Serialize>(result: &T) -> Value {
    let text = serde_json::to_string(result).expect("the result serialises to JSON");
    serde_json::from_str(&text).expect("the JSON is read again")
}

/// A request as such a caller makes it.
fn given<T: DeserializeOwned>(request: &Value) -> T {
    serde_json::from_str(&request.to_string()).expect("the request is read from JSON")
}

fn refused<T>(result: Result<T, Error>) -> Value {
    match result {
        Ok(_) => unreachable!("the call is refused"),
        Err(e) => out(&e),
    }
}

fn text(value: &Value) -> String {
    value.as_str().expect("a text").to_string()
}

fn ids(list: &Value, key: &str) -> Vec<String> {
    list.as_array()
        .expect("a list")
        .iter()
        .map(|item| text(&item[key]))
        .collect()
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

fn bytes(photo: &str) -> Vec<u8> {
    std::fs::read(photo).expect("the photo is read")
}

fn view(engine: &Engine, photos: &Value) -> Value {
    let photos: Vec<PathBuf> = given(photos);
    out(&engine
        .view_selection(&photos, &|| false, &mut |_| {})
        .expect("the photos are read"))
}

fn field<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["fields"]
        .as_array()
        .expect("the fields")
        .iter()
        .find(|field| field["field_id"] == id)
        .expect("the field is there")
}

fn stage(engine: &Engine, photos: &Value, field: &str, entry: &str) -> Result<Value, Error> {
    let request: StageRequest = given(&json!({"files": photos, "field_id": field, "text": entry}));
    engine.stage(&request).map(|report| out(&report))
}

/// The outcome of each photo of a write or a restore, by the photo's path.
fn outcome<'a>(report: &'a Value, photo: &Value) -> &'a Value {
    report["files"]
        .as_array()
        .expect("the photos of the batch")
        .iter()
        .find(|file| file[0] == *photo)
        .map(|file| &file[1])
        .expect("the photo is in the batch")
}

/// Two engines on one store: the agent's, which only stages here, and the one of a person, who reviews
/// and writes. Either of them can do the one and the other (an agent may write too: SPEC.md §16).
#[test]
fn an_agent_stages_and_a_person_reviews_writes_and_restores() {
    if !writes_here() {
        return;
    }
    let lab = Lab::new();
    lab.photo("a.jpg", vec![xmp(&["one"])]);
    lab.photo("b.jpg", vec![xmp(&["one", "two"]), iptc(&["one", "two"])]);
    lab.photo("c.jpg", vec![]);
    lab.photo("d.jpg", vec![]);
    std::fs::write(lab.photos().join("d.xmp"), "a sidecar").unwrap();
    let agent = common::engine(&lab.data_dir());
    let person = &lab.engine;

    // List, and read the fields. What is read-only or cannot be read says why, with a code.
    let listing = out(&thumbs::list_folder(&lab.photos()).unwrap());
    let paths: Vec<Value> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].clone())
        .collect();
    let [a, b, c, d] = <[Value; 4]>::try_from(paths).unwrap();
    let gone = json!(lab.photos().join("gone.jpg"));
    let seen = view(&agent, &json!([a, b, c, d, gone]));
    assert_eq!(seen["count"], 4);
    assert_eq!(field(&seen, "keywords")["mixed"], true);
    assert_eq!(seen["read_only"][0][0], d);
    assert_eq!(seen["read_only"][0][1]["code"], "associated_sidecar");
    assert_eq!(seen["unreadable"][0][0], gone);
    assert_eq!(seen["unreadable"][0][1]["reason"], "failed");
    assert_eq!(seen["unreadable"][0][1]["detail"]["kind"], "io");
    let all = out(&agent.all_metadata(Path::new(&text(&a))).unwrap());
    assert!(all.as_array().unwrap().iter().any(|row| row["value"] == "one"));

    // Stage, and be refused.
    let before: Vec<Vec<u8>> = [&a, &b, &c, &d].map(|photo| bytes(&text(photo))).into();
    let staged = stage(&agent, &json!([a, b, c, d, gone]), "keywords", "+++two").unwrap();
    assert_eq!(staged["staged"].as_array().unwrap().len(), 3);
    assert_eq!(staged["unchanged"], json!([b]));
    assert_eq!(staged["not_staged"][0][0], gone);
    assert_eq!(staged["not_staged"][0][1]["reason"], "failed");
    let no_value = refused(stage(&agent, &json!([a]), "keywords", "+++"));
    assert_eq!(
        (&no_value["kind"], &no_value["refusal"]),
        (&json!("refused"), &json!("invalid_value"))
    );
    assert_eq!(
        refused(stage(&agent, &json!([a]), "none", "x"))["kind"],
        "invalid_input"
    );

    // Correct one pending change and delete another, by their IDs.
    let pending = out(&agent.pending().unwrap());
    let of = |list: &Value, photo: &Value| {
        let found = list.as_array().unwrap().iter().find(|op| op["path"] == *photo);
        text(&found.expect("a pending change of the photo")["id"])
    };
    let corrected = out(&agent.replace_pending(&of(&pending, &a), "+++three").unwrap());
    assert_eq!(corrected["staged"][0]["expected"]["value"], json!(["one", "three"]));
    let stale = refused(agent.replace_pending(&of(&pending, &a), "+++four"));
    assert_eq!(stale["kind"], "conflict");
    let empty = refused(agent.replace_pending(&of(&out(&agent.pending().unwrap()), &a), "---"));
    assert_eq!(empty["refusal"], "invalid_value");
    let discarded = out(&agent.discard(&[of(&pending, &c)]).unwrap());
    assert_eq!(
        (&discarded["discarded"], &discarded["not_discarded"]),
        (&json!(1), &json!([]))
    );
    stage(&agent, &json!([c]), "title", "A title").unwrap();

    // Nothing of this has touched a photo.
    for (photo, before) in [&a, &b, &c, &d].into_iter().zip(&before) {
        assert_eq!(&bytes(&text(photo)), before);
    }

    // The person, in another process, sees what is pending and what it would do. One photo is
    // changed by another program meanwhile.
    std::fs::copy(text(&b), text(&c)).unwrap();
    assert_eq!(out(&person.pending_count().unwrap()), 3);
    assert_eq!(out(&person.space_estimate().unwrap())["files"], 3);
    let review = out(&person.review().unwrap());
    let impact = &review["impact"];
    assert_eq!(
        (&impact["will_change"], &impact["conflict"], &impact["unsupported"]),
        (&json!(1), &json!(1), &json!(1)),
        "{review}"
    );
    assert!(impact["bytes_to_retain"].as_u64().unwrap() > 0);

    // Write: an outcome with a code for every photo. What was not written stays pending.
    let written = out(&person.write(&never(), &mut |_, _| {}).unwrap());
    assert_eq!(outcome(&written, &a)["outcome"], "committed");
    assert_eq!(outcome(&written, &c)["outcome"], "conflict");
    assert_eq!(outcome(&written, &c)["detail"]["code"], "source_changed");
    assert_eq!(outcome(&written, &d)["outcome"], "refused");
    assert_eq!(outcome(&written, &d)["detail"]["code"], "associated_sidecar");
    assert_eq!(field(&view(&agent, &json!([a])), "keywords")["text"], "one; three;");
    assert_eq!(bytes(&text(&d)), before[3]);
    let left = out(&agent.pending().unwrap());
    let mut waiting = ids(&left, "path");
    waiting.sort();
    assert_eq!(waiting, [text(&c), text(&d)]);
    let more = stage(&agent, &json!([c]), "title", "Another").unwrap();
    assert_eq!(more["not_staged"][0][1]["reason"], "conflict");
    assert_eq!(more["not_staged"][0][1]["detail"]["code"], "source_changed");
    agent.discard(&ids(&left, "id")).unwrap();

    // Restore: the photo, then the whole batch, then what there is none of.
    let batch = out(&person.restorable_batch().unwrap());
    assert_eq!((&batch["batch_id"], &batch["files"]), (&written["batch_id"], &json!(1)));
    let last = out(&person.last_write(Path::new(&text(&a))).unwrap());
    assert_eq!(last["batch_id"], written["batch_id"]);
    let restored = out(&person.restore_last_write(Path::new(&text(&a))).unwrap());
    assert_eq!(outcome(&restored, &a)["outcome"], "committed");
    assert_eq!(bytes(&text(&a)), before[0]);
    let again = person.restore_batch(&text(&batch["batch_id"]), &never(), &mut |_, _| {});
    assert_eq!(outcome(&out(&again.unwrap()), &a)["outcome"], "no_op");
    let unknown = person.restore_batch("no such batch", &never(), &mut |_, _| {});
    assert_eq!(refused(unknown)["kind"], "invalid_input");
    let never_written = person.restore_last_write(Path::new(&text(&b)));
    assert_eq!(refused(never_written)["kind"], "invalid_input");

    // The retained originals: listed, and removed only by the IDs of the list.
    let kept = out(&person.retained(&lab.photos()).unwrap());
    let batches = kept["batches"].as_array().unwrap();
    assert_eq!(batches.len(), 2, "what the write and the restore replaced");
    let mut originals: Vec<String> = batches.iter().flat_map(|b| ids(&b["copies"], "backup_id")).collect();
    assert_eq!(
        out(&person.retained_folders(&[]).unwrap())[0]["copies"],
        originals.len()
    );
    originals.push("no such copy".to_string());
    let removed = person.remove_retained(&originals, &never(), &mut |_| {}).unwrap();
    let removed = out(&removed);
    assert_eq!(removed["removed"], 2);
    assert_eq!(removed["kept"][0][1]["reason"], "refused");
    assert_eq!(removed["kept"][0][1]["detail"]["code"], "not_recorded");
    let replaced = person.remove_replaced(&["none".to_string()], &never(), &mut |_| {});
    let replaced = out(&replaced.unwrap());
    assert_eq!(replaced["kept"][0][1]["detail"]["code"], "not_recorded");
    assert_eq!(out(&person.restorable_batch().unwrap()), Value::Null);
}

#[test]
fn what_was_staged_in_the_window_no_other_way_takes_back() {
    let lab = Lab::new();
    let a = lab.photo("a.jpg", vec![xmp(&["one"])]);
    let b = lab.photo("b.jpg", vec![]);
    let person = &lab.engine;
    let mut agent = common::engine(&lab.data_dir());
    agent.set_staged_by(given(&json!({"by": "agent", "name": "it"})));
    let mut shell = common::engine(&lab.data_dir());
    shell.set_staged_by(given(&json!({"by": "command_line"})));
    let staged = |engine: &Engine, photo: &Path, entry: &str| {
        let report = stage(engine, &json!([photo]), "keywords", entry).unwrap();
        text(&report["staged"][0]["id"])
    };
    let persons = staged(person, &a, "+++mine");
    let agents = staged(&agent, &a, "+++its");
    let shells = staged(&shell, &b, "+++typed");
    let by: Vec<Value> = out(&person.pending().unwrap())
        .as_array()
        .unwrap()
        .iter()
        .map(|op| op["staged_by"]["by"].clone())
        .collect();
    assert_eq!(by, ["window", "agent", "command_line"]);

    // Neither of the others deletes or corrects what a person staged. What else was named goes.
    for other in [&agent, &shell] {
        let report = out(&other.discard(std::slice::from_ref(&persons)).unwrap());
        assert_eq!(report["discarded"], 0);
        assert_eq!(report["not_discarded"][0][0], json!(a));
        assert_eq!(report["not_discarded"][0][1]["detail"]["code"], "staged_in_window");
        let edited = refused(other.replace_pending(&persons, "theirs"));
        assert_eq!(edited["refusal"], "staged_in_window");
    }
    let report = out(&agent.discard(&[persons.clone(), agents.clone(), shells]).unwrap());
    assert_eq!(
        (&report["discarded"], report["not_discarded"].as_array().unwrap().len()),
        (&json!(2), 1)
    );
    assert_eq!(ids(&out(&person.pending().unwrap()), "id"), [persons.as_str()]);

    // A person takes back everything, and what a person corrects is the person's from then on.
    let agents = staged(&agent, &b, "+++its");
    let corrected = out(&person.replace_pending(&agents, "+++mine").unwrap());
    assert_eq!(corrected["staged"][0]["staged_by"]["by"], "window");
    let agents = staged(&agent, &a, "+++its");
    assert_eq!(person.discard(&[agents]).unwrap().discarded, 1);

    // A review of some photos says nothing of the others.
    let only_b = |path: &str| Path::new(path) == b.as_path();
    let review = out(&person.review_of(&only_b).unwrap());
    assert_eq!(ids(&review["plans"], "path"), [b.to_string_lossy()]);
    assert_eq!(out(&person.space_estimate_of(&only_b).unwrap())["files"], 1);
    assert_eq!(out(&person.space_estimate().unwrap())["files"], 2);
    // Keywords are edited, and nothing else is, for whoever asks first.
    assert!(person.only_keywords("keywords").is_ok());
    assert_eq!(refused(person.only_keywords("title"))["refusal"], "unverified_mapping");
    assert_eq!(refused(person.only_keywords("none"))["kind"], "invalid_input");
}

#[test]
fn recovery_takes_its_decisions_from_outside_and_nothing_else() {
    if !writes_here() || !common::puts_back_here("HEADLESS") {
        return;
    }
    use fasttagger_core::commit::Step;
    let mut lab = Lab::new();
    let photo = lab.photo("a.jpg", vec![xmp(&["one"])]);
    let original = std::fs::read(&photo).unwrap();
    lab.stage(&photo, "+++two");
    lab.engine.set_fault(Some(Box::new(|at| match at {
        Step::CommittingRecorded => Err(Error::internal("stopped by the test")),
        _ => Ok(()),
    })));
    let written = out(&lab.write());
    assert_eq!(outcome(&written, &json!(photo))["outcome"], "needs_recovery");
    // The photo is gone, as after a replace that was interrupted.
    std::fs::remove_file(&photo).unwrap();

    let lab = lab.restart();
    let found = out(&lab.engine.recover().unwrap());
    assert_eq!(found[0]["decision"], "offer_restore");
    let items = out(&lab.engine.recovery_items().unwrap());
    assert_eq!(items[0]["can_put_back"], true);
    let id = text(&items[0]["transaction_id"]);
    assert_eq!(
        refused(lab.engine.resolve("none", Resolution::AcceptCurrent))["kind"],
        "invalid_input"
    );
    let resolved = out(&lab.engine.resolve(&id, given(&json!("put_back"))).unwrap());
    assert_eq!(resolved["state"], "FAILED");
    assert_eq!(std::fs::read(&photo).unwrap(), original);
    assert_eq!(out(&lab.engine.recovery_items().unwrap()), json!([]));

    // A copy that a Windows replace left is put back by its path. Where it goes is in its name:
    // another file, however it is named to the call, is never published as a photo.
    let name = "b.jpg.fasttagger-api-0123456789abcdef0123456789abcdef";
    std::fs::write(lab.photos().join(name), &original).unwrap();
    std::fs::write(lab.photos().join("notes.txt"), "not a photo").unwrap();
    let elsewhere = lab.photos().join("notes.txt");
    let not_one = refused(lab.engine.recover_api_backup(&elsewhere));
    assert_eq!(not_one["refusal"], "not_recorded");
    let missing = lab.photos().join(name.replace('b', "c"));
    assert_eq!(
        refused(lab.engine.recover_api_backup(&missing))["refusal"],
        "not_the_recorded_file"
    );
    let inventory = out(&lab.engine.inventory(&lab.photos()).unwrap());
    let left = &inventory["api_backups"][0];
    assert_eq!(left["destination_exists"], false);
    lab.engine
        .recover_api_backup(Path::new(&text(&left["backup_path"])))
        .unwrap();
    assert_eq!(bytes(&text(&left["original_path"])), original);
    assert!(out(&lab.engine.clean_staging(&lab.photos()).unwrap()).is_u64());
}

#[test]
fn the_settings_the_lists_and_the_chooser_are_driven_through_json() {
    let mut lab = Lab::new();
    let list = lab.dir.path().join("places.txt");
    std::fs::write(&list, "Norway\n Telemark\n Oslo\nSweden\n").unwrap();
    let list = list.to_string_lossy().into_owned();
    let one = lab.photo("one.jpg", vec![xmp(&["Oslo", "mine"])]);
    let two = lab.photo("two.jpg", vec![xmp(&["Oslo"])]);
    let photos = json!([one, two]);

    // Save an edited copy. A copy that is out of date is refused, and what is wrong in one is too.
    let read_first = out(&lab.engine.configured());
    let mut edited = read_first.clone();
    edited["settings"]["keyword_files"] = json!([{"path": list, "active": true}]);
    lab.engine
        .save_configured(given::<Configured>(&edited), "user")
        .unwrap();
    let late = refused(lab.engine.save_configured(given(&read_first), "user"));
    assert_eq!(late["kind"], "conflict");
    let mut twice = out(&lab.engine.configured());
    assert_eq!(twice["settings"], edited["settings"]);
    twice["fields"][1] = twice["fields"][0].clone();
    twice["fields"][1]["label"] = json!("Another");
    assert_eq!(
        refused(lab.engine.save_configured(given(&twice), "user"))["kind"],
        "invalid_input"
    );
    assert_eq!(
        out(&lab.engine.configured())["fields"],
        read_first["fields"],
        "nothing was saved"
    );
    let file = out(&engine::read_keyword_file(Path::new(&list)).unwrap());
    assert_eq!(file["lines"].as_array().unwrap().len(), 4);
    let no_file = refused(engine::read_keyword_file(&lab.photos()));
    assert_eq!(no_file["kind"], "invalid_input");

    // Choose from the lists, for photos that differ: only the difference is staged.
    let lists = out(&lab.engine.library());
    assert_eq!(lists["state"]["state"], "valid");
    let library: Library = given(&lists["library"]);
    let node = |name: &str| library.nodes.iter().position(|node| node.text == name).unwrap();
    let keywords = view(&lab.engine, &photos);
    let keywords = field(&keywords, "keywords");
    let common: Vec<String> = given(&keywords["common"]);
    assert_eq!(common, ["Oslo"]);
    let options: Options = given(&edited["settings"]["chooser"]);
    let mut chooser = Chooser::open(&library, &common, given(&keywords["hierarchical"]), options);
    chooser.toggle(&library, node("Oslo"));
    chooser.toggle(&library, node("Telemark"));
    // A place that no node has changes nothing.
    chooser.toggle(&library, 9_999);
    let rows = out(&chooser.rows(&library));
    assert_eq!(rows[0]["tick"], "partial");
    let actions = out(&chooser.actions(&library, &common, given(&keywords["mixed"])));
    assert_eq!(
        actions,
        json!([
            {"kind": "append", "value": ["Telemark"]},
            {"kind": "remove", "value": ["Oslo"]}
        ])
    );
    let choose = |field: &str, actions: &Value, fingerprint: &str| {
        let (photos, actions): (Vec<PathBuf>, Vec<EditAction>) = (given(&photos), given(actions));
        lab.engine.stage_actions(&photos, field, &actions, fingerprint)
    };
    let fingerprint = text(&lists["library"]["fingerprint"]);
    let staged = out(&choose("keywords", &actions, &fingerprint).unwrap());
    let mut values: Vec<String> = staged["staged"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["action"]["kind"] == "remove")
        .map(|op| op["expected"]["value"].to_string())
        .collect();
    values.sort();
    assert_eq!(values, [r#"["Telemark"]"#, r#"["mine","Telemark"]"#]);

    // The chooser's call is no way around the checks of an entry, and an old version of the lists
    // is a conflict.
    assert_eq!(refused(choose("keywords", &actions, "old"))["kind"], "conflict");
    for value in ["***multiple_values***", "a\u{0}b"] {
        for kind in ["append", "set"] {
            let items = match kind {
                "set" => json!({"kind": "list", "value": [value]}),
                _ => json!([value]),
            };
            let action = json!([{"kind": kind, "value": items}]);
            assert_eq!(
                refused(choose("keywords", &action, &fingerprint))["refusal"],
                "invalid_value"
            );
        }
    }
    assert_eq!(
        refused(choose("title", &actions, &fingerprint))["kind"],
        "invalid_input"
    );
    // A chooser of other lists proposes nothing: it never empties the field.
    let others = Library::build(&[]);
    assert!(chooser.actions(&others, &common, false).is_empty());
}

#[test]
fn an_import_is_previewed_reviewed_and_applied_through_json() {
    let mut lab = Lab::new();
    let list = lab.dir.path().join("places.txt");
    std::fs::write(&list, "Norway\n").unwrap();
    let export = lab.dir.path().join("export.xml");
    let xml = "<properties>\
               <entry key=\"1.Keypath\">places.txt</entry>\
               <entry key=\"1.KeypathN\">1places.txt</entry>\
               <entry key=\"2.Keypath\">gone.txt</entry>\
               <entry key=\"2.KeypathN\">1gone.txt</entry>\
               <entry key=\"11.Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1</entry>\
               <entry key=\"12.Metadata.Hidden\">XMP-dc:Title|none|1</entry>\
               <entry key=\"Abbreviation.gy\">Geyser;</entry>\
               <entry key=\"Abbreviation.two words\">x</entry>\
               </properties>";
    std::fs::write(&export, xml).unwrap();

    let preview = out(&import::preview(&export, None).unwrap());
    let preview: ImportPreview = given(&preview);
    // What is proposed is what FPT used and what can be used here.
    let proposed = out(&preview.suggested());
    assert_eq!(proposed["keyword_files"], json!([list]));
    assert_eq!(proposed["fields"], json!([["properties/11.Metadata.Words", "Words"]]));
    assert_eq!(proposed["abbreviations"], json!(["properties/Abbreviation.gy"]));
    assert_eq!(
        (&proposed["replace"], &proposed["replace_fields"]),
        (&json!(false), &json!(true))
    );
    let choice: ImportChoice = given(&proposed);
    let before = lab.engine.configured();
    let shown = out(&import::changes(&lab.engine, &preview, &choice).unwrap());
    assert!(!shown["lines"].as_array().unwrap().is_empty());
    assert_eq!(lab.engine.configured(), before, "a review changes nothing");
    let report = out(&import::apply(&mut lab.engine, &preview, &choice).unwrap());
    assert_eq!(report["fields"][0]["label"], "Words");
    assert_eq!(out(&lab.engine.import_report().unwrap())[0]["id"], report["id"]);
    assert_eq!(out(&lab.engine.configured())["settings"]["use_abbreviations"], true);
    let mut unknown = choice;
    unknown.keyword_files = vec!["elsewhere.txt".to_string()];
    assert_eq!(
        refused(import::apply(&mut lab.engine, &preview, &unknown))["kind"],
        "invalid_input"
    );
}

/// SPEC.md §1.5 rule 2: no GUI type in the core.
#[test]
fn the_core_knows_no_window() {
    let of_a_window = |line: &str| {
        ["egui", "eframe", "winit", "epaint"]
            .iter()
            .any(|name| line.contains(name))
    };
    let core = common::repository_root().join("crates").join("fasttagger-core");
    let manifest = std::fs::read_to_string(core.join("Cargo.toml")).unwrap();
    for line in manifest.lines().filter(|line| !line.trim_start().starts_with('#')) {
        assert!(!of_a_window(line), "{line}");
    }
    for entry in std::fs::read_dir(core.join("src")).unwrap() {
        let file = entry.unwrap().path();
        let code = std::fs::read_to_string(&file).unwrap();
        let uses = code
            .lines()
            .map(str::trim_start)
            .find(|line| !line.starts_with("//") && of_a_window(line));
        assert_eq!(uses, None, "{}", file.display());
    }
}
