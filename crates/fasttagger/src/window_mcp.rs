//! The window through MCP, for tests by agents (a `ui-test` build only; SPEC.md §12.4): an egui
//! plugin that says what a screen reader would be told, and that puts in the events that a user's mouse
//! and keyboard make. It calls nothing of the application, so nothing can be done through it that a
//! user of the window cannot do, and it works the same in a real window and without a display
//! ([`crate::headless`]).
//!
//! One call at a time. It begins with a frame without input, so that it sees the window as it is; its
//! events come in the frames after that, and its answer when the window has nothing more to draw
//! because of them (or after [`SETTLE`]: a wheel may turn) and has drawn the answers of the worker to
//! them (at most [`WORK`]). The application says at the end of each frame whether it waits for its
//! worker ([`waits_for_its_work`]); that is all that the plugin learns of it.
//!
//! A click, a drag or a key gives the window the keyboard, as a user's click into a window or keys typed
//! into it find it there: egui gives no widget the keys of a window that the system does not
//! give the keyboard to, and the agent's own terminal has it. The window keeps it until the system says
//! that it gives or takes the keyboard. The system's own focus is not moved: the window does not come to
//! the front of the desktop that the tests run on.

use crate::mcp::{self, Content};
use crate::mcp_http::{self, Port};
use accesskit_consumer::{NodeRef, Tree};
use eframe::egui::accesskit::{Action, ActionData, ActionRequest, NodeId, Role, Toggled, TreeId, TreeUpdate};
use eframe::egui::{
    ColorImage, Context, Event, FullOutput, Id, Key, Modifiers, MouseWheelSource, MouseWheelUnit, Plugin,
    PointerButton, Pos2, RawInput, Rect, TouchPhase, Vec2, ViewportCommand, ViewportId, pos2, vec2,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a call waits for a window that goes on drawing.
const SETTLE: Duration = Duration::from_millis(400);
/// How long a call waits for the work that its input started, such as a deleted change. It is
/// well under [`ANSWER`]: a long write is answered while it goes on, and says so.
const WORK: Duration = Duration::from_secs(15);
/// How often a window that waits for its work looks again, also where the work ends without an answer.
const LOOK_AGAIN: Duration = Duration::from_millis(20);
/// How long an agent waits for the window at all.
const ANSWER: Duration = Duration::from_secs(30);

const INSTRUCTIONS: &str = "\
This is the window of FastTagger in a test build, on disposable photos. Elements are found by role and \
accessible label, as a screen reader finds them; only what is on screen exists. `tree` shows everything, `find` \
some elements. Input goes to the window as the mouse and keyboard of a user would send it. An input is answered \
when the window has done and drawn the work that it started. The answer waits 15 seconds at most. An answer with \
\"working\": true says that the window still works. Ask again with `find` until what you expect is there.";

/// What is said to a tool. Which of it a tool takes is in its schema.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Arguments {
    id: Option<String>,
    label: Option<String>,
    contains: Option<String>,
    role: Option<String>,
    nth: Option<usize>,
    x: Option<f32>,
    y: Option<f32>,
    to: Option<Box<Arguments>>,
    dx: f32,
    dy: f32,
    button: Button,
    count: Option<usize>,
    modifiers: Vec<Modifier>,
    key: String,
    text: String,
    action: String,
    value: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Modifier {
    Ctrl,
    Shift,
    Alt,
    /// Ctrl, or Cmd on macOS.
    Command,
}

impl Button {
    fn egui(self) -> PointerButton {
        match self {
            Button::Left => PointerButton::Primary,
            Button::Right => PointerButton::Secondary,
            Button::Middle => PointerButton::Middle,
        }
    }
}

fn held(modifiers: &[Modifier]) -> Modifiers {
    let mac = cfg!(target_os = "macos");
    let has = |modifier| modifiers.contains(&modifier);
    let command = has(Modifier::Command) || (!mac && has(Modifier::Ctrl));
    Modifiers {
        alt: has(Modifier::Alt),
        ctrl: has(Modifier::Ctrl) || (!mac && command),
        shift: has(Modifier::Shift),
        mac_cmd: mac && command,
        command,
    }
}

fn tools() -> Vec<Value> {
    // An element, or a place.
    let target = json!({
        "label": { "type": "string", "description": "The element's accessible label, whole." },
        "contains": { "type": "string", "description": "A part of the label." },
        "role": { "type": "string", "description": "The element's role: Button, TextInput, CheckBox, Label, ListBoxOption (a photo), TreeItem, …" },
        "nth": { "type": "integer", "minimum": 0, "description": "Which of several, from 0 in the order of the tree. Without it there must be one." },
        "id": { "type": "string", "description": "The id that tree or find gave; instead of a label and a role." },
        "x": { "type": "number", "description": "With y, instead of an element: a place in the window, in points." },
        "y": { "type": "number" },
    });
    let modifiers =
        json!({ "type": "array", "items": { "type": "string", "enum": ["ctrl", "shift", "alt", "command"] } });
    let tool = |name: &str, description: &str, base: Option<&Value>, more: Value, required: &[&str]| {
        let mut properties = base.and_then(Value::as_object).cloned().unwrap_or_default();
        properties.extend(more.as_object().cloned().unwrap_or_default());
        json!({
            "name": name,
            "description": description,
            "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
        })
    };
    vec![
        tool(
            "tree",
            "Everything on screen with its ids, roles, labels, values, states and places (in points), as a tree.",
            None,
            json!({}),
            &[],
        ),
        tool(
            "find",
            "The elements with this label and role, as they are now. The answer may be empty.",
            Some(&target),
            json!({}),
            &[],
        ),
        tool(
            "click",
            "Moves the pointer to the middle of the element, presses and releases. An element that is disabled, or \
             that the pointer does not reach there, is refused.",
            Some(&target),
            json!({
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "count": { "type": "integer", "minimum": 1, "maximum": 3, "description": "2 is a double click." },
                "modifiers": modifiers,
            }),
            &[],
        ),
        tool("hover", "Moves the pointer there.", Some(&target), json!({}), &[]),
        tool(
            "drag",
            "Presses the left button there, moves the pointer in steps to `to`, and releases.",
            Some(&target),
            json!({ "to": { "type": "object", "properties": target, "additionalProperties": false } }),
            &["to"],
        ),
        tool(
            "scroll",
            "Moves the pointer there and turns the wheel by so many points. A positive dy shows what is below, and a \
             positive dx what is to the right.",
            Some(&target),
            json!({ "dx": { "type": "number" }, "dy": { "type": "number" } }),
            &[],
        ),
        tool(
            "press_key",
            "Presses and releases a key: Enter, Escape, Tab, Space, Backspace, Delete, ArrowDown, PageDown, Home, F5, A, …",
            None,
            json!({
                "key": { "type": "string" },
                "modifiers": modifiers,
                "count": { "type": "integer", "minimum": 1, "maximum": 100 },
            }),
            &["key"],
        ),
        tool(
            "type_text",
            "Types the text, sign by sign, into what has the keyboard (click an entry box first). A line break is the \
             Enter key, a tab is the Tab key.",
            None,
            json!({ "text": { "type": "string" } }),
            &["text"],
        ),
        tool(
            "accessibility_action",
            "Does what a screen reader does, without the pointer.",
            Some(&target),
            json!({
                "action": { "type": "string", "enum": ["click", "focus", "increment", "decrement", "set_value", "replace_selected_text", "scroll_into_view"] },
                "value": { "type": "string", "description": "For set_value and replace_selected_text." },
            }),
            &["action"],
        ),
        tool("screenshot", "The window as a picture (PNG).", None, json!({}), &[]),
    ]
}

/// Lets agents use the window of `ctx` through the port.
pub fn attach(ctx: &Context, listener: Port) -> std::io::Result<()> {
    let (sender, calls) = channel();
    ctx.add_plugin(WindowMcp::new(calls));
    let (ctx, sender, known) = (ctx.clone(), Mutex::new(sender), tools());
    mcp_http::serve(
        listener,
        mcp::Server {
            name: "fasttagger-window",
            instructions: INSTRUCTIONS.to_string(),
            tools: tools(),
        },
        Box::new(move |tool, arguments| {
            mcp::check_arguments(&known, tool, &arguments)?;
            Ok(vec![call(&ctx, &sender, tool, arguments)?])
        }),
    )
}

/// Asks the window, on the thread of a connection, and waits for its answer.
fn call(ctx: &Context, calls: &Mutex<Sender<Asked>>, tool: &str, arguments: Value) -> Result<Content, String> {
    let arguments: Arguments = serde_json::from_value(arguments).map_err(|e| e.to_string())?;
    let (reply, answer) = sync_channel(1);
    let asked = Asked {
        tool: tool.to_string(),
        arguments,
        reply,
    };
    let sent = calls.lock().map_err(|_| "the server has failed")?.send(asked);
    sent.map_err(|_| "the window is gone")?;
    wake(ctx);
    match answer.recv_timeout(ANSWER).map_err(|_| "the window did not answer")?? {
        Answer::Json(value) => Ok(Content::Json(value)),
        Answer::Picture(picture) => Ok(Content::Png(png(&picture)?)),
    }
}

/// Whether the application waits for work that changes what it shows, as it said in its last frame.
#[derive(Clone, Copy)]
struct Working(bool);

fn working_id() -> Id {
    Id::unique("fasttagger window MCP: the window works")
}

/// The application says, at the end of each frame, whether it still waits for work that changes what it
/// shows: the answers of its worker. An input is answered only when that work is drawn, so that
/// what the next call reads is what the input did. It calls nothing of the application.
pub(crate) fn waits_for_its_work(ctx: &Context, working: bool) {
    ctx.data_mut(|data| data.insert_temp(working_id(), Working(working)));
}

/// Asks for a frame, also of a window that nobody sees.
fn wake(ctx: &Context) {
    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::RequestPaintWhileHidden);
}

