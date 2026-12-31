//! Night 2026-12-13 (track C): compaction boundaries across restarts.
//!
//! A session grown past the compaction threshold is compacted from the terminal (`/compact`, no model call), then the
//! app is restarted on the file twice. After each restart a prompt is sent and the request it makes must pass the API's
//! request-shape rules (`request_shape::check`, the same check the mock applies to every body). This is the sequence
//! behind the operator's December reports of `role 'system' must follow a user or assistant message` after compact and
//! restart. Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;
use spidair_testkit::request_shape;
use spidair_types::ids::now_ms;
use spidair_types::{
    AssistantMessage, ContentBlock, Message, StopReason, TextContent, ToolCall, ToolResultMessage, UserMessage,
};

use crate::interactive_pty::{Harness, MODEL, POLL, Term, WAIT, user_texts};
use crate::night_sessions_kill::{Lcg, complete_lines, kill9, request_with, session_files, the_session_file};

/// Prompt and answer pairs appended to the seeded session. Each answer is long enough that the session needs a
/// compaction (the cut keeps the newest part of the conversation).
const PAIRS: usize = 120;

/// The entry type of a compaction line.
const COMPACTION: &str = "compaction";

/// Appends [`PAIRS`] prompt and answer pairs to the session file at `path`.
fn grow(path: &Path) {
    let mut session = Session::open(path).expect("the seeded session opens");
    let filler = "a long answer about the session that the compaction has to summarise. ".repeat(24);
    for i in 0..PAIRS {
        session
            .append_message(Message::User(UserMessage {
                timestamp: now_ms(),
                ..UserMessage::new(format!("grown prompt {i}: {filler}"))
            }))
            .expect("a prompt");
        // Stamped now: an old timestamp reads as an idle cache, and the app asks before it sends.
        let answer = AssistantMessage {
            content: vec![ContentBlock::Text(TextContent {
                text: format!("grown reply {i}: {filler}"),
                ..TextContent::default()
            })],
            provider: "anthropic".into(),
            model: MODEL.into(),
            stop_reason: StopReason::Stop,
            timestamp: now_ms(),
            ..AssistantMessage::default()
        };
        session.append_message(Message::Assistant(answer)).expect("an answer");
    }
}

/// Whether the session file holds an entry of `kind`.
fn has_entry(path: &Path, kind: &str) -> bool {
    complete_lines(path)
        .iter()
        .any(|line| serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["type"] == kind))
}

/// Starts the app on `file`, sends `prompt`, waits for `answer`, and checks the request that carried the prompt.
fn turn_after_start(h: &Harness, file: &Path, prompt: &str, answer: &str) -> Term {
    turn_after_start_shown(h, file, "grown reply", prompt, answer)
}

/// [`turn_after_start`] for a session whose screen first shows `shown` (a text near the end of the transcript).
fn turn_after_start_shown(h: &Harness, file: &Path, shown: &str, prompt: &str, answer: &str) -> Term {
    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for(shown);
    term.type_line(prompt);
    term.wait_for(answer);
    let body = request_with(h, prompt);
    request_shape::check(&body).unwrap_or_else(|e| panic!("the request of {prompt:?} is invalid: {e}"));
    assert!(
        user_texts(&body).iter().any(|t| t.contains(prompt)),
        "the request of {prompt:?} lacks its own prompt"
    );
    term
}

/// Waits until `file` holds an entry of `kind`; `term`'s screen is in the failure.
/// Waits until the editor's row shows `text` at its start: the transcript shows a refused prompt too, and a key sent
/// while only the transcript has it would clear nothing.
fn wait_in_editor(term: &Term, text: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let screen = term.screen();
        if screen
            .lines()
            .any(|row| row.split('│').any(|cell| cell.trim_start().starts_with(text)))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{text:?} not in the editor within {WAIT:?}:\n{screen}"
        );
        thread::sleep(POLL);
    }
}

