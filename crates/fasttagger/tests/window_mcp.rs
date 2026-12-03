//! The worked example of SPEC.md §12.4: the application runs without a display as a process
//! of its own, and everything that is done to it goes through the window's MCP server, as an
//! agent does it. Run it with `cargo test -p fasttagger --features ui-test --test window_mcp`.
//!
//! What needs a screen that the egui window does not have yet is marked NOT_RUN and kept as it was: its
//! labels are those of the Slint window, and the work that builds the screen brings them to its own.
//!
//! `FASTTAGGER_UI_TEST_BIN` names the application where it is not at the place it was built
//! (tools/wintest.sh). `FASTTAGGER_SCREENSHOT_DIR` keeps the screenshots; git ignores them.

use fasttagger_core::engine::{Engine, Settings};
use fasttagger_core::fsops::sha256_file;
use fasttagger_core::synth;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const STEP: Duration = Duration::from_millis(50);
const PORT: &str = "FASTTAGGER_WINDOW_MCP_PORT";
const HOST: &str = "FASTTAGGER_WINDOW_MCP_HOST";
const SLOW_ANSWERS: &str = "FASTTAGGER_UI_TEST_SLOW_ANSWERS_MS";

fn program() -> PathBuf {
    std::env::var_os("FASTTAGGER_UI_TEST_BIN").map_or_else(|| env!("CARGO_BIN_EXE_fasttagger").into(), PathBuf::from)
}

/// Saves "Keep a copy of each original after a write" as on in this data folder, where it is off
/// (SPEC.md §8.8): these tests restore what they write.
fn keep_copies(data_dir: &Path) {
    let mut engine = Engine::open(data_dir).expect("the data folder opens");
    if !engine.settings().keep_originals {
        let settings = Settings {
            keep_originals: true,
            ..engine.settings().clone()
        };
        let fields = engine.fields().to_vec();
        engine.save_configuration(fields, settings, "user").unwrap();
    }
}

/// Waits until `get` gives something, or fails.
fn wait_for<T>(what: &str, mut get: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = get() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited too long for: {what}");
        std::thread::sleep(STEP);
    }
}

/// The running application; it ends with the test.
struct Window {
    child: Child,
    port: u16,
}

impl Drop for Window {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // What the window showed when the test gave up.
            let tree = request(self.port, "tools/call", json!({ "name": "tree" }));
            eprintln!("{}", tree.map(|tree| tree.to_string()).unwrap_or_default());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http(port: u16, body: &str) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let length = body.len();
    write!(
        stream,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}"
    )
    .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    answer.split_once("\r\n\r\n").map(|(_, body)| body.to_string())
}

fn request(port: u16, method: &str, params: Value) -> Option<Value> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    serde_json::from_str(&http(port, &body.to_string())?).ok()
}

impl Window {
    fn open(root: &Path, data_dir: &Path, folder: &Path) -> Window {
        Window::start(root, data_dir, folder, true)
    }

    /// Without a display, or the real window on the screen.
    fn start(root: &Path, data_dir: &Path, folder: &Path, headless: bool) -> Window {
        Window::start_with(root, data_dir, folder, headless, None)
    }

    /// As [`Window::open`], with each answer of its worker so many milliseconds late, as from a slow
    /// store (`FASTTAGGER_UI_TEST_SLOW_ANSWERS_MS`).
    fn open_slow(root: &Path, data_dir: &Path, folder: &Path, late_ms: u32) -> Window {
        Window::start_with(root, data_dir, folder, true, Some(late_ms))
    }

    fn start_with(root: &Path, data_dir: &Path, folder: &Path, headless: bool, late_ms: Option<u32>) -> Window {
        // A data folder outside the root must be new: there the test ticks the setting in the window.
        if data_dir.starts_with(root) {
            keep_copies(data_dir);
        }
        for _ in 0..5 {
            let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let mut command = Command::new(program());
            if headless {
                command.arg("--headless");
            }
            match late_ms {
                Some(late) => command.env(SLOW_ANSWERS, late.to_string()),
                None => command.env_remove(SLOW_ANSWERS),
            };
            let child = command
                .arg("--photo-root")
                .arg(root)
                .arg("--data-dir")
                .arg(data_dir)
                .arg(folder)
                .env(PORT, port.to_string())
                .env_remove(HOST)
                .spawn()
                .expect("the application starts");
            let mut started = Window { child, port };
            let serves = wait_for("the MCP server", || match started.child.try_wait().unwrap() {
                Some(_) => Some(false),
                None => request(port, "initialize", json!({})).map(|_| true),
            });
            if serves {
                return started;
            }
            // A connection of another test took the port in between: the application said so and ended.
            // (A real window that cannot be opened ends too.)
        }
        unreachable!("the application ended each time");
    }

    /// What the tool answers, or what it refuses.
    fn ask(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let answer = request(self.port, "tools/call", json!({ "name": tool, "arguments": arguments }));
        let result = answer.expect("an answer")["result"].take();
        let text = || result["content"][0]["text"].as_str().expect("a text").to_string();
        if result["isError"] == json!(true) {
            return Err(text());
        }
        Ok(serde_json::from_str(&text()).expect("JSON in the text"))
    }

    fn call(&self, tool: &str, arguments: Value) -> Value {
        let answer = self.ask(tool, arguments.clone());
        assert!(answer.is_ok(), "{tool} {arguments}: {answer:?}");
        answer.unwrap()
    }

    /// The elements with this label and role, as they are now.
    fn find(&self, label: &str, role: &str) -> Vec<Value> {
        let mut found = self.call("find", json!({ "label": label, "role": role }));
        found["elements"].as_array_mut().map(std::mem::take).unwrap_or_default()
    }

    fn one(&self, label: &str, role: &str) -> Option<Value> {
        let found = self.find(label, role);
        assert!(found.len() <= 1, "more than one {role} is labelled {label:?}");
        found.into_iter().next()
    }

    fn there(&self, label: &str, role: &str) -> Value {
        wait_for(&format!("{role} {label:?}"), || self.one(label, role))
    }

    /// Waits for the one enabled element with this label and role.
    fn enabled(&self, label: &str, role: &str) -> Value {
        wait_for(&format!("{role} {label:?}"), || {
            self.one(label, role).filter(|found| found["enabled"] == json!(true))
        })
    }

    /// By its name, as it is when the click is made: in a list that changes meanwhile, the id of a row
    /// is that of its place.
    fn click(&self, element: &Value) {
        self.call("click", json!({ "label": element["label"], "role": element["role"] }));
    }

    fn click_at(&self, label: &str, role: &str) {
        self.click(&self.enabled(label, role));
    }

    fn type_text(&self, text: &str) {
        self.call("type_text", json!({ "text": text }));
    }

    /// Presses a key with the modifiers that are held.
    fn press(&self, key: &str, modifiers: &[&str]) {
        self.call("press_key", json!({ "key": key, "modifiers": modifiers }));
    }

    /// The window as a PNG, with how many different colours it has.
    fn screenshot(&self, name: &str) -> (Vec<u8>, usize) {
        let answer = request(self.port, "tools/call", json!({ "name": "screenshot" })).expect("an answer");
        let image = &answer["result"]["content"][0];
        assert_eq!(
            image["mimeType"], "image/png",
            "{}",
            answer["result"]["content"][0]["text"]
        );
        let png = base64(image["data"].as_str().unwrap());
        if let Some(dir) = std::env::var_os("FASTTAGGER_SCREENSHOT_DIR") {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(Path::new(&dir).join(format!("window-mcp-{name}.png")), &png).unwrap();
        }
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (1380, 900));
        let size = info.line_size / info.width as usize;
        let colours: std::collections::HashSet<&[u8]> = pixels.chunks_exact(size).collect();
        let count = colours.len();
        (pixels, count)
    }
}

/// FastTagger's server for agents (SPEC.md §16), as an agent's program runs it beside the
/// window: a process of its own on the same state, asked over its standard input and output.
struct AgentServer {
    child: Child,
    input: ChildStdin,
    lines: Receiver<String>,
    last: u64,
}

impl Drop for AgentServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AgentServer {
    fn start(data_dir: &Path, folder: &Path) -> AgentServer {
        let mut child = Command::new(program())
            .arg("mcp")
            .arg("--folder")
            .arg(folder)
            .arg("--data-dir")
            .arg(data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the server starts");
        let (sender, lines) = channel();
        let output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        let input = child.stdin.take().unwrap();
        let mut server = AgentServer {
            child,
            input,
            lines,
            last: 0,
        };
        let client = json!({ "name": "test-agent", "version": "1" });
        let hello = server.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client }),
        );
        assert_eq!(hello["result"]["serverInfo"]["name"], "fasttagger");
        server
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.last += 1;
        let message = json!({ "jsonrpc": "2.0", "id": self.last, "method": method, "params": params });
        writeln!(self.input, "{message}").unwrap();
        let line = self.lines.recv_timeout(WAIT).expect("the server answers");
        let answer: Value = serde_json::from_str(&line).expect("every line is JSON");
        assert_eq!(answer["id"], self.last);
        answer
    }

    /// The answer of a tool that does what it is asked.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        let result = &answer["result"];
        assert_ne!(result["isError"], json!(true), "{tool}: {answer}");
        serde_json::from_str(result["content"][0]["text"].as_str().expect("a text")).expect("JSON in the text")
    }
}

