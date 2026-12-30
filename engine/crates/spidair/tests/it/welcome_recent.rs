//! The welcome's background reads (`spidair::welcome_recent`): the Resume list (newest first, the current session left
//! out, this folder only, names and models from the session file, the read limits of 64 KB head and 8 MB tail), the
//! Todo list of the newest session, the extension and context-file counts, and the usage cache.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::json;
use spidair::welcome_recent::{
    HEAD_BYTES, Reads, TAIL_BUDGET, context_count, extension_count, read_all, read_recent, spawn, usage,
};
use spidair_tui::app::UiRequest;
use spidair_tui::boot::welcome_data::{TodoItem, WelcomeProvider, WelcomeTodo, WelcomeUsage};
use std::collections::BTreeMap;
use tokio::sync::mpsc::unbounded_channel;

/// The folder the tests run as: an absolute path in the platform's own form (`/work` on Unix, `C:\work` on Windows),
/// as the product compares it with `std::path::absolute` of the session's header `cwd`. Nothing has to exist.
fn folder() -> PathBuf {
    std::path::absolute("work").unwrap()
}

/// The header of a session started in `cwd`. The JSON encoding escapes the separators of a Windows path.
fn header_in(cwd: &Path) -> String {
    json!({"type":"session","version":3,"id":"sess","timestamp":"2026-11-26T00:00:00.000Z",
        "cwd": cwd.to_str().unwrap()})
    .to_string()
}

/// A session line in Pi's format: `session` header first, then entries with `id` and `parentId`.
fn user(id: &str, parent: &str, text: &str) -> String {
    json!({"type":"message","id":id,"parentId":parent,"timestamp":"2026-11-26T00:00:01.000Z",
        "message":{"role":"user","content":[{"type":"text","text":text}],"timestamp":1_795_652_051_000_u64}})
    .to_string()
}

fn model(id: &str, parent: &str, model_id: &str) -> String {
    json!({"type":"model_change","id":id,"parentId":parent,"timestamp":"2026-11-26T00:00:02.000Z",
        "provider":"anthropic","modelId":model_id})
    .to_string()
}

fn name(id: &str, parent: &str, name: &str) -> String {
    json!({"type":"session_info","id":id,"parentId":parent,"timestamp":"2026-11-26T00:00:03.000Z","name":name})
        .to_string()
}

/// Writes `lines` as `<dir>/<file>` with the given age: `secs` after the epoch, so the order is fixed.
fn write(dir: &Path, file: &str, lines: &[String], secs: u64) -> PathBuf {
    write_in(dir, file, &header_in(&folder()), lines, secs)
}

/// As [`write`], with the session header `header` (for a session of another folder).
fn write_in(dir: &Path, file: &str, header: &str, lines: &[String], secs: u64) -> PathBuf {
    let path = dir.join(file);
    let mut body = String::from(header);
    body.push('\n');
    for line in lines {
        body.push_str(line);
        body.push('\n');
    }
    fs::write(&path, body).unwrap();
    let f = File::options().write(true).open(&path).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
    path
}

fn titles(dir: &Path, current: Option<&Path>) -> Vec<String> {
    read_recent(dir, &folder(), current)
        .sessions
        .into_iter()
        .map(|s| s.title)
        .collect()
}

#[test]
fn newest_first_and_the_current_session_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a-old.jsonl", &[user("u1", "sess", "old question")], 1_000);
    write(dir.path(), "b-mid.jsonl", &[user("u1", "sess", "mid question")], 2_000);
    write(dir.path(), "c-new.jsonl", &[user("u1", "sess", "new question")], 3_000);
    let current = write(dir.path(), "d-current.jsonl", &[user("u1", "sess", "this run")], 4_000);
    assert_eq!(
        titles(dir.path(), Some(&current)),
        ["new question", "mid question", "old question"],
        "the three newest others, newest first, without the current one"
    );
    assert_eq!(
        titles(dir.path(), None).first().map(String::as_str),
        Some("this run"),
        "without a current session the newest file is first"
    );
}

