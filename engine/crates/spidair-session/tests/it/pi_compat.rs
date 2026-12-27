//! Sessions against Pi: scrubbed real sessions resume to the context Pi builds (expected output made by
//! `pi_context.mjs`), files written here resume in Pi, and the side index never changes an answer.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use common::{manifest_dir, pi_context, temp_dir};
use serde_json::{Value, json};
use spidair_session::{Entry, NewCompaction, Session};
use spidair_types::{AssistantMessage, ContentBlock, Message, StopReason, SystemMessage, ThinkingLevel, UserMessage};

const FIXTURES: [&str; 3] = ["compactions", "subagent", "orphans"];

fn fixture(name: &str) -> PathBuf {
    manifest_dir().join("tests/fixtures").join(name)
}

fn copy_fixture(name: &str) -> PathBuf {
    let path = temp_dir().join(format!("{name}.jsonl"));
    fs::copy(fixture(&format!("{name}.jsonl")), &path).unwrap();
    path
}

fn context_json(path: &Path) -> Value {
    serde_json::to_value(Session::open(path).unwrap().build_context().unwrap()).unwrap()
}

#[test]
fn fixtures_resume_like_pi() {
    for name in FIXTURES {
        let path = copy_fixture(name);
        let want: Value = serde_json::from_slice(&fs::read(fixture(&format!("{name}.context.json"))).unwrap()).unwrap();
        assert_eq!(context_json(&path), want, "{name} cold");
        assert_eq!(context_json(&path), want, "{name} warm");
    }
    let big = copy_fixture("compactions");
    context_json(&big);
    assert!(
        Path::new(&format!("{}.idx", big.display())).exists(),
        "large file gets an index"
    );
    let small = copy_fixture("subagent");
    context_json(&small);
    assert!(
        !Path::new(&format!("{}.idx", small.display())).exists(),
        "small file gets none"
    );
}

#[test]
fn expected_fixtures_are_pis_current_output() {
    for name in FIXTURES {
        let Some(pi) = pi_context(&copy_fixture(name)) else {
            // Every CI job that runs the full suite runs this test, so a green run proves the packages were there for the
            // `if let Some(pi)` checks of the other tests too.
            assert!(
                std::env::var_os("CI").is_none(),
                "CI without node or the @earendil-works/pi-coding-agent package (`npm ci`, see tests/pi_context.mjs)"
            );
            eprintln!("node or the Pi build missing: skipped");
            return;
        };
        let want: Value = serde_json::from_slice(&fs::read(fixture(&format!("{name}.context.json"))).unwrap()).unwrap();
        assert_eq!(pi, want, "{name}");
    }
}

fn append_raw(path: &Path, lines: &[Value]) {
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

#[test]
fn stale_index_is_extended_or_rebuilt() {
    let path = copy_fixture("compactions");
    let cold = context_json(&path);
    let s = Session::open(&path).unwrap();
    let leaf = s.leaf_id().unwrap().to_owned();
    // Node appends behind the index: the tail is scanned
    append_raw(
        &path,
        &[
            json!({"type": "message", "id": "n1", "parentId": leaf, "timestamp": "2026-11-28T00:00:00.000Z",
        "message": {"role": "user", "content": "appended by node", "timestamp": 1}}),
        ],
    );
    let grown = context_json(&path);
    assert_eq!(
        grown["messages"].as_array().unwrap().len(),
        cold["messages"].as_array().unwrap().len() + 1
    );
    let idx = format!("{}.idx", path.display());
    fs::remove_file(&idx).unwrap();
    assert_eq!(context_json(&path), grown, "same answer without index");
    // the file is replaced by a shorter one: the index is rejected
    let text = fs::read_to_string(&path).unwrap();
    let half: String = text.split_inclusive('\n').take(1300).collect();
    fs::write(&path, &half).unwrap();
    let rewritten = context_json(&path);
    fs::remove_file(&idx).ok();
    assert_eq!(rewritten, context_json(&path));
    // same size, the last indexed line differs: the index, which holds that line's model, is rejected
    fs::write(&path, &text).unwrap();
    let leaf = Session::open(&path).unwrap().leaf_id().unwrap().to_owned();
    append_raw(
        &path,
        &[
            json!({"type": "model_change", "id": "m1", "parentId": leaf, "timestamp": "2026-11-28T00:00:01.000Z",
            "provider": "anthropic", "modelId": "claude-a"}),
        ],
    );
    fs::remove_file(&idx).ok();
    assert_eq!(context_json(&path)["model"]["modelId"], "claude-a");
    assert!(Path::new(&idx).exists(), "the file is over the index threshold");
    let indexed = fs::read_to_string(&path).unwrap();
    let flipped = indexed.replacen("\"claude-a\"", "\"claude-b\"", 1);
    assert_eq!(flipped.len(), indexed.len());
    let written = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, &flipped).unwrap();
    // two writes can share one coarse mtime: the change is made visible to the stamp
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(written + std::time::Duration::from_secs(1)).unwrap();
    drop(file);
    let after = context_json(&path);
    assert_eq!(after["model"], json!({"provider": "anthropic", "modelId": "claude-b"}));
    // a broken index is ignored
    fs::write(&idx, "garbage").unwrap();
    assert_eq!(after, context_json(&path));
}