/// Standard base64 with padding, for the one place that needs it.
fn base64(text: &str) -> Vec<u8> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => unreachable!("not base64"),
    };
    let mut bytes = Vec::new();
    for group in text.trim_end_matches('=').as_bytes().chunks(4) {
        let bits = group
            .iter()
            .fold(0_u32, |bits, byte| bits << 6 | u32::from(value(*byte)))
            << (6 * (4 - group.len()));
        bytes.extend_from_slice(&bits.to_be_bytes()[1..group.len()]);
    }
    bytes
}

const ENTRY: &str = "Keywords that are in no list";

/// The ExifTool oracle of the core's tests, a black box that reads what the window wrote (SPEC.md §10.11).
#[path = "../../fasttagger-core/tests/oracle/mod.rs"]
#[allow(dead_code, unused_imports)]
mod oracle;

/// The user's real trash, which no window test puts a photo into.
#[path = "../../fasttagger-core/tests/common/real_trash.rs"]
mod real_trash;

#[test]
fn an_agent_stages_writes_sees_and_restores_a_keyword() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 3, 0).unwrap();
    let photo = &photos[0];
    // On Windows a photo that is being replaced is missing for a moment: it has no hash then.
    let hashes = || -> Vec<Option<String>> { photos.iter().map(|p| Some(sha256_file(p).ok()?.0)).collect() };
    let original = hashes();
    let contents = vec![std::fs::read(photo).unwrap()];
    let in_real_trash = real_trash::holding(&folder, &contents);
    let window = Window::open(place.path(), &place.path().join("state"), &folder);

    // Select the photo and wait until its fields can be edited.
    let name = photo.file_name().unwrap().to_str().unwrap();
    window.click(&window.there(name, "ListBoxOption"));
    window.enabled(ENTRY, "TextInput");
    let (before, colours) = window.screenshot("selected");
    assert!(colours > 20, "the window shows something: {colours} colours");

    // Stage: "Change" can be used once the entry differs. No photo changes.
    window.click_at(ENTRY, "TextInput");
    window.type_text("glacier; Gletscher; fjörd");
    window.click_at("Change", "Button");
    // Hierarchical keywords are staged with the flat ones that belong to them.
    window.there("2 pending changes", "Button");
    assert_eq!(hashes(), original, "staging leaves every photo as it is");
    let (staged, _) = window.screenshot("staged");
    assert!(before != staged, "the window looks different after staging");

    // Write: only this photo changes, and the window says so.
    window.click_at("Write Changed Metadata", "Button");
    wait_for("the written photo", || {
        hashes()[0]
            .as_ref()
            .filter(|now| original[0].as_ref() != Some(*now))
            .map(drop)
    });
    let written = format!("{name}, written");
    window.there("No pending changes", "Button");
    window.there(&written, "ListBoxOption");
    assert_eq!(hashes()[1..], original[1..], "the other photos stay as they are");
    let bytes = std::fs::read(photo).unwrap();
    for keyword in ["glacier", "Gletscher", "fjörd"] {
        assert!(
            bytes.windows(keyword.len()).any(|part| part == keyword.as_bytes()),
            "the keyword {keyword} is in the photo"
        );
    }
    // The panel shows what is on disk now.
    let panel_shows = |text: &str| {
        wait_for(&format!("{text:?} in the panel"), || {
            let shown = window.one(ENTRY, "TextInput")?;
            (shown["enabled"] == json!(true) && shown["value"] == json!(text)).then_some(())
        });
    };
    panel_shows("glacier; Gletscher; fjörd;");
    let (after, _) = window.screenshot("written");
    assert!(staged != after, "the window looks different after the write");

    // Restore: the photo is what it was, byte for byte.
    window.click_at("Menu", "Button");
    window.click_at("Restore last write", "Button");
    wait_for("the restored photo", || (hashes() == original).then_some(()));
    panel_shows("");
    window.screenshot("restored");

    // Rename with F2: the name without its extension is selected, so typing replaces it. The photo has
    // its new name on disk and in the window, with the same bytes.
    window.click(&window.there(name, "ListBoxOption"));
    window.press("F2", &[]);
    window.enabled("New name", "TextInput");
    window.type_text("lake");
    window.press("Enter", &[]);
    let renamed = photo.with_file_name("lake.jpg");
    wait_for("the renamed photo", || {
        (Some(sha256_file(&renamed).ok()?.0) == original[0]).then_some(())
    });
    assert!(!photo.exists());
    let cell = window.there("lake.jpg", "ListBoxOption");
    window.screenshot("renamed");

    // Delete asks first, and puts the photo into the trash of this test build, in its photo root.
    window.click(&cell);
    window.press("Delete", &[]);
    let confirm = window.enabled("Move to the trash", "Button");
    assert!(renamed.exists(), "nothing happens before the question is answered");
    window.screenshot("delete");
    window.click(&confirm);
    wait_for("the photo in the trash", || {
        place.path().join("Trash/files/lake.jpg").exists().then_some(())
    });
    wait_for("the photo gone", || (!renamed.exists()).then_some(()));
    real_trash::assert_untouched(&folder, &contents, in_real_trash);
}

/// An agent's program writes and restores through FastTagger's server for agents while the window is open
/// on the same photos (SPEC.md §16). The window shows it as it shows another FastTagger's work, and
/// nobody does anything in it.
#[test]
fn what_an_agent_writes_and_restores_is_shown_in_the_open_window_without_a_user_action() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 3, 0).unwrap();
    let photo = &photos[0];
    // On Windows a photo that is being replaced is missing for a moment: it has no hash then.
    let hashes = || -> Vec<Option<String>> { photos.iter().map(|p| Some(sha256_file(p).ok()?.0)).collect() };
    let original = hashes();
    let state = place.path().join("state");
    let window = Window::open(place.path(), &state, &folder);
    let name = photo.file_name().unwrap().to_str().unwrap();
    window.click(&window.there(name, "ListBoxOption"));
    // The box of the field that the agent stages (Keywords; the keyword box above is for Hierarchical
    // Keywords).
    let panel_shows = |text: &str| {
        wait_for(&format!("{text:?} in the panel"), || {
            let shown = window.one("Keywords", "MultilineTextInput")?;
            (shown["enabled"] == json!(true) && shown["value"] == json!(text)).then_some(())
        });
    };
    panel_shows("");

    // The agent stages, and the window counts it; then the agent writes.
    let mut agent = AgentServer::start(&state, &folder);
    let staged = agent.call(
        "stage",
        json!({ "photos": [photo], "field_id": "keywords", "text": "+++glacier; fjörd" }),
    );
    assert_eq!(staged["staged"].as_array().unwrap().len(), 1, "{staged}");
    window.there("1 pending change", "Button");
    assert_eq!(hashes(), original, "staging changes no photo");
    let written = agent.call("write", json!({}));
    assert_eq!(written["files"][0][1]["outcome"], "committed", "{written}");
    assert!(hashes()[0].is_some() && hashes()[0] != original[0]);
    assert_eq!(hashes()[1..], original[1..], "the other photos stay as they are");
    // The window has nothing pending, shows what the photo holds now, and offers to restore it.
    window.there("No pending changes", "Button");
    panel_shows("glacier; fjörd;");
    window.screenshot("written-by-an-agent");
    window.click_at("Menu", "Button");
    window.enabled("Restore last write", "Button");
    window.press("Escape", &[]);

    // The agent restores the photo: byte for byte, and the window shows it so.
    let restored = agent.call("restore_last", json!({ "photo": photo }));
    assert_eq!(restored["files"][0][1]["outcome"], "committed", "{restored}");
    assert_eq!(hashes(), original);
    panel_shows("");
    window.screenshot("restored-by-an-agent");
}

/// The settings that an agent saves and its update of the search index are shown in the open window
/// without a user action, as its writes are (SPEC.md §16): the Search page
/// counts the search folder that the agent added, and then the photos that its update put in the index.
#[test]
fn an_agents_settings_and_index_update_are_shown_in_the_open_window_without_a_user_action() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    synth::write_folder(&folder, 3, 0).unwrap();
    let state = place.path().join("state");
    let window = Window::open(place.path(), &state, &folder);
    window.there("IMG_00001.jpg", "ListBoxOption");
    window.click_at("Search Metadata", "Button");
    window.there(
        "No search folders. Add them in Settings, under \"Search folders\".",
        "Label",
    );

    let mut agent = AgentServer::start(&state, &folder);
    let mut configured = agent.call("settings_read", json!({}));
    configured["settings"]["repositories"] = json!([folder]);
    let saved = agent.call("settings_save", json!({ "configured": configured }));
    assert_eq!(saved["settings"]["repositories"], json!([folder]));
    window.there(
        "Index: 0 photos in 1 folder, never updated. Press Update Index.",
        "Label",
    );
    let updated = agent.call("search_index_update", json!({}));
    assert_eq!(updated["photos"], 3, "{updated}");
    window.there("Index: 3 photos in 1 folder.", "Label");
    window.screenshot("index-updated-by-an-agent");
}

