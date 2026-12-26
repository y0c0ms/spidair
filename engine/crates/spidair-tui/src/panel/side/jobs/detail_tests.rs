//! Tests of the detail reader: a read that fails or never answers frees its slot without a busy wake, the wrapped body is
//! kept until its inputs change, a missing `events.jsonl` is unavailable, and a log without a line break keeps its tail.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::theme::Theme;

fn job_row(id: &str, command: &str) -> Row {
    let now = Instant::now();
    Row {
        id: id.to_owned(),
        kind: Kind::Job,
        title: command.lines().next().unwrap_or_default().to_owned(),
        command: command.to_owned(),
        who: String::new(),
        agent: String::new(),
        model: String::new(),
        thinking: String::new(),
        budget: String::new(),
        question: String::new(),
        state: State::Running,
        started_ms: 0,
        ended_ms: None,
        output: None,
        last: String::new(),
        last_seen: now,
        counts: (0, 0),
        pid: None,
        exit_code: None,
        parent: None,
    }
}

/// A read of `id` that started at `started` and whose reply comes on the returned sender (kept alive by the caller).
fn reading_of(watch: &mut Watch, id: &str, started: Instant) -> mpsc::Sender<Files> {
    let (tx, rx) = mpsc::channel();
    watch.reading = Some(Reading {
        id: id.to_owned(),
        state: State::Running,
        started,
        rx,
    });
    watch.last_id = Some(id.to_owned());
    watch.last_started = Some(started);
    tx
}

#[test]
fn a_read_whose_thread_ended_without_a_reply_frees_the_slot_and_does_not_busy_wake() {
    let now = Instant::now();
    let row = job_row("job-stuck", "sleep 1");
    let mut watch = Watch::new();
    let tx = reading_of(&mut watch, "job-stuck", now);
    drop(tx);
    assert!(watch.drain(now, Some("job-stuck")), "the failed read is shown");
    assert!(watch.reading.is_none(), "the slot is free again");
    assert_eq!(watch.error(&row), Some("detail read failed"));
    assert_eq!(
        watch.deadline(now, true, Some(&row)),
        Some(now + POLL),
        "the next read waits for its poll, not a wake every 25 ms"
    );
}

#[test]
fn a_read_past_its_limit_is_abandoned_and_the_slot_is_free() {
    let now = Instant::now();
    let row = job_row("job-hung", "mount");
    let mut watch = Watch::new();
    let _tx = reading_of(&mut watch, "job-hung", now);
    let later = now + READ_LIMIT + Duration::from_millis(1);
    assert!(
        !watch.drain(now + Duration::from_secs(1), Some("job-hung")),
        "a read within its limit is still waited for"
    );
    assert!(watch.reading.is_some());
    assert!(watch.drain(later, Some("job-hung")), "past the limit it is abandoned");
    assert!(watch.reading.is_none());
    assert_eq!(watch.error(&row), Some("detail read timed out"));
    assert_ne!(
        watch.deadline(later, true, Some(&row)),
        Some(later + REPLY_WAIT),
        "an abandoned read does not keep the view waking every 25 ms"
    );
}

#[test]
fn a_reply_for_another_row_frees_the_slot_without_showing_it() {
    let now = Instant::now();
    let shown = job_row("job-shown", "cargo test");
    let mut watch = Watch::new();
    let tx = reading_of(&mut watch, "job-other", now);
    tx.send(Files {
        log_tail: Some("other row's log".to_owned()),
        ..Files::default()
    })
    .expect("the reply");
    assert!(!watch.drain(now, Some(shown.id.as_str())));
    assert!(watch.reading.is_none());
    assert!(watch.files(&shown).is_none(), "another row's files are not drawn");
}

#[test]
fn the_wrapped_body_is_kept_until_the_row_the_width_or_the_files_change() {
    let row = job_row("job-body", "cargo test --workspace");
    let theme = Theme::default();
    let mut watch = Watch::new();
    let _ = watch.body(&row, 40, &theme);
    let _ = watch.body(&row, 40, &theme);
    assert_eq!(watch.wraps, 1, "a frame at the same width does not wrap again");
    let _ = watch.body(&row, 30, &theme);
    assert_eq!(watch.wraps, 2, "a new width wraps again");
    watch.land(
        "job-body".to_owned(),
        State::Running,
        Some("job-body"),
        Ok(Files {
            log_tail: Some("line".to_owned()),
            ..Files::default()
        }),
    );
    let _ = watch.body(&row, 30, &theme);
    assert_eq!(watch.wraps, 3, "a reply that changed the files wraps again");
    let _ = watch.body(&row, 30, &theme);
    assert_eq!(watch.wraps, 3);
}

