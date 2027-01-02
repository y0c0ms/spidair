//! Tests for the extension registry: load order, handler lookup, null answers, and shared UI state.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, Registry, ToolCall};

type Reply = Box<dyn FnMut(&mut Cx<'_>) -> Value + Send>;

/// A test extension that records its calls into shared state and replies through a closure.
struct Probe {
    name: &'static str,
    handles: Vec<EventName>,
    calls: Arc<AtomicUsize>,
    log: Arc<Mutex<Vec<String>>>,
    reply: Reply,
}

impl Probe {
    fn new(name: &'static str, handles: &[EventName], log: &Arc<Mutex<Vec<String>>>, reply: Reply) -> Self {
        Self {
            name,
            handles: handles.to_vec(),
            calls: Arc::new(AtomicUsize::new(0)),
            log: Arc::clone(log),
            reply,
        }
    }
}

impl Extension for Probe {
    fn name(&self) -> &str {
        self.name
    }

    fn handles(&self, name: EventName) -> bool {
        self.handles.contains(&name)
    }

    fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut log) = self.log.lock() {
            log.push(self.name.to_string());
        }
        (self.reply)(cx)
    }
}

fn new_log() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn take_log(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock()
        .map(|mut entries| std::mem::take(&mut *entries))
        .unwrap_or_default()
}

fn input_event() -> HostEvent {
    HostEvent::new(EventName::Input, json!({ "text": "hi" }))
}

fn answer(text: &'static str) -> Reply {
    Box::new(move |_cx| json!({ "answer": text }))
}

fn silent() -> Reply {
    Box::new(|_cx| Value::Null)
}

#[test]
fn dispatch_runs_handlers_in_load_order() {
    // spec: EXT.md section 7 "dispatch order by load order"; FORK-REUSE "Learned the hard way" item 8
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.a", &[EventName::Input], &log, answer("a"))));
    registry.register(Box::new(Probe::new("ext.b", &[EventName::Input], &log, answer("b"))));

    let answers = registry.dispatch(&input_event());

    assert_eq!(take_log(&log), vec!["ext.a", "ext.b"]);
    assert_eq!(
        answers,
        vec![
            ("ext.a".to_string(), json!({ "answer": "a" })),
            ("ext.b".to_string(), json!({ "answer": "b" })),
        ]
    );
}

#[test]
fn dispatch_follows_registration_order_not_name_order() {
    // spec: EXT.md section 7 "dispatch order by load order"; FORK-REUSE "Learned the hard way" item 8 (second order)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.b", &[EventName::Input], &log, answer("b"))));
    registry.register(Box::new(Probe::new("ext.a", &[EventName::Input], &log, answer("a"))));

    let answers = registry.dispatch(&input_event());

    assert_eq!(take_log(&log), vec!["ext.b", "ext.a"]);
    let names: Vec<&str> = answers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec!["ext.b", "ext.a"]);
}

#[test]
fn extension_that_does_not_handle_the_event_is_never_called() {
    // spec: EXT.md section 7 "events" (the registry calls only handlers of the event)
    let log = new_log();
    let mut registry = Registry::new();
    let other = Probe::new("ext.other", &[EventName::SessionStart], &log, answer("never"));
    let calls = Arc::clone(&other.calls);
    registry.register(Box::new(other));
    registry.register(Box::new(Probe::new(
        "ext.input",
        &[EventName::Input],
        &log,
        answer("in"),
    )));

    let answers = registry.dispatch(&input_event());

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a non-handling extension must not be called"
    );
    assert_eq!(take_log(&log), vec!["ext.input"]);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].0, "ext.input");
}