/// Set to 1, the test of the keys below opens the real window on the screen instead of one without a
/// display (a display, or the desktop session of a Mac).
const REAL_WINDOW: &str = "FASTTAGGER_UI_TEST_REAL_WINDOW";

/// The keys of the photos reach the window as a user's keys do, also when the system gives the keyboard
/// to another window: the agent's terminal has it while the real window is on the screen. On macOS,
/// Delete and Cmd-Backspace must open their question there too. Without a display unless
/// `FASTTAGGER_UI_TEST_REAL_WINDOW=1`.
#[test]
fn the_keys_of_the_photos_reach_a_window_that_the_system_does_not_give_the_keyboard() {
    let real = std::env::var_os(REAL_WINDOW).is_some_and(|value| value == "1");
    eprintln!("WINDOW: {}", if real { "the real window" } else { "without a display" });
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 2, 0).unwrap();
    let hashes = || -> Vec<String> { photos.iter().map(|p| sha256_file(p).unwrap().0).collect() };
    let original = hashes();
    let window = Window::start(place.path(), &place.path().join("state"), &folder, !real);
    let names: Vec<&str> = photos
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    window.click(&window.there(names[0], "ListBoxOption"));
    window.enabled(ENTRY, "TextInput");

    // Delete, and on a Mac Cmd-Backspace too, ask about the photo; Esc keeps it.
    let trash = ("Move to the trash", "Button");
    let mut presses: Vec<(&str, &[&str], (&str, &str))> = vec![("Delete", &[], trash)];
    if cfg!(target_os = "macos") {
        presses.push(("Backspace", &["command"], trash));
    }
    // F2 asks for the new name.
    presses.push(("F2", &[], ("New name", "TextInput")));
    for (key, modifiers, (label, role)) in presses {
        window.press(key, modifiers);
        wait_for(&format!("{key} {modifiers:?}: {role} {label:?}"), || {
            window.one(label, role).filter(|found| found["enabled"] == json!(true))
        });
        window.press("Escape", &[]);
        wait_for(&format!("{label:?} closed"), || {
            window.one(label, role).is_none().then_some(())
        });
    }
    // The arrow keys go to another photo.
    window.press("ArrowRight", &[]);
    wait_for("the second photo selected", || {
        let found = window.one(names[1], "ListBoxOption")?;
        (found["selected"] == json!(true)).then_some(())
    });
    assert_eq!(hashes(), original, "no photo was changed");
}

/// Each way of using the window that the server has, on the real window.
#[test]
fn an_agent_uses_the_pointer_the_wheel_and_the_keyboard_as_a_user_does() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    synth::write_folder(&folder, 40, 0).unwrap();
    let window = Window::open(place.path(), &place.path().join("state"), &folder);
    let photo = |n: usize| format!("IMG_{n:05}.jpg");
    let selected = |n: usize| {
        wait_for(&format!("photo {n} selected"), || {
            let shown = window.one(&photo(n), "ListBoxOption")?;
            (shown["selected"] == json!(true)).then_some(())
        });
    };

    // The whole window as a tree.
    window.there(&photo(1), "ListBoxOption");
    let tree = window.call("tree", json!({}));
    assert_eq!((&tree["width"], &tree["height"]), (&json!(1380.0), &json!(900.0)));
    let text = tree["elements"].to_string();
    for label in ["Photos", "IMG_00001.jpg", "Menu", "40 photos"] {
        assert!(text.contains(&format!("\"label\":\"{label}\"")), "{label}: {text}");
    }

    // A click, a click with Shift, and the keys.
    window.click(&window.there(&photo(2), "ListBoxOption"));
    selected(2);
    window.press("ArrowRight", &[]);
    selected(3);
    window.call(
        "click",
        json!({ "label": photo(5), "role": "ListBoxOption", "modifiers": ["shift"] }),
    );
    for n in 3..=5 {
        selected(n);
    }
    assert_ne!(window.one(&photo(2), "ListBoxOption").unwrap()["selected"], json!(true));

    // Only what is on screen exists; the wheel brings the rest.
    let last = photo(40);
    assert_eq!(window.find(&last, "ListBoxOption"), Vec::<Value>::new());
    assert!(
        window
            .ask("click", json!({ "label": last }))
            .unwrap_err()
            .contains("no such element")
    );
    window.call("scroll", json!({ "label": "Photos", "role": "List", "dy": 20000 }));
    window.click(&window.there(&last, "ListBoxOption"));
    selected(40);
    window.press("Home", &[]);
    window.there(&photo(1), "ListBoxOption");
    selected(1);

    // A drag of the slider makes the photos smaller.
    let size = || {
        window.one(&photo(1), "ListBoxOption").unwrap()["width"]
            .as_f64()
            .unwrap()
    };
    let before = size();
    let slider = window.enabled("The size of the photos", "Slider");
    let y = slider["y"].as_f64().unwrap() + slider["height"].as_f64().unwrap() / 2.0;
    let from = json!({ "id": slider["id"], "to": { "x": slider["x"].as_f64().unwrap() + 4.0, "y": y } });
    window.call("drag", from);
    assert!(size() < before, "{} is not smaller than {before}", size());

    // Text with accents, a correction, and the clipboard.
    let value = || window.one(ENTRY, "TextInput").unwrap()["value"].clone();
    window.click_at(ENTRY, "TextInput");
    window.type_text("Ærøx, naïve");
    window.press("Home", &[]);
    window.call("press_key", json!({ "key": "ArrowRight", "count": 4 }));
    window.press("Backspace", &[]);
    assert_eq!(value(), json!("Ærø, naïve"));
    window.press("A", &["command"]);
    window.press("X", &["command"]);
    assert_eq!(value(), json!(""));
    window.press("V", &["command"]);
    window.press("V", &["command"]);
    assert_eq!(value(), json!("Ærø, naïveÆrø, naïve"));
    window.click_at("Cancel", "Button");
    assert_eq!(value(), json!(""));

    // What an assistive technology does.
    window.call(
        "accessibility_action",
        json!({ "label": ENTRY, "role": "TextInput", "action": "set_value", "value": "Öl" }),
    );
    assert_eq!(value(), json!("Öl"));
    window.click_at("Cancel", "Button");

    // What is not clicked is refused and not passed over: a disabled element, one that a menu is in
    // front of, a place that is not in the window, and one of several.
    let refused = |arguments: Value| window.ask("click", arguments).unwrap_err();
    assert!(refused(json!({ "label": "Write Changed Metadata" })).contains("disabled"));
    assert!(refused(json!({ "x": 5000, "y": 5 })).contains("not on screen"));
    assert!(refused(json!({ "role": "ListBoxOption" })).contains("say which"));
    assert!(refused(json!({ "label": "Menu", "colour": "red" })).contains("no argument"));
    window.click_at("Folder: photos", "Button");
    window.there("Recent folders", "Label");
    let covered = refused(json!({ "label": photo(1), "role": "ListBoxOption" }));
    assert!(covered.contains("in front of"), "{covered}");
    // The menu's own element is reached, and Escape closes the menu.
    window.call("hover", json!({ "label": "Open Image Folder…", "role": "Button" }));
    window.press("Escape", &[]);
    assert_eq!(window.find("Recent folders", "Label"), Vec::<Value>::new());
    window.click(&window.there(&photo(1), "ListBoxOption"));
    window.screenshot("used");
}

/// The MultiTagger as an agent uses it (SPEC.md §3.2). The list is FPT's file form, in the data
/// folder.
#[test]
fn an_agent_ticks_in_the_multitagger() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 2, 0).unwrap();
    // The application makes its data folder itself, and the list comes into it after that.
    let window = Window::open(place.path(), &state, &folder);
    let list = state.join("multikeywords.txt");
    let lists = "[MWG:KEYWORDS]\n [land]\n  glacier\n  moraine\n\n";
    std::fs::write(&list, lists).unwrap();

    let name = photos[0].file_name().unwrap().to_str().unwrap();
    window.click(&window.there(name, "ListBoxOption"));
    window.click_at("Menu", "Button");
    window.click_at("MultiTagger", "Button");
    window.click_at("land: glacier", "CheckBox");
    window.there("1 pending change", "Button");
    assert_eq!(window.there("land: glacier", "CheckBox")["checked"], json!(true));
    window.screenshot("multitagger");
    let before = sha256_file(&photos[0]).unwrap();
    window.click_at("Write Changed Metadata", "Button");
    wait_for("the written photo", || {
        sha256_file(&photos[0]).ok().filter(|now| *now != before)
    });
    // A new value, and the list file after Save Lists.
    window.click_at("New value in the list land", "TextInput");
    window.type_text("esker\n");
    window.click_at("Save Lists", "Button");
    wait_for("the saved list", || {
        let now = std::fs::read_to_string(&list).ok()?;
        (now == lists.replace("moraine\n", "moraine\n  esker\n")).then_some(())
    });
}