fn png(picture: &ColorImage) -> Result<Vec<u8>, String> {
    let size = |n: usize| u32::try_from(n).map_err(|_| "the picture is too large".to_string());
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, size(picture.size[0])?, size(picture.size[1])?);
    encoder.set_color(png::ColorType::Rgb);
    let pixels: Vec<u8> = picture.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&pixels))
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

enum Answer {
    Json(Value),
    Picture(Arc<ColorImage>),
}

/// A call on its way to the window.
struct Asked {
    tool: String,
    arguments: Arguments,
    reply: SyncSender<Result<Answer, String>>,
}

/// The call that is being answered.
struct Running {
    asked: Asked,
    stage: Stage,
}

enum Stage {
    /// The next frame shows the window as it is.
    Look,
    /// What is still to be put in, a step with each frame.
    Act(VecDeque<Step>),
    /// The input is in: the answer comes when the window has done what it started and drawn it.
    Settle {
        drawn_by: Instant,
        worked_by: Instant,
    },
    Picture(Arc<Mutex<Option<Arc<ColorImage>>>>),
}

/// What is put in with one frame.
enum Step {
    Events(Vec<Event>),
    /// The button goes down and up at a place, or at an element where the pointer is.
    Click(Place, PointerButton, Modifiers),
    Command(ViewportCommand),
}