fn user(text: &str) -> Message {
    Message::User(UserMessage::new(text))
}

fn assistant(text: &str) -> Message {
    Message::Assistant(AssistantMessage {
        content: vec![ContentBlock::text(text)],
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: "claude-x".into(),
        stop_reason: StopReason::Stop,
        timestamp: 2,
        ..AssistantMessage::default()
    })
}

fn texts(ctx: &Value) -> Vec<String> {
    ctx["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| match (&m["content"], &m["summary"]) {
            (Value::String(s), _) | (_, Value::String(s)) => s.clone(),
            (Value::Array(b), _) => b[0]["text"].as_str().unwrap_or("").to_owned(),
            _ => String::new(),
        })
        .collect()
}

/// The session file opens again with the cwd it was written with.
fn assert_reads_back_cwd(path: &Path, cwd: &str) {
    assert_eq!(
        Session::open(path).unwrap().cwd(),
        cwd,
        "read back with the cwd it was written with"
    );
}

#[test]
fn written_sessions_resume_here_and_in_pi() {
    let dir = temp_dir();
    // absolute on both OSes: the session stores `absolute(cwd)`, so the header is compared with that
    let work = dir.join("work");
    let mut s = Session::create(&dir, &work).unwrap();
    s.append_model_change("anthropic", "claude-x").unwrap();
    s.append_thinking_level_change(ThinkingLevel::High).unwrap();
    let sys = Message::System(SystemMessage {
        content: "be brief".into(),
        timestamp: 1,
        extra: serde_json::from_value(json!({"sections": {"env": "linux"}})).unwrap(),
    });
    s.append_message(sys).unwrap();
    assert!(!s.path().exists(), "no file before the first user message");
    let first = s.append_message(user("one")).unwrap();
    assert!(s.path().exists());
    assert!(
        s.path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(&format!("_{}.jsonl", s.id()))
    );
    s.append_message(assistant("two")).unwrap();
    s.append_custom("state", Some(json!({"n": 1}))).unwrap();
    s.append_custom_message("note", "three".into(), true, None).unwrap();
    let kept = s.append_message(user("four")).unwrap();
    s.append_compaction(NewCompaction {
        summary: "one to three".into(),
        first_kept_entry_id: Some(kept.clone()),
        tokens_before: 1234,
        ..NewCompaction::default()
    })
    .unwrap();
    s.append_message(assistant("five")).unwrap();
    let tip = s.append_message(user("six")).unwrap();
    s.branch(&kept).unwrap();
    s.append_message(assistant("five b")).unwrap();
    s.branch_with_summary(Some(&first), "tried five b", None).unwrap();
    s.append_message(assistant("seven")).unwrap();
    assert!(s.branch("nope").is_err());

    let ours = serde_json::to_value(s.build_context().unwrap()).unwrap();
    assert_eq!(texts(&ours), ["be brief", "one", "tried five b", "seven"]);
    assert_eq!(ours["thinkingLevel"], "high");
    assert_eq!(ours["model"], json!({"provider": "anthropic", "modelId": "claude-x"}));
    assert_eq!(context_json(s.path()), ours, "reopened");

    s.branch(&tip).unwrap();
    let main = serde_json::to_value(s.build_context().unwrap()).unwrap();
    assert_eq!(texts(&main), ["be brief", "one to three", "four", "five", "six"]);
    assert_eq!(main["messages"][1]["role"], "compactionSummary");
    assert_eq!(main["messages"][1]["tokensBefore"], 1234);
    if let Some(pi) = pi_context(s.path()) {
        assert_eq!(pi, ours, "Pi resumes our file at its last entry");
    }
    let header: Value = serde_json::from_str(fs::read_to_string(s.path()).unwrap().lines().next().unwrap()).unwrap();
    assert_eq!(
        header,
        json!({"type": "session", "version": 3, "id": s.id(), "timestamp": header["timestamp"], "cwd": work.to_str().unwrap()})
    );
    assert_reads_back_cwd(s.path(), work.to_str().unwrap());
}