/// The Metadata Explorer of the Search page (SPEC.md §3.2): the values of a field, a filter, its
/// Search, and the view counts of the photos that were viewed, set back to zero. No photo is written.
#[test]
fn an_agent_explores_the_values_of_the_index_and_its_view_counts() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let mut photos = Vec::new();
    for (name, keywords) in [("a.jpg", &["dog"][..]), ("b.jpg", &["dog", "cat"]), ("c.jpg", &["cat"])] {
        let spec = synth::JpegSpec {
            segments: vec![synth::xmp_segment(&synth::xmp_packet(keywords)).unwrap()],
            ..synth::JpegSpec::default()
        };
        photos.push(folder.join(name));
        std::fs::write(folder.join(name), synth::jpeg(&spec).unwrap()).unwrap();
    }
    let before: Vec<(String, u64)> = photos.iter().map(|photo| sha256_file(photo).unwrap()).collect();
    {
        let mut engine = fasttagger_core::engine::Engine::open(&state).unwrap();
        let settings = fasttagger_core::engine::Settings {
            repositories: vec![folder.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let fields = engine.fields().to_vec();
        engine.save_configuration(fields, settings, "user").unwrap();
    }
    let window = Window::open(place.path(), &state, &folder);
    window.there("a.jpg", "ListBoxOption");
    window.click_at("Search Metadata", "Button");
    window.click_at("Update Index", "Button");
    window.there("Index: 3 photos in 1 folder.", "Label");
    window.click_at("Metadata Explorer", "Button");
    window.click_at("Field to explore", "ComboBox");
    window.click_at("Keywords", "Button");
    window.there("2 values in 3 photos.", "Label");
    window.there("dog", "Label");
    window.click_at("Filter the values", "TextInput");
    window.type_text("do\n");
    window.there("1 value of 2 in 3 photos, filtered by \"do\".", "Label");
    window.screenshot("explorer");
    window.click_at("Search These Values", "Button");
    window.there("2 photos found in 3 photos.", "Label");
    window.click_at("View the Photos", "Button");
    window.there("Folder: Search results", "Button");
    window.click_at("Search Metadata", "Button");
    window.click_at("Field to explore", "ComboBox");
    window.click_at("View count (FPTVIEWS)", "Button");
    window.there("2 values in 3 photos.", "Label");
    window.click_at("Reset View Counts…", "Button");
    window.click_at("Set to 0", "Button");
    window.there("The view counts are 0 again. 2 photos had views.", "Label");
    window.there("1 value in 3 photos.", "Label");
    let after: Vec<(String, u64)> = photos.iter().map(|photo| sha256_file(photo).unwrap()).collect();
    assert_eq!(after, before, "no photo is written");
}

/// The slideshow and its settings (SPEC.md §3.2).
#[test]
fn an_agent_watches_the_selected_photos_as_a_slideshow() {
    use fasttagger_core::engine::{Engine, Settings, SlideshowSettings, StageRequest};
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 3, 0).unwrap();
    {
        // It waits on the first photo, with its buttons; the second photo has a caption.
        let mut engine = Engine::open(&state).unwrap();
        let slideshow = SlideshowSettings {
            auto_start: false,
            controls: true,
            ..SlideshowSettings::default()
        };
        let settings = Settings {
            slideshow,
            ..engine.settings().clone()
        };
        let fields = engine.fields().to_vec();
        engine.save_configuration(fields, settings, "user").unwrap();
        let request = StageRequest {
            files: vec![photos[1].clone()],
            field_id: "caption".to_string(),
            text: "Lazy day on the beach".to_string(),
        };
        engine.stage(&request).unwrap();
    }
    let originals: Vec<_> = photos.iter().map(|photo| sha256_file(photo).unwrap()).collect();
    let window = Window::open(place.path(), &state, &folder);
    window.click(&window.there("IMG_00001.jpg", "ListBoxOption"));
    window.call(
        "click",
        json!({ "label": "IMG_00003.jpg", "role": "ListBoxOption", "modifiers": ["shift"] }),
    );
    window.press("Space", &[]);
    window.there("IMG_00001.jpg   1 of 3", "Label");
    window.click_at("Next photo", "Button");
    window.there("IMG_00002.jpg   2 of 3", "Label");
    window.there("Lazy day on the beach", "Label");
    let (_, colours) = window.screenshot("slideshow");
    assert!(colours > 3, "the photo and its caption are drawn");
    window.click_at("Play", "Button");
    window.there("Pause", "Button");
    window.press("Space", &[]);
    window.there("Play", "Button");
    window.press("Escape", &[]);
    window.there("Photos", "List");
    // Its page of the settings.
    window.press("Comma", &["command"]);
    window.click_at("Slideshow", "Button");
    window.there("Caption from Caption", "CheckBox");
    window.screenshot("slideshow-settings");
    let now: Vec<_> = photos.iter().map(|photo| sha256_file(photo).unwrap()).collect();
    assert_eq!(now, originals, "nothing was written");
}

/// Sort and Thumbnails (SPEC.md §3.2).
#[test]
fn an_agent_arranges_the_photos() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    synth::write_folder(&folder, 3, 0).unwrap();
    let window = Window::open(place.path(), &place.path().join("state"), &folder);
    let at = |name: &str| -> f64 { window.there(name, "ListBoxOption")["x"].as_f64().unwrap() };
    assert!(at("IMG_00001.jpg") < at("IMG_00002.jpg") && at("IMG_00002.jpg") < at("IMG_00003.jpg"));
    window.click_at("Menu", "Button");
    window.click_at("Sort and Thumbnails…", "Button");
    window.click_at("Ascending", "CheckBox");
    window.click_at("Label Keywords", "CheckBox");
    window.click_at("Promote", "TextInput");
    window.type_text("00002");
    window.screenshot("arrange");
    window.click_at("Use this arrangement", "Button");
    // The promoted photo first, and the others from the last one on.
    wait_for("the order", || {
        let (one, two, three) = (at("IMG_00001.jpg"), at("IMG_00002.jpg"), at("IMG_00003.jpg"));
        (two < three && three < one).then_some(())
    });
    // The label says what is staged.
    window.click(&window.there("IMG_00001.jpg", "ListBoxOption"));
    window.click_at(ENTRY, "TextInput");
    window.type_text("Lake");
    window.click_at("Change", "Button");
    window.there("IMG_00001.jpg, staged, not written, Lake;", "ListBoxOption");
    window.screenshot("arranged");
}

/// The Command Builder (SPEC.md §3.4): Ctrl-E, a rename by the date taken and a check, as a
/// user does them. Its other forms ask for a file in a dialog of the system (`tests/window/commands.rs`).
#[test]
fn an_agent_renames_photos_by_their_date_taken_and_checks_them() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    for (name, seed) in [("a.jpg", 1), ("b.jpg", 2)] {
        let date = synth::exif_texts_segment(&[(synth::DATE_TIME_ORIGINAL, "2019:06:23 15:27:38")]).unwrap();
        let spec = synth::JpegSpec {
            seed,
            segments: vec![date],
            ..synth::JpegSpec::default()
        };
        std::fs::write(folder.join(name), synth::jpeg(&spec).unwrap()).unwrap();
    }
    let window = Window::open(place.path(), &place.path().join("state"), &folder);
    window.click(&window.there("a.jpg", "ListBoxOption"));
    window.press("A", &["command"]);
    window.press("E", &["command"]);
    window.there("Choose the reference photo…", "Button");
    window.screenshot("copy keywords");
    window.click_at("Export to CSV", "Button");
    window.there("Columns separated by tabs", "RadioButton");
    window.screenshot("export");
    window.click_at("Import keywords from CSV", "Button");
    window.there("Choose a CSV file…", "Button");
    window.click_at("Rename by date taken", "Button");
    window.there("a.jpg becomes 20190623_152738.jpg", "Label");
    window.there("b.jpg becomes 20190623_152738-1.jpg", "Label");
    window.screenshot("rename by date");
    window.click_at("Rename 2 photos", "Button");
    window.there("Renamed: 2 photos.", "Label");
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(names(), ["20190623_152738-1.jpg", "20190623_152738.jpg"]);
    window.click_at("Validate", "Button");
    window.click_at("Validate 2 photos", "Button");
    window.there(
        "Checked: 2 photos. Good: 2; with notes: 0; read only: 0; cannot be read: 0.",
        "Label",
    );
    window.there("20190623_152738.jpg: good", "Label");
    window.click_at("Back to the photos", "Button");
    window.there("20190623_152738.jpg", "ListBoxOption");
}

