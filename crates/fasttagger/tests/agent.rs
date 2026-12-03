//! FastTagger for an agent (SPEC.md §16): the application as a process of its own, asked
//! over its standard input and output as an agent's program asks, and as commands. Refusals are told
//! apart by their codes, never by their words. No photo changes in any of it.
//!
//! `FASTTAGGER_BIN` names the application where it is not at the place it was built
//! (tools/wintest.sh).

use fasttagger_core::commit::{FileOutcome, Step};
use fasttagger_core::engine::{Engine, KeywordFileSetting, Settings, StageRequest};
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::{Error, portable, search, synth};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Only a test that fails waits this long.
const WAIT: Duration = Duration::from_secs(60);

fn program() -> PathBuf {
    std::env::var_os("FASTTAGGER_BIN").map_or_else(|| env!("CARGO_BIN_EXE_fasttagger").into(), PathBuf::from)
}

/// Photos that an agent may name, others that it may not, and FastTagger's state.
struct Place {
    dir: tempfile::TempDir,
}

fn put_photo(folder: &Path, name: &str, keywords: &[&str]) -> PathBuf {
    let spec = synth::JpegSpec {
        segments: if keywords.is_empty() {
            Vec::new()
        } else {
            vec![synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap()]
        },
        ..synth::JpegSpec::default()
    };
    let path = folder.join(name);
    std::fs::write(&path, synth::jpeg(&spec).unwrap()).unwrap();
    path
}

impl Place {
    /// A place whose writes keep their copies of the originals, which these tests restore and try to
    /// remove: a person turned "Keep a copy of each original after a write" on (SPEC.md §8.8), as an agent
    /// may not turn it off.
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["photos", "private"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        let place = Place { dir };
        let mut person = place.window();
        assert!(!person.settings().keep_originals, "off in a new installation");
        let keeping = Settings {
            keep_originals: true,
            ..person.settings().clone()
        };
        person
            .save_configuration(person.fields().to_vec(), keeping, "user")
            .unwrap();
        place
    }

    fn photos(&self) -> PathBuf {
        self.dir.path().join("photos")
    }

    fn private(&self) -> PathBuf {
        self.dir.path().join("private")
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// The engine of the window: a person's.
    fn window(&self) -> Engine {
        Engine::open(&self.state()).unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(program());
        command.args(args).arg("--data-dir").arg(self.state());
        // FastPhotoTagger's own folder is looked for in the user's.
        command.env("HOME", self.dir.path()).env("USERPROFILE", self.dir.path());
        command
    }

    /// What a command prints, as JSON, and whether it succeeded.
    fn run(&self, args: &[&str]) -> (bool, Value) {
        let output = self.command(args).output().expect("the application runs");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().count(), 1, "{args:?}: {text}");
        (output.status.success(), serde_json::from_str(&text).expect("JSON"))
    }

    fn server(&self, folders: &[&Path]) -> Server {
        let mut args = vec!["mcp"];
        for folder in folders {
            args.extend(["--folder", folder.to_str().unwrap()]);
        }
        let mut command = self.command(&args);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the server starts");
        let (sender, lines) = channel();
        let output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in output.lines() {
                if sender.send(line.unwrap()).is_err() {
                    return;
                }
            }
        });
        let mut server = Server {
            input: child.stdin.take(),
            child,
            lines,
            last: 0,
        };
        let hello = server.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "test-agent", "version": "1" },
            }),
        );
        assert_eq!(hello["result"]["serverInfo"]["name"], "fasttagger");
        for folder in folders {
            let instructions = hello["result"]["instructions"].as_str().unwrap();
            assert!(instructions.contains(folder.to_str().unwrap()), "{instructions}");
        }
        server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        server
    }
}

/// The running server; it ends with the test.
struct Server {
    child: Child,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
    last: u64,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn send(&mut self, message: &Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }

    fn receive(&self) -> Value {
        let line = self.lines.recv_timeout(WAIT).expect("the server answers");
        serde_json::from_str(&line).expect("every line is JSON")
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.last += 1;
        let id = self.last;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let answer = self.receive();
        assert_eq!(answer["id"], id);
        answer
    }

    /// Everything that the tool answers with, or the error that it refuses with.
    fn ask(&mut self, tool: &str, arguments: &Value) -> Result<Vec<Value>, Value> {
        let answer = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        let result = &answer["result"];
        let contents = result["content"].as_array().expect("contents").iter();
        let contents = contents.map(|content| {
            assert_eq!(content["type"], "text");
            serde_json::from_str::<Value>(content["text"].as_str().unwrap()).expect("JSON in the text")
        });
        let mut contents: Vec<Value> = contents.collect();
        if result["isError"] == json!(true) {
            assert_eq!(contents.len(), 1);
            return Err(contents.remove(0));
        }
        Ok(contents)
    }

    /// The whole answer of a tool.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        match self.ask(tool, &arguments) {
            Ok(mut contents) if contents.len() == 1 => contents.remove(0),
            other => unreachable!("{tool} {arguments}: {other:?}"),
        }
    }

    /// Sends a call of a tool that asks for progress with `token`, and returns the ID of its request.
    fn begin(&mut self, tool: &str, arguments: &Value, token: &str) -> u64 {
        self.last += 1;
        let params = json!({ "name": tool, "arguments": arguments, "_meta": { "progressToken": token } });
        self.send(&json!({ "jsonrpc": "2.0", "id": self.last, "method": "tools/call", "params": params }));
        self.last
    }

    /// The lines up to the answer to request `id`, the answer last.
    fn until_answered(&self, id: u64) -> Vec<Value> {
        let mut lines = Vec::new();
        loop {
            let line = self.receive();
            let answered = line["id"] == id;
            lines.push(line);
            if answered {
                return lines;
            }
        }
    }

    /// The kind and the code that a call is refused with.
    fn refused(&mut self, tool: &str, arguments: Value) -> (String, String) {
        let Err(error) = self.ask(tool, &arguments) else {
            unreachable!("{tool} {arguments} is refused")
        };
        let text = |key: &str| error[key].as_str().unwrap_or_default().to_string();
        assert!(!text("message").is_empty(), "{error}");
        (text("kind"), text("refusal"))
    }
}

fn refusal(code: &str) -> (String, String) {
    ("refused".to_string(), code.to_string())
}

fn kind(of: &str) -> (String, String) {
    (of.to_string(), String::new())
}

fn stage_in(engine: &Engine, photo: &Path, text: &str) -> String {
    let request = StageRequest {
        files: vec![photo.to_path_buf()],
        field_id: "keywords".to_string(),
        text: text.to_string(),
    };
    let report = engine.stage(&request).unwrap();
    assert_eq!(report.staged.len(), 1, "{report:?}");
    report.staged[0].id.clone()
}

fn field<'a>(view: &'a Value, id: &str) -> &'a Value {
    let fields = view["fields"].as_array().expect("the fields");
    fields.iter().find(|field| field["field_id"] == id).expect("the field")
}

fn hashes(photos: &[PathBuf]) -> Vec<String> {
    photos.iter().map(|photo| sha256_file(photo).unwrap().0).collect()
}