#[derive(Clone, Copy)]
struct Place {
    at: Pos2,
    /// Whose middle this was when the call began.
    element: Option<NodeId>,
}

/// The plugin.
struct WindowMcp {
    calls: Mutex<Receiver<Asked>>,
    running: Option<Running>,
    seen: Seen,
    /// A call gave the window the keyboard; what the system said of it then.
    given: Option<bool>,
}

/// Whether input of this tool finds the keyboard in the window, as a user's does: a click or a drag goes
/// into the window, keys are typed into it. Pointing, the wheel and a screen reader's actions do not.
fn gives_the_keyboard(tool: &str) -> bool {
    matches!(tool, "click" | "drag" | "press_key" | "type_text")
}

impl Plugin for WindowMcp {
    fn debug_name(&self) -> &'static str {
        "fasttagger window MCP"
    }

    fn setup(&mut self, ctx: &Context) {
        // As a screen reader asks for it.
        ctx.enable_accesskit();
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        if self.running.is_none()
            && let Ok(calls) = self.calls.get_mut()
            && let Ok(asked) = calls.try_recv()
        {
            let stage = Stage::Look;
            self.running = Some(Running { asked, stage });
        }
        // The system gave the keyboard to the window or took it: from now on it decides again.
        if self.given.is_some_and(|system| system != input.focused) {
            self.given = None;
        }
        if let Some(running) = &self.running
            && matches!(running.stage, Stage::Act(_))
            && gives_the_keyboard(&running.asked.tool)
        {
            self.given.get_or_insert(input.focused);
        }
        if self.given.is_some() {
            input.focused = true;
        }
        if let Some(running) = &mut self.running
            && let Stage::Act(steps) = &mut running.stage
        {
            let put = match steps.pop_front() {
                None => Ok(()),
                Some(Step::Events(events)) => {
                    input.events.extend(events);
                    Ok(())
                }
                Some(Step::Command(command)) => {
                    ctx.send_viewport_cmd_to(ViewportId::ROOT, command);
                    Ok(())
                }
                Some(Step::Click(place, button, modifiers)) => self.seen.reached(ctx, place).map(|()| {
                    let press = |pressed| Event::PointerButton {
                        pos: place.at,
                        button,
                        pressed,
                        modifiers,
                    };
                    input.events.extend([press(true), press(false)]);
                }),
            };
            let done = steps.is_empty();
            match put {
                Ok(()) if done => {
                    running.stage = Stage::Settle {
                        drawn_by: Instant::now() + SETTLE,
                        worked_by: Instant::now() + WORK,
                    }
                }
                Ok(()) => {}
                Err(why) => {
                    let modifiers = Event::ModifiersChanged(Modifiers::NONE);
                    input.events.push(modifiers);
                    self.finish(ctx, Err(why));
                }
            }
        }
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut FullOutput) {
        let Some(running) = &mut self.running else {
            return;
        };
        if let Some(update) = &output.platform_output.accesskit_update {
            self.seen = Seen::new(update, output.pixels_per_point, ctx.content_rect());
        }
        let idle = output
            .viewport_output
            .values()
            .all(|viewport| viewport.repaint_delay != Duration::ZERO);
        let answer = match &mut running.stage {
            Stage::Look => match self.seen.begin(ctx, &running.asked) {
                Ok(Begun::Answer(value)) => Some(Ok(Answer::Json(value))),
                Ok(Begun::Goes(stage)) => {
                    running.stage = stage;
                    None
                }
                Err(why) => Some(Err(why)),
            },
            Stage::Act(_) => None,
            Stage::Settle { drawn_by, worked_by } => {
                let now = Instant::now();
                // What the application said at the end of this frame, after what the input made it send.
                let working = ctx
                    .data(|data| data.get_temp::<Working>(working_id()))
                    .is_some_and(|w| w.0);
                if working && now < *worked_by {
                    // What the answers change is drawn in its own time after them.
                    *drawn_by = now + SETTLE;
                    ctx.request_repaint_after(LOOK_AGAIN);
                    None
                } else if idle || now > *drawn_by {
                    // At the limit the agent is told that the window still works.
                    let said = if working {
                        json!({ "done": true, "working": true })
                    } else {
                        json!({ "done": true })
                    };
                    Some(Ok(Answer::Json(said)))
                } else {
                    None
                }
            }
            Stage::Picture(arrived) => {
                let arrived = arrived.lock().ok().and_then(|mut arrived| arrived.take());
                arrived.map(|picture| Ok(Answer::Picture(picture)))
            }
        };
        match (&running.stage, answer) {
            (_, Some(answer)) => self.finish(ctx, answer),
            // A window with something to draw goes on by itself, and one that asks for another frame
            // is never seen to end.
            (Stage::Settle { .. }, None) => {}
            // It makes the window look when it arrives.
            (Stage::Picture(_), None) => {}
            (Stage::Look | Stage::Act(_), None) => wake(ctx),
        }
    }
}