#[test]
fn an_agent_replaces_a_keyword_in_inspect() {
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let photo = folder.join("one.jpg");
    let spec = synth::JpegSpec {
        segments: vec![synth::xmp_segment(&synth::xmp_packet(&["dog", "ox"])).unwrap()],
        ..synth::JpegSpec::default()
    };
    std::fs::write(&photo, synth::jpeg(&spec).unwrap()).unwrap();
    let before = std::fs::read(&photo).unwrap();
    let window = Window::open(place.path(), &place.path().join("state"), &folder);
    window.there("one.jpg", "ListBoxOption");
    window.click_at("Menu", "Button");
    window.click_at("Inspect Metadata", "Button");
    let cell = |label: &str| {
        window.there(label, "ListBoxOption");
    };
    cell("one.jpg: dog; ox;");
    window.click_at("Search for", "TextInput");
    window.type_text("dog;");
    window.click_at("Replace with", "TextInput");
    window.type_text("wolf;");
    window.click_at("Replace All", "Button");
    cell("one.jpg: wolf; ox; (changed)");
    window.screenshot("inspect");
    window.click_at("Stage the changed cells", "Button");
    cell("one.jpg: wolf; ox; (staged)");
    assert_eq!(
        std::fs::read(&photo).unwrap(),
        before,
        "staging leaves the photo as it is"
    );
    window.click_at("Back to the photos", "Button");
    window.there("1 pending change", "Button");
}

/// What the oracle reads in a photo: `-TAG=value` lines of the tags asked for, by their group of family 0;
/// the items of a list with `|` between them.
fn oracle_reads(oracle: &oracle::ExifToolBackend, photo: &Path, tags: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = ["-args", "-G0", "-charset", "iptc=utf8", "-sep", "|"]
        .map(str::to_string)
        .to_vec();
    args.extend(tags.iter().map(|tag| format!("-{tag}")));
    args.push(photo.to_str().unwrap().to_string());
    let answer = oracle
        .supervisor()
        .run(oracle::Lane::Read, oracle::Priority::Verification, args);
    let answer = answer.expect("the oracle reads the photo");
    String::from_utf8(answer.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Caption, Keywords and Title, the first three fields of a new FPT 4.3 installation (SPEC.md §3.2),
/// are edited in the panel. An agent types a caption and a title for two photos at
/// once, writes, starts the window again and reads them back; the oracle reads the same tags.
#[test]
fn an_agent_types_a_caption_and_a_title_for_two_photos_and_reads_them_back() {
    use fasttagger_core::engine::Engine;
    use fasttagger_core::plan::FieldDefinition;
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 2, 0).unwrap();
    let hashes = || -> Vec<Option<String>> { photos.iter().map(|p| Some(sha256_file(p).ok()?.0)).collect() };
    let original = hashes();
    // The fields of a new installation of FPT 4.3.
    let field = |id: &str, label: &str, tag: &str| FieldDefinition {
        id: id.to_string(),
        label: label.to_string(),
        tags: vec![tag.to_string()],
        multiline: false,
        legacy_size: None,
        legacy_db: None,
        flat_field: None,
        provenance: "user".to_string(),
    };
    let fields = vec![
        field("caption", "Caption", "IPTC:Caption-Abstract"),
        field("keywords", "Keywords", "IPTC:Keywords"),
        field("title", "Title", "XMP:Title"),
    ];
    let mut engine = Engine::open(&state).unwrap();
    let settings = engine.settings().clone();
    engine.save_configuration(fields, settings, "user").unwrap();
    drop(engine);

    let names: Vec<&str> = photos
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    let window = Window::open(place.path(), &state, &folder);
    window.click(&window.there(names[0], "ListBoxOption"));
    window.enabled("Caption", "TextInput");
    // Both photos, by the keyboard of the grid.
    window.press("A", &["command"]);
    for name in &names {
        wait_for(&format!("{name} selected"), || {
            let shown = window.one(name, "ListBoxOption")?;
            (shown["selected"] == json!(true)).then_some(())
        });
    }
    window.click_at("Caption", "TextInput");
    window.type_text("Glacier at noon");
    // With the preview open the fields' boxes have their least room: the next one is scrolled to.
    let title = json!({ "label": "Title", "role": "TextInput", "action": "scroll_into_view" });
    window.call("accessibility_action", title);
    window.click_at("Title", "TextInput");
    window.type_text("Ice");
    window.there("Change Title", "Button");
    window.press("S", &["command"]);
    window.there("4 pending changes", "Button");
    assert_eq!(hashes(), original, "staging leaves every photo as it is");
    window.screenshot("fields-staged");
    window.click_at("Write Changed Metadata", "Button");
    window.there("No pending changes", "Button");
    for name in &names {
        window.there(&format!("{name}, written"), "ListBoxOption");
    }
    drop(window);
    // On Windows the lock of a process goes a moment after it.
    let running = |entry: &std::fs::DirEntry| entry.file_name().to_string_lossy().starts_with("running-");
    for lock in std::fs::read_dir(&state).unwrap().flatten().filter(running) {
        wait_for("the lock of the window before", || {
            std::fs::File::open(lock.path()).ok()?.try_lock().ok()
        });
    }

    // A new start of the window on the folder reads them back, photo by photo.
    let window = Window::open(place.path(), &state, &folder);
    for name in &names {
        window.click(&window.there(name, "ListBoxOption"));
        for (label, text) in [("Caption", "Glacier at noon"), ("Title", "Ice")] {
            wait_for(&format!("{label} of {name}"), || {
                let shown = window.one(label, "TextInput")?;
                (shown["value"] == json!(text)).then_some(())
            });
        }
    }
    window.screenshot("fields-read-back");

    let oracle = match oracle::find() {
        oracle::Oracle::Ready(oracle) => oracle,
        oracle::Oracle::NotRun(reason) => {
            eprintln!("ORACLE NOT_RUN: the caption and title that the window wrote: {reason}");
            return;
        }
    };
    for photo in &photos {
        let read = oracle_reads(&oracle, photo, &["IPTC:Caption-Abstract", "XMP:Title"]);
        assert_eq!(
            read,
            ["-IPTC:Caption-Abstract=Glacier at noon", "-XMP:Title=Ice"],
            "{photo:?}"
        );
    }
}

/// Many users keep their photos on a NAS. An agent writes keywords,
/// a caption and a title on five photos at once, as a user does, and restores them; each is what it was,
/// byte for byte. With `FASTTAGGER_TEST_PHOTOS_IN` the photos are in a new folder there (`tools/wintest.sh
/// --samba` gives a share of Samba set up like a common NAS's). FastTagger's data is on this machine's disk,
/// in a new folder, as FastTagger asks of a user's (SPEC.md §14.1), with the fields of a new installation.
/// What the folder check answers there is printed first, and nothing of the test stays there afterwards.
#[test]
fn an_agent_writes_keywords_a_caption_and_a_title_on_five_photos_and_restores_them() {
    use fasttagger_core::commit::{Publishing, check_folder};
    let place = match std::env::var_os("FASTTAGGER_TEST_PHOTOS_IN").filter(|there| !there.is_empty()) {
        Some(there) => tempfile::tempdir_in(there).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let data = tempfile::tempdir().unwrap();
    let state = data.path().join("state");
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 5, 0).unwrap();
    let listed = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let names_before = listed();

    // The folder check, as a write asks it, with each step that it reached.
    let steps = std::cell::RefCell::new(Vec::new());
    let checked = check_folder(&folder, &|step| {
        steps.borrow_mut().push(format!("{step:?}"));
        Ok(())
    });
    eprintln!(
        "FOLDER CHECK of the photos' folder: {} (its steps: {})",
        checked.as_ref().map_or_else(
            |refusal| format!("refused: {}", refusal.message),
            |publishing| match publishing {
                Publishing::Works => "passed".to_string(),
                // Written all the same; only a missing photo is not put back there.
                Publishing::Unsupported(why) => format!("passed without the rename that overwrites nothing ({why})"),
            }
        ),
        steps.borrow().join(", ")
    );
    assert!(checked.is_ok(), "the folder check refuses the folder: {checked:?}");
    assert_eq!(
        listed(),
        names_before,
        "the folder check leaves nothing next to the photos"
    );

    let hashes = || -> Vec<Option<String>> { photos.iter().map(|p| Some(sha256_file(p).ok()?.0)).collect() };
    let original = hashes();

    let names: Vec<&str> = photos
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    let window = Window::open(place.path(), &state, &folder);
    // The writes keep their copies, which the restore below puts back: a person ticks the setting, off in a
    // new installation (SPEC.md §8.8).
    window.click_at("Menu", "Button");
    window.click_at("Settings…", "Button");
    window.click_at("Writing", "Button");
    window.click_at(fasttagger::settings_page::KEEP_ORIGINALS, "CheckBox");
    window.click_at("Save", "Button");
    window.there("Saved. Changes that are already pending stay as they are.", "Label");
    window.click_at("Back to the photos", "Button");
    window.click(&window.there(names[0], "ListBoxOption"));
    // The caption of a new installation has lines.
    window.enabled("Caption", "MultilineTextInput");
    window.press("A", &["command"]);
    for name in &names {
        wait_for(&format!("{name} selected"), || {
            let shown = window.one(name, "ListBoxOption")?;
            (shown["selected"] == json!(true)).then_some(())
        });
    }
    window.click_at(ENTRY, "TextInput");
    window.type_text("glacier; fjörd");
    window.click_at("Change", "Button");
    // With the preview open the fields' boxes have their least room: each box is scrolled to first.
    let caption = json!({ "label": "Caption", "role": "MultilineTextInput", "action": "scroll_into_view" });
    window.call("accessibility_action", caption);
    window.click_at("Caption", "MultilineTextInput");
    window.type_text("Glacier at noon");
    let title = json!({ "label": "Title", "role": "TextInput", "action": "scroll_into_view" });
    window.call("accessibility_action", title);
    window.click_at("Title", "TextInput");
    window.type_text("Ice");
    window.there("Change Title", "Button");
    window.press("S", &["command"]);
    // Four fields of five photos: the keywords are staged with their hierarchical ones.
    window.there("20 pending changes", "Button");
    assert_eq!(hashes(), original, "staging leaves every photo as it is");
    window.click_at("Write Changed Metadata", "Button");
    window.there("No pending changes", "Button");
    for name in &names {
        window.there(&format!("{name}, written"), "ListBoxOption");
    }
    let written = hashes();
    for (photo, (now, before)) in photos.iter().zip(written.iter().zip(&original)) {
        assert!(now.is_some() && now != before, "{photo:?} was written");
        let bytes = std::fs::read(photo).unwrap();
        for text in ["glacier", "fjörd", "Glacier at noon", "Ice"] {
            assert!(
                bytes.windows(text.len()).any(|part| part == text.as_bytes()),
                "{text:?} is in {photo:?}"
            );
        }
    }
    window.screenshot("five-written");
    match oracle::find() {
        oracle::Oracle::Ready(oracle) => {
            for photo in &photos {
                let read = oracle_reads(&oracle, photo, &["XMP:Description", "XMP:Subject", "XMP:Title"]);
                assert_eq!(
                    read,
                    [
                        "-XMP:Description=Glacier at noon",
                        "-XMP:Subject=glacier|fjörd",
                        "-XMP:Title=Ice"
                    ],
                    "{photo:?}"
                );
            }
        }
        oracle::Oracle::NotRun(reason) => {
            eprintln!("ORACLE NOT_RUN: what the window wrote on the five photos: {reason}")
        }
    }

    // Restore the batch: every photo is what it was, byte for byte.
    window.click_at("Menu", "Button");
    window.click_at("Restore batch (5 photos)…", "Button");
    window.click_at("Restore them", "Button");
    wait_for("the restored photos", || (hashes() == original).then_some(()));
    window.screenshot("five-restored");
    drop(window);
    let running = |entry: &std::fs::DirEntry| entry.file_name().to_string_lossy().starts_with("running-");
    for lock in std::fs::read_dir(&state).unwrap().flatten().filter(running) {
        wait_for("the lock of the window", || {
            std::fs::File::open(lock.path()).ok()?.try_lock().ok()
        });
    }
    eprintln!("NEXT TO THE PHOTOS after the restore: {:?}", listed());
    let left = place.path().to_path_buf();
    let removed = place.close();
    assert!(
        removed.is_ok() && !left.exists(),
        "nothing of the test stays where its photos were: {removed:?}"
    );
}

/// In the window's own size (1380 × 900), with two photos selected and Caption and Title shown under the keyword
/// tree, the open Preview box keeps its room: its line is under a picture of at least 100 points, not right under
/// its name, and the picture is drawn.
#[test]
fn an_agent_sees_the_picture_of_the_open_preview_beside_caption_and_title() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 2, 0).unwrap();
    let names: Vec<&str> = photos
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();
    let window = Window::open(place.path(), &state, &folder);
    window.click(&window.there(names[0], "ListBoxOption"));
    window.press("A", &["command"]);
    for name in &names {
        wait_for(&format!("{name} selected"), || {
            let shown = window.one(name, "ListBoxOption")?;
            (shown["selected"] == json!(true)).then_some(())
        });
    }
    window.there("Hide the other fields", "Button");
    window.there("Title", "TextInput");
    assert!(
        window.one("Caption", "TextInput").is_some() || window.one("Caption", "MultilineTextInput").is_some(),
        "the box of the caption is there"
    );
    let open = window.there("Preview box", "Button");
    assert_eq!(open["description"], json!("Close the box"), "the box is open: {open}");
    let place_of = |element: &Value, field: &str| element[field].as_f64().expect("a place");
    let picture = wait_for("the picture of the preview", || {
        window.call("find", json!({ "contains": "Preview of ", "role": "Image" }))["elements"]
            .as_array()
            .and_then(|found| found.first().cloned())
    });
    let line = window.there("Height of the preview box", "Splitter");
    let (top, height) = (place_of(&picture, "y"), place_of(&picture, "height"));
    assert!(height >= 100.0, "the picture has {height} points: {picture}");
    assert!(
        place_of(&line, "y") >= top + height,
        "the line {line} is under the picture {picture}"
    );
    assert!(place_of(&line, "y") > place_of(&open, "y") + 100.0, "{line} {open}");

    // The picture is drawn: in the screenshot, the box's ground holds a photo of the size that fits it.
    let (left, width) = (place_of(&picture, "x") as usize, place_of(&picture, "width") as usize);
    let (top, height) = (top as usize, height as usize);
    let drawn = wait_for("the photo drawn in the preview", || {
        let (pixels, _) = window.screenshot("preview-beside-fields");
        let size = pixels.len() / (1380 * 900);
        let pixel = |x: usize, y: usize| &pixels[(y * 1380 + x) * size..(y * 1380 + x) * size + 3];
        // The corner is the box's ground: a photo that fits its height leaves the sides free.
        let ground = pixel(left + 2, top + height / 2).to_vec();
        let differs = |x: usize, y: usize| pixel(x, y).iter().zip(&ground).any(|(a, b)| a.abs_diff(*b) > 24);
        let rows = (top..top + height)
            .filter(|y| (left..left + width).any(|x| differs(x, *y)))
            .count();
        (rows + 4 >= height).then_some(rows)
    });
    assert!(drawn >= 96, "{drawn} rows of the picture differ from the ground");
}