#[test]
fn only_the_first_three_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5u64 {
        write(
            dir.path(),
            &format!("s{i}.jsonl"),
            &[user("u1", "sess", &format!("q{i}"))],
            1_000 + i,
        );
    }
    assert_eq!(titles(dir.path(), None), ["q4", "q3", "q2"]);
}

#[test]
fn name_wins_over_the_first_message_and_the_last_model_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    let lines = [
        user("u1", "sess", "  first\n  message  "),
        model("m1", "u1", "claude-old"),
        name("n1", "m1", "  Named one  "),
        model("m2", "n1", "claude-opus-5-5"),
    ];
    write(dir.path(), "named.jsonl", &lines, 2_000);
    write(
        dir.path(),
        "plain.jsonl",
        &[user("u1", "sess", "  first\n  message  ")],
        1_000,
    );
    let got = read_recent(dir.path(), &folder(), None).sessions;
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].title, "Named one");
    assert!(got[0].named);
    assert_eq!(got[0].model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(got[0].mtime_ms, 2_000_000);
    assert_eq!(got[1].title, "first message", "whitespace collapsed");
    assert!(!got[1].named);
    assert_eq!(got[1].model, None);
}

#[test]
fn files_without_a_conversation_or_name_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "empty.jsonl", &[model("m1", "sess", "claude")], 3_000);
    write(dir.path(), "real.jsonl", &[user("u1", "sess", "kept")], 1_000);
    fs::write(dir.path().join("broken.jsonl"), "not a session\n").unwrap();
    assert_eq!(titles(dir.path(), None), ["kept"]);
}

#[test]
fn a_name_after_the_head_is_found_in_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let filler = json!({"type":"custom","id":"pad","parentId":"sess","data":"x".repeat(1024)}).to_string();
    let mut lines = vec![user("u1", "sess", "long session"), name("n0", "u1", "stale name")];
    for i in 0..(HEAD_BYTES / 1024 * 3) {
        lines.push(filler.replace("\"pad\"", &format!("\"pad{i}\"")));
    }
    lines.push(name("n1", "pad0", "Newest name"));
    lines.push(model("m1", "n1", "claude-haiku-5-5"));
    write(dir.path(), "long.jsonl", &lines, 1_000);
    let got = read_recent(dir.path(), &folder(), None).sessions;
    assert_eq!(got[0].title, "Newest name");
    assert_eq!(got[0].model.as_deref(), Some("claude-haiku-5-5"));
}

#[test]
fn nothing_beyond_the_tail_budget_is_read() {
    let dir = tempfile::tempdir().unwrap();
    // A name at about 1.2 MB: past the 64 KB head, and before the last 8 MB of a file of about 9.4 MB.
    let filler = |i: usize, size: usize| {
        json!({"type":"custom","id":format!("f{i}"),"parentId":"sess","data":"y".repeat(size)}).to_string()
    };
    let mut lines = vec![user("u1", "sess", "first words")];
    lines.extend((0..300).map(|i| filler(i, 4096)));
    lines.push(name("n0", "f299", "buried name"));
    let after = usize::try_from((TAIL_BUDGET + (1 << 20)) / 4096 + 1).unwrap();
    lines.extend((300..300 + after).map(|i| filler(i, 4096)));
    let path = write(dir.path(), "huge.jsonl", &lines, 1_000);
    assert!(fs::metadata(&path).unwrap().len() > TAIL_BUDGET + 1024 * 1024);
    let got = read_recent(dir.path(), &folder(), None).sessions;
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].title, "first words",
        "the old name is out of reach, so the first message shows"
    );
    assert!(!got[0].named);
}

#[test]
fn a_missing_folder_gives_no_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("none");
    assert_eq!(read_recent(&missing, &folder(), None).sessions.len(), 0);
}

