//! The cache warnings at a switch. A model switch, or a thinking change on an Anthropic model, in a session whose context the
//! next prompt would re-read: the warning comes at the switch (not only before the next request), with the tokens and the
//! dollars of that re-read. `cache-control.warn: false` shows none.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::interactive_pty::{ENTER, Harness, MODEL, Term};

/// The second model of the `/model` switch: priced like the first.
const ALT: &str = "claude-haiku-4-5";

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The terminal is wider than the default 120 columns: a notice of this length is cut with `…` at 120.
const COLS: u16 = 200;

/// The screen with every run of whitespace (a wrap of a long notice) collapsed to one space.
fn flat(term: &Term) -> String {
    term.screen().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Points models.json at the mock: two models of one anthropic provider, both priced at `$3/M` input, the first one (and
/// the second) with thinking when `reasoning` is set.
fn price_models(h: &Harness, reasoning: bool) {
    let cost = || json!({"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75});
    let models = json!({"providers": {"anthropic": {
        "baseUrl": h.mock.base_url(),
        "apiKey": "test-key",
        "models": [{"id": MODEL, "reasoning": reasoning}, {"id": ALT, "reasoning": reasoning}],
        "modelOverrides": {MODEL: {"subagent": true, "cost": cost()}, ALT: {"subagent": true, "cost": cost()}}
    }}});
    fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
}

/// A session of one exchange answered just now, whose last response used `tokens` tokens of context: the next prompt
/// re-reads that context, and no idle question applies (the answer is recent).
fn recent_session(h: &Harness, tokens: u64) -> PathBuf {
    let now = now_ms();
    let header = json!({"type": "session", "version": 3, "id": "switch", "timestamp": "2026-11-26T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let user = json!({"type": "message", "id": "u0", "parentId": null, "timestamp": "2026-11-26T00:00:01.000Z",
        "message": {"role": "user", "content": format!("an earlier question {}", "q".repeat(8000)), "timestamp": now - 1000}});
    let answer = json!({"type": "message", "id": "a0", "parentId": "u0", "timestamp": "2026-11-26T00:00:02.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "an earlier answer"}],
            "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop", "timestamp": now,
            "usage": {"input": tokens - 100, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": tokens,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
    let mut text = [header, user, answer].map(|v: Value| v.to_string()).join("\n");
    text.push('\n');
    let path = h.agent.join("switch.jsonl");
    fs::write(&path, text).unwrap();
    path
}

/// Starts the app on `session` in a [`COLS`]-wide terminal.
fn spawn_on(h: &Harness, session: &Path, extra: &[(&str, &str)]) -> Term {
    h.spawn_sized(&["--session", session.to_str().unwrap()], extra, COLS, 36)
}

/// Switches to the second model with the `/model` panel.
fn switch_to_alt_model(term: &mut Term) {
    term.wait_for(MODEL);
    term.type_line("/model");
    term.wait_for("alt+s star");
    term.send(b"claude-haiku");
    term.wait_for("filter: claude-haiku");
    term.send(ENTER);
    term.wait_settled(std::time::Duration::from_millis(100));
    term.send(ENTER);
    term.wait_for(&format!("Model: anthropic/{ALT}"));
}

#[test]
fn a_model_switch_warns_at_the_switch_with_the_reread_tokens_and_dollars() {
    let h = Harness::new(vec![]);
    price_models(&h, false);
    let session = recent_session(&h, 50_100);
    let mut term = spawn_on(&h, &session, &[]);
    switch_to_alt_model(&mut term);
    // Nothing is sent: the warning is at the switch, not at the next prompt.
    term.wait_for("busted by the switch");
    let text = flat(&term);
    assert!(
        text.contains("Prompt cache will be busted by the switch to anthropic/claude-haiku-4-5"),
        "{text}"
    );
    assert!(text.contains("about 50100 tokens will be re-read"), "{text}");
    assert!(text.contains("$0.15"), "the re-read at $3/M: {text}");
    assert!(h.mock.requests().is_empty(), "no request was sent");
}

#[test]
fn a_thinking_change_warns_at_the_change_with_the_reread_cost() {
    let h = Harness::new(vec![]);
    price_models(&h, true);
    let session = recent_session(&h, 50_100);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("busted by the thinking change");
    let text = flat(&term);
    assert!(text.contains("about 50100 tokens will be re-read"), "{text}");
    assert!(text.contains("$0.15"), "{text}");
    assert!(h.mock.requests().is_empty(), "no request was sent");
}

#[test]
fn cache_control_warn_false_shows_no_switch_warning() {
    let h = Harness::new(vec![]);
    price_models(&h, false);
    // The user settings of the run (`SPIDAIR_USER_SETTINGS`), as an operator sets `cache-control.warn` there.
    let user_settings = h.agent.join("user-settings.json");
    fs::write(&user_settings, json!({"cache-control": {"warn": false}}).to_string()).unwrap();
    let session = recent_session(&h, 50_100);
    let extra = [("SPIDAIR_USER_SETTINGS", user_settings.to_str().unwrap())];
    let mut term = spawn_on(&h, &session, &extra);
    switch_to_alt_model(&mut term);
    term.wait_settled(std::time::Duration::from_millis(400));
    assert!(!term.screen().contains("busted"), "no warning:\n{}", term.screen());
}