fn wait_for_entry(file: &Path, term: &Term, kind: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_entry(file, kind) {
        assert!(
            Instant::now() < deadline,
            "no {kind} entry was written:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// A prompt the provider refuses for its content is dropped from the conversation, and its entry stays in the file. The
/// session must still compact.
#[test]
fn a_session_with_a_refused_prompt_still_compacts_from_the_terminal() {
    // The conversation holds the seeded turn and the grown pairs, so the refused prompt is the message after them.
    let refusal = format!(
        r#"{{"type":"error","error":{{"type":"invalid_request_error","message":"messages.{}.content.0.text: contains a control character"}}}}"#,
        2 + 2 * PAIRS
    );
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Error {
            status: 400,
            body: refusal,
        },
        Reply::Text("after compact answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow(&file);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    term.type_line("the refused prompt");
    wait_for_entry(&file, &term, "context_edit");
    // The refused text is back in the editor (the chat shows it too, so the editor's own row is waited for): clear it,
    // then compact.
    wait_in_editor(&term, "the refused prompt");
    term.send(b"\x15");
    term.type_line("/compact");
    wait_for_entry(&file, &term, COMPACTION);
    h.mock.expect_bust("a compaction");
    term.type_line("after compact");
    term.wait_for("after compact answer");
    let body = request_with(&h, "after compact");
    request_shape::check(&body).unwrap_or_else(|e| panic!("the request after compaction is invalid: {e}"));
    assert!(
        !user_texts(&body).iter().any(|t| t.contains("the refused prompt")),
        "the refused prompt is back in the request"
    );
    term.quit();
}

#[test]
fn night_sessions_compact_then_restart_twice_sends_valid_requests() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("after compact answer".into()),
        Reply::Text("after restart one answer".into()),
        Reply::Text("after restart two answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow(&file);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    term.type_line("/compact");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_entry(&file, COMPACTION) {
        assert!(
            Instant::now() < deadline,
            "no compaction entry was written:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
    // The compaction loads the `recall` bundle, so the tool list changes with the first request after it: a cache bust
    // the compaction makes (the history is rewritten), declared to the mock as the engine would declare it.
    h.mock.expect_bust("a compaction");
    term.type_line("after compact");
    term.wait_for("after compact answer");
    let body = request_with(&h, "after compact");
    request_shape::check(&body).unwrap_or_else(|e| panic!("the request after compaction is invalid: {e}"));
    term.quit();

    let mut term = turn_after_start(&h, &file, "after restart one", "after restart one answer");
    term.quit();
    let mut term = turn_after_start(&h, &file, "after restart two", "after restart two answer");
    term.quit();
    assert!(
        session_files(&h.agent).len() == 1,
        "the restarts made another session file"
    );
}

/// One round of a kill during `/compact`: the compaction is written in one line, so the kill lands before it or after
/// it. Either way the file keeps every complete line it had, and the resumed request is valid. A written compaction
/// loads the `recall` bundle, so the resumed request's tool list is declared as a bust.
fn compact_kill_round(seed: u64) {
    let mut rng = Lcg(seed);
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("after kill answer".into()),
    ]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("seed the session");
    first.wait_for("seeded answer");
    first.quit();
    let file = the_session_file(&h.agent);
    grow(&file);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    let before = complete_lines(&file);
    term.type_line("/compact");
    thread::sleep(Duration::from_millis(rng.next_ms(80)));
    kill9(&mut term);
    drop(term);

    let after_kill = complete_lines(&file);
    assert!(
        after_kill.len() >= before.len() && after_kill[..before.len()] == before[..],
        "compaction kill seed {seed}: a complete line on disk before the kill is gone or changed"
    );
    if has_entry(&file, COMPACTION) {
        h.mock.expect_bust("a compaction");
    }
    let _ = turn_after_start(&h, &file, "after kill", "after kill answer");
    let after_resume = complete_lines(&file);
    assert!(
        after_resume.len() >= after_kill.len() && after_resume[..after_kill.len()] == after_kill[..],
        "compaction kill seed {seed}: the resume changed a complete line that was on disk"
    );
}

#[test]
fn night_sessions_kill_during_compaction_resumes_with_a_valid_request() {
    let rounds: u64 = std::env::var("NIGHT_KILL_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    for round in 0..rounds {
        compact_kill_round(4000 + round);
    }
}

/// A compaction, then a bundle loaded by a tool call (a system turn of the session after the kept tail), then a restart:
/// the request after the restart must be valid. The loaded bundle changes the tool list (a bust declared to the mock).
#[test]
fn compact_then_a_tool_load_then_restart_sends_a_valid_request() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::ToolUse {
            id: "toolu_night_enable".into(),
            name: "enable_tools".into(),
            input: serde_json::json!({"bundle": "web"}),
            then_text: "web tools loaded".into(),
        },
        Reply::Text("after restart answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow(&file);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    term.type_line("/compact");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_entry(&file, COMPACTION) {
        assert!(
            Instant::now() < deadline,
            "no compaction entry was written:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
    h.mock.expect_bust("a compaction");
    term.type_line("load the web tools");
    term.wait_for("web tools loaded");
    term.quit();

    let _ = turn_after_start(&h, &file, "after restart", "after restart answer");
    // The load worked, and the request after the restart still says so. This model is sent no new tool declarations (it
    // calls the loaded tools through `use_tool`), so the call's own result is what names them.
    let body = request_with(&h, "after restart");
    let result = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == "toolu_night_enable")
        .expect("the result of the enable_tools call is in the request");
    assert!(
        result["is_error"] != serde_json::Value::Bool(true) && result.to_string().contains("web_search"),
        "the web bundle was not loaded: {result}"
    );
}

/// Automatic compaction: the next prompt of a session over its threshold compacts first (the `/auto-compact` marker sets
/// the threshold low for the model), and the request of that prompt is valid. Then the session is restarted twice, and each
/// restart's request is valid too. This is the sequence the operator's December 400s came after (compact, then restart).
#[test]
fn an_automatic_compaction_then_two_restarts_send_valid_requests() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("after auto answer".into()),
        Reply::Text("after restart one answer".into()),
        Reply::Text("after restart two answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow(&file);
    // The `/auto-compact` marker: a threshold under the grown session's context, for this model: the next prompt
    // compacts first.
    let settings = serde_json::json!({
        "defaultProvider": "anthropic",
        "defaultModel": MODEL,
        "compaction": {"spidairAutoCompact": {"tokens": 20_000, "models": [format!("anthropic/{MODEL}")]}}
    });
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    term.type_line("after auto");
    term.wait_for("after auto answer");
    // The compaction runs at the end of the turn, after its answer is on the screen: wait for the entry.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_entry(&file, COMPACTION) {
        assert!(
            Instant::now() < deadline,
            "the prompt over the threshold wrote no compaction:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
    let body = request_with(&h, "after auto");
    request_shape::check(&body).unwrap_or_else(|e| panic!("the request after an automatic compaction is invalid: {e}"));
    term.quit();

    // The automatic compaction runs at the end of the turn that crossed the threshold, after its request was sent: the
    // first request after it (the restart's) carries the compacted history and the `recall` bundle, a bust declared here.
    h.mock.expect_bust("the automatic compaction");
    let _ = turn_after_start(&h, &file, "after restart one", "after restart one answer");
    let _ = turn_after_start(&h, &file, "after restart two", "after restart two answer");
}

/// Two manual compactions in one session (the second over the first one's summary), then a restart: the request of the
/// prompt after the restart is valid.
#[test]
fn compacting_twice_then_restarting_sends_a_valid_request() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("between answer".into()),
        Reply::Text("after restart answer".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow(&file);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("grown reply");
    term.type_line("/compact");
    wait_for_compactions(&file, &term, 1);
    h.mock.expect_bust("a compaction");
    // A long prompt (about 24k tokens): the second compaction has content beyond the kept tail to drop. It is pasted, as a terminal
    // sends such a text: typed, it is 96,000 keys, and a loaded machine worked on those for longer than a wait of this test lasts.
    term.send(format!("\x1b[200~between {}\x1b[201~", "lorem ipsum ".repeat(8000)).as_bytes());
    term.type_line("");
    term.wait_for("between answer");
    term.type_line("/compact");
    wait_for_compactions(&file, &term, 2);
    term.quit();

    h.mock.expect_bust("a second compaction");
    // The long prompt is the last thing on screen after the restart, so the restarted screen is anchored on it.
    let _ = turn_after_start_shown(&h, &file, "between answer", "after restart", "after restart answer");
}

/// Appends one prompt whose tool loop makes `calls` calls, each with a result of about 2,000 tokens, and a last answer.
fn grow_one_turn(path: &Path, calls: usize) {
    let mut session = Session::open(path).expect("the seeded session opens");
    let mut append = |message: Message| session.append_message(message).expect("an entry");
    let answer = |content: ContentBlock| {
        Message::Assistant(AssistantMessage {
            content: vec![content],
            provider: "anthropic".into(),
            model: MODEL.into(),
            timestamp: now_ms(),
            ..AssistantMessage::default()
        })
    };
    append(Message::User(UserMessage {
        timestamp: now_ms(),
        ..UserMessage::new("do the big job")
    }));
    for i in 0..calls {
        let id = format!("toolu_big_{i}");
        let args = serde_json::json!({"path": format!("src/f{i}.rs")});
        append(answer(ContentBlock::ToolCall(ToolCall::new(&id, "read", args))));
        append(Message::ToolResult(ToolResultMessage {
            tool_call_id: id,
            tool_name: "read".into(),
            content: vec![ContentBlock::text(format!("file {i} {}", "x".repeat(8_000)))],
            timestamp: now_ms(),
            ..ToolResultMessage::default()
        }));
    }
    append(answer(ContentBlock::text("the big job is done")));
}

/// A context filled by the tool loop of one prompt, after a short first turn. The next request does not fit, so the engine
/// compacts and retries: the cut is inside the loop and the retry fits. It used to be at the prompt, which dropped the short
/// turn alone: the retry still had 206,000 tokens.
#[test]
fn an_overflow_after_one_long_turn_retries_with_a_request_that_fits() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("answer after the retry".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    grow_one_turn(&file, 100);

    let mut term = h.spawn(&["--session", file.to_str().unwrap()]);
    term.wait_for("the big job is done");
    h.mock.expect_bust("a compaction");
    term.type_line("and now the next step");
    term.wait_for("answer after the retry");
    assert!(has_entry(&file, COMPACTION), "the overflow compacted the session");
    let body = request_with(&h, "and now the next step");
    let tokens = body["messages"].to_string().len() / 4;
    assert!((20_000..70_000).contains(&tokens), "the retry has {tokens} tokens");
    request_shape::check(&body).unwrap_or_else(|e| panic!("the retry is invalid: {e}"));
    term.quit();
}

/// Waits until the session file holds `count` compaction entries.
fn wait_for_compactions(file: &Path, term: &Term, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let n = complete_lines(file)
            .iter()
            .filter(|line| serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["type"] == COMPACTION))
            .count();
        if n >= count {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{count} compactions were not written:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
}
