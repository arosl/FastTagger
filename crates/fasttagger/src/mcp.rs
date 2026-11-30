//! MCP: the messages of a server that offers tools (JSON-RPC), over lines of a standard input and
//! output. It knows tools by their descriptions and calls the handler that it is given. FastTagger's server
//! for agents ([`crate::agent`]) is of every build and opens no port; only a `ui-test` build has the
//! way over HTTP too (`mcp_http.rs`), for the window.

use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The versions of the protocol that are spoken, the newest first.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// The longest line. A request that names 10,000 photos has about one megabyte.
const LONGEST: u64 = 16 * 1024 * 1024;
/// How many requests wait at most; whoever sends more waits.
const QUEUE: usize = 64;

/// What a tool answers with.
pub enum Content {
    Json(Value),
    /// A picture as PNG.
    Png(Vec<u8>),
}

/// What became of a call; nothing, where it was given up because it was cancelled. The error is said to
/// the agent as the tool's result.
pub type Answer = Result<Vec<Content>, String>;

pub struct Server {
    pub name: &'static str,
    /// What an agent should know before its first call.
    pub instructions: String,
    /// The tools with their names, descriptions and schemas, as `tools/list` has them.
    pub tools: Vec<Value>,
}

/// A call of a tool that there is.
pub struct Called<'a> {
    pub tool: &'a str,
    pub arguments: Value,
    /// The name that the agent's program gave itself when it connected; empty without one.
    pub client: &'a str,
    /// Nobody waits for the answer any more.
    pub stop: &'a AtomicBool,
    /// Tells the agent how far a long call has come: how many steps are done, of how many. It says
    /// nothing unless the agent asked for progress with a token in its request, and nothing once the call
    /// is cancelled.
    pub progress: &'a dyn Fn(u64, u64),
}

/// The notification that tells how far a request has come (MCP "progress": the token is the one that
/// the request carried, and `progress` only grows).
fn progress_notification(token: &Value, done: u64, total: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {
            "progressToken": token,
            "progress": done,
            "total": total,
            "message": format!("{done} of {total}"),
        },
    })
}

/// An argument that the tool does not have: a misspelt one must not be one that was left out.
pub fn check_arguments(tools: &[Value], name: &str, arguments: &Value) -> Result<(), String> {
    let given = arguments.as_object().ok_or("the arguments are an object")?;
    let tool = tools.iter().find(|tool| tool["name"] == name);
    let known = tool.and_then(|tool| tool["inputSchema"]["properties"].as_object());
    match given
        .keys()
        .find(|key| !known.is_some_and(|known| known.contains_key(*key)))
    {
        Some(key) => Err(format!("{name} has no argument {key:?}")),
        None => Ok(()),
    }
}

fn failed(id: &Value, code: i32, text: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } })
}

/// The answer to what is no JSON.
pub fn not_json() -> Value {
    failed(&Value::Null, -32700, "this is not JSON")
}

/// The answer to a JSON-RPC message; a notification has none. `call` is asked for a tool that there
/// is, with what was given to it.
pub fn answer(server: &Server, message: &Value, call: &mut dyn FnMut(&str, Value) -> Answer) -> Option<Value> {
    let id = message.get("id")?;
    let Some(method) = message["method"].as_str() else {
        return Some(failed(id, -32600, "a request has a method"));
    };
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = VERSIONS.iter().find(|known| **known == asked).unwrap_or(&VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": server.name, "version": env!("CARGO_PKG_VERSION") },
                "instructions": server.instructions,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": server.tools }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            if !server.tools.iter().any(|tool| tool["name"] == name) {
                return Some(failed(id, -32602, "there is no such tool"));
            }
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match call(name, arguments) {
                Ok(contents) => json!({ "content": contents.iter().map(shown).collect::<Vec<_>>() }),
                Err(why) => json!({ "content": [{ "type": "text", "text": why }], "isError": true }),
            }
        }
        _ => return Some(failed(id, -32601, "there is no such method")),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn shown(content: &Content) -> Value {
    match content {
        Content::Json(value) => json!({ "type": "text", "text": value.to_string() }),
        Content::Png(png) => json!({ "type": "image", "mimeType": "image/png", "data": base64(png) }),
    }
}