/// An agent turns the wheel over the Preview box, as a user does: the preview is zoomed (the photo
/// covers the box, the panel stays where it was), and "Zoom to fit" shows it as it was. Screenshots
/// `preview-fitted` and `preview-zoomed` with `FASTTAGGER_SCREENSHOT_DIR`.
#[test]
fn an_agent_zooms_the_preview_with_the_wheel_and_fits_it_again() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photo = synth::jpeg(&synth::JpegSpec {
        width: 2400,
        height: 1600,
        seed: 5,
        ..synth::JpegSpec::default()
    })
    .unwrap();
    std::fs::write(folder.join("IMG_00001.jpg"), photo).unwrap();
    let window = Window::open(place.path(), &state, &folder);
    window.click(&window.there("IMG_00001.jpg", "ListBoxOption"));
    let label = "Preview of IMG_00001.jpg";
    let fit = "Zoom the preview to fit";
    let picture = window.there(label, "Image");
    let at = |field: &str| picture[field].as_f64().expect("a place") as usize;
    let (left, top, width, height) = (at("x"), at("y"), at("width"), at("height"));
    // The pixels of the box, in a screenshot.
    let shot = |name: &str| {
        let (pixels, _) = window.screenshot(name);
        let size = pixels.len() / (1380 * 900);
        let mut inside = Vec::new();
        for y in top..top + height {
            let start = (y * 1380 + left) * size;
            inside.extend_from_slice(&pixels[start..start + width * size]);
        }
        (inside, size)
    };
    let differ = |a: &[u8], b: &[u8], size: usize| {
        let pairs = a.chunks_exact(size).zip(b.chunks_exact(size));
        pairs
            .filter(|(a, b)| a.iter().zip(b.iter()).take(3).any(|(a, b)| a.abs_diff(*b) > 24))
            .count()
    };
    let all = width * height;
    // To fit, with the box's ground above and under a photo that is wider than the box; it stays so.
    let (fitted, size) = wait_for("the preview's own picture", || {
        let first = shot("preview-fitted");
        std::thread::sleep(Duration::from_millis(300));
        let again = shot("preview-fitted");
        (window.one(fit, "Button")?["enabled"] == json!(false) && differ(&first.0, &again.0, first.1) == 0)
            .then_some(again)
    });
    window.call("scroll", json!({ "label": label, "role": "Image", "dy": -600 }));
    window.enabled(fit, "Button");
    let moved = window.there(label, "Image");
    assert_eq!(
        (&moved["x"], &moved["y"]),
        (&picture["x"], &picture["y"]),
        "the panel stays"
    );
    // Zoomed, until every pixel of the photo is there and the picture stays.
    let zoomed = wait_for("the zoomed preview", || {
        let first = shot("preview-zoomed");
        std::thread::sleep(Duration::from_millis(300));
        let again = shot("preview-zoomed");
        (differ(&first.0, &again.0, size) == 0).then_some(again.0)
    });
    let changed = differ(&fitted, &zoomed, size);
    assert!(changed * 3 > all, "{changed} of {all} pixels of the box changed");
    window.click_at(fit, "Button");
    wait_for("the preview fitted again", || {
        (window.one(fit, "Button")?["enabled"] == json!(false)).then_some(())
    });
    wait_for("the picture as it was before the zoom", || {
        let (again, _) = shot("preview-fitted-again");
        (differ(&fitted, &again, size) * 100 < all).then_some(())
    });
}