impl WindowMcp {
    fn new(calls: Receiver<Asked>) -> WindowMcp {
        WindowMcp {
            calls: Mutex::new(calls),
            running: None,
            seen: Seen::default(),
            given: None,
        }
    }

    fn finish(&mut self, ctx: &Context, answer: Result<Answer, String>) {
        if let Some(running) = self.running.take() {
            // Whoever does not wait any more needs no answer.
            let _ = running.asked.reply.send(answer);
        }
        // Another call may wait.
        wake(ctx);
    }
}

/// What a call begins with, once the window was seen.
enum Begun {
    Answer(Value),
    Goes(Stage),
}

/// An element as a screen reader is told of it.
struct Element {
    id: NodeId,
    role: Role,
    label: Option<String>,
    disabled: bool,
    rect: Option<Rect>,
    /// All of it, for the agent.
    says: Map<String, Value>,
    /// The elements in it, by their places in [`Seen::elements`].
    children: Vec<usize>,
}

/// The window as it was drawn last.
#[derive(Default)]
struct Seen {
    /// In the order of the tree, the outermost first.
    elements: Vec<Element>,
    outermost: Vec<usize>,
    screen: Option<Rect>,
    pixels_per_point: f32,
}

impl Seen {
    fn new(update: &TreeUpdate, pixels_per_point: f32, screen: Rect) -> Seen {
        let tree = Tree::new(update.clone(), true);
        let mut seen = Seen {
            elements: Vec::new(),
            outermost: Vec::new(),
            screen: Some(screen),
            pixels_per_point,
        };
        seen.outermost = seen.add(tree.state().root());
        seen
    }