#[test]
fn an_agent_reads_and_stages_and_a_person_writes() {
    let place = Place::new();
    let folder = place.photos();
    let photos = vec![
        put_photo(&folder, "a.jpg", &["river"]),
        put_photo(&folder, "b.jpg", &[]),
        put_photo(&folder, "c.jpg", &["river", "lake"]),
    ];
    std::fs::write(folder.join("c.xmp"), "a sidecar").unwrap();
    let before = hashes(&photos);
    let mut agent = place.server(&[&folder]);

    // What there is, and each tool says what it does. What an agent may not do is there to be refused.
    let tools = agent.request("tools/list", json!({}))["result"]["tools"].take();
    let names: Vec<&str> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "folder_list",
            "photos_read",
            "photo_metadata",
            "stage",
            "lists_read",
            "lists_choose",
            "pending_list",
            "pending_edit",
            "pending_delete",
            "review",
            "write",
            "restore_last",
            "restore_batch",
            "recovery_list",
            "recovery_resolve",
            "recovery_put_back",
            "recovery_clean",
            "originals_list",
            "originals_remove",
            "settings_read",
            "settings_save",
            "suggestions_read",
            "import_preview",
            "import_review",
            "import_report",
            "import_apply",
            "search_index_status",
            "search_index_update",
            "search",
            "searches_kept",
        ]
    );
    // Not offered at all: the window's own start, a turn, and what is no staging.
    for not_a_tool in ["recover", "rotate", "suggestions_add", "searches_save"] {
        let answer = agent.request("tools/call", json!({ "name": not_a_tool, "arguments": {} }));
        assert_eq!(answer["error"]["code"], -32602, "{answer}");
    }

    // List, and read. What is read-only says why, by its code.
    let listing = agent.call("folder_list", json!({ "folder": folder }));
    let paths: Vec<Value> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].clone())
        .collect();
    assert_eq!(paths, photos.iter().map(|photo| json!(photo)).collect::<Vec<_>>());
    let seen = agent.call("photos_read", json!({ "photos": paths }));
    assert_eq!(
        (&seen["count"], &field(&seen, "keywords")["mixed"]),
        (&json!(3), &json!(true))
    );
    assert_eq!(field(&seen, "keywords")["held"], json!(["river", "lake"]));
    assert_eq!(seen["read_only"][0][1]["code"], "associated_sidecar");
    let all = agent.call("photo_metadata", json!({ "photo": paths[0] }));
    assert!(all.as_array().unwrap().iter().any(|row| row["value"] == "river"));
    let settings = agent.call("settings_read", json!({}));
    assert!(
        settings["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "keywords")
    );

    // Stage: what was staged says who did it, for everybody who looks.
    let staged = agent.call(
        "stage",
        json!({ "photos": paths, "field_id": "keywords", "text": "+++lake; fjörd" }),
    );
    assert_eq!(staged["staged"].as_array().unwrap().len(), 3);
    let by = json!({ "by": "agent", "name": "test-agent" });
    assert_eq!(staged["staged"][0]["staged_by"], by);
    let pending = agent.call("pending_list", json!({}));
    assert!(pending.as_array().unwrap().iter().all(|op| op["staged_by"] == by));
    let seen = agent.call("photos_read", json!({ "photos": [paths[0]] }));
    assert_eq!(field(&seen, "keywords")["text"], "river;");
    assert_eq!(field(&seen, "keywords")["staged_text"], "river; lake; fjörd;");
    let review = agent.call("review", json!({}));
    assert_eq!(review["review"]["impact"]["will_change"], 2, "{review}");
    assert_eq!(review["space"]["files"], 3);

    // Correct one, and delete two.
    let id = |op: &Value| op["id"].clone();
    let corrected = agent.call(
        "pending_edit",
        json!({ "operation_id": id(&pending[0]), "text": "+++glacier" }),
    );
    assert_eq!(corrected["staged"][0]["expected"]["value"], json!(["river", "glacier"]));
    let deleted = agent.call(
        "pending_delete",
        json!({ "operation_ids": [id(&pending[1]), id(&pending[2])] }),
    );
    assert_eq!(
        (&deleted["discarded"], &deleted["not_discarded"]),
        (&json!(2), &json!([]))
    );
    assert_eq!(hashes(&photos), before, "no photo changed");

    // The person's window, on the same store: it shows the agent's change, stages its own, and the agent
    // takes back nothing of it.
    let person = place.window();
    assert_eq!(
        person.pending().unwrap()[0].staged_by,
        serde_json::from_value(by).unwrap()
    );
    let own = stage_in(&person, &photos[1], "mine");
    let not_yours = agent.call("pending_delete", json!({ "operation_ids": [own] }));
    assert_eq!(not_yours["discarded"], 0);
    assert_eq!(not_yours["not_discarded"][0][1]["detail"]["code"], "staged_in_window");
    assert_eq!(
        agent.refused("pending_edit", json!({ "operation_id": own, "text": "theirs" })),
        refusal("staged_in_window")
    );
    assert_eq!(person.pending_count().unwrap(), 2);

    // Nothing is written until the person writes.
    assert_eq!(hashes(&photos), before, "no photo changed");
    person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    let seen = agent.call("photos_read", json!({ "photos": [paths[0]] }));
    assert_eq!(field(&seen, "keywords")["text"], "river; glacier;");
    assert_eq!(agent.call("pending_list", json!({})), json!([]));
    let kept = agent.call("originals_list", json!({ "folder": folder }));
    assert_eq!(kept["retained"]["batches"][0]["copies"].as_array().unwrap().len(), 2);
    assert_eq!(kept["folders"][0]["copies"], 2);

    // The server ends when the agent is gone.
    drop(agent.input.take());
    let ended = agent.child.wait().unwrap();
    assert!(ended.success(), "{ended}");
}