#[test]
fn a_run_without_its_events_file_says_the_tool_is_unavailable() {
    let dir = TempDir::new().expect("tempdir");
    let files = read(&Request::Run {
        state: State::Running,
        task: None,
        events: Some(dir.path().join("events.jsonl")),
        output: None,
    });
    assert!(files.events_unavailable, "a missing events file is not an empty one");
    let mut row = job_row("run-x", "");
    row.kind = Kind::Run;
    let lines = body_lines(&row, Some(&files), None, 60, &Theme::default());
    let text: String = lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("tool now: unavailable"), "{text}");
}

#[test]
fn a_finished_run_shows_no_current_tool() {
    let files = Files {
        events_unavailable: false,
        ..Files::default()
    };
    let mut row = job_row("run-done", "");
    row.kind = Kind::Run;
    row.state = State::Done;
    let lines = body_lines(&row, Some(&files), None, 60, &Theme::default());
    let text: String = lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains("tool now"), "{text}");
}

#[test]
fn a_log_with_no_line_break_in_its_tail_keeps_the_tail_as_one_line() {
    let dir = TempDir::new().expect("tempdir");
    let log = dir.path().join("job.log");
    let mut text = "x".repeat(200 * 1024);
    text.push_str("partial-line-marker-6060");
    fs::write(&log, text).expect("write log");
    let tail = read_log_tail(&log).expect("the log is read");
    assert!(tail.contains("partial-line-marker-6060"), "the newest bytes are kept");
}

#[test]
fn colour_and_cursor_sequences_in_a_log_are_not_drawn() {
    let files = Files {
        log_tail: Some("\u{1b}[32mok\u{1b}[0m done\n\u{1b}[2Knext".to_owned()),
        ..Files::default()
    };
    let lines = body_lines(&job_row("job-colour", "ls"), Some(&files), None, 60, &Theme::default());
    let text: String = lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("  ok done"), "{text}");
    assert!(text.contains("  next"), "{text}");
    assert!(!text.contains("[32m") && !text.contains("[2K"), "{text}");
}

#[test]
fn a_subagent_jobs_session_record_is_named_and_not_dumped() {
    let files = Files {
        log_tail: Some("{\"usage\":{\"input\":1}}".to_owned()),
        ..Files::default()
    };
    let mut row = job_row("job-sub", "");
    row.title = "Started run-1 (delegate).".to_owned();
    row.output = Some(PathBuf::from("/tmp/runs/run-1/session.jsonl"));
    let lines = body_lines(&row, Some(&files), None, 60, &Theme::default());
    let text: String = lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("summary") && text.contains("a session record"), "{text}");
    assert!(!text.contains("usage"), "{text}");
}

#[test]
fn a_row_is_read_again_only_when_something_about_it_is_due() {
    let now = Instant::now();
    let running = job_row("job-due", "ls");
    let finished = Row {
        state: State::Done,
        ..job_row("job-due", "ls")
    };
    let loaded = |state: State, error: Option<&str>| {
        let mut watch = Watch::new();
        watch.last_id = Some("job-due".to_owned());
        watch.last_started = Some(now);
        watch.loaded_id = Some("job-due".to_owned());
        watch.loaded_state = Some(state);
        watch.error = error.map(str::to_owned);
        watch
    };
    let soon = now + POLL / 2;
    let poll = now + POLL;
    let live = loaded(State::Running, None);
    assert!(live.due(soon, &job_row("job-next", "ls")), "another row");
    assert!(!live.due(soon, &running));
    assert!(live.due(poll, &running), "a live row is polled");
    assert!(live.due(soon, &finished), "the state changed");
    assert!(!loaded(State::Done, None).due(now + POLL * 9, &finished), "read once");
    assert!(!loaded(State::Done, Some("x")).due(soon, &finished));
    assert!(
        loaded(State::Done, Some("x")).due(poll, &finished),
        "a failed read is tried again"
    );
    let mut other = loaded(State::Running, None);
    other.loaded_id = Some("job-before".to_owned());
    assert!(other.due(now, &running), "its files are not the shown ones");
}