/// Each click comes as soon as the folder's count is shown and the button can be used. Before the first,
/// what the application does at its start on other threads is there: its data folder, which is
/// between the two, and the first folder among the recent ones.
#[test]
fn an_agent_goes_to_the_next_folder_and_back_by_the_recent_folders() {
    let place = tempfile::tempdir().unwrap();
    let (one, two) = (place.path().join("one"), place.path().join("two"));
    let inner = two.join("inner");
    std::fs::create_dir(&one).unwrap();
    std::fs::create_dir_all(&inner).unwrap();
    for (folder, count) in [(&one, 1), (&two, 2), (&inner, 3)] {
        synth::write_folder(folder, count, 0).unwrap();
    }
    let state = place.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let window = Window::open(place.path(), &state, &one);
    // Each folder is known by the number of its photos. That there are none is said in the place of the
    // photos too.
    let shows = |status: &str| {
        wait_for(status, || (!window.find(status, "Label").is_empty()).then_some(()));
    };
    shows("1 photo");
    window.click_at("Folder: one", "Button");
    window.there("one", "Button");
    window.press("Escape", &[]);
    // "state" is the folder between the two, and has no photos.
    window.click_at("Next folder", "Button");
    shows("No photos in this folder.");
    window.click_at("Next folder", "Button");
    shows("2 photos");
    window.click_at("Folder: two", "Button");
    window.there("Subfolders", "Label");
    window.click(&window.there("inner", "Button"));
    shows("3 photos");
    window.click_at("Up one folder", "Button");
    shows("2 photos");
    window.click_at("Folder: two", "Button");
    window.there("Recent folders", "Label");
    window.click(&window.there("one", "Button"));
    shows("1 photo");
}

/// Whatever ends the process, what was staged is there at the next start, and the end is
/// written down without a photo's name.
#[test]
fn a_window_that_is_killed_loses_no_pending_change_and_the_next_one_says_so() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 2, 0).unwrap();
    let hashes = || -> Vec<String> { photos.iter().map(|p| sha256_file(p).unwrap().0).collect() };
    let original = hashes();
    let name = photos[0].file_name().unwrap().to_str().unwrap();

    let mut window = Window::open(place.path(), &state, &folder);
    window.click(&window.there(name, "ListBoxOption"));
    window.click_at(ENTRY, "TextInput");
    window.type_text("glacier");
    window.click_at("Change", "Button");
    window.there("2 pending changes", "Button");
    // No code of the window runs after this.
    window.child.kill().unwrap();
    window.child.wait().unwrap();
    let log = state.join("ends.log");
    assert!(!log.exists());
    // On Windows the lock of a process goes a moment after it.
    let running = |entry: &std::fs::DirEntry| entry.file_name().to_string_lossy().starts_with("running-");
    let found: Vec<_> = std::fs::read_dir(&state).unwrap().flatten().filter(running).collect();
    assert_eq!(found.len(), 1, "{found:?}");
    wait_for("the lock of the killed window", || {
        std::fs::File::open(found[0].path()).ok()?.try_lock().ok()
    });

    let next = Window::open(place.path(), &state, &folder);
    next.there("2 pending changes", "Button");
    assert_eq!(hashes(), original, "nothing was written");
    let log = std::fs::read_to_string(&log).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("ended without being closed"), "{log}");
    assert!(!log.contains(name) && !log.contains("glacier"), "{log}");
    // What was staged is still the edit that was asked for.
    next.click_at("Write Changed Metadata", "Button");
    next.there("No pending changes", "Button");
    let bytes = std::fs::read(&photos[0]).unwrap();
    assert!(
        bytes.windows(7).any(|part| part == b"glacier"),
        "the keyword is in the photo"
    );
    assert_eq!(hashes()[1], original[1], "the other photo stays as it is");
}

#[test]
fn a_start_that_could_reach_other_photos_is_refused() {
    let place = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let (root, state, photos) = (
        place.path().to_path_buf(),
        place.path().join("state"),
        place.path().join("photos"),
    );
    std::fs::create_dir(&photos).unwrap();
    let start = |arguments: &[&Path], host: Option<&str>, port: &str| {
        let mut command = Command::new(program());
        command
            .arg("--headless")
            .args(arguments)
            .env(PORT, port)
            .env_remove(HOST)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(host) = host {
            command.env(HOST, host);
        }
        let mut child = command.spawn().expect("the application starts");
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                unreachable!("the application did not refuse {arguments:?} {host:?} {port:?}");
            }
            std::thread::sleep(STEP);
        };
        let mut said = String::new();
        child.stderr.take().unwrap().read_to_string(&mut said).unwrap();
        (status.code(), said)
    };
    let refused = |arguments: &[&Path], host: Option<&str>, port: &str| {
        let (status, said) = start(arguments, host, port);
        assert_eq!(status, Some(2), "{said}");
        said
    };
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let option = |name: &'static str| Path::new(name);
    let (photo_root, data_dir) = (option("--photo-root"), option("--data-dir"));

    let said = refused(&[photo_root, &root, &photos], None, &port);
    assert!(said.contains("--data-dir"), "{said}");
    let said = refused(&[data_dir, &state, &photos], None, &port);
    assert!(said.contains("--photo-root"), "{said}");
    let said = refused(&[photo_root, &root, data_dir, &state, outside.path()], None, &port);
    assert!(said.contains("the folder"), "{said}");
    let said = refused(&[photo_root, &root, data_dir, outside.path(), &photos], None, &port);
    assert!(said.contains("--data-dir"), "{said}");
    let allowed: &[&Path] = &[photo_root, &root, data_dir, &state, &photos];
    let said = refused(allowed, Some("0.0.0.0"), &port);
    assert!(said.contains(HOST), "{said}");
    let said = refused(allowed, None, "0");
    assert!(said.contains(PORT), "{said}");
    // A port that another program has is said, and no window runs on without its server.
    let (status, said) = start(allowed, None, &port);
    assert_eq!(status, Some(1), "{said}");
    assert!(said.contains("cannot have its port"), "{said}");
    assert!(!state.exists(), "a refused start made something");
}