    /// Adds the element with what is in it, and gives its place; what has no name and no use of its
    /// own is left out, and gives the places of what is in it.
    fn add(&mut self, node: NodeRef<'_>) -> Vec<usize> {
        if node.is_hidden() || node.role() == Role::TextRun {
            return Vec::new();
        }
        // A text is what it says, unless something else is its label.
        let label = node
            .label()
            .or_else(|| node.value().filter(|_| node.role() == Role::Label));
        let label = label.filter(|label| !label.is_empty());
        let plain = matches!(node.role(), Role::GenericContainer | Role::Unknown) && label.is_none();
        let place = (!plain).then_some(self.elements.len());
        if place.is_some() {
            self.elements.push(element(&node, label, self.pixels_per_point));
        }
        let mut children = Vec::new();
        for child in node.children() {
            children.extend(self.add(child));
        }
        let Some(place) = place else {
            return children;
        };
        self.elements[place].children = children;
        vec![place]
    }

    fn branch(&self, place: usize) -> Value {
        let element = &self.elements[place];
        let mut says = element.says.clone();
        if !element.children.is_empty() {
            let children: Vec<Value> = element.children.iter().map(|child| self.branch(*child)).collect();
            says.insert("children".to_string(), Value::Array(children));
        }
        Value::Object(says)
    }

    /// The elements that the arguments name.
    fn find(&self, wanted: &Arguments) -> Result<Vec<&Element>, String> {
        if wanted.x.is_some() || wanted.y.is_some() {
            return Err("a place is no element".to_string());
        }
        let id = match &wanted.id {
            Some(id) => Some(NodeId(id.parse().map_err(|_| format!("{id:?} is no id"))?)),
            None => None,
        };
        if id.is_none() && wanted.label.is_none() && wanted.contains.is_none() && wanted.role.is_none() {
            return Err("name an element by its label, a part of it, its role or its id".to_string());
        }
        let is = |element: &&Element| {
            let label = element.label.as_deref().unwrap_or_default();
            id.is_none_or(|id| element.id == id)
                && wanted.label.as_ref().is_none_or(|text| label == text)
                && wanted
                    .contains
                    .as_ref()
                    .is_none_or(|text| label.contains(text.as_str()))
                && wanted.role.as_ref().is_none_or(|role| is_role(element.role, role))
        };
        let found: Vec<&Element> = self.elements.iter().filter(is).collect();
        Ok(match wanted.nth {
            Some(nth) => found.into_iter().skip(nth).take(1).collect(),
            None => found,
        })
    }

    /// The one element that the arguments name.
    fn one(&self, wanted: &Arguments) -> Result<&Element, String> {
        match self.find(wanted)?.as_slice() {
            [] => Err("there is no such element on screen".to_string()),
            [one] => Ok(one),
            many => {
                let says: Vec<Value> = many.iter().map(|e| Value::Object(e.says.clone())).collect();
                let says = Value::Array(says);
                Err(format!(
                    "there are {} such elements; say which by nth or id: {says}",
                    many.len()
                ))
            }
        }
    }

    /// The place that the arguments name, by an element or by its coordinates.
    fn place(&self, wanted: &Arguments) -> Result<Place, String> {
        let place = match (wanted.x, wanted.y) {
            (Some(x), Some(y)) => Place {
                at: pos2(x, y),
                element: None,
            },
            (None, None) => {
                let element = self.one(wanted)?;
                Place {
                    at: element.rect.ok_or("the element has no place")?.center(),
                    element: Some(element.id),
                }
            }
            _ => return Err("a place has an x and a y".to_string()),
        };
        if self.screen.is_some_and(|screen| screen.contains(place.at)) {
            Ok(place)
        } else {
            Err("this place is not on screen".to_string())
        }
    }