#[test]
fn the_wake_follows_the_read_that_is_due() {
    let now = Instant::now();
    let row = job_row("job-wake", "ls");
    let mut watch = Watch::new();
    let _tx = reading_of(&mut watch, "job-wake", now);
    assert_eq!(watch.deadline(now, true, Some(&row)), Some(now + REPLY_WAIT));
    watch.reading = None;
    assert_eq!(watch.deadline(now, true, Some(&row)), Some(now), "nothing shown yet");
    watch.show("job-wake", State::Waiting, Files::default());
    assert_eq!(
        watch.deadline(now, true, Some(&row)),
        Some(now),
        "shown in another state"
    );
    watch.show("job-wake", State::Running, Files::default());
    assert_eq!(watch.deadline(now, true, Some(&row)), Some(now + POLL));
    watch.last_id = Some("job-else".to_owned());
    assert_eq!(
        watch.deadline(now, true, Some(&row)),
        Some(now),
        "the last read was another row's"
    );
}

#[test]
fn a_read_in_flight_is_not_replaced_and_is_dropped_at_its_limit() {
    let now = Instant::now();
    let row = job_row("job-one", "ls");
    let mut watch = Watch::new();
    let tx = reading_of(&mut watch, "job-one", now);
    watch.sync(now + POLL * 2, true, Some(&row));
    tx.send(log_of("first read"))
        .expect("the first read is still waited for");
    assert!(watch.drain(now + POLL * 2, Some("job-one")));
    assert_eq!(watch.files(&row), Some(&log_of("first read")));
    let _tx = reading_of(&mut watch, "job-one", now);
    assert!(
        watch.drain(now + READ_LIMIT, Some("job-one")),
        "the limit itself is too long"
    );
}

#[test]
fn a_new_runs_folder_wraps_the_pane_again() {
    let row = job_row("job-dir", "ls");
    let theme = Theme::default();
    let mut watch = Watch::new();
    watch.show("job-dir", State::Running, log_of("old-folder-line"));
    assert!(plain(watch.body(&row, 40, &theme).0).contains("old-folder-line"));
    watch.set_runs_dir(PathBuf::from("/elsewhere"));
    assert!(!plain(watch.body(&row, 40, &theme).0).contains("old-folder-line"));
}

fn log_of(text: &str) -> Files {
    Files {
        log_tail: Some(text.to_owned()),
        ..Files::default()
    }
}

fn plain(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_file_is_marked_truncated_only_past_its_limit_and_a_tail_drops_only_a_cut_line() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("file");
    fs::write(&path, "one\ntwo\n").expect("write");
    assert_eq!(read_prefix(&path, 9).as_deref(), Some("one\ntwo\n"));
    assert_eq!(read_prefix(&path, 8).as_deref(), Some("one\ntwo\n"));
    assert_eq!(read_prefix(&path, 7).as_deref(), Some("one\ntwo\n… (truncated)"));
    assert_eq!(read_tail(&path, 9).as_deref(), Some("one\ntwo\n"));
    assert_eq!(
        read_tail(&path, 8).as_deref(),
        Some("one\ntwo\n"),
        "the first line is whole"
    );
    assert_eq!(read_tail(&path, 6).as_deref(), Some("two\n"));
}

#[test]
fn files_of_ordinary_size_are_read_whole() {
    let dir = TempDir::new().expect("tempdir");
    let sample = |mark: &str| format!("{mark}\n{}", "filler line of text\n".repeat(400));
    let log = dir.path().join("job.log");
    fs::write(&log, sample("log-start")).expect("write");
    assert!(read_log_tail(&log).expect("the log").starts_with("log-start"));
    let task = dir.path().join("task.md");
    fs::write(&task, sample("task-start")).expect("write");
    let output = dir.path().join("output.md");
    fs::write(&output, sample("output-start")).expect("write");
    let events = dir.path().join("events.jsonl");
    let tool = r#"{"type":"tool_execution_start","toolCallId":"a","toolName":"grep","args":{}}"#;
    fs::write(&events, format!("{tool}\n{}", "{\"type\":\"other\"}\n".repeat(400))).expect("write");
    let files = read(&Request::Run {
        state: State::Done,
        task: Some(task),
        events: Some(events),
        output: Some(output),
    });
    assert_eq!(files.task, Some(sample("task-start")));
    assert_eq!(files.output, Some(sample("output-start")));
    assert_eq!(files.current_tool.as_deref(), Some("grep {}"));
}

