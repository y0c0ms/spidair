//! The mock as a cache gate: what it refuses, what a declaration covers, what fails the test when the mock is dropped, and the
//! numbers it reports as read from the cache.

#![expect(clippy::unwrap_used, reason = "test helpers fail the test loudly")]

use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use crate::mock_anthropic_shape::{send, send_with};

/// A request with `system` and the user turns `prompts`; the last turn carries a cache breakpoint when `marked`.
fn request(system: &str, prompts: &[&str], marked: bool) -> Value {
    let mut turns: Vec<Value> = prompts
        .iter()
        .map(|text| json!({"role": "user", "content": [{"type": "text", "text": text}]}))
        .collect();
    if marked {
        turns.last_mut().unwrap()["content"][0]["cache_control"] = json!({"type": "ephemeral"});
    }
    json!({"model": "m", "system": system, "messages": turns})
}

async fn mock() -> MockAnthropic {
    MockAnthropic::start((0..8).map(|_| Reply::Text("ok".into())).collect()).await
}

/// Whether the answer is a reply (else it is the 400).
fn answered(response: &str) -> bool {
    response.starts_with("HTTP/1.1 200 OK\r\n")
}

/// What dropping the mock fails with, if it does.
fn failure_of_drop(mock: MockAnthropic) -> Option<String> {
    let failure = catch_unwind(AssertUnwindSafe(|| drop(mock))).err()?;
    Some(*failure.downcast::<String>().unwrap())
}

