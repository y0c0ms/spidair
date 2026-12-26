//! The phrase registry: F21 (collisions are refused and the message names both), VM-68 (what is stored), VM-69 (a
//! matched extension phrase calls its command, with no model call).

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use std::sync::{Arc, Mutex};

use ext_voice::{Handled, PhraseRegistry, RunState, handle_utterance};
use serde_json::{Value, json};
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, Registry};

/// An extension that records the commands it is called with.
struct Recorder {
    calls: Arc<Mutex<Vec<(String, String)>>>,
}

impl Extension for Recorder {
    fn name(&self) -> &'static str {
        "ext-a"
    }

    fn handles(&self, _name: EventName) -> bool {
        false
    }

    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        Value::Null
    }

    fn command(&mut self, name: &str, args: &str, _cx: &mut Cx<'_>) -> Option<Value> {
        self.calls.lock().unwrap().push((name.into(), args.into()));
        Some(json!({"ok": true}))
    }
}

#[test]
fn f21_a_phrase_colliding_with_a_builtin_is_refused_and_the_message_names_both() {
    let phrases = PhraseRegistry::new();
    let err = phrases
        .register("ext-a", "show git", "Open the git view", "git-open", "")
        .unwrap_err();
    let message = err.to_string();
    assert!(message.contains("show git") && message.contains("Git"), "{message}");
    assert!(message.contains("ext-a"), "{message}");
    let err = phrases.register("ext-a", "stop", "Stop", "halt", "").unwrap_err();
    assert!(err.to_string().contains("stop"), "{err}");
}

#[test]
fn f21_a_phrase_taken_by_another_extension_is_refused_and_the_message_names_both() {
    let phrases = PhraseRegistry::new();
    phrases
        .register(
            "ext-a",
            "restart the preview",
            "Restart the preview",
            "preview restart",
            "",
        )
        .unwrap();
    let err = phrases
        .register("ext-b", "Restart the preview!", "Restart it", "restart", "")
        .unwrap_err();
    let message = err.to_string();
    assert!(message.contains("ext-a") && message.contains("ext-b"), "{message}");
    assert!(message.contains("restart the preview"), "{message}");
    assert_eq!(phrases.entries().len(), 1, "the refused phrase is not stored");
}

#[test]
fn vm68_registration_stores_the_phrase_its_description_and_the_command() {
    let phrases = PhraseRegistry::new();
    phrases
        .register(
            "ext-a",
            "Restart the Preview.",
            "Restart the preview server",
            "preview restart",
            "--fast",
        )
        .unwrap();
    let entry = phrases.lookup("restart the preview").expect("registered");
    assert_eq!(entry.phrase, "restart the preview");
    assert_eq!(entry.description, "Restart the preview server");
    assert_eq!(entry.command, "preview restart");
    assert_eq!(entry.args, "--fast");
    assert_eq!(entry.owner, "ext-a");
}

#[test]
fn vm69_a_matched_extension_phrase_calls_its_command_with_no_model_call() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut ext = Registry::new();
    ext.register(Box::new(Recorder {
        calls: Arc::clone(&calls),
    }));
    let phrases = PhraseRegistry::new();
    phrases
        .register(
            "ext-a",
            "restart the preview",
            "Restart the preview",
            "preview restart",
            "fast",
        )
        .unwrap();
    let handled = handle_utterance("Restart the preview!", &phrases, &mut ext, &RunState::new());
    assert_eq!(handled, Handled::Extension(Some(json!({"ok": true}))));
    assert_eq!(
        *calls.lock().unwrap(),
        [("preview restart".to_owned(), "fast".to_owned())]
    );
}

#[test]
fn idle_registry_does_no_work_when_voice_is_off() {
    // Idle cost (VM-190 in the spec, the voice-off rule): with voice off nothing is registered, no run is gated, and a
    // phrase is answered from the state alone (no extension is called, no model is called).
    let phrases = PhraseRegistry::new();
    assert!(
        phrases.entries().is_empty(),
        "no extension phrase exists until an extension registers one"
    );
    let gate = ext_voice::RunGate::new();
    assert!(!gate.active(), "no run is gated while voice is off");
    assert_eq!(gate.aborts(), 0);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut ext = Registry::new();
    ext.register(Box::new(Recorder {
        calls: Arc::clone(&calls),
    }));
    let handled = handle_utterance("stop", &phrases, &mut ext, &RunState::new());
    assert_eq!(
        handled,
        Handled::Acts(vec![ext_voice::Act::Notice("Nothing to stop.".into())])
    );
    assert!(calls.lock().unwrap().is_empty(), "no extension is called");
}