/// The requests that are not answered yet, by their IDs, each with its stop.
#[derive(Clone, Default)]
struct Waiting(Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>);

impl Waiting {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stop of a request that arrived. Two that wait under one ID have one stop.
    fn add(&self, id: &Value) -> Arc<AtomicBool> {
        Arc::clone(self.lock().entry(id.to_string()).or_default())
    }

    fn cancel(&self, id: &Value) {
        if let Some(stop) = self.lock().get(&id.to_string()) {
            stop.store(true, Ordering::SeqCst);
        }
    }

    fn done(&self, id: &Value) {
        self.lock().remove(&id.to_string());
    }
}

/// A line that arrived.
enum Line {
    Message(Value, Arc<AtomicBool>),
    NotJson,
}

/// Answers messages, one on each line, until the input ends and everything that arrived is answered.
/// The messages are read on a thread of their own, so that a call that takes long can be cancelled;
/// the calls are made here, one after the other. An error says why nobody can be answered any more.
pub fn lines(
    server: &Server,
    input: impl Read + Send + 'static,
    output: &mut dyn Write,
    call: &mut dyn FnMut(Called) -> Answer,
) -> std::io::Result<()> {
    let (sender, arrived) = sync_channel(QUEUE);
    let waiting = Waiting::default();
    let known = waiting.clone();
    std::thread::Builder::new()
        .name("mcp".to_string())
        .spawn(move || read_lines(input, &known, &sender))?;
    let mut client = String::new();
    // The progress of a call is written while the call runs, so the output is shared with the answers.
    let output = RefCell::new(output);
    for line in arrived {
        let said = match line {
            Line::NotJson => Some(not_json()),
            Line::Message(message, stop) => {
                if message["method"] == "initialize" {
                    let name = message["params"]["clientInfo"]["name"].as_str();
                    client = name.unwrap_or_default().to_string();
                }
                // Only an agent that gave a token is told how far a call has come.
                let token = message["params"]["_meta"]["progressToken"].clone();
                let told = std::cell::Cell::new(0_u64);
                let progress = |done: u64, total: u64| {
                    let asked = matches!(token, Value::String(_) | Value::Number(_));
                    if !asked || done <= told.get() || stop.load(Ordering::SeqCst) {
                        return;
                    }
                    told.set(done);
                    let mut output = output.borrow_mut();
                    let note = progress_notification(&token, done, total.max(done));
                    // Nobody reads what is written any more: the call is given up, and the answer that
                    // fails the same way ends the server.
                    if writeln!(output, "{note}").and_then(|()| output.flush()).is_err() {
                        stop.store(true, Ordering::SeqCst);
                    }
                };
                let mut given_up = false;
                let said = answer(server, &message, &mut |tool, arguments| {
                    // What was cancelled while it waited is not begun.
                    let made = if stop.load(Ordering::SeqCst) {
                        Ok(Vec::new())
                    } else {
                        call(Called {
                            tool,
                            arguments,
                            client: &client,
                            stop: &stop,
                            progress: &progress,
                        })
                    };
                    given_up = made.as_ref().is_ok_and(Vec::is_empty);
                    made
                });
                if let Some(id) = message.get("id") {
                    waiting.done(id);
                }
                // A call that went to its end all the same is answered: it may have changed something.
                said.filter(|_| !given_up)
            }
        };
        if let Some(said) = said {
            let mut output = output.borrow_mut();
            writeln!(output, "{said}")?;
            output.flush()?;
        }
    }
    Ok(())
}