#[test]
fn an_agent_reaches_the_named_folders_and_no_others() {
    let place = Place::new();
    let (folder, private) = (place.photos(), place.private());
    std::fs::create_dir(folder.join("sub")).unwrap();
    let mine = put_photo(&folder, "a.jpg", &["river"]);
    let below = put_photo(&folder.join("sub"), "b.jpg", &[]);
    let theirs = put_photo(&private, "secret.jpg", &["hidden"]);
    let before = hashes(&[mine.clone(), below.clone(), theirs.clone()]);
    // The person has pending changes, an interrupted write, retained originals and an index of both.
    let mut person = place.window();
    let (settings, fields) = (person.settings().clone(), person.fields().to_vec());
    let repositories = [&folder, &private].map(|f| f.to_string_lossy().into_owned()).to_vec();
    person
        .save_configuration(
            fields,
            Settings {
                repositories,
                ..settings
            },
            "user",
        )
        .unwrap();
    for photo in [&mine, &theirs] {
        stage_in(&person, photo, "+++first");
    }
    person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    for folder in [&folder, &private] {
        stage_in(&person, &put_photo(folder, "lost.jpg", &[]), "+++lost");
    }
    person.set_fault(Some(Box::new(|at| match at {
        Step::CommittingRecorded => Err(Error::internal("stopped by the test")),
        _ => Ok(()),
    })));
    person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    person.set_fault(None);
    for folder in [&folder, &private] {
        std::fs::remove_file(folder.join("lost.jpg")).unwrap();
    }
    person.recover().unwrap();
    assert_eq!(person.recovery_items().unwrap().len(), 2);
    stage_in(&person, &mine, "+++pending");
    let secret = stage_in(&person, &theirs, "+++pending");
    let mut index = search::Index::open(&place.state()).unwrap();
    let updated = index.update(&person.index_request().unwrap(), &AtomicBool::new(false), &mut |_| {});
    assert_eq!(updated.unwrap().photos, 3);
    let now = hashes(&[mine.clone(), below.clone(), theirs.clone()]);
    assert_ne!(now, before);

    let mut agent = place.server(&[&folder]);
    // The folder with what is in it.
    agent.call("folder_list", json!({ "folder": folder.join("sub") }));
    agent.call("photos_read", json!({ "photos": [mine, below] }));
    // Nothing else, whatever way it is named.
    let (code, not_whole) = (refusal("outside_folders"), kind("invalid_input"));
    let around = folder.join("..").join("private").join("secret.jpg");
    let mut ways = vec![(theirs.clone(), &code)];
    ways.push((around, &not_whole));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&private, folder.join("linked")).unwrap();
        std::os::unix::fs::symlink(&theirs, folder.join("linked.jpg")).unwrap();
        for linked in [folder.join("linked").join("secret.jpg"), folder.join("linked.jpg")] {
            ways.push((linked, &code));
        }
        assert_eq!(
            agent.refused("folder_list", json!({ "folder": folder.join("linked") })),
            refusal("outside_folders")
        );
    }
    for (way, code) in ways {
        let refused = agent.refused("photo_metadata", json!({ "photo": way }));
        assert_eq!(refused, *code, "{}", way.display());
        assert_eq!(agent.refused("suggestions_read", json!({ "photo": way })), *code);
        assert_eq!(agent.refused("photos_read", json!({ "photos": [mine, way] })), *code);
        let stage = json!({ "photos": [mine, way], "field_id": "keywords", "text": "x" });
        assert_eq!(agent.refused("stage", stage), *code);
        let choose = json!({ "photos": [way], "field_id": "keywords", "fingerprint": "" });
        assert_eq!(agent.refused("lists_choose", choose), *code);
    }
    for tool in ["folder_list", "recovery_list", "originals_list"] {
        for (other, code) in [
            (private.clone(), &code),
            (place.dir.path().to_path_buf(), &code),
            (folder.join(".."), &not_whole),
        ] {
            assert_eq!(agent.refused(tool, json!({ "folder": other })), *code);
        }
    }
    assert_eq!(
        agent.refused("settings_read", json!({ "list_file": private.join("list.txt") })),
        refusal("outside_folders")
    );
    // A name beside the folder is not in it.
    let beside = place.dir.path().join("photos2").join("a.jpg");
    assert_eq!(
        agent.refused("photo_metadata", json!({ "photo": beside })),
        refusal("outside_folders")
    );
    assert_eq!(
        agent.refused("photo_metadata", json!({ "photo": "a.jpg" })),
        kind("invalid_input")
    );

    // Of what the person has elsewhere, it sees nothing.
    let in_folder = |list: &Value| -> usize {
        let paths = list.as_array().unwrap().iter().map(|of| of["path"].as_str().unwrap());
        paths
            .inspect(|path| assert!(Path::new(path).starts_with(&folder), "{path}"))
            .count()
    };
    let everything = person.pending().unwrap().len();
    let seen = in_folder(&agent.call("pending_list", json!({})));
    assert_eq!(everything, 2 * seen);
    let review = agent.call("review", json!({}));
    assert_eq!(2 * in_folder(&review["review"]["plans"]), everything);
    assert_eq!(review["space"]["files"], 1);
    let code = refusal("outside_folders");
    assert_eq!(
        agent.refused("pending_delete", json!({ "operation_ids": [secret] })),
        code
    );
    let edit = json!({ "operation_id": secret, "text": "x" });
    assert_eq!(agent.refused("pending_edit", edit), code);
    let waiting = agent.call("recovery_list", json!({ "folder": folder }));
    assert_eq!(in_folder(&waiting["items"]), 1);
    let kept = agent.call("originals_list", json!({}));
    assert_eq!(kept["folders"].as_array().unwrap().len(), 1);
    let every = json!({ "search": { "terms": [{ "entries": [{ "field": "keywords", "text": "first" }] }] } });
    assert_eq!(agent.call("search", every.clone())["photos"], json!([mine]));
    assert_eq!(
        person
            .find(&serde_json::from_value(every["search"].clone()).unwrap())
            .unwrap()
            .photos
            .len(),
        2
    );
    for tool in [
        "settings_read",
        "searches_kept",
        "search_index_status",
        "suggestions_read",
    ] {
        let said = agent.call(tool, json!({})).to_string();
        assert!(!said.contains("secret.jpg"), "{tool}: {said}");
    }
    // An agent's search is not one of the person's recent ones.
    assert_eq!(person.kept_searches().unwrap().recent, []);
    assert_eq!(hashes(&[mine, below, theirs]), now, "no photo changed");

    // A server that nobody named a folder for, or one that is not there, does not start.
    let output = place.command(&["mcp"]).stdin(Stdio::null()).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let missing = place.photos().join("missing");
    let output = place
        .command(&["mcp", "--folder", missing.to_str().unwrap()])
        .stdin(Stdio::null())
        .output();
    let output: Output = output.unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty() && !output.stderr.is_empty());
}

#[test]
fn an_agent_is_refused_what_the_window_refuses() {
    let place = Place::new();
    let folder = place.photos();
    let photo = put_photo(&folder, "a.jpg", &["river"]);
    let before = hashes(std::slice::from_ref(&photo));
    std::fs::write(folder.join("notes.txt"), "not a photo").unwrap();
    std::fs::write(folder.join("broken.jpg"), "not a photo either").unwrap();
    std::fs::create_dir(folder.join("folder.jpg")).unwrap();
    let mut agent = place.server(&[&folder]);
    let stage = |photo: &Path, field: &str, text: &str| json!({ "photos": [photo], "field_id": field, "text": text });

    // Keywords are edited, and every other field is to be read.
    for field in ["title", "caption"] {
        let settings = agent.call("settings_read", json!({}));
        let there = settings["fields"].as_array().unwrap().iter().any(|f| f["id"] == field);
        let wanted = if there {
            refusal("unverified_mapping")
        } else {
            kind("invalid_input")
        };
        assert_eq!(agent.refused("stage", stage(&photo, field, "x")), wanted, "{field}");
    }
    assert_eq!(
        agent.refused("stage", stage(&photo, "title", "x")),
        refusal("unverified_mapping")
    );
    assert_eq!(
        agent.refused("stage", stage(&photo, "no such field", "x")),
        kind("invalid_input")
    );
    for value in ["+++", "---", "a\u{0}b", "***multiple_values***"] {
        assert_eq!(
            agent.refused("stage", stage(&photo, "keywords", value)),
            refusal("invalid_value"),
            "{value:?}"
        );
    }
    // What is no photo of a folder's listing is not looked into, and what cannot be read says so.
    for name in ["notes.txt", "folder.jpg"] {
        let arguments = json!({ "photo": folder.join(name) });
        assert_eq!(
            agent.refused("photo_metadata", arguments),
            kind("invalid_input"),
            "{name}"
        );
    }
    let nothing = agent.call("stage", stage(&folder.join("broken.jpg"), "keywords", "x"));
    assert_eq!(nothing["not_staged"][0][1]["reason"], "failed", "{nothing}");
    let gone = agent.call("stage", stage(&folder.join("gone.jpg"), "keywords", "x"));
    assert_eq!(gone["not_staged"][0][1]["detail"]["kind"], "io", "{gone}");
    // A pipe with a photo's name would be waited for.
    #[cfg(target_os = "linux")]
    {
        let pipe = folder.join("pipe.jpg");
        let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        assert_eq!(
            agent.refused("photo_metadata", json!({ "photo": pipe })),
            kind("invalid_input")
        );
    }

    // Requests that are not what a tool takes.
    for (tool, arguments) in [
        ("stage", json!({ "photos": [photo], "field_id": "keywords" })),
        (
            "stage",
            json!({ "photos": [photo], "field_id": "keywords", "text": "x", "force": true }),
        ),
        ("stage", json!({ "photos": photo, "field_id": "keywords", "text": "x" })),
        ("stage", json!({ "photos": [], "field_id": "keywords", "text": "x" })),
        ("photos_read", json!([photo])),
        ("pending_list", json!({ "limit": -1 })),
        ("search", json!({ "search": { "terms": [] } })),
    ] {
        assert_eq!(
            agent.refused(tool, arguments.clone()),
            kind("invalid_input"),
            "{tool} {arguments}"
        );
    }
    assert_eq!(
        agent.refused("pending_edit", json!({ "operation_id": "gone", "text": "x" })),
        kind("conflict")
    );

    // A photo that changed after something was staged for it: the agent's next change is a conflict.
    agent.call("stage", stage(&photo, "keywords", "+++lake"));
    std::fs::write(
        &photo,
        std::fs::read(put_photo(&folder, "other.jpg", &["other"])).unwrap(),
    )
    .unwrap();
    let changed = agent.call("stage", stage(&photo, "keywords", "+++fjord"));
    assert_eq!(changed["not_staged"][0][1]["detail"]["code"], "source_changed");
    let review = agent.call("review", json!({}));
    assert_eq!(review["review"]["impact"]["conflict"], 1);
    assert_ne!(hashes(&[photo]), before, "by the test, not by the agent");
}