#[test]
fn unknown_entries_pass_through() {
    let dir = temp_dir();
    let mut s = Session::create(&dir, &dir).unwrap();
    let a = s.append_message(user("a")).unwrap();
    let label = json!({"type": "label", "id": "lab1", "parentId": a, "timestamp": "2026-11-28T00:00:00.000Z",
        "targetId": a, "label": "here", "future": [1, 2]});
    let raw = label.to_string();
    append_raw(s.path(), std::slice::from_ref(&label));
    let mut s = Session::open(s.path()).unwrap();
    assert_eq!(s.leaf_id(), Some("lab1"));
    let path = s.path_entries().unwrap();
    assert_eq!(path[1], Entry::Other(label));
    assert_eq!(path[1].kind(), "label");
    assert_eq!(path[1].parent_id(), Some(a.as_str()));
    s.append_message(user("b")).unwrap();
    assert_eq!(
        texts(&serde_json::to_value(s.build_context().unwrap()).unwrap()),
        ["a", "b"]
    );
    assert!(fs::read_to_string(s.path()).unwrap().contains(&raw));
    let b = s.leaf_id().unwrap().to_owned();
    assert_eq!(s.entry(&b).unwrap().parent_id(), Some("lab1"));
    assert!(s.entry("missing").is_err());
}

#[test]
fn partial_last_line_gets_a_newline_before_appending() {
    let dir = temp_dir();
    let mut s = Session::create(&dir, &dir).unwrap();
    s.append_message(user("a")).unwrap();
    let path = s.path().to_path_buf();
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.trim_end()).unwrap();
    let mut s = Session::open(&path).unwrap();
    s.append_message(user("b")).unwrap();
    let s = Session::open(&path).unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(
        texts(&serde_json::to_value(s.build_context().unwrap()).unwrap()),
        ["a", "b"]
    );
}

#[test]
fn old_versions_are_migrated() {
    let dir = temp_dir();
    let path = dir.join("old.jsonl");
    let lines = [
        json!({"type": "session", "id": "old", "timestamp": "2025-01-01T00:00:00.000Z", "cwd": "/w"}),
        json!({"type": "message", "timestamp": "2025-01-01T00:00:01.000Z",
            "message": {"role": "user", "content": "hi", "timestamp": 1}}),
        json!({"type": "message", "timestamp": "2025-01-01T00:00:02.000Z",
            "message": {"role": "hookMessage", "customType": "x", "content": "hook", "display": true, "timestamp": 2}}),
    ];
    fs::write(&path, "").unwrap();
    append_raw(&path, &lines);
    let s = Session::open(&path).unwrap();
    assert_eq!(s.header().version, Some(3));
    let ctx = serde_json::to_value(s.build_context().unwrap()).unwrap();
    assert_eq!(ctx["messages"][1]["role"], "custom");
    assert_eq!(texts(&ctx), ["hi", "hook"]);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(pi, ctx);
    }
}