fn read_lines(input: impl Read, waiting: &Waiting, messages: &SyncSender<Line>) {
    let mut input = BufReader::new(input);
    loop {
        let mut line = Vec::new();
        let read = input.by_ref().take(LONGEST).read_until(b'\n', &mut line);
        if line.is_empty() || read.is_err() {
            return;
        }
        // A line that is longer is read no further: where the next one begins is not known.
        let whole = line.ends_with(b"\n") || (line.len() as u64) < LONGEST;
        if whole && line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let message = match serde_json::from_slice::<Value>(&line) {
            Ok(message) if whole => message,
            _ => {
                if messages.send(Line::NotJson).is_err() || !whole {
                    return;
                }
                continue;
            }
        };
        if message["method"] == "notifications/cancelled" {
            waiting.cancel(&message["params"]["requestId"]);
            continue;
        }
        let stop = match message.get("id") {
            Some(id) => waiting.add(id),
            None => Arc::default(),
        };
        if messages.send(Line::Message(message, stop)).is_err() {
            return;
        }
    }
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let bits = group
            .iter()
            .enumerate()
            .fold(0_u32, |bits, (i, byte)| bits | u32::from(*byte) << (16 - 8 * i));
        for sign in 0..4 {
            if sign <= group.len() {
                text.push(char::from(SIGNS[(bits >> (18 - 6 * sign)) as usize & 63]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn server() -> Server {
        Server {
            name: "test",
            instructions: String::new(),
            tools: vec![json!({ "name": "say", "inputSchema": { "type": "object", "properties": { "text": {} } } })],
        }
    }

    pub(crate) fn call(tools: &[Value], tool: &str, arguments: &Value) -> Answer {
        check_arguments(tools, tool, arguments)?;
        match arguments["text"].as_str() {
            Some("png") => Ok(vec![Content::Png(vec![1, 2, 3, 4])]),
            Some(text) => Ok(vec![Content::Json(json!({ "said": text }))]),
            None => Err("what?".to_string()),
        }
    }

    fn ask(message: &Value) -> Option<Value> {
        let server = server();
        answer(&server, message, &mut |tool, arguments| {
            call(&server.tools, tool, &arguments)
        })
    }

    #[test]
    fn the_protocol_is_answered() {
        let request = |method: &str, params: Value| {
            ask(&json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })).unwrap()
        };
        let hello = request("initialize", json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(hello["id"], 7);
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        let hello = request("initialize", json!({ "protocolVersion": "1999-01-01" }));
        assert_eq!(hello["result"]["protocolVersion"], VERSIONS[0]);
        assert_eq!(request("tools/list", json!({}))["result"]["tools"][0]["name"], "say");
        let said = request("tools/call", json!({ "name": "say", "arguments": { "text": "x" } }));
        assert_eq!(said["result"]["content"][0]["text"], r#"{"said":"x"}"#);
        let png = request("tools/call", json!({ "name": "say", "arguments": { "text": "png" } }));
        assert_eq!(png["result"]["content"][0]["data"], "AQIDBA==");
        // What a tool refuses is its result, so that the agent reads why.
        let refused = request("tools/call", json!({ "name": "say" }));
        assert_eq!(refused["result"]["isError"], true);
        let misspelt = request("tools/call", json!({ "name": "say", "arguments": { "txet": "x" } }));
        assert_eq!(misspelt["result"]["isError"], true);
        assert_eq!(request("tools/call", json!({ "name": "no" }))["error"]["code"], -32602);
        assert_eq!(request("resources/list", json!({}))["error"]["code"], -32601);
        assert_eq!(
            ask(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })),
            None
        );
        assert_eq!(ask(&json!({ "id": 1 })).unwrap()["error"]["code"], -32600);
        assert_eq!(not_json()["error"]["code"], -32700);
    }

    /// What the lines are answered with, and the calls that were made.
    fn told(lines: Vec<u8>) -> (Vec<Value>, Vec<String>) {
        let server = server();
        let mut output = Vec::new();
        let mut calls = Vec::new();
        super::lines(&server, std::io::Cursor::new(lines), &mut output, &mut |called| {
            calls.push(format!("{}: {}", called.client, called.arguments));
            call(&server.tools, called.tool, &called.arguments)
        })
        .unwrap();
        let said = String::from_utf8(output).unwrap();
        let said = said.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        (said, calls)
    }

    fn says(id: u32, text: &str) -> String {
        let params = json!({ "name": "say", "arguments": { "text": text } });
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }).to_string()
    }

    #[test]
    fn each_line_is_answered_by_one_line_in_their_order() {
        let hello = json!({ "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "it" } } });
        let initialized = json!({ "method": "notifications/initialized" });
        // An empty line, a line end of Windows, and a last line without an end.
        let text = format!(
            "{hello}\r\n\n{initialized}\n{}\n{{\n{}",
            says(2, "a\nb"),
            says(3, "fjörd")
        );
        let (said, calls) = told(text.into_bytes());
        let ids: Vec<&Value> = said.iter().map(|said| &said["id"]).collect();
        assert_eq!(ids, [&json!(1), &json!(2), &Value::Null, &json!(3)]);
        assert_eq!(said[1]["result"]["content"][0]["text"], r#"{"said":"a\nb"}"#);
        assert_eq!(said[2]["error"]["code"], -32700);
        assert_eq!(calls, [r#"it: {"text":"a\nb"}"#, r#"it: {"text":"fjörd"}"#]);
    }

    #[test]
    fn a_line_without_an_end_is_not_read_for_ever() {
        let long = format!("{}\n{}\n", "x".repeat(LONGEST as usize + 1), says(1, "after"));
        let (said, calls) = told(long.into_bytes());
        assert_eq!(said.len(), 1);
        assert_eq!(said[0]["error"]["code"], -32700);
        assert!(calls.is_empty());
        // Bytes that are no text.
        let (said, _) = told(b"\xff\xfe\n".to_vec());
        assert_eq!(said[0]["error"]["code"], -32700);
    }

    /// Lines that a test gives out one by one.
    struct Fed(std::sync::mpsc::Receiver<String>, Vec<u8>);

    impl Read for Fed {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            if self.1.is_empty() {
                self.1 = self.0.recv().unwrap_or_default().into_bytes();
            }
            let count = into.len().min(self.1.len());
            into[..count].copy_from_slice(&self.1[..count]);
            self.1.drain(..count);
            Ok(count)
        }
    }

    #[test]
    fn what_is_cancelled_is_given_up_or_not_begun() {
        let server = server();
        let (feed, fed) = std::sync::mpsc::channel();
        feed.send(format!("{}\n", says(1, "long"))).unwrap();
        let mut output = Vec::new();
        let mut feed = Some(feed);
        let mut begun = Vec::new();
        super::lines(&server, Fed(fed, Vec::new()), &mut output, &mut |called| {
            let text = called.arguments["text"].as_str().unwrap().to_string();
            assert!(!called.stop.load(Ordering::SeqCst), "{text}");
            begun.push(text.clone());
            if let Some(feed) = feed.take() {
                // The call runs. Another one waits. Now both are cancelled, and one that nobody made.
                feed.send(format!("{}\n", says(2, "waits"))).unwrap();
                for id in [7, 2, 1] {
                    let cancel = json!({ "method": "notifications/cancelled", "params": { "requestId": id } });
                    feed.send(format!("{cancel}\n")).unwrap();
                }
                for (id, text) in [(3, "next"), (4, "goes on")] {
                    feed.send(format!("{}\n", says(id, text))).unwrap();
                }
                let since = std::time::Instant::now();
                while !called.stop.load(Ordering::SeqCst) {
                    assert!(since.elapsed().as_secs() < 60, "the call is cancelled");
                    std::thread::yield_now();
                }
                return Ok(Vec::new());
            }
            if text == "goes on" {
                // Cancelled, and at its end all the same.
                called.stop.store(true, Ordering::SeqCst);
            }
            call(&server.tools, called.tool, &called.arguments)
        })
        .unwrap();
        assert_eq!(begun, ["long", "next", "goes on"]);
        let said = String::from_utf8(output).unwrap();
        let ids: Vec<Value> = said
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["id"].take())
            .collect();
        assert_eq!(ids, [3, 4]);
    }

    /// A call with or without a token, which tells its progress and then lets the test decide whether it
    /// is cancelled in between.
    fn walked(token: Option<Value>, cancel_after: Option<u64>) -> Vec<Value> {
        let server = server();
        let mut params = json!({ "name": "say", "arguments": { "text": "walk" } });
        if let Some(token) = token {
            params["_meta"] = json!({ "progressToken": token });
        }
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let cancel = json!({ "method": "notifications/cancelled", "params": { "requestId": 1 } });
        let (feed, fed) = std::sync::mpsc::channel();
        feed.send(format!("{request}\n")).unwrap();
        let mut output = Vec::new();
        let mut feed = Some(feed);
        super::lines(&server, Fed(fed, Vec::new()), &mut output, &mut |called| {
            // 1, 2, 2 again (not more than before), 3, 4 of 3 (a total is never less than the steps).
            for done in [1, 2, 2, 3, 4] {
                (called.progress)(done, 3);
                if Some(done) == cancel_after {
                    feed.as_ref().unwrap().send(format!("{cancel}\n")).unwrap();
                    let since = std::time::Instant::now();
                    while !called.stop.load(Ordering::SeqCst) {
                        assert!(since.elapsed().as_secs() < 60, "the call is cancelled");
                        std::thread::yield_now();
                    }
                }
            }
            // The input ends with the call.
            feed = None;
            if called.stop.load(Ordering::SeqCst) {
                return Ok(Vec::new());
            }
            Ok(vec![Content::Json(json!({ "said": "walked" }))])
        })
        .unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn progress_is_told_to_an_agent_that_asked_for_it_and_stops_when_it_cancels() {
        // Without a token, or with one that is no token, nothing but the answer.
        for token in [None, Some(json!(null)), Some(json!({ "a": 1 }))] {
            let said = walked(token, None);
            assert_eq!(said.len(), 1, "{said:?}");
            assert_eq!(said[0]["id"], 1);
        }
        // With one, each step that goes further, with the token as it was given; then the answer.
        for token in [json!("t-1"), json!(7)] {
            let said = walked(Some(token.clone()), None);
            let steps: Vec<(&Value, &Value, &Value)> = said[..said.len() - 1]
                .iter()
                .map(|note| {
                    assert_eq!(note["method"], "notifications/progress");
                    assert_eq!(note.get("id"), None);
                    assert_eq!(note["params"]["progressToken"], token);
                    (
                        &note["params"]["progress"],
                        &note["params"]["total"],
                        &note["params"]["message"],
                    )
                })
                .collect();
            assert_eq!(
                steps,
                [
                    (&json!(1), &json!(3), &json!("1 of 3")),
                    (&json!(2), &json!(3), &json!("2 of 3")),
                    (&json!(3), &json!(3), &json!("3 of 3")),
                    (&json!(4), &json!(4), &json!("4 of 4")),
                ]
            );
            assert_eq!(said.last().unwrap()["id"], 1);
        }
        // Cancelled after the second step: nothing more is told, and the call is given up unanswered.
        let said = walked(Some(json!("t")), Some(2));
        let told: Vec<&Value> = said.iter().map(|note| &note["params"]["progress"]).collect();
        assert_eq!(told, [&json!(1), &json!(2)]);
        assert!(said.iter().all(|note| note["method"] == "notifications/progress"));
    }

    #[test]
    fn an_agent_that_is_gone_ends_the_server() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let server = server();
        let two = format!("{}\n{}\n", says(1, "a"), says(2, "b"));
        let mut calls = 0;
        let ended = super::lines(&server, std::io::Cursor::new(two), &mut Closed, &mut |called| {
            calls += 1;
            call(&server.tools, called.tool, &called.arguments)
        });
        assert_eq!(ended.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(calls, 1);
    }
}