    /// Whether a click at this place reaches the element that it is for. The pointer is there.
    fn reached(&self, ctx: &Context, place: Place) -> Result<(), String> {
        let Some(id) = place.element else {
            return Ok(());
        };
        let Some(element) = self.elements.iter().find(|element| element.id == id) else {
            return Err("the element has just gone; it was not clicked".to_string());
        };
        if element.disabled {
            return Err("the element is disabled; it was not clicked".to_string());
        }
        let under =
            ctx.interaction_snapshot(|now| now.contains_pointer.iter().any(|id| id.accesskit_id() == element.id));
        if under {
            Ok(())
        } else {
            Err("something else is in front of the element, or it is scrolled away; it was not clicked".to_string())
        }
    }

    fn begin(&self, ctx: &Context, asked: &Asked) -> Result<Begun, String> {
        let a = &asked.arguments;
        let steps = match asked.tool.as_str() {
            "tree" => {
                let size = self.screen.map_or(Vec2::ZERO, |screen| screen.size());
                return Ok(Begun::Answer(json!({
                    "width": size.x,
                    "height": size.y,
                    "pixels_per_point": self.pixels_per_point,
                    "elements": self.outermost.iter().map(|place| self.branch(*place)).collect::<Vec<Value>>(),
                })));
            }
            "find" => {
                let found: Vec<Value> = self.find(a)?.iter().map(|e| Value::Object(e.says.clone())).collect();
                return Ok(Begun::Answer(json!({ "elements": found })));
            }
            "screenshot" => {
                let arrived = Arc::new(Mutex::new(None));
                let (place, window) = (Arc::clone(&arrived), ctx.clone());
                ctx.request_screenshot(move |picture| {
                    if let Ok(mut place) = place.lock() {
                        *place = Some(picture);
                    }
                    wake(&window);
                });
                return Ok(Begun::Goes(Stage::Picture(arrived)));
            }
            "hover" => vec![Step::Events(vec![Event::PointerMoved(self.place(a)?.at)])],
            "click" => self.click(a)?,
            "drag" => self.drag(a)?,
            "scroll" => {
                let wheel = Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    // egui's delta is how the content moves.
                    delta: vec2(-a.dx, -a.dy),
                    phase: TouchPhase::Move,
                    source: MouseWheelSource::Unknown,
                    modifiers: Modifiers::NONE,
                };
                vec![
                    Step::Events(vec![Event::PointerMoved(self.place(a)?.at)]),
                    Step::Events(vec![wheel]),
                ]
            }
            "press_key" => press_key(a)?,
            "type_text" => a.text.chars().map(typed).collect(),
            "accessibility_action" => vec![Step::Events(vec![self.action(a)?])],
            other => return Err(format!("{other} is not known to the window")),
        };
        Ok(Begun::Goes(Stage::Act(steps.into())))
    }

    fn click(&self, a: &Arguments) -> Result<Vec<Step>, String> {
        let place = self.place(a)?;
        let modifiers = held(&a.modifiers);
        let mut steps = vec![Step::Events(vec![
            Event::PointerMoved(place.at),
            Event::ModifiersChanged(modifiers),
        ])];
        for _ in 0..a.count.unwrap_or(1).clamp(1, 3) {
            steps.push(Step::Click(place, a.button.egui(), modifiers));
        }
        steps.push(Step::Events(vec![Event::ModifiersChanged(Modifiers::NONE)]));
        Ok(steps)
    }

    fn drag(&self, a: &Arguments) -> Result<Vec<Step>, String> {
        const MOVES: u8 = 8;
        let from = self.place(a)?.at;
        let to = self.place(a.to.as_deref().ok_or("a drag has an end")?)?.at;
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut steps = vec![
            Step::Events(vec![Event::PointerMoved(from)]),
            Step::Events(vec![button(from, true)]),
        ];
        for i in 1..=MOVES {
            let at = from.lerp(to, f32::from(i) / f32::from(MOVES));
            steps.push(Step::Events(vec![Event::PointerMoved(at)]));
        }
        steps.push(Step::Events(vec![button(to, false)]));
        Ok(steps)
    }

    /// What a screen reader asks of an element.
    fn action(&self, a: &Arguments) -> Result<Event, String> {
        let element = self.one(a)?;
        let action = match a.action.as_str() {
            "click" => Action::Click,
            "focus" => Action::Focus,
            "increment" => Action::Increment,
            "decrement" => Action::Decrement,
            "set_value" => Action::SetValue,
            "replace_selected_text" => Action::ReplaceSelectedText,
            "scroll_into_view" => Action::ScrollIntoView,
            other => return Err(format!("{other:?} is no action")),
        };
        let numeric = matches!(element.role, Role::Slider | Role::SpinButton | Role::Splitter);
        let data = match &a.value {
            None => None,
            Some(value) if numeric => {
                let value = value.parse().map_err(|_| "the value of this element is a number")?;
                Some(ActionData::NumericValue(value))
            }
            Some(value) => Some(ActionData::Value(value.as_str().into())),
        };
        Ok(Event::AccessKitActionRequest(ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: element.id,
            data,
        }))
    }
}