#[test]
fn the_reads_arrive_on_the_ui_channel_without_blocking_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.jsonl", &[user("u1", "sess", "from the thread")], 1_000);
    let agent = tempfile::tempdir().unwrap();
    // On Unix the usage cache is a FIFO: the reads cannot end before the test writes it.
    #[cfg(unix)]
    let cache = {
        let cache = agent.path().join("usage-cache.json");
        let made = std::process::Command::new("mkfifo").arg(&cache).status().unwrap();
        assert!(made.success(), "mkfifo {}", cache.display());
        cache
    };
    let (tx, mut rx) = unbounded_channel();
    let reads = reads(dir.path(), agent.path(), None);
    let (returned_tx, returned) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        spawn(reads, tx);
        returned_tx.send(()).ok();
    });
    returned
        .recv_timeout(Duration::from_secs(10))
        .expect("spawn returns while a read is blocked");
    #[cfg(unix)]
    {
        assert!(rx.try_recv().is_err(), "nothing arrives while a read is blocked");
        fs::write(&cache, "{}").unwrap();
    }
    match rx.blocking_recv() {
        Some(UiRequest::SetRecent(recent)) => {
            let titles: Vec<_> = recent.sessions.iter().map(|s| s.title.as_str()).collect();
            assert_eq!(titles, ["from the thread"]);
        }
        other => panic!("expected SetRecent, got {other:?}"),
    }
}

/// A todo tool result that sets `items` (`[text, status]` pairs, ids counted from 1).
fn todo_result(id: &str, parent: &str, items: &[(&str, &str)]) -> String {
    let items: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, (text, status))| json!({"id": i + 1, "text": text, "status": status}))
        .collect();
    json!({"type":"message","id":id,"parentId":parent,"timestamp":"2026-11-26T00:00:04.000Z",
        "message":{"role":"toolResult","toolCallId":"c1","toolName":"todo","isError":false,"timestamp":1,
            "content":[{"type":"text","text":"ok"}],
            "details":{"state":{"items":items,"nextId":items.len() + 1},"action":"set"}}})
    .to_string()
}

fn clear(id: &str, parent: &str) -> String {
    json!({"type":"custom","id":id,"parentId":parent,"customType":"spidair-todo-clear"}).to_string()
}

fn reads(dir: &Path, agent: &Path, current: Option<&Path>) -> Reads {
    Reads {
        dir: dir.to_path_buf(),
        cwd: folder(),
        current: current.map(Path::to_path_buf),
        agent_dir: agent.to_path_buf(),
        no_context_files: false,
        append_system_prompt: false,
    }
}

#[test]
fn sessions_of_other_folders_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    write_in(
        dir.path(),
        "other.jsonl",
        &header_in(&folder().join("elsewhere")),
        &[user("u1", "sess", "other folder")],
        3_000,
    );
    write(dir.path(), "here-old.jsonl", &[user("u1", "sess", "here old")], 1_000);
    write(dir.path(), "here-new.jsonl", &[user("u1", "sess", "here new")], 2_000);
    assert_eq!(titles(dir.path(), None), ["here new", "here old"]);
    let got = read_recent(dir.path(), &folder().join("elsewhere"), None);
    let titles: Vec<_> = got.sessions.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["other folder"], "the other folder lists its own sessions");
}

#[test]
fn the_todo_list_is_the_open_items_of_the_newest_session() {
    let dir = tempfile::tempdir().unwrap();
    let todo = todo_result(
        "t1",
        "u1",
        &[
            ("first", "done"),
            ("second", "in_progress"),
            ("third", "pending"),
            ("fourth", "blocked"),
        ],
    );
    write(
        dir.path(),
        "new.jsonl",
        &[user("u1", "sess", "with a list"), todo],
        2_000,
    );
    write(dir.path(), "old.jsonl", &[user("u1", "sess", "older")], 1_000);
    let got = read_recent(dir.path(), &folder(), None);
    assert_eq!(
        got.todo,
        Some(WelcomeTodo {
            done: 1,
            total: 4,
            open: vec![
                TodoItem {
                    text: "second".into(),
                    in_progress: true,
                },
                TodoItem {
                    text: "third".into(),
                    in_progress: false,
                },
                TodoItem {
                    text: "fourth".into(),
                    in_progress: false,
                },
            ],
        }),
        "blocked counts as pending, as Node shows it"
    );
}