#[tokio::test]
async fn a_moved_prefix_gets_a_400_takes_no_reply_and_fails_the_test() {
    let mock = MockAnthropic::start(vec![Reply::Text("one".into()), Reply::Text("two".into())]).await;
    let base = mock.base_url();
    assert!(answered(&send(&base, &request("s", &["a"], true)).await));
    let refused = send(&base, &request("moved", &["a", "b"], true)).await;
    assert!(
        refused.contains("request 2 changed the system of request 1"),
        "{refused}"
    );
    let next = send(&base, &request("moved", &["a", "b", "c"], true)).await;
    assert!(
        answered(&next) && next.contains(r#""text":"wo""#),
        "the refused request took no reply: {next}"
    );
    assert_eq!(mock.cache_violations().len(), 1);
    assert!(
        failure_of_drop(mock)
            .unwrap()
            .contains("the prompt cache invariant broke")
    );
}

#[tokio::test]
async fn a_declaration_covers_one_request_and_one_too_many_fails_the_test() {
    let mock = mock().await;
    let base = mock.base_url();
    // The first request of a session has nothing to move, so it uses no declaration.
    mock.expect_bust("the settings changed");
    assert!(answered(&send(&base, &request("s", &["a"], true)).await));
    assert!(answered(&send(&base, &request("t", &["a"], true)).await));
    assert!(
        !answered(&send(&base, &request("u", &["a"], true)).await),
        "only one request"
    );
    mock.new_session();
    assert!(answered(&send(&base, &request("v", &["z"], true)).await));
    mock.expect_bust("nobody sends this");
    let failure = failure_of_drop(mock).unwrap();
    assert!(
        failure.contains("2 violation(s)") && failure.contains("nobody sends this"),
        "{failure}"
    );
}

#[tokio::test]
async fn sessions_with_an_affinity_header_are_compared_with_themselves() {
    let mock = mock().await;
    let base = mock.base_url();
    for (session, system) in [("a", "s"), ("b", "t"), ("a", "s"), ("b", "t")] {
        let response = send_with(
            &base,
            &request(system, &["q"], true),
            &format!("x-session-affinity: {session}\r\n"),
        )
        .await;
        assert!(answered(&response), "{response}");
    }
    let usage = mock.cache_usage();
    assert_eq!((usage[0].0, usage[1].0), (0, 0));
    assert_eq!((usage[2].0, usage[3].0), (usage[0].1, usage[1].1));
    assert_eq!(failure_of_drop(mock), None);
}

#[tokio::test]
async fn a_refused_shape_fails_the_test_unless_it_is_wanted() {
    let assistant_first = json!({"model": "m", "messages": [{"role": "assistant", "content": "hi"}]});
    let directive = json!({"model": "m", "messages": [
        {"role": "user", "content": "q"}, {"role": "system", "content": [], "output_config": {"effort": "low"}}]});
    for refused in [&assistant_first, &directive] {
        for wanted in 0..3 {
            let mock = mock().await;
            mock.expect_refusals(wanted);
            assert!(!answered(&send(&mock.base_url(), refused).await));
            assert_eq!(mock.refusals().len(), 1);
            let failure = failure_of_drop(mock);
            assert_eq!(failure.is_none(), wanted == 1, "{wanted} wanted: {failure:?}");
        }
    }
    let mock = mock().await;
    let beta = "anthropic-beta: mid-conversation-output-config-2026-07-01\r\n";
    assert!(answered(&send_with(&mock.base_url(), &directive, beta).await));
}

#[tokio::test]
async fn only_what_ends_at_a_breakpoint_is_read_from_the_cache() {
    let mock = mock().await;
    let base = mock.base_url();
    for (prompts, marked) in [
        (&["a"][..], false),
        (&["a", "b"], false),
        (&["a", "b"], true),
        (&["a", "b", "c"], true),
        (&["a", "b", "c", "d"], false),
        (&["a", "b", "c", "d", "e"], true),
    ] {
        assert!(answered(&send(&base, &request("s", prompts, marked)).await));
    }
    let usage = mock.cache_usage();
    assert_eq!(usage[..2], [(0, 0), (0, 0)], "no breakpoint: nothing is cached");
    assert_eq!(usage[2].0, 0, "the requests before it wrote nothing");
    assert_eq!(usage[3].0, usage[2].1, "it reads what the request before it wrote");
    assert_eq!(usage[4], (0, 0));
    assert_eq!(
        usage[5].0,
        usage[3].0 + usage[3].1,
        "the cache of an older request is read"
    );
    assert!(usage[5].1 > 0);
}

#[tokio::test]
async fn an_announced_bust_excuses_only_the_next_request() {
    let log = std::env::temp_dir().join(format!("spidair-testkit-announced-{}.log", std::process::id()));
    let announce = || {
        let mut file = std::fs::File::options().create(true).append(true).open(&log).unwrap();
        writeln!(file, "spidair: Prompt cache will be busted: the system prompt changed").unwrap();
    };
    announce(); // before the mock looks: about nothing it sees
    let mock = mock().await;
    let base = mock.base_url();
    assert!(answered(&send(&base, &request("s", &["a"], true)).await));
    mock.accept_announced_busts(log.clone());
    assert!(
        !answered(&send(&base, &request("t", &["a"], true)).await),
        "an old announcement"
    );
    announce();
    assert!(answered(&send(&base, &request("u", &["a"], true)).await), "announced");
    announce();
    assert!(
        answered(&send(&base, &request("u", &["a", "b"], true)).await),
        "nothing moved"
    );
    assert!(
        !answered(&send(&base, &request("v", &["a", "b"], true)).await),
        "the announcement was about the request before"
    );
    std::fs::remove_file(&log).unwrap();
    assert!(failure_of_drop(mock).unwrap().contains("2 violation(s)"));
}

/// Appends to `log` the engine's line for a move back that kept `kept` wire messages.
fn log_move_back(log: &std::path::Path, kept: usize) {
    let mut file = std::fs::File::options().create(true).append(true).open(log).unwrap();
    writeln!(
        file,
        "spidair: cache: moved back to {kept} kept wire messages; the cached prefix stays"
    )
    .unwrap();
}

#[tokio::test]
async fn a_logged_move_back_excuses_a_shorter_history_but_not_changed_settings() {
    let log = std::env::temp_dir().join(format!("spidair-testkit-moved-back-{}.log", std::process::id()));
    log_move_back(&log, 1); // before the mock looks: about nothing it sees
    let mock = mock().await;
    let base = mock.base_url();
    mock.accept_announced_busts(log.clone());
    assert!(answered(&send(&base, &request("s", &["a", "b"], true)).await));
    assert!(
        !answered(&send(&base, &request("s", &["a"], true)).await),
        "a history cut short with no move back in the log"
    );
    log_move_back(&log, 1);
    assert!(
        answered(&send(&base, &request("s", &["a", "c"], true)).await),
        "moved back and prompted again"
    );
    log_move_back(&log, 1);
    assert!(
        !answered(&send(&base, &request("other", &["a"], true)).await),
        "a move back keeps the system prompt"
    );
    std::fs::remove_file(&log).unwrap();
    assert!(failure_of_drop(mock).unwrap().contains("2 violation(s)"));
}

#[tokio::test]
async fn a_rewritten_kept_message_after_a_move_back_still_fails() {
    let log = std::env::temp_dir().join(format!("spidair-testkit-rewritten-{}.log", std::process::id()));
    let mock = mock().await;
    let base = mock.base_url();
    mock.accept_announced_busts(log.clone());
    assert!(answered(&send(&base, &request("s", &["a", "b", "c"], true)).await));
    log_move_back(&log, 2);
    assert!(
        !answered(&send(&base, &request("s", &["rewritten", "b", "d"], true)).await),
        "the first kept message changed"
    );
    assert!(answered(
        &send(&base, &request("s", &["rewritten", "b", "d"], true)).await
    ));
    log_move_back(&log, 2);
    assert!(
        !answered(&send(&base, &request("s", &["rewritten"], true)).await),
        "a kept message is gone"
    );
    std::fs::remove_file(&log).unwrap();
    assert!(failure_of_drop(mock).unwrap().contains("2 violation(s)"));
}