/// Whether `role` is the name of this role, however its letters are written.
fn is_role(is: Role, role: &str) -> bool {
    format!("{is:?}").eq_ignore_ascii_case(role)
}

fn element(node: &NodeRef<'_>, label: Option<String>, pixels_per_point: f32) -> Element {
    let (id, _) = node.locate();
    let mut says = Map::new();
    let mut say = |name: &str, value: Value| {
        says.insert(name.to_string(), value);
    };
    say("id", json!(id.0.to_string()));
    say("role", json!(format!("{:?}", node.role())));
    if let Some(label) = &label {
        say("label", json!(label));
    }
    // The value of a text input is there also when it is empty.
    if let Some(value) = node.value().or_else(|| node.is_text_input().then(String::new))
        && label.as_ref() != Some(&value)
    {
        say("value", json!(value));
    }
    if let Some(value) = node.numeric_value() {
        say("numeric_value", json!(value));
    }
    if let Some(text) = node.description() {
        say("description", json!(text));
    }
    let disabled = node.is_disabled();
    say("enabled", json!(!disabled));
    match node.toggled() {
        Some(Toggled::True) => say("checked", json!(true)),
        Some(Toggled::False) => say("checked", json!(false)),
        Some(Toggled::Mixed) => say("checked", json!("mixed")),
        None => {}
    }
    if let Some(selected) = node.is_selected() {
        say("selected", json!(selected));
    }
    if node.is_focused() {
        say("focused", json!(true));
    }
    let rect = node.bounding_box().map(|rect| {
        let point = |x: f64, y: f64| pos2(x as f32, y as f32) / pixels_per_point.max(f32::EPSILON);
        Rect::from_min_max(point(rect.x0, rect.y0), point(rect.x1, rect.y1))
    });
    if let Some(rect) = rect {
        for (name, value) in [
            ("x", rect.left()),
            ("y", rect.top()),
            ("width", rect.width()),
            ("height", rect.height()),
        ] {
            say(name, json!(value.round()));
        }
    }
    Element {
        id,
        role: node.role(),
        label,
        disabled,
        rect,
        says,
        children: Vec::new(),
    }
}