#[test]
fn an_agent_chooses_from_the_lists_and_long_answers_come_in_parts() {
    let place = Place::new();
    let folder = place.photos();
    let photos = [
        put_photo(&folder, "a.jpg", &["Oslo"]),
        put_photo(&folder, "b.jpg", &["mine"]),
    ];
    let before = hashes(&photos);
    let mut agent = place.server(&[&folder]);
    let empty = agent.call("lists_read", json!({}));
    assert_eq!(empty["library"]["nodes"], json!([]));

    // A person saves the list in the window: the server that runs uses it.
    let list = place.private().join("places.txt");
    std::fs::write(&list, "Norway\n Telemark\n Oslo\nSweden\n").unwrap();
    let mut person = place.window();
    let settings = Settings {
        keyword_files: vec![KeywordFileSetting {
            path: list.to_string_lossy().into_owned(),
            active: true,
        }],
        ..Settings::default()
    };
    let fields = person.fields().to_vec();
    person.save_configuration(fields, settings, "user").unwrap();
    let lists = agent.call("lists_read", json!({}));
    assert_eq!(lists["state"]["state"], "valid");
    assert_eq!(lists["library"]["nodes"].as_array().unwrap().len(), 4);
    let found = agent.call("lists_read", json!({ "find": "TELE" }));
    assert_eq!(found["found"][0]["names"], json!(["Norway", "Telemark"]));
    let telemark = found["found"][0]["node"].clone();
    let oslo = agent.call("lists_read", json!({ "find": "oslo" }))["found"][0]["node"].clone();
    // A list file of the settings is read wherever it is.
    let file = agent.call("settings_read", json!({ "list_file": list }));
    assert_eq!(file["lines"].as_array().unwrap().len(), 4);

    // Ticks: what is ticked already stays, and only the difference is staged.
    let choose = |tick: &Value, untick: &Value, fingerprint: &Value| json!({ "photos": photos, "field_id": "keywords", "tick": tick, "untick": untick, "fingerprint": fingerprint });
    let version = &found["fingerprint"];
    let chosen = agent.call("lists_choose", choose(&json!([telemark]), &json!([oslo]), version));
    let values: Vec<String> = chosen["staged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|op| op["expected"].to_string())
        .collect();
    assert!(
        values.iter().any(|value| value.contains(r#"["mine","Telemark"]"#)),
        "{values:?}"
    );
    assert!(values.iter().all(|value| !value.contains("Sweden")), "{values:?}");
    let seen = agent.call("photos_read", json!({ "photos": [photos[0]] }));
    assert!(
        field(&seen, "keywords")["staged_text"]
            .as_str()
            .unwrap()
            .contains("Telemark")
    );
    assert_eq!(
        agent.refused("lists_choose", choose(&json!([99]), &json!([]), version)),
        kind("invalid_input")
    );
    // The lists changed: nothing is chosen from the ones that the agent knows.
    std::fs::write(&list, "Sweden\nNorway\n").unwrap();
    assert_eq!(
        agent.refused("lists_choose", choose(&json!([telemark]), &json!([]), version)),
        kind("conflict")
    );
    assert_eq!(hashes(&photos), before, "no photo changed");

    // A long list comes in parts, and the answer says so.
    for number in 0..230 {
        put_photo(&folder, &format!("n{number:03}.jpg"), &[]);
    }
    let entries = |said: &[Value]| said[0]["entries"].as_array().unwrap().len();
    let part = agent.ask("folder_list", &json!({ "folder": folder })).unwrap();
    assert_eq!(entries(&part), 200);
    assert_eq!(
        part[1]["cut"][0],
        json!({ "list": "/entries", "offset": 0, "entries": 200, "of": 232 })
    );
    let rest = agent
        .ask("folder_list", &json!({ "folder": folder, "offset": 200 }))
        .unwrap();
    assert_eq!(entries(&rest), 32);
    let all = agent
        .ask("folder_list", &json!({ "folder": folder, "limit": 1000 }))
        .unwrap();
    assert_eq!((entries(&all), all.len()), (232, 1));
    let one = agent.ask("pending_list", &json!({ "limit": 1, "offset": 1 })).unwrap();
    assert_eq!(one[0].as_array().unwrap().len(), 1);
}

#[test]
fn every_operation_is_a_command_with_json() {
    let place = Place::new();
    let folder = place.photos();
    let photo = put_photo(&folder, "a.jpg", &["river"]);
    let before = hashes(std::slice::from_ref(&photo));
    let (photo, folder_text) = (photo.to_str().unwrap(), folder.to_str().unwrap());
    let export = place.private().join("export.xml");
    let xml = "<properties><entry key=\"11.Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1</entry></properties>";
    std::fs::write(&export, xml).unwrap();
    let export = export.to_str().unwrap();
    let ok = |args: &[&str]| {
        let (succeeded, said) = place.run(args);
        assert!(succeeded, "{args:?}: {said}");
        said
    };

    assert_eq!(
        ok(&["folder", "list", "--folder", folder_text])["entries"][0]["path"],
        photo
    );
    assert_eq!(ok(&["photos", "read", "--photos", photo])["count"], 1);
    assert!(ok(&["photo", "metadata", "--photo", photo]).is_array());
    let staged = ok(&[
        "stage",
        "--photos",
        photo,
        "--field-id",
        "keywords",
        "--text",
        "---river",
    ]);
    assert_eq!(staged["staged"][0]["staged_by"], json!({ "by": "command_line" }));
    let id = staged["staged"][0]["id"].as_str().unwrap();
    let edited = ok(&["pending", "edit", "--operation-id", id, "--text", "+++lake"]);
    let id = edited["staged"][0]["id"].as_str().unwrap();
    assert_eq!(ok(&["pending", "list"])[0]["id"], id);
    assert_eq!(ok(&["review"])["review"]["impact"]["will_change"], 1);
    assert_eq!(ok(&["pending", "delete", "--operation-ids", id])["discarded"], 1);
    // Write, and restore: the photo, and then the batch.
    let stage = [
        "stage",
        "--photos",
        photo,
        "--field-id",
        "keywords",
        "--text",
        "+++lake",
    ];
    for restore in ["last", "batch"] {
        ok(&stage);
        assert_eq!(ok(&["write"])["files"][0][1]["outcome"], "committed");
        let batch = ok(&["originals", "list"])["restorable"]["batch_id"].clone();
        let restored = match restore {
            "last" => ok(&["restore", "last", "--photo", photo]),
            _ => ok(&["restore", "batch", "--batch-id", batch.as_str().unwrap()]),
        };
        assert_eq!(restored["files"][0][1]["outcome"], "committed", "{restore}");
    }
    assert_eq!(ok(&["recovery", "clean", "--folder", folder_text])["removed"], 0);
    let resolve = [
        "recovery",
        "resolve",
        "--transaction-id",
        "none",
        "--resolution",
        "accept_current",
    ];
    let (succeeded, said) = place.run(&resolve);
    assert_eq!((succeeded, &said["kind"]), (false, &json!("invalid_input")));
    let backup = folder.join("a.jpg.fasttagger-api-0123456789abcdef0123456789abcdef");
    let (succeeded, said) = place.run(&["recovery", "put", "back", "--backup", backup.to_str().unwrap()]);
    assert_eq!((succeeded, &said["refusal"]), (false, &json!("not_the_recorded_file")));
    let lists = ok(&["lists", "read"]);
    let version = lists["library"]["fingerprint"].as_str().unwrap();
    let choose = [
        "lists",
        "choose",
        "--photos",
        photo,
        "--field-id",
        "keywords",
        "--fingerprint",
        version,
    ];
    assert_eq!(ok(&choose)["unchanged"], json!([photo]));
    ok(&["recovery", "list", "--folder", folder_text]);
    ok(&["originals", "list", "--folder", folder_text]);
    ok(&["settings", "read"]);
    ok(&["suggestions", "read", "--photo", photo]);
    let preview = ok(&["import", "preview", "--export", export]);
    assert_eq!(
        preview["choice"]["fields"],
        json!([["properties/11.Metadata.Words", "Words"]])
    );
    let choice = preview["choice"].to_string();
    assert!(ok(&["import", "review", "--export", export, "--choice", &choice])["lines"].is_array());
    assert_eq!(ok(&["import", "report"]), Value::Null);
    ok(&["search", "index", "status"]);
    ok(&["searches", "kept"]);
    let search = r#"{"terms":[{"entries":[{"field":"keywords","text":"river"}]}]}"#;
    // A refusal is JSON too, with its code and the exit status 1. A mistake in the options is 2.
    let (succeeded, said) = place.run(&["search", "--search", search]);
    assert_eq!(
        (succeeded, &said["kind"]),
        (false, &json!("invalid_input")),
        "there is no index"
    );
    let (succeeded, said) = place.run(&["stage", "--photos", photo, "--field-id", "title", "--text", "x"]);
    assert_eq!((succeeded, &said["refusal"]), (false, &json!("unverified_mapping")));
    for mistaken in [&["stage", "--photos", photo][..], &["pending", "list", "--write"]] {
        let output = place.command(mistaken).output().unwrap();
        assert_eq!(
            (output.status.code(), output.stdout.len()),
            (Some(2), 0),
            "{mistaken:?}"
        );
    }
    // A relative name is the photo in this folder, and what is staged for it names the whole path.
    let sub = folder.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let mut command = place.command(&[
        "stage",
        "--photos",
        "../a.jpg",
        "--field-id",
        "keywords",
        "--text",
        "+++lake",
    ]);
    assert!(command.current_dir(&sub).output().unwrap().status.success());
    let path = place.window().pending().unwrap()[0].path.clone();
    assert_eq!(
        std::fs::canonicalize(&path).unwrap(),
        std::fs::canonicalize(photo).unwrap()
    );
    assert!(Path::new(&path).is_absolute() && !path.contains(".."), "{path}");
    assert_eq!(hashes(&[PathBuf::from(photo)]), before, "no photo changed");
}

/// The outcome of each photo of a write's or a restore's report, by the photo's name.
fn outcomes(report: &Value) -> Vec<(String, String)> {
    let files = report["files"].as_array().expect("the photos of a report").iter();
    let named = files.map(|file| {
        let path = Path::new(file[0].as_str().unwrap());
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        (name, file[1]["outcome"].as_str().unwrap().to_string())
    });
    named.collect()
}

fn named(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, outcome)| (name.to_string(), outcome.to_string()))
        .collect()
}

/// What a photo's keywords are on disk, as an agent reads them.
fn keywords_of(agent: &mut Server, photo: &Path) -> Value {
    field(&agent.call("photos_read", json!({ "photos": [photo] })), "keywords")["text"].clone()
}

#[test]
fn an_agent_writes_what_is_pending_as_the_window_does_and_restores_it_byte_for_byte() {
    let place = Place::new();
    let (folder, private) = (place.photos(), place.private());
    let a = put_photo(&folder, "a.jpg", &["river"]);
    let b = put_photo(&folder, "b.jpg", &[]);
    let c = put_photo(&folder, "c.jpg", &["river"]);
    let secret = put_photo(&private, "secret.jpg", &[]);
    let all = [a.clone(), b.clone(), c.clone(), secret.clone()];
    // The same photos elsewhere, for the window's own write of the same changes.
    let twin = place.dir.path().join("twin");
    std::fs::create_dir(&twin).unwrap();
    for photo in [&a, &b] {
        std::fs::copy(photo, twin.join(photo.file_name().unwrap())).unwrap();
    }
    let originals = hashes(&all);
    let person = place.window();
    stage_in(&person, &a, "+++lake");
    stage_in(&person, &secret, "+++hidden");
    let mut agent = place.server(&[&folder]);
    let staged = agent.call(
        "stage",
        json!({ "photos": [b], "field_id": "keywords", "text": "glacier; fjörd" }),
    );
    assert_eq!(staged["staged"].as_array().unwrap().len(), 1);

    // The agent writes what is pending in its folder: the person's change and its own, each photo
    // verified and committed with its original retained. The photo that has nothing pending is not touched.
    let written = agent.call("write", json!({}));
    assert_eq!(
        outcomes(&written),
        named(&[("a.jpg", "committed"), ("b.jpg", "committed")]),
        "{written}"
    );
    assert_eq!(written["not_started"], json!([]));
    assert_eq!(keywords_of(&mut agent, &a), "river; lake;");
    assert_eq!(keywords_of(&mut agent, &b), "glacier; fjörd;");
    let now = hashes(&all);
    for (written, before) in now.iter().zip(&originals).take(2) {
        assert_ne!(written, before);
    }
    assert_eq!(now[2..], originals[2..], "the others are as they were");
    // What is pending elsewhere stays pending, the person's.
    assert_eq!(agent.call("pending_list", json!({})), json!([]));
    let left = person.pending().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(Path::new(&left[0].path), secret);
    let as_written = [std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()];

    // Restore one photo, then what is left of the batch: each byte for byte. Only the last write is restored.
    let kept = agent.call("originals_list", json!({}));
    assert_eq!(kept["restorable"]["batch_id"], written["batch_id"]);
    assert_eq!(kept["restorable"]["files"], 2);
    let restored = agent.call("restore_last", json!({ "photo": a }));
    assert_eq!(outcomes(&restored), named(&[("a.jpg", "committed")]));
    assert_eq!(hashes(&all)[0], originals[0]);
    assert_eq!(
        agent.refused("restore_batch", json!({ "batch_id": "another" })),
        kind("conflict")
    );
    assert_eq!(
        agent.refused("restore_last", json!({ "photo": secret })),
        refusal("outside_folders")
    );
    let restored = agent.call("restore_batch", json!({ "batch_id": written["batch_id"] }));
    assert_eq!(
        outcomes(&restored),
        named(&[("a.jpg", "no_op"), ("b.jpg", "committed")]),
        "{restored}"
    );
    assert_eq!(hashes(&all), originals);
    assert_eq!(keywords_of(&mut agent, &b), "");
    assert_eq!(agent.call("originals_list", json!({}))["restorable"], Value::Null);

    // The window's write of the same changes makes the same bytes: the agent's write went its way.
    stage_in(&person, &twin.join("a.jpg"), "+++lake");
    stage_in(&person, &twin.join("b.jpg"), "glacier; fjörd");
    let theirs = person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    assert_eq!(theirs.count(|o| matches!(o, FileOutcome::Committed { .. })), 3);
    for (bytes, name) in as_written.iter().zip(["a.jpg", "b.jpg"]) {
        assert!(std::fs::read(twin.join(name)).unwrap() == *bytes, "{name}");
    }
    // That last write is of photos elsewhere: the agent has nothing of it to restore.
    assert_eq!(agent.call("originals_list", json!({}))["restorable"], Value::Null);
    assert_eq!(
        agent.refused("restore_batch", json!({ "batch_id": theirs.batch_id })),
        kind("conflict")
    );
    assert_ne!(hashes(&all)[3], originals[3], "written by the person, and not restored");
    // A write of a photo here and of one elsewhere: the agent restores the one here alone.
    stage_in(&person, &c, "+++more");
    stage_in(&person, &secret, "+++more");
    let both = person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    let before = hashes(&all);
    let kept = agent.call("originals_list", json!({}));
    assert_eq!(
        (&kept["restorable"]["batch_id"], &kept["restorable"]["files"]),
        (&json!(both.batch_id), &json!(1))
    );
    let restored = agent.call("restore_batch", json!({ "batch_id": both.batch_id }));
    assert_eq!(outcomes(&restored), named(&[("c.jpg", "committed")]));
    let after = hashes(&all);
    assert_eq!((&after[2], &after[3]), (&originals[2], &before[3]));
}

#[test]
fn an_agent_takes_the_decisions_of_the_recovery_view() {
    let place = Place::new();
    let (folder, private) = (place.photos(), place.private());
    let lost = put_photo(&folder, "lost.jpg", &["river"]);
    let changed = put_photo(&folder, "changed.jpg", &[]);
    let theirs = put_photo(&private, "lost.jpg", &[]);
    let original = std::fs::read(&lost).unwrap();
    // Three writes are interrupted after their intent was recorded. Then a photo is lost in each folder,
    // and another program changes one.
    let mut person = place.window();
    for photo in [&lost, &changed, &theirs] {
        stage_in(&person, photo, "+++interrupted");
    }
    person.set_fault(Some(Box::new(|at| match at {
        Step::CommittingRecorded => Err(Error::internal("stopped by the test")),
        _ => Ok(()),
    })));
    person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    person.set_fault(None);
    std::fs::remove_file(&lost).unwrap();
    std::fs::remove_file(&theirs).unwrap();
    std::fs::rename(put_photo(&folder, "other.jpg", &["other"]), &changed).unwrap();
    let changed_now = std::fs::read(&changed).unwrap();
    person.recover().unwrap();
    assert_eq!(person.recovery_items().unwrap().len(), 3);
    // Next to the photos: a copy that an interrupted replace left (its name says whose), and a working
    // folder that nothing refers to.
    let id = "0123456789abcdef0123456789abcdef";
    let (gone, copy) = (
        folder.join("gone.jpg"),
        folder.join(format!("gone.jpg.fasttagger-api-{id}")),
    );
    std::fs::write(&copy, &original).unwrap();
    let not_here = private.join(format!("x.jpg.fasttagger-api-{id}"));
    std::fs::write(&not_here, &original).unwrap();
    let leftover = folder.join(".fasttagger").join("staging").join("leftover");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("half"), b"half").unwrap();

    let mut agent = place.server(&[&folder]);
    let waiting = agent.call("recovery_list", json!({}));
    let items = waiting["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2, "the one elsewhere is not shown: {waiting}");
    let item = |photo: &Path| items.iter().find(|item| item["path"] == json!(photo)).unwrap().clone();
    let (lost_item, changed_item) = (item(&lost), item(&changed));
    assert_eq!(
        (&lost_item["can_put_back"], &changed_item["can_put_back"]),
        (&json!(true), &json!(false))
    );
    let decide =
        |item: &Value, resolution: &str| json!({ "transaction_id": item["transaction_id"], "resolution": resolution });
    // Refused: what waits elsewhere, what waits for nothing, what is no decision, and what the view does not offer.
    let elsewhere = person
        .recovery_items()
        .unwrap()
        .into_iter()
        .find(|i| Path::new(&i.path) == theirs);
    let elsewhere = json!({ "transaction_id": elsewhere.unwrap().transaction_id });
    assert_eq!(
        agent.refused("recovery_resolve", decide(&elsewhere, "put_back")),
        refusal("outside_folders")
    );
    let nothing = json!({ "transaction_id": "nothing" });
    assert_eq!(
        agent.refused("recovery_resolve", decide(&nothing, "accept_current")),
        kind("invalid_input")
    );
    assert_eq!(
        agent.refused("recovery_resolve", decide(&lost_item, "replay")),
        kind("invalid_input")
    );
    assert_eq!(
        agent.refused("recovery_resolve", decide(&changed_item, "put_back")),
        kind("invalid_input")
    );
    assert!(std::fs::read(&changed).unwrap() == changed_now && !lost.exists());

    // The decisions, as the view's buttons take them: the copy is put back byte for byte, and the changed
    // photo is kept as it is.
    let put_back = agent.call("recovery_resolve", decide(&lost_item, "put_back"));
    assert!(
        put_back["detail"].as_str().unwrap().starts_with("resolved"),
        "{put_back}"
    );
    assert!(
        std::fs::read(&lost).unwrap() == original,
        "the photo is back, byte for byte"
    );
    agent.call("recovery_resolve", decide(&changed_item, "accept_current"));
    assert!(std::fs::read(&changed).unwrap() == changed_now, "as it is");
    assert_eq!(agent.call("recovery_list", json!({}))["items"], json!([]));
    assert_eq!(person.recovery_items().unwrap().len(), 1, "the person's decision waits");
    assert!(!theirs.exists());

    // A missing photo is put back from the copy that a replace left, and the copy stays. Never over a file.
    let found = agent.call("recovery_list", json!({ "folder": folder }));
    let backups = &found["inventory"]["api_backups"];
    assert_eq!(
        (&backups[0]["backup_path"], &backups[0]["destination_exists"]),
        (&json!(copy), &json!(false)),
        "{found}"
    );
    assert_eq!(agent.call("recovery_put_back", json!({ "backup": copy })), json!({}));
    assert!(std::fs::read(&gone).unwrap() == original && copy.exists());
    assert_eq!(
        agent.refused("recovery_put_back", json!({ "backup": copy })),
        kind("invalid_input")
    );
    assert_eq!(
        agent.refused("recovery_put_back", json!({ "backup": lost })),
        refusal("not_recorded")
    );
    assert_eq!(
        agent.refused("recovery_put_back", json!({ "backup": not_here })),
        refusal("outside_folders")
    );
    assert!(!private.join("x.jpg").exists());

    // The leftover working files go, and the retained originals stay.
    let listed = found["inventory"]["orphan_staging"].as_array().unwrap().clone();
    assert!(listed.contains(&json!(leftover)), "{found}");
    let retained = agent.call("originals_list", json!({ "folder": folder }));
    let cleaned = agent.call("recovery_clean", json!({ "folder": folder }));
    assert_eq!(cleaned["removed"], listed.len());
    assert!(!leftover.exists());
    let after = agent.call("recovery_list", json!({ "folder": folder }));
    assert_eq!(after["inventory"]["orphan_staging"], json!([]));
    assert_eq!(agent.call("originals_list", json!({ "folder": folder })), retained);
    assert_eq!(
        agent.refused("recovery_clean", json!({ "folder": private })),
        refusal("outside_folders")
    );
}

#[test]
fn removing_retained_originals_is_refused_to_an_agent_with_its_reason() {
    let place = Place::new();
    let folder = place.photos();
    let photo = put_photo(&folder, "a.jpg", &["river"]);
    let person = place.window();
    stage_in(&person, &photo, "+++lake");
    person.write(&AtomicBool::new(false), &mut |_, _| {}).unwrap();
    let mut agent = place.server(&[&folder]);
    let state = |agent: &mut Server| agent.call("originals_list", json!({ "folder": folder }));
    let before = state(&mut agent);
    let copies = &before["retained"]["batches"][0]["copies"];
    assert_eq!(copies.as_array().unwrap().len(), 1, "{before}");
    let backup = copies[0]["backup_id"].as_str().unwrap().to_string();
    let says_why = |error: &Value| {
        let message = error["message"].as_str().unwrap_or_default().to_lowercase();
        message.contains("cannot be undone") && message.contains("window")
    };

    for given in [json!({}), json!({ "backup_ids": [backup] })] {
        let Err(error) = agent.ask("originals_remove", &given) else {
            unreachable!("the removal is refused")
        };
        assert_eq!(
            (error["kind"].as_str(), error["refusal"].as_str()),
            (Some("refused"), Some("not_for_agents")),
            "{error}"
        );
        assert!(says_why(&error), "{error}");
    }
    let (succeeded, said) = place.run(&["originals", "remove", "--backup-ids", &backup]);
    assert!(
        !succeeded && said["refusal"] == "not_for_agents" && says_why(&said),
        "{said}"
    );
    assert_eq!(state(&mut agent), before, "nothing changed");
}

/// An agent saves fields and settings as the Settings page does (SPEC.md §16): an open window's engine
/// and a new start read them, with the agent as their origin. The page's checks hold, settings that another
/// saved after they were read are not saved over, and through the server a list or a search folder that the
/// settings do not have yet is one of its folders.
#[test]
fn an_agent_saves_settings_and_the_window_and_a_new_start_read_them() {
    let place = Place::new();
    let folder = place.photos();
    let list = folder.join("places.txt");
    std::fs::write(&list, "Norway\n Telemark\n").unwrap();
    let secret = place.private().join("secret.txt");
    std::fs::write(&secret, "hidden\n").unwrap();
    let mut person = place.window();
    let mut agent = place.server(&[&folder]);
    let read = agent.call("settings_read", json!({}));
    let mut configured = read.clone();
    let settings = &mut configured["settings"];
    settings["use_abbreviations"] = json!(true);
    settings["abbreviations"] = json!([["gy", "Geyser"]]);
    settings["keyword_files"] = json!([{ "path": list, "active": true }]);
    settings["repositories"] = json!([folder]);
    let with = |key: &str, value: Value| {
        let mut changed = configured.clone();
        changed["settings"][key] = value;
        json!({ "configured": changed })
    };

    // What the page refuses, and what is not in the server's folders, is not saved.
    let mut twice = configured.clone();
    twice["fields"][1]["label"] = twice["fields"][0]["label"].clone();
    let twice = json!({ "configured": twice });
    assert_eq!(agent.refused("settings_save", twice), kind("invalid_input"));
    let outside = refusal("outside_folders");
    let secret_list = json!([{ "path": secret, "active": true }]);
    assert_eq!(
        agent.refused("settings_save", with("keyword_files", secret_list.clone())),
        outside
    );
    let private = json!([place.private()]);
    assert_eq!(agent.refused("settings_save", with("repositories", private)), outside);
    // Without the copies of the originals, each later write removes one: a person turns that off.
    assert_eq!(read["settings"]["keep_originals"], json!(true));
    assert_eq!(
        agent.refused("settings_save", with("keep_originals", json!(false))),
        refusal("not_for_agents")
    );
    assert_eq!(agent.call("settings_read", json!({})), read, "nothing was saved");

    // Saved, and in use at once: the agent's lists have the list's keywords.
    let saved = agent.call("settings_save", json!({ "configured": configured }));
    assert_eq!(saved["settings"], configured["settings"]);
    assert_eq!(saved["fields"], configured["fields"]);
    assert_ne!(saved["revision"], read["revision"]);
    let found = agent.call("lists_read", json!({ "find": "telemark" }));
    assert_eq!(found["found"][0]["names"], json!(["Norway", "Telemark"]));
    // The window that is open reads them, and so does a new start; the agent is their origin.
    let as_json = |engine: &Engine| json!({ "fields": engine.fields(), "settings": engine.settings() });
    let in_use = json!({ "fields": saved["fields"], "settings": saved["settings"] });
    assert!(person.refresh_configuration().unwrap());
    assert_eq!(as_json(&person), in_use);
    let new_start = place.window();
    assert_eq!(as_json(&new_start), in_use);
    let origin = new_start.store().setting("settings").unwrap().unwrap().1;
    assert_eq!(origin, "agent:test-agent");

    // What was read before that save is not saved over it.
    let stale = json!({ "configured": read });
    assert_eq!(agent.refused("settings_save", stale), kind("conflict"));
    assert_eq!(as_json(&place.window()), in_use);
    // A command reaches what its user reaches; and what the settings have, the server keeps.
    let mut theirs = saved.clone();
    let lists = theirs["settings"]["keyword_files"].as_array_mut().unwrap();
    lists.push(json!({ "path": secret, "active": false }));
    let (succeeded, said) = place.run(&["settings", "save", "--configured", &theirs.to_string()]);
    assert!(succeeded, "{said}");
    assert_eq!(
        place.window().store().setting("settings").unwrap().unwrap().1,
        "command_line"
    );
    let mut kept = agent.call("settings_read", json!({}));
    assert_eq!(kept["settings"]["keyword_files"][1]["path"], json!(secret));
    kept["settings"]["use_suggestions"] = json!(false);
    let kept = agent.call("settings_save", json!({ "configured": kept }));
    assert_eq!(kept["settings"]["keyword_files"], theirs["settings"]["keyword_files"]);
}

/// An agent imports a settings export of FastPhotoTagger from its folders, as the window's Import Settings
/// does: preview, review, apply, report. (That the result equals the window's import is
/// `tests/window/import.rs`.)
#[test]
fn an_agent_imports_a_settings_export_of_its_folders() {
    let place = Place::new();
    let folder = place.photos();
    let xml = "<properties><entry key=\"11.Metadata.Words\">IPTC:Keywords XMP-dc:Subject|large|1</entry></properties>";
    let (export, theirs) = (folder.join("export.xml"), place.private().join("export.xml"));
    for file in [&export, &theirs] {
        std::fs::write(file, xml).unwrap();
    }
    let mut agent = place.server(&[&folder]);
    let before = agent.call("settings_read", json!({}));
    for tool in ["import_preview", "import_review", "import_apply"] {
        let refused = agent.refused(tool, json!({ "export": theirs }));
        assert_eq!(refused, refusal("outside_folders"), "{tool}");
    }
    let preview = agent.call("import_preview", json!({ "export": export }));
    let chosen = json!({ "export": export, "choice": preview["choice"] });
    assert!(agent.call("import_review", chosen.clone())["lines"].is_array());
    assert_eq!(
        agent.call("settings_read", json!({})),
        before,
        "nothing is imported yet"
    );
    let report = agent.call("import_apply", chosen);
    assert_eq!(report["fields"][0]["label"], "Words", "{report}");
    let kept = agent.call("import_report", json!({}));
    assert_eq!(kept[0], report);
    let labels = |configured: &Value| -> Vec<Value> {
        let fields = configured["fields"].as_array().unwrap().iter();
        fields.map(|field| field["label"].clone()).collect()
    };
    assert_eq!(labels(&agent.call("settings_read", json!({}))), [json!("Words")]);
    let in_window = json!({ "fields": place.window().fields() });
    assert_eq!(labels(&in_window), [json!("Words")]);
}

/// An agent brings the search index up to date as Update Index does, and a search finds what was written
/// since only after that.
#[test]
fn an_agent_updates_the_search_index_and_a_search_finds_the_new_keyword() {
    let place = Place::new();
    let folder = place.photos();
    let photos = [
        put_photo(&folder, "a.jpg", &["river"]),
        put_photo(&folder, "b.jpg", &[]),
    ];
    let mut agent = place.server(&[&folder]);
    // Without search folders there is nothing to update, as in the window.
    assert_eq!(agent.refused("search_index_update", json!({})), kind("invalid_input"));
    let mut configured = agent.call("settings_read", json!({}));
    configured["settings"]["repositories"] = json!([folder]);
    agent.call("settings_save", json!({ "configured": configured }));
    let updated = agent.call("search_index_update", json!({}));
    let counts = |report: &Value| {
        (
            report["photos"].clone(),
            report["read"].clone(),
            report["cancelled"].clone(),
        )
    };
    assert_eq!(counts(&updated), (json!(2), json!(2), json!(false)), "{updated}");
    assert_eq!(agent.call("search_index_status", json!({}))["photos"], 2);
    let glacier = json!({ "search": { "terms": [{ "entries": [{ "field": "keywords", "text": "glacier" }] }] } });
    assert_eq!(agent.call("search", glacier.clone())["photos"], json!([]));
    let staged = json!({ "photos": [photos[1]], "field_id": "keywords", "text": "+++glacier" });
    agent.call("stage", staged);
    assert_eq!(agent.call("write", json!({}))["files"][0][1]["outcome"], "committed");
    // The index has what the photos held when it was made.
    assert_eq!(agent.call("search", glacier.clone())["photos"], json!([]));
    let updated = agent.call("search_index_update", json!({}));
    assert_eq!(counts(&updated), (json!(2), json!(1), json!(false)), "{updated}");
    assert_eq!(agent.call("search", glacier)["photos"], json!([photos[1]]));
    // A person's engine finds it too, and the command updates as well.
    let search: search::Search = serde_json::from_value(json!({
        "terms": [{ "entries": [{ "field": "keywords", "text": "glacier" }] }]
    }))
    .unwrap();
    assert_eq!(
        place.window().find(&search).unwrap().photos,
        [photos[1].to_string_lossy()]
    );
    let (succeeded, said) = place.run(&["search", "index", "update"]);
    assert_eq!((succeeded, &said["read"]), (true, &json!(0)), "{said}");
}

/// Portable use (SPEC.md §15): with the settings file next to the program, an agent's save goes into
/// it too, as the window's does, so that the window's next start does not take the old settings back
/// from the file.
#[test]
fn an_agents_save_goes_into_the_settings_file_next_to_the_program() {
    let place = Place::new();
    let beside = program().parent().map(tempfile::tempdir_in).unwrap().unwrap();
    let linked = beside.path().join(program().file_name().unwrap());
    std::fs::hard_link(program(), &linked)
        .or_else(|_| std::fs::copy(program(), &linked).map(drop))
        .unwrap();
    let file = beside.path().join(portable::FILE);
    let person = place.window();
    portable::write(&file, person.fields(), person.settings()).unwrap();
    drop(person);
    let run = |args: &[&str]| -> Value {
        let mut command = Command::new(&linked);
        let output = command
            .args(args)
            .arg("--data-dir")
            .arg(place.state())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{args:?}: {text}");
        serde_json::from_str(&text).expect("JSON")
    };
    let mut configured = run(&["settings", "read"]);
    configured["settings"]["abbreviations"] = json!([["gy", "Geyser"]]);
    run(&["settings", "save", "--configured", &configured.to_string()]);
    let engine = place.window();
    let (_, in_file) = portable::read(&engine, &file).unwrap();
    assert_eq!(in_file.abbreviations, [("gy".to_string(), "Geyser".to_string())]);
    assert_eq!(&in_file, engine.settings());
}

/// The server opens no socket at all.
#[cfg(target_os = "linux")]
#[test]
fn the_server_is_reached_by_its_standard_input_alone() {
    let place = Place::new();
    let folder = place.photos();
    put_photo(&folder, "a.jpg", &[]);
    let mut agent = place.server(&[&folder]);
    agent.call("folder_list", json!({ "folder": folder }));
    let mut open = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/{}/fd", agent.child.id())).unwrap() {
        if let Ok(target) = std::fs::read_link(entry.unwrap().path()) {
            open.push(target.to_string_lossy().into_owned());
        }
    }
    // The question finds what is open.
    assert!(open.iter().any(|target| target.starts_with("pipe:")), "{open:?}");
    assert!(open.iter().all(|target| !target.starts_with("socket:")), "{open:?}");
}

