//! Tests for input routing: slash decisions, shortcut returns, editor events.

use std::time::Instant;

use serde_json::json;
use spidair_ext::event::EventName;
use spidair_ext::input::{
    Decision, Outcome, Route, Router, SLASH_INPUT_TIMEOUT, paste_event, shortcut_handled, shortcut_held,
};

const BUILTINS: &[&str] = &["/model", "/queue", "/new", "/help"];
const PREFIXES: &[&str] = &["/template", "/skill:"];

fn router() -> Router {
    Router::new(BUILTINS, PREFIXES)
}

/// Submit `line` with an `input` handler and return the held id.
fn held_id(router: &mut Router, line: &str) -> u64 {
    match router.submit(line, true).route {
        Route::AwaitInput { id, .. } => id,
        other => panic!("expected AwaitInput for {line:?}, got {other:?}"),
    }
}

#[test]
fn slash_fastpath_no_handler_runs_builtin_at_once() {
    // spec: slash_fastpath_no_handler_runs_builtin_without_wait
    let mut router = router();
    let submission = router.submit("/model", false);
    assert_eq!(
        submission.route,
        Route::Builtin {
            text: String::from("/model")
        }
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_fastpath_handler_holds_builtin() {
    // spec: slash_fastpath_handler_is_dispatched_first
    let mut router = router();
    let submission = router.submit("/model", true);
    match submission.route {
        Route::AwaitInput { id, text } => {
            assert_eq!(text, "/model");
            assert_eq!(router.pending_id(), Some(id));
        }
        other => panic!("expected AwaitInput, got {other:?}"),
    }
}

#[test]
fn slash_input_handled_consumes_line() {
    // spec: slash_input_handled_stops_builtin
    let mut router = router();
    let id = held_id(&mut router, "/new");
    assert_eq!(router.decide(id, Decision::Handled), Outcome::Consumed);
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_continue_runs_builtin() {
    // spec: slash_input_continue_runs_builtin
    let mut router = router();
    let id = held_id(&mut router, "/model");
    assert_eq!(
        router.decide(id, Decision::Continue),
        Outcome::Run(Route::Builtin {
            text: String::from("/model")
        })
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_transform_of_builtin_runs_without_second_wait() {
    // spec: slash_input_transform_routes_the_new_text
    let mut router = router();
    let id = held_id(&mut router, "/model");
    assert_eq!(
        router.decide(id, Decision::Transform(String::from("/help"))),
        Outcome::Run(Route::Builtin {
            text: String::from("/help")
        })
    );
    assert_eq!(router.pending_id(), None, "no second hold");
}

#[test]
fn input_dispatch_once_transform_of_prompt_is_marked_dispatched() {
    // spec: input_dispatch_once_transform_marks_prompt
    let mut router = router();
    let id = held_id(&mut router, "/model");
    assert_eq!(
        router.decide(id, Decision::Transform(String::from("write tests"))),
        Outcome::Run(Route::Prompt {
            text: String::from("write tests"),
            dispatched: true,
        })
    );
}

#[test]
fn input_dispatch_once_plain_prompt_is_not_marked() {
    // spec: input_dispatch_once_plain_prompt_unmarked
    let mut router = router();
    let submission = router.submit("write tests", true);
    assert_eq!(
        submission.route,
        Route::Prompt {
            text: String::from("write tests"),
            dispatched: false,
        }
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_poll_before_deadline_is_pending() {
    // spec: slash_input_model_waits_for_decision
    let mut router = router();
    let id = held_id(&mut router, "/model");
    assert_eq!(router.poll(id, Instant::now()), Outcome::Pending);
    assert_eq!(router.pending_id(), Some(id), "still held");
}

#[test]
fn slash_input_timeout_runs_builtin() {
    // spec: slash_input_timeout_runs_builtin, slash_fastpath_handler_timeout_still_runs_builtin
    let mut router = router();
    let id = held_id(&mut router, "/model");
    let late = Instant::now() + SLASH_INPUT_TIMEOUT + std::time::Duration::from_secs(1);
    assert_eq!(
        router.poll(id, late),
        Outcome::Run(Route::Builtin {
            text: String::from("/model")
        })
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_stale_id_is_ignored_and_live_one_still_works() {
    // spec: slash_input_stale_decision_is_ignored
    let mut router = router();
    let stale = held_id(&mut router, "/model");
    assert_eq!(
        router.decide(stale, Decision::Continue),
        Outcome::Run(Route::Builtin {
            text: String::from("/model"),
        })
    );
    let live = held_id(&mut router, "/help");
    assert_ne!(stale, live, "ids increment per hold");
    assert_eq!(router.decide(stale, Decision::Handled), Outcome::Ignored);
    assert_eq!(router.pending_id(), Some(live), "a stale id keeps the live hold");
    assert_eq!(router.poll(stale, Instant::now()), Outcome::Ignored);
    assert_eq!(router.decide(live, Decision::Handled), Outcome::Consumed);
}

#[test]
fn slash_input_stale_poll_is_ignored() {
    // spec: slash_input_stale_decision_is_ignored
    let mut router = router();
    let id = held_id(&mut router, "/help");
    let late = Instant::now() + SLASH_INPUT_TIMEOUT + std::time::Duration::from_secs(1);
    assert_eq!(router.poll(id + 7, late), Outcome::Ignored);
    assert_eq!(router.pending_id(), Some(id));
}

#[test]
fn slash_input_plain_prompt_never_awaits() {
    // spec: slash_input_plain_prompt_not_routed
    let mut router = router();
    let submission = router.submit("hello there", true);
    assert_eq!(
        submission.route,
        Route::Prompt {
            text: String::from("hello there"),
            dispatched: false,
        }
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_unknown_command_never_awaits() {
    // Unknown slash commands take the extension command path, never a hold.
    let mut router = router();
    let submission = router.submit("/deploy-now prod", true);
    assert_eq!(
        submission.route,
        Route::ExtensionCommand {
            name: String::from("deploy-now"),
        }
    );
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_prompt_prefixes_stay_prompts() {
    // spec: slash_input_plain_prompt_not_routed
    let mut router = router();
    for line in ["/template review", "/skill:lint now"] {
        let submission = router.submit(line, true);
        assert_eq!(
            submission.route,
            Route::Prompt {
                text: line.to_string(),
                dispatched: false,
            },
            "{line}"
        );
    }
    assert_eq!(router.pending_id(), None);
}

#[test]
fn slash_input_table_every_builtin_holds_with_handler() {
    // spec: slash_input_table_routes_every_builtin
    for token in BUILTINS {
        let mut router = router();
        let submission = router.submit(token, true);
        assert!(
            matches!(submission.route, Route::AwaitInput { .. }),
            "{token} must hold: {:?}",
            submission.route
        );
    }
}

#[test]
fn queue_message_fires_input_once() {
    // spec: queue_message_fires_input_once
    let mut router = router();
    let id = held_id(&mut router, "/queue hi");
    assert_eq!(
        router.decide(id, Decision::Continue),
        Outcome::Run(Route::Queue {
            text: String::from("hi"),
            dispatched: false,
        })
    );
    let id = held_id(&mut router, "/queue hi");
    assert_eq!(
        router.decide(id, Decision::Transform(String::from("/queue hi"))),
        Outcome::Run(Route::Queue {
            text: String::from("hi"),
            dispatched: true,
        }),
        "a queued message is never routed as a plain Prompt"
    );
}

#[test]
fn queue_without_message_is_the_builtin() {
    let mut router = router();
    let submission = router.submit("/queue", false);
    assert_eq!(
        submission.route,
        Route::Builtin {
            text: String::from("/queue")
        }
    );
}

#[test]
fn editor_submit_precedes_route() {
    // Index check: the EditorSubmit event is events[0], before the route.
    let mut router = router();
    let submission = router.submit("/model", true);
    assert_eq!(submission.events.len(), 1);
    assert_eq!(submission.events[0].name, EventName::EditorSubmit);
    assert_eq!(submission.events[0].payload, json!({ "text": "/model" }));
    assert!(matches!(submission.route, Route::AwaitInput { .. }));
    let submission = router.submit("hello", false);
    assert_eq!(submission.events[0].name, EventName::EditorSubmit);
    assert_eq!(submission.events[0].payload, json!({ "text": "hello" }));
}

#[test]
fn editor_submit_absent_for_empty_line() {
    // An empty line never reaches any handler: no events, no route.
    let mut router = router();
    for line in ["", "   ", "\t"] {
        let submission = router.submit(line, true);
        assert!(submission.events.is_empty(), "{line:?}");
        assert_eq!(submission.route, Route::Nothing);
    }
    assert_eq!(router.pending_id(), None);
}

#[test]
fn paste_multiline_is_sent_raw() {
    // spec: editor_paste_multiline_is_sent_raw
    let text = "line one\n  line two\n";
    let event = paste_event(text, false).expect("paste reported with no picker");
    assert_eq!(event.name, EventName::EditorPaste);
    assert_eq!(event.payload, json!({ "text": text }));
}

#[test]
fn paste_with_picker_open_is_none() {
    // spec: editor_paste_picker_reports_nothing
    assert_eq!(paste_event("pasted", true), None);
}

#[test]
fn shortcut_handled_table() {
    // spec: shortcut_return_handled_keeps_model_selector_closed, shortcut_return_undefined_opens_model_selector
    let cases = [
        (json!(true), true),
        (json!({ "handled": true }), true),
        (json!(false), false),
        (json!({ "handled": false }), false),
        (json!(null), false),
        (json!({}), false),
        (json!("handled"), false),
    ];
    for (value, expected) in cases {
        assert_eq!(shortcut_handled(&value), expected, "{value}");
    }
}

#[test]
fn shortcut_held_only_overridable_keys() {
    // spec: shortcut_return_false_on_plain_key_changes_nothing
    let overridable = ["ctrl+l"];
    assert!(shortcut_held("ctrl+l", &overridable));
    assert!(!shortcut_held("alt+7", &overridable));
}