fn key_event(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

fn press_key(a: &Arguments) -> Result<Vec<Step>, String> {
    let key = Key::from_name(&a.key).ok_or_else(|| format!("{:?} is no key", a.key))?;
    let modifiers = held(&a.modifiers);
    let mut steps = vec![Step::Events(vec![Event::ModifiersChanged(modifiers)])];
    for _ in 0..a.count.unwrap_or(1).clamp(1, 100) {
        // What the window's own shell makes of these keys.
        let command = match key {
            Key::C if modifiers.command_only() => Some(ViewportCommand::RequestCopy),
            Key::X if modifiers.command_only() => Some(ViewportCommand::RequestCut),
            Key::V if modifiers.command_only() => Some(ViewportCommand::RequestPaste),
            _ => None,
        };
        match command {
            Some(command) => steps.push(Step::Command(command)),
            None => steps.extend([true, false].map(|pressed| Step::Events(vec![key_event(key, pressed, modifiers)]))),
        }
    }
    steps.push(Step::Events(vec![Event::ModifiersChanged(Modifiers::NONE)]));
    Ok(steps)
}

/// A sign as a keyboard sends it: its key, where it has one, and the text.
fn typed(sign: char) -> Step {
    let key = match sign {
        '\n' | '\r' => Some(Key::Enter),
        '\t' => Some(Key::Tab),
        _ => Key::from_name(&sign.to_uppercase().to_string()),
    };
    let modifiers = Modifiers {
        shift: sign.is_uppercase(),
        ..Modifiers::NONE
    };
    let mut events = Vec::new();
    events.extend(key.map(|key| key_event(key, true, modifiers)));
    if !sign.is_control() {
        events.push(Event::Text(sign.to_string()));
    }
    events.extend(key.map(|key| key_event(key, false, modifiers)));
    Step::Events(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Id, Sense};

    /// A window with one widget that has the keyboard and counts the Delete keys that it gets, as the grid
    /// of the photos takes them only while it has the keyboard (`Response::has_focus`).
    struct Window {
        ctx: Context,
        calls: Sender<Asked>,
        deletes: usize,
        has_focus: bool,
    }

    impl Window {
        fn new() -> Window {
            let ctx = Context::default();
            let (calls, received) = channel();
            ctx.add_plugin(WindowMcp::new(received));
            Window {
                ctx,
                calls,
                deletes: 0,
                has_focus: false,
            }
        }

        /// A frame, with the keyboard where the system has it.
        fn frame(&mut self, system_focus: bool) {
            let input = RawInput {
                focused: system_focus,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
                ..RawInput::default()
            };
            let (mut deletes, mut has_focus) = (0, false);
            let output = self.ctx.run_ui(input, |ui| {
                let widget = ui.interact(ui.max_rect(), Id::unique("photos"), Sense::click());
                if !ui.memory(|memory| memory.has_focus(widget.id)) {
                    widget.request_focus();
                }
                has_focus = widget.has_focus();
                if has_focus && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete)) {
                    deletes += 1;
                }
            });
            // Nothing is painted.
            output.drop_without_applying_deltas();
            self.deletes += deletes;
            self.has_focus = has_focus;
        }

        /// Asks for a tool and turns the window until it answers, with a limit.
        fn call(&mut self, tool: &str, arguments: Arguments, system_focus: bool) -> Result<(), String> {
            let (reply, answer) = sync_channel(1);
            let tool = tool.to_string();
            self.calls.send(Asked { tool, arguments, reply }).unwrap();
            let limit = Instant::now() + Duration::from_secs(10);
            while Instant::now() < limit {
                self.frame(system_focus);
                if let Ok(answered) = answer.try_recv() {
                    return answered.map(drop);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("the window did not answer");
        }
    }

    fn delete() -> Arguments {
        Arguments {
            key: "Delete".to_string(),
            ..Arguments::default()
        }
    }

    #[test]
    fn a_key_finds_the_keyboard_in_a_window_that_the_system_does_not_give_it_to() {
        let mut window = Window::new();
        window.frame(false);
        window.frame(false);
        assert!(
            !window.has_focus,
            "no widget has the keys of a window without the keyboard"
        );

        window.call("press_key", delete(), false).unwrap();
        assert_eq!(window.deletes, 1, "the key reaches the widget that has the keyboard");
        window.frame(false);
        assert!(window.has_focus, "the window keeps the keyboard after the call");

        // The system gives the keyboard and takes it again (the user clicked another window): it decides.
        window.frame(true);
        window.frame(false);
        assert!(!window.has_focus, "the system took the keyboard");
        // Pointing gives no keyboard, as a user's pointer over a window does not.
        let at = Arguments {
            x: Some(10.0),
            y: Some(10.0),
            ..Arguments::default()
        };
        window.call("hover", at, false).unwrap();
        assert!(!window.has_focus, "a pointer over the window gives it no keyboard");
        window.call("press_key", delete(), false).unwrap();
        assert_eq!(window.deletes, 2);
    }

    #[test]
    fn a_window_that_has_the_keyboard_gives_it_up_when_the_system_takes_it() {
        let mut window = Window::new();
        window.call("press_key", delete(), true).unwrap();
        assert_eq!(window.deletes, 1);
        window.frame(false);
        assert!(!window.has_focus, "the system took the keyboard after the call");
    }
}
