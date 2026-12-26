//! A prompt sent after a long idle period, on a session whose last response is two hours old: the cache question appears
//! with its text and its three answers, and each answer does what it says. The model is priced (the question is only for
//! a billed model), so the provider cache counts as expired after its five minutes.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL, user_texts, wait_for_requests};

/// Down arrow: moves the dialog's highlight to the next answer.
const DOWN: &[u8] = b"\x1b[B";
/// The prompt the operator types after the idle period.
const PROMPT: &str = "next question";

/// Unix time in ms, two hours ago.
fn two_hours_ago() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    u64::try_from(now).unwrap() - 2 * 60 * 60 * 1000
}

/// Points models.json at the mock with a priced model (the cache question is for a billed model only).
pub(crate) fn price_the_model(h: &Harness) {
    let models = json!({"providers": {"anthropic": {
        "baseUrl": h.mock.base_url(),
        "apiKey": "test-key",
        "modelOverrides": {MODEL: {
            "subagent": true,
            "cost": {"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75}
        }}
    }}});
    fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
}

/// A session file of eight earlier exchanges of 8,000 characters each (the compaction keeps a tail of 22k estimated
/// tokens and summarises the rest), the last answered two hours ago with a usage of 50k tokens. Returns its path.
pub(crate) fn idle_session(h: &Harness) -> PathBuf {
    let old = two_hours_ago();
    let header = json!({"type": "session", "version": 3, "id": "idle", "timestamp": "2026-11-26T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let mut lines = vec![header.to_string()];
    let mut parent: Value = Value::Null;
    for i in 0..8 {
        let (user_id, answer_id) = (format!("u{i}"), format!("a{i}"));
        let when = if i == 7 { old } else { old - 60_000 * (8 - i) };
        let user = json!({"type": "message", "id": user_id, "parentId": parent, "timestamp": "2026-11-26T00:00:01.000Z",
            "message": {"role": "user", "content": format!("an earlier question {i} {}", "q".repeat(8000)), "timestamp": when}});
        let usage = if i == 7 { 50_100 } else { 1_000 };
        let answer = json!({"type": "message", "id": answer_id, "parentId": user_id, "timestamp": "2026-11-26T00:00:02.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": format!("an earlier answer {i} {}", "a".repeat(8000))}],
                "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop",
                "timestamp": when,
                "usage": {"input": usage - 100, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": usage,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
        lines.push(user.to_string());
        lines.push(answer.to_string());
        parent = Value::String(format!("a{i}"));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let path = h.agent.join("idle.jsonl");
    fs::write(&path, text).unwrap();
    path
}

/// Starts the app on the idle session and types the prompt, which the cache question meets.
fn prompt_after_idle(h: &Harness) -> crate::interactive_pty::Term {
    price_the_model(h);
    let session = idle_session(h);
    let mut term = h.spawn(&["--session", session.to_str().unwrap()]);
    term.wait_for("claud");
    term.send(PROMPT.as_bytes());
    term.send(ENTER);
    term.wait_for("The provider cache expired");
    let screen = term.screen();
    for answer in [
        "Send as is",
        "Compact first, then send",
        "Cancel (keep the prompt in the editor)",
    ] {
        assert!(screen.contains(answer), "the answer {answer:?} is shown:\n{screen}");
    }
    assert!(screen.contains("idle 2.0 h"), "the idle time:\n{screen}");
    let flat = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("(about $0.30)"),
        "the re-write of 50k tokens at the 1 h write price, $6/M (2x the $3 input):\n{screen}"
    );
    term
}

#[test]
fn send_as_is_sends_the_prompt_after_the_question() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let mut term = prompt_after_idle(&h);
    term.send(ENTER);
    wait_for_requests(&h.mock, 1);
    let body = h.mock.requests().last().cloned().unwrap();
    assert!(user_texts(&body).iter().any(|t| t == PROMPT), "{:?}", user_texts(&body));
}

#[test]
fn compact_first_compacts_and_then_sends_the_prompt() {
    let h = Harness::new(vec![
        Reply::Text("summary of the earlier exchange".into()),
        Reply::Text("ok".into()),
    ]);
    let mut term = prompt_after_idle(&h);
    term.send(DOWN);
    term.send(ENTER);
    // Compaction summarises locally (no model call): the one request is the prompt, sent after the compaction, so the
    // oldest exchange is gone from it.
    wait_for_requests(&h.mock, 1);
    let body = h.mock.requests().last().cloned().unwrap();
    let texts = user_texts(&body);
    assert!(texts.iter().any(|t| t == PROMPT), "the prompt is sent: {texts:?}");
    assert!(
        !texts.iter().any(|t| t.starts_with("an earlier question 0 ")),
        "the compaction dropped the oldest exchange: {texts:?}"
    );
}

#[test]
fn cancel_keeps_the_prompt_in_the_editor_and_sends_nothing() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    let mut term = prompt_after_idle(&h);
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    term.wait_settled(Duration::from_millis(600));
    assert!(h.mock.requests().is_empty(), "no request was sent");
    assert!(
        term.screen().contains(PROMPT),
        "the prompt is back in the editor:\n{}",
        term.screen()
    );
    assert!(
        !term.screen().contains("The provider cache expired"),
        "the question is closed"
    );
}