#[test]
fn null_answers_are_dropped() {
    // spec: EXT.md B10 / section 7 (Null = no answer)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.silent", &[EventName::Input], &log, silent())));
    registry.register(Box::new(Probe::new(
        "ext.talk",
        &[EventName::Input],
        &log,
        answer("yes"),
    )));
    registry.register(Box::new(Probe::new("ext.quiet", &[EventName::Input], &log, silent())));

    let answers = registry.dispatch(&input_event());

    assert_eq!(
        take_log(&log),
        vec!["ext.silent", "ext.talk", "ext.quiet"],
        "every handler still runs"
    );
    assert_eq!(answers, vec![("ext.talk".to_string(), json!({ "answer": "yes" }))]);
}

#[test]
fn dispatch_with_no_handlers_returns_nothing() {
    // spec: EXT.md section 4 step 2 (no input handler means the fast path)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new(
        "ext.start",
        &[EventName::SessionStart],
        &log,
        answer("x"),
    )));

    let answers = registry.dispatch(&input_event());
    assert_eq!(answers.len(), 0);
    assert_eq!(take_log(&log).len(), 0);
}

#[test]
fn has_handler_is_false_with_no_extensions() {
    // spec: EXT.md section 4 step 2 (has_handler(Input) gates the wait)
    let registry = Registry::new();
    assert!(!registry.has_handler(EventName::Input));
}

#[test]
fn has_handler_is_true_with_one_handler_and_false_for_unhandled_names() {
    // spec: EXT.md section 4 step 2; section 7 (registry: has_handler)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.input", &[EventName::Input], &log, silent())));

    assert!(registry.has_handler(EventName::Input));
    assert!(!registry.has_handler(EventName::SessionStart));
    assert!(!registry.has_handler(EventName::EditorSubmit));
}

#[test]
fn cx_writes_reach_the_registry_ui_state() {
    // spec: EXT.md B8 "setWorkingVisible sticks across turns"; section 7 (ui_state owns the state)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new(
        "ext.hide",
        &[EventName::Input],
        &log,
        Box::new(|cx| {
            cx.ui.set_working_visible(false);
            Value::Null
        }),
    )));

    assert!(registry.ui().working_visible());
    registry.dispatch(&input_event());
    assert!(!registry.ui().working_visible());
    assert!(!registry.ui().working_visible(), "the change sticks after dispatch");
}

#[test]
fn later_extension_sees_state_an_earlier_one_set_through_cx() {
    // spec: EXT.md section 7 (one shared UI state per dispatch, in load order)
    let log = new_log();
    let seen = Arc::new(Mutex::new(None::<bool>));
    let seen_by_b = Arc::clone(&seen);
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new(
        "ext.a",
        &[EventName::Input],
        &log,
        Box::new(|cx| {
            cx.ui.set_working_visible(false);
            Value::Null
        }),
    )));
    registry.register(Box::new(Probe::new(
        "ext.b",
        &[EventName::Input],
        &log,
        Box::new(move |cx| {
            if let Ok(mut slot) = seen_by_b.lock() {
                *slot = Some(cx.ui.working_visible());
            }
            Value::Null
        }),
    )));

    registry.dispatch(&input_event());

    assert_eq!(take_log(&log), vec!["ext.a", "ext.b"]);
    let observed = seen.lock().map_or(None, |slot| *slot);
    assert_eq!(observed, Some(false), "ext.b must see ext.a's write");
}

#[test]
fn pushed_effects_come_back_in_order_then_the_queue_is_empty() {
    // spec: EXT.md section 7 (effects are applied by the host in push order)
    let log = new_log();
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new(
        "ext.a",
        &[EventName::Input],
        &log,
        Box::new(|cx| {
            cx.effects.push(Effect::Notify {
                level: "info".to_string(),
                message: "first".to_string(),
            });
            cx.effects.push(Effect::Block {
                reason: "second".to_string(),
            });
            Value::Null
        }),
    )));
    registry.register(Box::new(Probe::new(
        "ext.b",
        &[EventName::Input],
        &log,
        Box::new(|cx| {
            cx.effects.push(Effect::SendMessage {
                text: "third".to_string(),
                trigger_turn: false,
            });
            Value::Null
        }),
    )));

    registry.dispatch(&input_event());

    assert_eq!(
        registry.take_effects(),
        vec![
            Effect::Notify {
                level: "info".to_string(),
                message: "first".to_string(),
            },
            Effect::Block {
                reason: "second".to_string(),
            },
            Effect::SendMessage {
                text: "third".to_string(),
                trigger_turn: false,
            },
        ]
    );
    assert!(registry.take_effects().is_empty(), "take_effects clears the queue");
}

