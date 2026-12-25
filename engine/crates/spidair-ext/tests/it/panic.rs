//! Panic isolation in dispatch: a panicking extension is caught, its effects for that event are dropped, and after
//! three panics it is quarantined with one notice. Also checks that panics can be caught at all (no `panic = "abort"`).

use std::panic::panic_any;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, Registry};

/// How the panicking extension panics, to exercise each payload shape.
#[derive(Clone, Copy)]
enum Kind {
    /// `panic!("literal")`: a `&'static str` payload.
    Literal,
    /// `panic!("formatted {}", n)`: a `String` payload.
    Formatted,
    /// `panic_any(42)`: neither string type.
    Other,
}

/// Panics on every event it handles, after pushing a `Notify` effect. Counts its calls.
struct Panicker {
    name: &'static str,
    calls: Arc<AtomicU32>,
    kind: Kind,
}

impl Extension for Panicker {
    fn name(&self) -> &str {
        self.name
    }

    fn handles(&self, name: EventName) -> bool {
        name == EventName::Input
    }

    fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: format!("{} call {call}", self.name),
        });
        match self.kind {
            Kind::Literal => panic!("literal boom"),
            Kind::Formatted => panic!("formatted boom {call}"),
            Kind::Other => panic_any(42_u32),
        }
    }
}

/// Answers every event with `text` and pushes one `Notify` effect.
struct Steady {
    name: &'static str,
    text: &'static str,
}

impl Extension for Steady {
    fn name(&self) -> &str {
        self.name
    }

    fn handles(&self, name: EventName) -> bool {
        name == EventName::Input
    }

    fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: self.text.to_string(),
        });
        json!({ "text": self.text })
    }
}

fn input() -> HostEvent {
    HostEvent::new(EventName::Input, json!({ "text": "hi" }))
}

fn panicker(kind: Kind) -> (Box<dyn Extension>, Arc<AtomicU32>) {
    let calls = Arc::new(AtomicU32::new(0));
    let extension = Panicker {
        name: "ext.panicker",
        calls: Arc::clone(&calls),
        kind,
    };
    (Box::new(extension), calls)
}

fn notify(message: &str) -> Effect {
    Effect::Notify {
        level: "info".to_string(),
        message: message.to_string(),
    }
}

#[test]
fn panic_unwinding_is_enabled_for_this_build() {
    // spec: EXT.md section 8.6 isolation needs panic = "unwind"; catch_unwind does nothing under abort
    let unwinds = cfg!(panic = "unwind");
    assert!(unwinds, "tests must build with panic = \"unwind\"");
    let manifest = include_str!("../../../../Cargo.toml");
    let crate_manifest = include_str!("../../Cargo.toml");
    assert!(
        !manifest.contains("panic = \"abort\""),
        "workspace must not set panic = \"abort\""
    );
    assert!(
        !crate_manifest.contains("panic = \"abort\""),
        "crate must not set panic = \"abort\""
    );
}

#[test]
fn panicker_is_quarantined_after_three_dispatches_and_not_called_again() {
    // spec: EXT.md section 8.6 (quarantine at panic 3; skipped by later dispatch)
    let mut registry = Registry::new();
    let (extension, calls) = panicker(Kind::Literal);
    registry.register(extension);

    for _ in 0..3 {
        assert_eq!(registry.dispatch(&input()).len(), 0);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(registry.is_quarantined("ext.panicker"));
    assert_eq!(registry.panic_count("ext.panicker"), 3);

    assert_eq!(registry.dispatch(&input()).len(), 0);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "the 4th dispatch must not call a quarantined extension"
    );
    assert_eq!(registry.panic_count("ext.panicker"), 3);
}

#[test]
fn exactly_one_notice_names_the_extension_then_none() {
    // spec: EXT.md section 8.6 (one notice per quarantined extension)
    let mut registry = Registry::new();
    let (extension, _calls) = panicker(Kind::Literal);
    registry.register(extension);

    registry.dispatch(&input());
    registry.dispatch(&input());
    assert!(registry.take_notices().is_empty(), "no notice before quarantine");

    registry.dispatch(&input());
    let notices = registry.take_notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].extension, "ext.panicker");
    assert_eq!(
        notices[0].message,
        "extension ext.panicker quarantined after 3 panics; its effects for those events were dropped; last panic: literal boom"
    );

    registry.dispatch(&input());
    assert!(registry.take_notices().is_empty(), "no second notice");
}

#[test]
fn notice_payload_is_taken_from_string_and_unknown_payloads_too() {
    // spec: EXT.md section 8.6 (payload via downcast &str or String, else "unknown panic")
    for (kind, last) in [(Kind::Formatted, "formatted boom 3"), (Kind::Other, "unknown panic")] {
        let mut registry = Registry::new();
        let (extension, _calls) = panicker(kind);
        registry.register(extension);
        for _ in 0..3 {
            registry.dispatch(&input());
        }
        let notices = registry.take_notices();
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].message.ends_with(&format!("last panic: {last}")),
            "got: {}",
            notices[0].message
        );
    }
}

#[test]
fn effects_of_the_panicking_event_are_dropped_and_earlier_and_later_ones_kept() {
    // spec: EXT.md section 8.6 (effects for the panicking event dropped; the rest of the dispatch continues)
    let mut registry = Registry::new();
    registry.register(Box::new(Steady {
        name: "ext.first",
        text: "first",
    }));
    let (extension, _calls) = panicker(Kind::Literal);
    registry.register(extension);
    registry.register(Box::new(Steady {
        name: "ext.last",
        text: "last",
    }));

    let answers = registry.dispatch(&input());

    assert_eq!(
        answers,
        vec![
            ("ext.first".to_string(), json!({ "text": "first" })),
            ("ext.last".to_string(), json!({ "text": "last" })),
        ],
        "a later extension in the same dispatch still answers; the panicker gives no answer"
    );
    assert_eq!(registry.take_effects(), vec![notify("first"), notify("last")]);
}

#[test]
fn effect_pushed_before_the_panic_is_removed() {
    // spec: EXT.md section 8.6 (truncate effects back to the length before the call)
    let mut registry = Registry::new();
    let (extension, _calls) = panicker(Kind::Formatted);
    registry.register(extension);

    registry.dispatch(&input());

    assert!(
        registry.take_effects().is_empty(),
        "the Notify pushed before the panic must be gone"
    );
}

#[test]
fn has_handler_is_false_after_quarantine_when_it_was_the_only_handler() {
    // spec: EXT.md section 8.6 (quarantined extensions are skipped by has_handler)
    let mut registry = Registry::new();
    let (extension, _calls) = panicker(Kind::Literal);
    registry.register(extension);

    assert!(registry.has_handler(EventName::Input));
    for _ in 0..3 {
        registry.dispatch(&input());
    }
    assert!(!registry.has_handler(EventName::Input));
    assert!(!registry.is_quarantined("nobody"));
    assert_eq!(registry.panic_count("nobody"), 0);
}