#[test]
fn list_and_continue_recent() {
    let dir = temp_dir();
    let mut fresh = Session::continue_recent(&dir.join("none"), &dir).unwrap();
    fresh.append_message(user("x")).unwrap();
    assert_eq!(fresh.len(), 1);
    assert!(!fresh.is_empty());
    let mut a = Session::create(&dir, &dir).unwrap();
    a.append_message(user("a")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut b = Session::create(&dir, &dir).unwrap();
    b.append_message(user("b")).unwrap();
    Session::create(&dir, &dir).unwrap(); // never written
    fs::write(dir.join("junk.jsonl"), "not json\n").unwrap();
    fs::write(dir.join("other.txt"), "x").unwrap();
    let list = Session::list(&dir).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].header.id, b.id());
    let resumed = Session::continue_recent(&dir, &dir).unwrap();
    assert_eq!(resumed.id(), b.id());
    assert_eq!(resumed.cwd(), dir.to_str().unwrap());
    assert!(Session::open(&dir.join("junk.jsonl")).is_err());
}

#[test]
fn default_dir_matches_pi() {
    // Pi: `--${cwd.replace(/^[/\\]/, "").replace(/[/\\:]/g, "-")}--` on the absolute cwd, so a Windows drive keeps
    // its letter (`C:\home\me\src\x` -> `C--home-me-src-x`). The expected path is joined like the product joins it.
    let (cwd, name) = if cfg!(windows) {
        (r"C:\home\me\src\x", "--C--home-me-src-x--")
    } else {
        ("/home/me/src/x", "--home-me-src-x--")
    };
    let agent = Path::new("/a/agent");
    assert_eq!(
        spidair_session::default_session_dir(agent, Path::new(cwd)),
        agent.join("sessions").join(name)
    );
}

#[test]
fn floats_read_back_exactly() {
    let dir = temp_dir();
    let mut s = Session::create(&dir, &dir).unwrap();
    let a = s.append_message(user("a")).unwrap();
    let line = r#"{"type":"message","id":"b","parentId":"PARENT","timestamp":"2026-11-28T00:00:00.000Z","message":{"role":"assistant","content":[],"api":"x","provider":"p","model":"m","usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{"input":0.14498540000000001,"output":0.0036600000000000005,"cacheRead":0,"cacheWrite":0,"total":0.15}},"stopReason":"stop","timestamp":3}}"#;
    let mut f = fs::OpenOptions::new().append(true).open(s.path()).unwrap();
    writeln!(f, "{}", line.replace("PARENT", &a)).unwrap();
    let ctx = serde_json::to_string(&Session::open(s.path()).unwrap().build_context().unwrap()).unwrap();
    assert!(
        ctx.contains("0.14498540000000001") && ctx.contains("0.0036600000000000005"),
        "{ctx}"
    );
}

/// Deliberate divergence: a legacy `model_change {"model": "prov/id"}` is split into provider and modelId here
/// (fork behaviour), while Pi's `buildSessionContext` returns `model: {}` for it. Only the `model` field may
/// differ; messages and thinkingLevel must match Pi exactly.
#[test]
fn legacy_model_change_differs_from_pi_only_in_model_field() {
    let dir = temp_dir();
    let mut s = Session::create(&dir, Path::new("/work")).unwrap();
    s.append_message(user("hi")).unwrap();
    let a1 = s.append_message(assistant("hello")).unwrap();
    drop(s);
    let path = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    append_raw(
        &path,
        &[
            json!({"type": "model_change", "id": "m1", "parentId": a1, "timestamp": "2026-11-28T00:00:03.000Z",
            "model": "anthropic/claude-x"}),
        ],
    );
    let mut s = Session::open(&path).unwrap();
    s.append_thinking_level_change(ThinkingLevel::High).unwrap();
    s.append_message(user("again")).unwrap();

    let mut ours = context_json(&path);
    assert_eq!(ours["model"], json!({"provider": "anthropic", "modelId": "claude-x"}));
    let Some(mut pi) = pi_context(&path) else {
        eprintln!("node or the Pi build missing: skipped");
        return;
    };
    assert_eq!(pi["model"], json!({}), "Pi drops the legacy model");
    ours.as_object_mut().unwrap().remove("model");
    pi.as_object_mut().unwrap().remove("model");
    assert_eq!(ours["thinkingLevel"], "high");
    assert_eq!(ours, pi, "everything but the model field matches Pi");
}