/// An extension that overrides `command` and records the name and args it was given.
struct Commander {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl Extension for Commander {
    fn name(&self) -> &'static str {
        "ext.cmd"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn command(&mut self, name: &str, args: &str, cx: &mut Cx<'_>) -> Option<Value> {
        if let Ok(mut seen) = self.seen.lock() {
            seen.push((name.to_string(), args.to_string()));
        }
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: format!("ran {name}"),
        });
        Some(json!({ "ran": name }))
    }
}

#[test]
fn command_override_is_called_and_its_effects_are_taken() {
    // spec: EXT.md section 1 (commands() hook); registry.rs Extension::command doc
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut extension = Commander {
        seen: Arc::clone(&seen),
    };
    let mut ui = spidair_ext::ui_state::UiState::default();
    let mut effects = Vec::new();

    let answer = {
        let mut cx = Cx {
            ui: &mut ui,
            effects: &mut effects,
        };
        extension.command("greet", "world now", &mut cx)
    };

    assert_eq!(
        seen.lock().map(|entries| entries.clone()).unwrap_or_default(),
        vec![("greet".to_string(), "world now".to_string())]
    );
    assert_eq!(answer, Some(json!({ "ran": "greet" })));
    assert_eq!(
        effects,
        vec![Effect::Notify {
            level: "info".to_string(),
            message: "ran greet".to_string(),
        }]
    );
}

#[test]
fn command_default_is_no_answer_and_pushes_nothing() {
    // spec: registry.rs Extension::command default (existing implementors keep compiling)
    let log = new_log();
    let mut extension = Probe::new("ext.plain", &[EventName::Input], &log, silent());
    let mut ui = spidair_ext::ui_state::UiState::default();
    let mut effects = Vec::new();
    let mut cx = Cx {
        ui: &mut ui,
        effects: &mut effects,
    };

    assert_eq!(extension.command("greet", "x", &mut cx), None);
    assert_eq!(effects, Vec::<Effect>::new());
}

/// An extension that offers one tool (`echo`), records the task list it was given, and answers with its arguments.
/// What a [`ToolProbe`] hands over, takes back and is told: `(carried, restored, notes)`.
type ProbeState = Arc<Mutex<(Option<Value>, Vec<Value>, Vec<String>)>>;

struct ToolProbe {
    todo: Arc<Mutex<Vec<Value>>>,
    ticks: Arc<AtomicUsize>,
    /// The state it hands over and takes back, and the `note` calls it saw.
    state: ProbeState,
}

impl ToolProbe {
    fn new(todo: &Arc<Mutex<Vec<Value>>>, ticks: &Arc<AtomicUsize>) -> Self {
        Self {
            todo: Arc::clone(todo),
            ticks: Arc::clone(ticks),
            state: Arc::new(Mutex::new((None, Vec::new(), Vec::new()))),
        }
    }

    /// The same probe, keeping `state` across a hand-over.
    fn with_state(state: &ProbeState) -> Self {
        Self {
            todo: Arc::new(Mutex::new(Vec::new())),
            ticks: Arc::new(AtomicUsize::new(0)),
            state: Arc::clone(state),
        }
    }
}

impl Extension for ToolProbe {
    fn name(&self) -> &'static str {
        "ext.tools"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn tools(&self) -> Vec<Value> {
        vec![json!({
            "name": "echo",
            "description": "Echo the arguments back.",
            "parameters": {"type": "object", "properties": {"say": {"type": "string"}}}
        })]
    }