/// A reading of many photos tells how far it has come, to an agent that asked for that with a token, and
/// ends when the agent cancels it (MCP progress and cancellation).
#[test]
fn a_long_reading_tells_its_progress_and_can_be_cancelled() {
    const PHOTOS: usize = 1000;
    let place = Place::new();
    let folder = place.photos();
    let photos: Vec<PathBuf> = (0..PHOTOS)
        .map(|n| put_photo(&folder, &format!("p{n:04}.jpg"), &["glacier"]))
        .collect();
    let before = hashes(&photos[..10]);
    let mut agent = place.server(&[&folder]);
    let arguments = json!({ "photos": photos });

    // Without a token the answer comes alone, whatever the reading takes.
    let alone = agent.call("photos_read", arguments.clone());
    assert_eq!(alone["count"], PHOTOS);

    // With one, notices that go further each time and never reach the end, then the answer.
    let id = agent.begin("photos_read", &arguments, "reading-1");
    let lines = agent.until_answered(id);
    let (answer, notices) = lines.split_last().unwrap();
    assert!(answer["result"]["isError"].is_null(), "{answer}");
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap()["count"], PHOTOS);
    assert!((2..=20).contains(&notices.len()), "{} notices", notices.len());
    let mut last = 0;
    for notice in notices {
        assert_eq!(notice["method"], "notifications/progress");
        assert!(notice.get("id").is_none(), "{notice}");
        let params = &notice["params"];
        assert_eq!(params["progressToken"], "reading-1");
        assert_eq!(params["total"], PHOTOS);
        let done = params["progress"].as_u64().unwrap();
        assert!(done > last && done < PHOTOS as u64, "{done} after {last}");
        assert_eq!(params["message"], format!("{done} of {PHOTOS}"));
        last = done;
    }

    // Cancelled once the first notice has come: there is no answer, and the server goes on. On a host so
    // busy that the reading ends before the cancellation is sent, the answer comes (it is no wrong
    // answer to a cancellation that was not yet there) and the attempt is made again; a server that does
    // not give up a cancelled reading answers every time.
    let mut cancelled = false;
    for attempt in 0..5 {
        let id = agent.begin("photos_read", &arguments, &format!("reading-{attempt}"));
        let first = agent.receive();
        if first["id"] == id {
            continue;
        }
        assert_eq!(first["method"], "notifications/progress", "{first}");
        assert_eq!(first["params"]["progressToken"], format!("reading-{attempt}"));
        agent.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } }));
        agent.last += 1;
        let ping = agent.last;
        agent.send(&json!({ "jsonrpc": "2.0", "id": ping, "method": "ping" }));
        let rest = agent.until_answered(ping);
        let (pong, notices) = rest.split_last().unwrap();
        assert_eq!(pong["result"], json!({}));
        if notices.iter().any(|line| line["id"] == id) {
            continue;
        }
        for line in notices {
            assert_eq!(line["method"], "notifications/progress", "{line}");
        }
        cancelled = true;
        break;
    }
    assert!(cancelled, "a reading that is cancelled is answered all the same");
    // And it reads again, whole.
    let again = agent.call("photos_read", json!({ "photos": &photos[..3] }));
    assert_eq!(again["count"], 3);
    assert_eq!(hashes(&photos[..10]), before);
}