#[test]
fn a_clear_entry_or_a_finished_list_gives_no_todo() {
    let dir = tempfile::tempdir().unwrap();
    let todo = todo_result("t1", "u1", &[("open", "pending")]);
    write(
        dir.path(),
        "cleared.jsonl",
        &[user("u1", "sess", "cleared"), todo, clear("c1", "t1")],
        2_000,
    );
    assert_eq!(read_recent(dir.path(), &folder(), None).todo, None);
    let finished = todo_result("t2", "u1", &[("a", "done"), ("b", "done")]);
    write(
        dir.path(),
        "cleared.jsonl",
        &[user("u1", "sess", "finished"), finished],
        3_000,
    );
    assert_eq!(read_recent(dir.path(), &folder(), None).todo, None);
}

#[test]
fn only_the_newest_session_gives_the_todo_list() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "old.jsonl",
        &[
            user("u1", "sess", "older"),
            todo_result("t1", "u1", &[("old item", "pending")]),
        ],
        1_000,
    );
    write(dir.path(), "new.jsonl", &[user("u1", "sess", "newer")], 2_000);
    assert_eq!(read_recent(dir.path(), &folder(), None).todo, None);
}

#[test]
fn a_todo_mark_in_the_unread_middle_is_not_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let filler =
        |i: usize| json!({"type":"custom","id":format!("f{i}"),"parentId":"sess","data":"z".repeat(4096)}).to_string();
    let mut lines = vec![
        user("u1", "sess", "long"),
        todo_result("t1", "u1", &[("buried", "pending")]),
    ];
    lines.extend((0..300).map(filler));
    let after = usize::try_from((TAIL_BUDGET + (1 << 20)) / 4096 + 1).unwrap();
    lines.extend((300..300 + after).map(filler));
    write(dir.path(), "huge.jsonl", &lines, 1_000);
    let got = read_recent(dir.path(), &folder(), None);
    assert_eq!(got.sessions.len(), 1);
    assert_eq!(got.todo, None, "the list may have changed past the tail budget");
}