/// A `ui-test` build without the port serves nothing: it opens the window and no listening port.
/// Here it is seen on the process.
#[cfg(target_os = "linux")]
#[test]
fn without_the_port_nothing_listens() {
    let place = tempfile::tempdir().unwrap();
    let state = place.path().join("state");
    // Whether a running window listens, with the port and without it.
    let listens = |port: Option<u16>| {
        let mut command = Command::new(program());
        command.arg("--headless").arg("--photo-root").arg(place.path());
        command.arg("--data-dir").arg(&state).env_remove(PORT).env_remove(HOST);
        if let Some(port) = port {
            command.env(PORT, port.to_string());
        }
        let mut child = command.spawn().expect("the application starts");
        wait_for("the window's own data", || state.exists().then_some(()));
        match port {
            Some(port) => drop(wait_for("the MCP server", || request(port, "ping", json!({})))),
            // The server of a start with the port is there within this time.
            None => std::thread::sleep(Duration::from_secs(2)),
        }
        let running = child.try_wait().unwrap().is_none();
        let inodes: Vec<String> = std::fs::read_dir(format!("/proc/{}/fd", child.id()))
            .unwrap()
            .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
            .filter_map(|link| Some(link.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.to_string()))
            .collect();
        let listening = ["tcp", "tcp6"].iter().any(|kind| {
            let table = std::fs::read_to_string(format!("/proc/{}/net/{kind}", child.id())).unwrap_or_default();
            table.lines().any(|line| {
                let columns: Vec<&str> = line.split_whitespace().collect();
                // State 0A is LISTEN; column 9 is the socket's inode.
                columns.get(3) == Some(&"0A") && columns.get(9).is_some_and(|n| inodes.iter().any(|i| i == n))
            })
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(running, "the application ended by itself");
        listening
    };
    assert!(!listens(None), "the application listens on a TCP port");
    // The same question finds the server where there is one.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert!(listens(Some(port)));
}

/// The shape of the picture of a photo in its cell of the grid, in a screenshot: its width and height in
/// pixels, as far as they differ from the background of the cell. The name under the picture is left out.
fn picture_in_cell(window: &Window, name: &str, shot: &str) -> (usize, usize) {
    // Its label says its state too ("…, written").
    let cell = wait_for(&format!("the cell of {name}"), || {
        let found = window.call("find", json!({ "contains": name, "role": "ListBoxOption" }));
        found["elements"].as_array().and_then(|cells| cells.first().cloned())
    });
    let (pixels, _) = window.screenshot(shot);
    let at = |field: &str| cell[field].as_f64().expect("the cell has its place") as usize;
    let (left, top, width, height) = (at("x"), at("y"), at("width"), at("height"));
    let size = pixels.len() / (1380 * 900);
    let pixel = |x: usize, y: usize| {
        let at = (y * 1380 + x) * size;
        &pixels[at..at + 3]
    };
    // The fill of the cell, inside its border.
    let ground = pixel(left + 8, top + 8).to_vec();
    let differs = |x: usize, y: usize| pixel(x, y).iter().zip(&ground).any(|(a, b)| a.abs_diff(*b) > 24);
    // The name is in the lowest part of the cell.
    let bottom = top + height.saturating_sub(36);
    let (mut columns, mut rows) = (Vec::new(), Vec::new());
    for y in top + 6..bottom {
        for x in left + 6..left + width.saturating_sub(6) {
            if differs(x, y) {
                columns.push(x);
                rows.push(y);
            }
        }
    }
    let extent = |values: &[usize]| {
        values
            .iter()
            .max()
            .zip(values.iter().min())
            .map_or(0, |(max, min)| max - min + 1)
    };
    (extent(&columns), extent(&rows))
}

/// The shape of the picture of the larger view beside the panel, in a screenshot: the extent of what
/// differs from the ground of the view, left of the panel and between the bars.
fn picture_in_view(window: &Window, shot: &str) -> (usize, usize) {
    let (pixels, _) = window.screenshot(shot);
    let size = pixels.len() / (1380 * 900);
    let pixel = |x: usize, y: usize| {
        let at = (y * 1380 + x) * size;
        &pixels[at..at + 3]
    };
    let ground = pixel(40, 120).to_vec();
    let differs = |x: usize, y: usize| pixel(x, y).iter().zip(&ground).any(|(a, b)| a.abs_diff(*b) > 24);
    let (mut columns, mut rows) = (Vec::new(), Vec::new());
    for y in 100..820 {
        for x in 20..960 {
            if differs(x, y) {
                columns.push(x);
                rows.push(y);
            }
        }
    }
    let extent = |values: &[usize]| {
        values
            .iter()
            .max()
            .zip(values.iter().min())
            .map_or(0, |(max, min)| max - min + 1)
    };
    (extent(&columns), extent(&rows))
}

/// Rotate left and Rotate right (SPEC.md §3.2): an agent turns a selected photo with the
/// keys, sees it turned in the grid before the write, writes, opens the folder again and sees it turned:
/// the photo's EXIF orientation is the next one, and the picture data is what it was.
#[test]
fn an_agent_turns_a_photo_writes_it_and_sees_it_turned_after_a_new_start() {
    use fasttagger_core::jpeg;
    use fasttagger_core::synth::JpegSpec;
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("photos");
    std::fs::create_dir(&folder).unwrap();
    let spec = JpegSpec {
        width: 128,
        height: 48,
        seed: 3,
        segments: vec![synth::exif_segment(1, None).unwrap()],
        ..JpegSpec::default()
    };
    let photo = folder.join("wide.jpg");
    std::fs::write(&photo, synth::jpeg(&spec).unwrap()).unwrap();
    let original = std::fs::read(&photo).unwrap();
    let state = place.path().join("state");
    let wide = |(width, height): (usize, usize)| width > height * 3 / 2;
    let tall = |(width, height): (usize, usize)| height > width * 3 / 2;

    let window = Window::open(place.path(), &state, &folder);
    window.click(&window.there("wide.jpg", "ListBoxOption"));
    window.enabled(ENTRY, "TextInput");
    let shape = picture_in_cell(&window, "wide.jpg", "before-the-turn");
    assert!(wide(shape), "the photo is shown as it is stored: {shape:?}");

    // A turn to the right is staged: the photo is shown turned at once, and the file is as it was.
    window.press("R", &["command", "shift"]);
    window.there("1 pending change", "Button");
    let shape = wait_for("the turned picture", || {
        let shape = picture_in_cell(&window, "wide.jpg", "turned");
        tall(shape).then_some(shape)
    });
    assert!(tall(shape));
    assert_eq!(
        std::fs::read(&photo).unwrap(),
        original,
        "staging leaves the photo as it is"
    );
    // The larger view, beside the panel, shows it turned too.
    window.press("O", &["command"]);
    let shape = wait_for("the turned photo in the larger view", || {
        let shape = picture_in_view(&window, "larger-view");
        tall(shape).then_some(shape)
    });
    assert!(tall(shape));
    window.press("O", &["command"]);
    window.there("Photos", "List");

    // Write: the orientation is the next one, the picture data is the same, and the photo stays turned.
    window.click_at("Write Changed Metadata", "Button");
    window.there("No pending changes", "Button");
    let written = std::fs::read(&photo).unwrap();
    assert_eq!(
        jpeg::exif_facts(&written[written.windows(6).position(|w| w == b"Exif\0\0").unwrap() + 6..]).orientation,
        Some(6)
    );
    let scan = |bytes: &[u8]| bytes[bytes.windows(2).position(|w| w == [0xff, 0xda]).unwrap()..].to_vec();
    assert_eq!(scan(&written), scan(&original), "the picture data is the same");
    let shape = wait_for("the written photo turned", || {
        let shape = picture_in_cell(&window, "wide.jpg", "written");
        tall(shape).then_some(shape)
    });
    assert!(tall(shape));
    drop(window);

    // A new start shows it turned too, by its own orientation.
    let window = Window::open(place.path(), &state, &folder);
    window.there("No pending changes", "Button");
    let shape = wait_for("the photo turned after a new start", || {
        let shape = picture_in_cell(&window, "wide.jpg", "after-a-new-start");
        tall(shape).then_some(shape)
    });
    assert!(tall(shape));
}

/// Every element of a `tree` answer, the outermost first.
fn flat(elements: &Value, into: &mut Vec<Value>) {
    for element in elements.as_array().into_iter().flatten() {
        let mut said = element.clone();
        if let Some(said) = said.as_object_mut() {
            said.remove("children");
        }
        into.push(said);
        flat(&element["children"], into);
    }
}

#[test]
fn after_a_pending_change_is_deleted_the_tree_has_the_remaining_rows_only() {
    let place = tempfile::tempdir().unwrap();
    let (folder, state) = (place.path().join("photos"), place.path().join("state"));
    std::fs::create_dir(&folder).unwrap();
    let photos = synth::write_folder(&folder, 3, 0).unwrap();
    let names: Vec<&str> = photos
        .iter()
        .map(|p| p.file_name().unwrap().to_str().unwrap())
        .collect();

    // Each answer of the worker comes late, as from a store on a network share, where the deleted rows
    // could still be in the tree after the click was answered.
    let window = Window::open_slow(place.path(), &state, &folder, 300);
    window.click(&window.there(names[0], "ListBoxOption"));
    window.press("A", &["command"]);
    for name in &names {
        wait_for(&format!("{name} selected"), || {
            (window.one(name, "ListBoxOption")?["selected"] == json!(true)).then_some(())
        });
    }
    window.click_at(ENTRY, "TextInput");
    window.type_text("glacier");
    window.click_at("Change", "Button");
    // The keyword of three photos, each with its hierarchical one.
    window.click_at("6 pending changes", "Button");
    window.there("Pending Changes: 6 changes", "Label");

    // The rows of the page as the tree has them, with the page's own count, from one answer.
    let rows = |tree: &Value| -> (Vec<String>, Vec<String>) {
        let mut all = Vec::new();
        flat(&tree["elements"], &mut all);
        let label = |e: &Value| e["label"].as_str().unwrap_or_default().to_string();
        let titles = all
            .iter()
            .filter(|e| label(e).starts_with("Pending Changes: "))
            .map(label)
            .collect();
        let rows = all
            .iter()
            .filter(|e| e["role"] == json!("ListBoxOption") && label(e).contains(": "))
            .map(label)
            .collect();
        (titles, rows)
    };
    let (_, before) = rows(&window.call("tree", json!({})));
    assert_eq!(before.len(), 6, "{before:?}");

    let deleted = before[0].clone();
    window.click(&json!({ "label": deleted, "role": "ListBoxOption" }));
    window.enabled("Delete this change", "Button");
    let done = window.call("click", json!({ "label": "Delete this change", "role": "Button" }));
    assert_eq!(
        done,
        json!({ "done": true }),
        "the click is answered after the worker's answers"
    );
    // The very next answer, without waiting: the page has deleted the row, and the tree says so.
    let (titles, after) = rows(&window.call("tree", json!({})));
    eprintln!("RIGHT AFTER THE DELETE: {titles:?}; rows in the tree: {after:?}");
    assert_eq!(titles, ["Pending Changes: 5 changes"]);
    assert!(!after.contains(&deleted), "the deleted row is gone: {after:?}");
    assert_eq!(after.len(), 5, "{after:?}");
    assert!(after.iter().all(|row| before.contains(row)), "{after:?}");
    assert!(window.find(&deleted, "ListBoxOption").is_empty());
    assert_eq!(window.find("5 pending changes", "Button").len(), 1);
    let (titles, again) = rows(&window.call("tree", json!({})));
    assert_eq!((titles, again), (vec!["Pending Changes: 5 changes".to_string()], after));
    window.screenshot("pending-after-delete");
}
