//! The guards as the host runs them: with the settings the user saved, and with the messages of the TUI.

use spidair_types::UserMessage;

use super::*;

/// The extensions of the TUI over a `settings.json` that holds `saved` for the extension `name`.
fn host_with(name: &str, saved: &Value) -> ExtHost {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"nativeExtensions": {"settings": {name: saved}}});
    std::fs::write(dir.path().join("settings.json"), settings.to_string()).unwrap();
    let host = ExtHost::tui_from_settings(Arc::new(Allow), dir.path(), Vec::new()).unwrap();
    host.emit(EventName::SessionStart, json!({}));
    lock(&host.pending).clear();
    host
}

/// What the extensions asked for since the last call: (runs aborted, messages sent).
fn asked(host: &ExtHost) -> (usize, usize) {
    let queued = std::mem::take(&mut *lock(&host.pending));
    let count = |wanted: fn(&Effect) -> bool| {
        queued
            .iter()
            .filter(|item| matches!(item, Queued::Effect { effect, .. } if wanted(effect)))
            .count()
    };
    (
        count(|effect| matches!(effect, Effect::Abort {})),
        count(|effect| matches!(effect, Effect::SendUserMessage { .. })),
    )
}

/// One response that thinks past the budget, then the end of its run.
fn thinks_too_long(host: &ExtHost, agent: &Agent) -> (usize, usize) {
    host.emit(EventName::MessageStart, json!({"message": {"role": "assistant"}}));
    let delta = json!({"type": "thinking_delta", "delta": "x".repeat(100)});
    host.emit(EventName::MessageUpdate, json!({"assistantMessageEvent": delta}));
    host.on_agent_event(agent, &AgentEvent::AgentSettled { aborted: true });
    asked(host)
}

/// A user message joins the conversation, as the agent reports it in every mode.
fn user_message(host: &ExtHost, agent: &Agent, text: &str) {
    host.on_agent_event(
        agent,
        &AgentEvent::MessageStart {
            message: Box::new(Message::User(UserMessage::new(text))),
        },
    );
}

/// The limit is per turn of the user. The TUI's event did not say that a user message started the run, so two interventions
/// anywhere in a session used the limit up for good, and every later one stopped the run without steering it.
///
/// It also shows that a budget set with `spidair ext` is one: it was checked, saved, and never read.
#[test]
fn a_new_message_gives_the_thinking_guard_its_interventions_back() {
    let agent = quiet_agent();
    let budget = json!({"enabled": true, "maxThinkingTokens": 1, "maxInterventions": 2});
    let host = host_with("thinking-guard", &budget);
    user_message(&host, &agent, "a prompt");
    for _ in 0..2 {
        assert_eq!(thinks_too_long(&host, &agent), (1, 1), "stopped and steered");
        user_message(&host, &agent, "the guard's own steer");
    }
    assert_eq!(
        thinks_too_long(&host, &agent),
        (1, 0),
        "used up: its own steers give nothing back"
    );
    user_message(&host, &agent, "the next prompt");
    assert_eq!(thinks_too_long(&host, &agent), (1, 1));
}

/// Whether the same failing call is refused at some point.
fn refuses_a_loop(host: &ExtHost) -> bool {
    (0..12).any(|i| {
        let id = format!("c{i}");
        let args = json!({"path": "a.txt"});
        host.turn_start();
        let refused = host.before_call(&id, "read", &args).is_err();
        host.after_call(&id, "read", &ToolOutput::text("the same text"));
        refused
    })
}

#[test]
fn the_loop_guard_takes_its_saved_settings() {
    assert!(refuses_a_loop(&host_with("loop-guard", &json!({"enabled": true}))));
    assert!(!refuses_a_loop(&host_with("loop-guard", &json!({"enabled": false}))));
}

/// An extension's message to the agent starts a run where a user can follow it, and none in a print run, which has its answer.
#[tokio::test]
async fn an_extensions_message_starts_a_run_except_in_print_mode() {
    for (host, runs) in [
        (ExtHost::for_tui(Arc::new(Allow), &[], Vec::new()), true),
        (ExtHost::for_rpc(Arc::new(Allow), &[], Vec::new()), true),
        (ExtHost::new(Arc::new(Allow), &[], Vec::new()), false),
    ] {
        lock(&host.pending).push(Queued::Effect {
            extension: "thinking-guard".to_owned(),
            effect: Effect::SendUserMessage {
                text: "decide now".to_owned(),
                deliver_as: None,
            },
        });
        let agent = quiet_agent();
        apply_pending(&Arc::new(host), &agent);
        assert_eq!(!agent.is_idle(), runs);
    }
}

/// A `settings.json` that cannot be read stops the start, as a bad one would switch extensions back on.
#[test]
fn settings_that_cannot_be_read_are_an_error_and_missing_ones_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let open = || ExtHost::tui_from_settings(Arc::new(Allow), dir.path(), Vec::new());
    assert!(open().is_ok());
    std::fs::create_dir(dir.path().join("settings.json")).unwrap();
    assert!(open().is_err());
}