#[test]
fn extensions_count_the_enabled_builtins_and_user_extensions() {
    let agent = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();
    let builtin: Vec<String> = spidair_extmgr::builtin_manifests()
        .iter()
        .filter_map(|s| s.loaded.as_ref().ok().map(|l| l.manifest.id.clone()))
        .collect();
    let base = extension_count(agent.path(), ext.path());
    assert!(base > 0, "the built-ins that are on are counted");
    let user_dir = ext.path().join("user-ext");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(
        user_dir.join("extension.toml"),
        "id = \"user-ext\"\nname = \"user-ext\"\nversion = \"0.1.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\n",
    )
    .unwrap();
    assert_eq!(
        extension_count(agent.path(), ext.path()),
        base + 1,
        "an installed user extension is on"
    );
    fs::write(
        agent.path().join("settings.json"),
        serde_json::json!({"nativeExtensions": {"disabled": builtin}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        extension_count(agent.path(), ext.path()),
        1,
        "only the user extension is left"
    );
    fs::write(
        agent.path().join("settings.json"),
        serde_json::json!({"nativeExtensions": {"disabled": ["user-ext"]}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        extension_count(agent.path(), ext.path()),
        base,
        "a disabled user extension is not counted"
    );
}

#[test]
fn context_files_are_the_prompt_ones_plus_the_append_file() {
    let cwd = tempfile::tempdir().unwrap();
    let agent = tempfile::tempdir().unwrap();
    fs::write(cwd.path().join("AGENTS.md"), "project rules").unwrap();
    assert_eq!(context_count(cwd.path(), agent.path(), false, false), 1);
    assert_eq!(
        context_count(cwd.path(), agent.path(), false, true),
        2,
        "the append file counts"
    );
    assert_eq!(
        context_count(cwd.path(), agent.path(), true, false),
        0,
        "--no-context-files"
    );
    fs::write(agent.path().join("AGENTS.md"), "global rules").unwrap();
    assert_eq!(
        context_count(cwd.path(), agent.path(), false, false),
        2,
        "the global file counts too"
    );
}

#[test]
fn usage_is_the_cache_of_the_connected_providers() {
    let agent = tempfile::tempdir().unwrap();
    let env = BTreeMap::new();
    assert_eq!(
        usage(agent.path(), &env),
        WelcomeUsage::empty(),
        "no cache: the placeholder"
    );
    fs::write(
        agent.path().join("usage-cache.json"),
        r#"{"anthropic":{"fetchedAt":1700000000000,"result":{"id":"anthropic","label":"Anthropic","status":"ok",
            "windows":[{"label":"5h window","utilizationPct":73,"resetsAt":"2023-11-14T22:13:20Z"},
                       {"label":"7d window","utilizationPct":12,"detail":"rate-limited"}]}}}"#,
    )
    .unwrap();
    let got = usage(agent.path(), &env);
    assert_eq!(got.fetched_at_ms, Some(1_700_000_000_000));
    assert_eq!(got.providers.len(), 1, "no auth: the cache's providers");
    let p: &WelcomeProvider = &got.providers[0];
    assert_eq!(p.label, "Anthropic");
    assert_eq!(
        p.slots[0].as_ref().map(|s| (s.pct, s.resets_at_ms, s.limited)),
        Some((73.0, Some(1_700_000_000_000), false))
    );
    assert_eq!(p.slots[1].as_ref().map(|s| (s.pct, s.limited)), Some((12.0, true)));
    assert!(p.slots[2].is_none());
    assert_eq!(
        p.note.as_deref(),
        Some("5h window 73% · 7d window 12%"),
        "the note is the window line, as Node"
    );
}

#[test]
fn a_connected_provider_without_a_cache_entry_says_so() {
    let agent = tempfile::tempdir().unwrap();
    fs::write(
        agent.path().join("auth.json"),
        r#"{"opencode-go":{"key":"not-a-real-key"}}"#,
    )
    .unwrap();
    fs::write(
        agent.path().join("usage-cache.json"),
        r#"{"anthropic":{"fetchedAt":5,"result":{"id":"anthropic","label":"Anthropic","status":"ok"}}}"#,
    )
    .unwrap();
    let env = BTreeMap::new();
    let got = usage(agent.path(), &env);
    assert_eq!(got.providers.len(), 1, "the connected provider only");
    assert_eq!(got.providers[0].note.as_deref(), Some("no data · /usage"));
    assert_eq!(
        got.fetched_at_ms, None,
        "the cache entries of unconnected providers are not used"
    );
}

#[test]
fn read_all_fills_the_counts_and_the_usage() {
    let dir = tempfile::tempdir().unwrap();
    let agent = tempfile::tempdir().unwrap();
    // A project folder of its own: its context files are only the ones written here.
    let cwd = tempfile::tempdir().unwrap();
    write_in(
        dir.path(),
        "a.jsonl",
        &header_in(cwd.path()),
        &[user("u1", "sess", "listed")],
        1_000,
    );
    fs::write(cwd.path().join("AGENTS.md"), "project rules").unwrap();
    fs::write(agent.path().join("AGENTS.md"), "global rules").unwrap();
    // The login keeps the provider listed whatever keys the test's environment holds.
    fs::write(
        agent.path().join("auth.json"),
        r#"{"anthropic":{"key":"not-a-real-key"}}"#,
    )
    .unwrap();
    fs::write(
        agent.path().join("usage-cache.json"),
        r#"{"anthropic":{"fetchedAt":1700000000000,"result":{"id":"anthropic","label":"Anthropic","status":"ok",
            "windows":[{"label":"5h window","utilizationPct":73}]}}}"#,
    )
    .unwrap();
    let mut reads = reads(dir.path(), agent.path(), None);
    reads.cwd = cwd.path().to_path_buf();
    let got = read_all(&reads);
    assert_eq!(got.sessions.len(), 1);
    assert_eq!(got.context_files, 2, "the project file and the global one");
    assert_eq!(got.usage.fetched_at_ms, Some(1_700_000_000_000));
    let cached: Vec<f64> = got
        .usage
        .providers
        .iter()
        .filter_map(|p| p.slots[0].as_ref().map(|s| s.pct))
        .collect();
    assert_eq!(cached, [73.0]);
    assert!(got.extensions > 0, "the built-ins that are on are counted");
}