    fn call_tool(&mut self, name: &str, call: &ToolCall<'_>, cx: &mut Cx<'_>) -> Option<Value> {
        if name != "echo" {
            return None;
        }
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: format!("echo in {}", call.cwd),
        });
        Some(json!({"content": [{"type": "text", "text": call.args["say"]}], "isError": false}))
    }

    fn set_todo_list(&mut self, list: &Value) {
        if let Ok(mut seen) = self.todo.lock() {
            seen.push(list.clone());
        }
    }

    fn tick(&mut self, cx: &mut Cx<'_>) {
        self.ticks.fetch_add(1, Ordering::SeqCst);
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: "tick".to_string(),
        });
    }

    fn carried_state(&self) -> Option<Value> {
        self.state.lock().ok().and_then(|state| state.0.clone())
    }

    fn restore_carried(&mut self, state: &Value) {
        if let Ok(mut kept) = self.state.lock() {
            kept.1.push(state.clone());
        }
    }

    fn note(&mut self, kind: &str, text: &str, cx: &mut Cx<'_>) {
        if let Ok(mut kept) = self.state.lock() {
            kept.2.push(format!("{kind}: {text}"));
        }
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: text.to_string(),
        });
    }
}

#[test]
fn tools_are_listed_with_their_extension_and_other_extensions_offer_none() {
    // spec: registry.rs Extension::tools (the host adds one model tool per entry)
    let (todo, ticks) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new(
        "ext.plain",
        &[EventName::Input],
        &new_log(),
        silent(),
    )));
    registry.register(Box::new(ToolProbe::new(&todo, &ticks)));

    let tools = registry.tools();
    assert_eq!(tools.len(), 1, "only the extension with tools offers one: {tools:?}");
    assert_eq!(tools[0].0, "ext.tools");
    assert_eq!(tools[0].1["name"], "echo");
}

#[test]
fn a_tool_call_runs_in_the_offering_extension_and_queues_its_effects() {
    // spec: registry.rs Extension::call_tool (the answer is a tool result, the effects go to the host)
    let (todo, ticks) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let mut registry = Registry::new();
    registry.register(Box::new(ToolProbe::new(&todo, &ticks)));

    let args = json!({"say": "hi"});
    let answer = registry.call_tool("echo", &ToolCall { args: &args, cwd: "/w" });
    assert_eq!(
        answer,
        Some(json!({"content": [{"type": "text", "text": "hi"}], "isError": false}))
    );
    assert_eq!(
        registry.take_effects(),
        vec![Effect::Notify {
            level: "info".to_string(),
            message: "echo in /w".to_string(),
        }]
    );
    let missing = json!({});
    assert_eq!(
        registry.call_tool(
            "nothing",
            &ToolCall {
                args: &missing,
                cwd: "/w"
            }
        ),
        None,
        "a name no extension offers is no answer"
    );
}

#[test]
fn the_task_list_and_a_tick_reach_the_extension() {
    // spec: registry.rs Extension::set_todo_list (the list the host reads from the session branch) and Extension::tick
    let (todo, ticks) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
    let mut registry = Registry::new();
    registry.register(Box::new(ToolProbe::new(&todo, &ticks)));

    registry.set_todo_list(&json!({"items": [{"id": 1, "text": "work", "status": "pending"}], "nextId": 2}));
    registry.tick();
    assert_eq!(ticks.load(Ordering::SeqCst), 1);
    assert_eq!(
        todo.lock().map(|seen| seen.clone()).unwrap_or_default(),
        vec![json!({"items": [{"id": 1, "text": "work", "status": "pending"}], "nextId": 2})]
    );
    assert_eq!(
        registry.take_effects(),
        vec![Effect::Notify {
            level: "info".to_string(),
            message: "tick".to_string(),
        }]
    );
}