#[test]
fn the_events_give_the_tool_still_open_and_the_last_assistant_text() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let read = |events: &[Value]| {
        let lines: Vec<String> = events.iter().map(Value::to_string).collect();
        fs::write(&path, lines.join("\n")).expect("write");
        read_events(&path).expect("the events")
    };
    let start = |id: &str, name: &str| json!({"type": "tool_execution_start", "toolCallId": id, "toolName": name});
    let end = |id: &str| json!({"type": "tool_execution_end", "toolCallId": id});
    let two = [start("a", "read"), start("b", "bash")];
    assert_eq!(read(&two).0.as_deref(), Some("bash"));
    assert_eq!(
        read(&[two[0].clone(), two[1].clone(), end("b")]).0.as_deref(),
        Some("read")
    );
    assert_eq!(
        read(&[two[0].clone(), two[1].clone(), end("a")]).0.as_deref(),
        Some("bash")
    );
    assert_eq!(read(&[start("a", "read"), end("a")]).0, None);
    assert_eq!(
        read(&[start("a", "read"), end("")]).0,
        None,
        "an end with no id closes the last"
    );

    let said =
        |role: &str, content: Value| json!({"type": "message_end", "message": {"role": role, "content": content}});
    let blocks = json!([
        {"type": "thinking", "text": "private"},
        {"type": "text", "text": "first block"},
        "bare block",
    ]);
    let events = [
        said("assistant", blocks),
        said("user", json!("asked")),
        said("assistant", json!("  ")),
    ];
    assert_eq!(read(&events).1.as_deref(), Some("first block\nbare block"));
    assert_eq!(
        read(&[said("assistant", json!("as a string"))]).1.as_deref(),
        Some("as a string")
    );

    let message = |role: &str, text: &str| json!({"role": role, "content": text});
    let ended = |retry: bool| {
        json!({"type": "agent_end", "willRetry": retry, "messages": [
            message("assistant", "earlier"), message("assistant", "final"),
            message("assistant", " "), message("user", "after"),
        ]})
    };
    let before = said("assistant", json!("before"));
    assert_eq!(read(&[before.clone(), ended(false)]).1.as_deref(), Some("final"));
    assert_eq!(
        read(&[before, ended(true)]).1.as_deref(),
        Some("before"),
        "a run that retries has not ended"
    );
}

#[test]
fn the_pane_says_what_is_missing_and_what_a_run_waits_for() {
    let theme = Theme::default();
    let run = |state: State| Row {
        kind: Kind::Run,
        state,
        ..job_row("run-a", "task")
    };
    let body = |row: &Row, files: Option<&Files>| plain(&body_lines(row, files, None, 60, &theme));
    let said = |text: Option<&str>, output: Option<&str>| Files {
        last_assistant: text.map(str::to_owned),
        output: output.map(str::to_owned),
        ..Files::default()
    };
    let running = run(State::Running);
    assert!(body(&running, None).contains("last assistant\n  reading…"));
    assert!(body(&running, Some(&said(None, None))).contains("last assistant\n  (none yet)"));
    assert!(body(&running, Some(&said(Some(" "), None))).contains("last assistant\n  (none yet)"));
    let done = run(State::Done);
    assert!(body(&done, Some(&said(None, Some(" \n")))).contains("output.md\n  (empty)"));

    let head = |row: &Row| plain(&head_lines(row, None, 0, false, 60, &theme));
    assert!(!head(&running).contains("question"));
    let asked = Row {
        question: "which branch?".to_owned(),
        ..run(State::Waiting)
    };
    assert!(head(&asked).contains("question: which branch?"), "{}", head(&asked));
    assert!(head(&asked).contains("state: waiting for an answer"));
    let ended = |code| Row {
        exit_code: code,
        state: State::Failed,
        ..job_row("job-a", "ls")
    };
    assert!(head(&ended(Some(3))).contains("exit 3"));
    assert!(head(&ended(None)).contains("exit —"));
}