/// Records the settings it is handed.
struct Settings(Arc<Mutex<Vec<Value>>>);

impl Extension for Settings {
    fn name(&self) -> &'static str {
        "settings.probe"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn set_settings(&mut self, settings: &Value) {
        if let Ok(mut seen) = self.0.lock() {
            seen.push(settings.clone());
        }
    }
}

#[test]
fn set_settings_reaches_every_extension() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    registry.register(Box::new(Settings(Arc::clone(&seen))));
    registry.set_settings(&json!({"n": 1}));
    assert_eq!(*seen.lock().unwrap(), [json!({"n": 1})]);
}

#[test]
fn the_state_of_a_hand_over_goes_out_by_name_and_comes_back_to_it() {
    // spec: registry.rs Extension::carried_state / restore_carried (the engine restart carries extension state)
    let state = Arc::new(Mutex::new((Some(json!({"open": ["ship it"]})), Vec::new(), Vec::new())));
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.plain", &[], &new_log(), silent())));
    registry.register(Box::new(ToolProbe::with_state(&state)));

    // Only the extension with state gives one, under its name.
    assert_eq!(
        registry.carried_state(),
        vec![("ext.tools".to_string(), json!({"open": ["ship it"]}))]
    );

    // The new engine's registry takes it back by name; a name it no longer has is skipped.
    registry.restore_carried("ext.tools", &json!({"open": []}));
    registry.restore_carried("ext.gone", &json!({"open": ["x"]}));
    assert_eq!(
        state.lock().map(|kept| kept.1.clone()).unwrap_or_default(),
        vec![json!({"open": []})],
        "the state reached the extension it is named for, and only that one"
    );
}

#[test]
fn a_note_reaches_every_extension_and_its_effects_are_queued() {
    // spec: registry.rs Extension::note (the host's own events, e.g. a restart)
    let state = Arc::new(Mutex::new((None, Vec::new(), Vec::new())));
    let mut registry = Registry::new();
    registry.register(Box::new(Probe::new("ext.plain", &[], &new_log(), silent())));
    registry.register(Box::new(ToolProbe::with_state(&state)));

    registry.note("restart_failed", "restart failed: exec: gone");
    assert_eq!(
        state.lock().map(|kept| kept.2.clone()).unwrap_or_default(),
        vec!["restart_failed: restart failed: exec: gone"]
    );
    assert_eq!(
        registry.take_effects(),
        vec![Effect::Notify {
            level: "info".to_string(),
            message: "restart failed: exec: gone".to_string(),
        }]
    );
}

/// A command extension that records each command it is called with, under its own name.
struct NamedCommander {
    name: &'static str,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Extension for NamedCommander {
    fn name(&self) -> &str {
        self.name
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn command(&mut self, name: &str, args: &str, _cx: &mut Cx<'_>) -> Option<Value> {
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(format!("{}:{name}:{args}", self.name));
        }
        Some(json!({ "owner": self.name }))
    }
}

#[test]
fn command_of_calls_only_the_owner_of_a_phrase() {
    // spec: VM-69 (a matched extension phrase calls its own extension's command); EXT.md section 8 (command dispatch)
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::new();
    registry.register(Box::new(NamedCommander {
        name: "ext.a",
        seen: Arc::clone(&seen),
    }));
    registry.register(Box::new(NamedCommander {
        name: "ext.b",
        seen: Arc::clone(&seen),
    }));

    let answer = registry.command_of("ext.b", "preview", "fast");

    assert_eq!(answer, Some(json!({ "owner": "ext.b" })));
    assert_eq!(
        seen.lock().map(|entries| entries.clone()).unwrap_or_default(),
        vec!["ext.b:preview:fast".to_string()],
        "the other extension is not called"
    );
    assert_eq!(registry.command_of("ext.missing", "preview", ""), None);
}
