//! Session tolerance: Pi's lenient reading of session files. Unknown entry types and garbage are skipped
//! (`pi_compat` covers the happy paths); these tests cover the legacy and null-valued cases the index and the
//! entry parser must not lose. Both the index (context settings) and the parsed entries must agree.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::common;

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use common::{pi_context, temp_dir};
use serde_json::{Value, json};
use spidair_session::{Entry, Session, with_load_progress};

const TS: &str = "2026-11-28T00:00:01.000Z";

/// A user message entry `id` under `parent` (null for the root).
fn user_entry(id: &str, parent: Option<&str>, text: &str) -> Value {
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": TS,
        "message": {"role": "user", "content": text, "timestamp": 1}})
}

/// Writes the header and then `lines` verbatim: garbage has to stay exactly as written.
fn write_lines(path: &PathBuf, lines: &[String]) {
    let mut text = serde_json::to_string(&header()).unwrap();
    for line in lines {
        text.push('\n');
        text.push_str(line);
    }
    text.push('\n');
    fs::write(path, text).unwrap();
}

/// The context texts of `session` (user messages only), as Pi's `messages[].content` strings.
fn texts(session: &Session) -> Vec<String> {
    let ctx = serde_json::to_value(session.build_context().unwrap()).unwrap();
    ctx["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["content"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Asserts that a read-only `session` refuses to append and leaves the file bytes alone.
fn assert_refuses_writes(session: &mut Session, path: &PathBuf, before: &[u8]) {
    assert!(session.is_read_only());
    let err = session.append_message(user("refused")).unwrap_err().to_string();
    assert!(err.contains("read-only"), "append must fail as read-only, got: {err}");
    assert_eq!(
        fs::read(path).unwrap(),
        before,
        "a refused append must not touch the file"
    );
}

/// A fresh file in the test temp dir.
fn temp_file(name: &str) -> PathBuf {
    temp_dir().join(format!("{name}.jsonl"))
}

fn header() -> Value {
    json!({"type": "session", "version": 3, "id": "s1", "timestamp": "2026-11-28T00:00:00.000Z", "cwd": "/tmp"})
}

fn write_session(path: &PathBuf, entries: &[Value]) {
    let mut lines = vec![serde_json::to_string(&header()).unwrap()];
    lines.extend(entries.iter().map(|e| serde_json::to_string(e).unwrap()));
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(path, text).unwrap();
}

#[test]
fn legacy_model_change_splits_at_first_slash() {
    let path = temp_file("legacy-model");
    write_session(
        &path,
        &[
            json!({"type": "model_change", "id": "m1", "parentId": null, "timestamp": "2026-11-28T00:00:01.000Z", "model": "prov/id"}),
        ],
    );
    let session = Session::open(&path).unwrap();
    let entry = session.entry("m1").unwrap();
    let Entry::ModelChange(m) = entry else {
        panic!("legacy model_change must parse as a model_change, got {entry:?}");
    };
    assert_eq!(m.provider, "prov");
    assert_eq!(m.model_id, "id");
    assert!(
        !m.extra.contains_key("model"),
        "the consumed legacy `model` key must not survive: extra={:?}",
        m.extra
    );
    let ctx = session.build_context().unwrap();
    let model = ctx.model.expect("context has a model");
    assert_eq!(model.provider, "prov");
    assert_eq!(model.model_id, "id");
}

#[test]
fn legacy_model_change_without_slash_keeps_model_in_extra() {
    let path = temp_file("legacy-model-noslash");
    write_session(
        &path,
        &[
            json!({"type": "model_change", "id": "m1", "parentId": null, "timestamp": "2026-11-28T00:00:01.000Z", "model": "just-a-model"}),
        ],
    );
    let session = Session::open(&path).unwrap();
    let entry = session.entry("m1").unwrap();
    let Entry::ModelChange(m) = entry else {
        panic!("legacy model_change must parse as a model_change, got {entry:?}");
    };
    assert_eq!(m.provider, "");
    assert_eq!(m.model_id, "");
    assert_eq!(m.extra.get("model").and_then(Value::as_str), Some("just-a-model"));
}

#[test]
fn thinking_level_null_is_kept() {
    let path = temp_file("null-thinking");
    write_session(
        &path,
        &[
            json!({"type": "thinking_level_change", "id": "t1", "parentId": null, "timestamp": "2026-11-28T00:00:01.000Z", "thinkingLevel": null}),
        ],
    );
    let session = Session::open(&path).unwrap();
    let entry = session.entry("t1").unwrap();
    let Entry::ThinkingLevelChange(ref t) = entry else {
        panic!("a null thinkingLevel must parse as a thinking_level_change, got {entry:?}");
    };
    assert_eq!(t.thinking_level, None);
    // The entry round-trips verbatim with its null.
    let line = serde_json::to_value(&entry).unwrap();
    assert_eq!(line["thinkingLevel"], Value::Null, "null is kept verbatim");
    // The context keeps the null, as Pi does (not a bogus "off", not "").
    let ctx = session.build_context().unwrap();
    assert_eq!(ctx.thinking_level, None);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(pi["thinkingLevel"], Value::Null, "Pi's thinkingLevel");
        assert_eq!(
            serde_json::to_value(&ctx).unwrap()["thinkingLevel"],
            pi["thinkingLevel"]
        );
    }
}

#[test]
fn thinking_level_null_after_a_level_wins() {
    let path = temp_file("null-thinking-wins");
    write_session(
        &path,
        &[
            json!({"type": "thinking_level_change", "id": "t0", "parentId": null, "timestamp": "2026-11-28T00:00:00.000Z", "thinkingLevel": "high"}),
            json!({"type": "thinking_level_change", "id": "t1", "parentId": "t0", "timestamp": "2026-11-28T00:00:01.000Z", "thinkingLevel": null}),
        ],
    );
    let session = Session::open(&path).unwrap();
    let ctx = session.build_context().unwrap();
    assert_eq!(ctx.thinking_level, None, "the null change wins over the earlier high");
    if let Some(pi) = pi_context(&path) {
        assert_eq!(pi["thinkingLevel"], Value::Null, "Pi's thinkingLevel");
        assert_eq!(
            serde_json::to_value(&ctx).unwrap()["thinkingLevel"],
            pi["thinkingLevel"]
        );
    }
}

#[test]
fn no_thinking_change_is_off() {
    let path = temp_file("no-thinking");
    write_session(
        &path,
        &[
            json!({"type": "message", "id": "u1", "parentId": null, "timestamp": "2026-11-28T00:00:01.000Z",
            "message": {"role": "user", "content": "hi", "timestamp": 1}}),
        ],
    );
    let ctx = Session::open(&path).unwrap().build_context().unwrap();
    assert_eq!(
        ctx.thinking_level.as_deref(),
        Some("off"),
        "the default when the path never changed it"
    );
    if let Some(pi) = pi_context(&path) {
        assert_eq!(pi["thinkingLevel"], "off", "Pi's default");
    }
}

fn user(text: &str) -> spidair_types::Message {
    spidair_types::Message::User(spidair_types::UserMessage {
        content: spidair_types::UserContent::Text(text.to_owned()),
        timestamp: 1,
        extra: spidair_types::Extra::new(),
    })
}

/// Garbage lines (not JSON, broken JSON) are skipped and counted, and kept verbatim; a JSON value that is not an
/// entry is counted as unknown, which makes the file read-only. Pi skips them too, so its context agrees.
#[test]
fn garbage_lines_are_skipped_counted_and_kept() {
    let path = temp_file("garbage");
    write_lines(
        &path,
        &[
            user_entry("u1", None, "one").to_string(),
            "not json".into(),
            "{ broken".into(),
            "[1,2]".into(),
            user_entry("u2", Some("u1"), "two").to_string(),
        ],
    );
    let before = fs::read(&path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert_eq!(
        session.path_entries().unwrap().len(),
        2,
        "only the two messages are entries"
    );
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (2, 1));
    assert_eq!(texts(&session), ["one", "two"]);
    assert_eq!(fs::read(&path).unwrap(), before, "open never rewrites the file");
    assert_refuses_writes(&mut session, &path, &before);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }
}

/// A second `session` line in the body is ignored, not counted: Pi's `_buildIndex` skips it too, and the
/// header is still the first one.
#[test]
fn second_header_in_body_is_skipped() {
    let path = temp_file("second-header");
    let mut second = header();
    second["id"] = "s2".into();
    write_lines(
        &path,
        &[
            user_entry("u1", None, "one").to_string(),
            second.to_string(),
            user_entry("u2", Some("u1"), "two").to_string(),
        ],
    );
    let mut session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 0));
    assert!(!session.is_read_only());
    assert_eq!(session.id(), "s1", "the first header stays the header");
    assert_eq!(session.len(), 2);
    assert_eq!(texts(&session), ["one", "two"]);
    session.append_message(user("three")).unwrap();
    assert_eq!(texts(&session), ["one", "two", "three"]);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }
}

/// An entry without a string id, and one whose `parentId` is a number, are skipped and counted, so the session
/// is read-only. The valid entries load and the bad lines are kept as written.
///
/// Divergence from Pi: Pi keeps such a line in its tree. In the middle of the file it does not change Pi's context
/// (checked below); as the last line Pi resumes at it (an entry without id, or the bad-parent entry, which
/// ends the path), while we skip it and resume at the last valid entry.
#[test]
fn missing_id_and_bad_parent_are_skipped_and_flagged() {
    let path = temp_file("missing-id");
    let no_id = json!({"type": "message", "parentId": "u1", "timestamp": TS,
        "message": {"role": "user", "content": "anonymous", "timestamp": 1}});
    let bad_parent = json!({"type": "message", "id": "bad", "parentId": 5, "timestamp": TS,
        "message": {"role": "user", "content": "bad parent", "timestamp": 1}});
    write_lines(
        &path,
        &[
            user_entry("u1", None, "one").to_string(),
            no_id.to_string(),
            bad_parent.to_string(),
            user_entry("u2", Some("u1"), "two").to_string(),
        ],
    );
    let before = fs::read(&path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 2));
    assert_eq!(session.len(), 2, "the valid entries load");
    assert_eq!(texts(&session), ["one", "two"]);
    assert!(session.entry("bad").is_err(), "the bad-parent entry is not in the tree");
    assert_refuses_writes(&mut session, &path, &before);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }

    // The same two lines at the end: Pi resumes at them, we do not.
    let tail = temp_file("missing-id-last");
    write_lines(
        &tail,
        &[
            user_entry("u1", None, "one").to_string(),
            user_entry("u2", Some("u1"), "two").to_string(),
            no_id.to_string(),
        ],
    );
    let tail_session = Session::open(&tail).unwrap();
    assert_eq!(texts(&tail_session), ["one", "two"]);
    if let Some(pi) = pi_context(&tail) {
        assert_eq!(
            pi["messages"][1]["content"], "anonymous",
            "Pi resumes at the entry without id"
        );
        assert_ne!(serde_json::to_value(tail_session.build_context().unwrap()).unwrap(), pi);
    }
}

#[test]
fn duplicate_id_fails_on_append() {
    let path = temp_file("duplicate");
    write_lines(
        &path,
        &[
            user_entry("a", None, "first").to_string(),
            user_entry("b", Some("a"), "child").to_string(),
            user_entry("a", None, "second").to_string(),
        ],
    );
    let before = fs::read(&path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert!(session.is_read_only());
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 1));
    let Entry::Message(m) = session.entry("a").unwrap() else {
        panic!("a must be a message");
    };
    assert!(
        matches!(&m.message, spidair_types::Message::User(u) if matches!(&u.content, spidair_types::UserContent::Text(t) if t == "second")),
        "the later line wins: {m:?}"
    );
    assert_eq!(session.leaf_id(), Some("a"), "the last line stays the leaf");
    assert_eq!(texts(&session), ["second"]);
    assert_refuses_writes(&mut session, &path, &before);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }
}

/// On a file over the index threshold the counts come out the same on the cold open (scan, index written) and on
/// the next open (index read), and the bytes never change.
#[test]
fn tolerance_counts_are_stable_on_the_index_path() {
    let path = temp_file("index-path");
    let padding = "x".repeat(2000);
    let mut lines = vec!["not json".to_owned()];
    let mut parent = None;
    for i in 0..600 {
        let id = format!("m{i}");
        lines.push(user_entry(&id, parent.as_deref(), &padding).to_string());
        parent = Some(id);
        if i == 300 {
            lines.push("{ broken".into());
        }
    }
    lines.push(user_entry("m0", parent.as_deref(), "repeated").to_string());
    write_lines(&path, &lines);
    let before = fs::read(&path).unwrap();
    assert!(before.len() > 1 << 20, "the file must be over the index threshold");

    let cold = Session::open(&path).unwrap();
    let index = PathBuf::from(format!("{}.idx", path.display()));
    assert!(index.exists(), "the index is written on the cold open");
    let scanned = Rc::new(Cell::new(0));
    let sink = Rc::clone(&scanned);
    let warm = with_load_progress(Rc::new(move |bytes| sink.set(sink.get() + bytes)), || {
        Session::open(&path).unwrap()
    });
    assert_eq!(scanned.get(), 0, "the next open reads the index, not the lines");
    assert_eq!((cold.garbage_lines(), cold.unknown_lines()), (2, 1));
    assert_eq!((warm.garbage_lines(), warm.unknown_lines()), (2, 1));
    assert_eq!(cold.len(), warm.len());
    assert_eq!(fs::read(&path).unwrap(), before);
}

/// An old-format file is migrated in place, which rewrites it: the garbage lines survive verbatim, and a
/// non-object line does not break the migration.
#[test]
fn migration_keeps_garbage_lines_verbatim() {
    let path = temp_file("migrate-garbage");
    let v1_header = json!({"type": "session", "id": "s1", "timestamp": TS, "cwd": "/tmp"});
    let v1_message = |text: &str| {
        json!({"type": "message", "timestamp": TS,
        "message": {"role": "user", "content": text, "timestamp": 1}})
    };
    let text = format!(
        "{}\n{}\nnot json\n[1,2]\n{}\n",
        v1_header,
        v1_message("one"),
        v1_message("two")
    );
    fs::write(&path, text).unwrap();
    let session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (1, 1));
    assert!(session.is_read_only());
    assert_eq!(texts(&session), ["one", "two"]);
    let rewritten = fs::read_to_string(&path).unwrap();
    assert!(rewritten.contains("\nnot json\n"), "garbage kept verbatim: {rewritten}");
    assert!(rewritten.contains("\n[1,2]\n"), "non-object kept verbatim: {rewritten}");
}

/// Unknown entry types are tree nodes: they keep their place in the path and in the file, contribute no messages,
/// and never make the session read-only. Their fields are not read as known kinds, so a field that reuses a known
/// name with another JSON type (`message: "text"`, `provider: 5`, `thinkingLevel: 3`) does not break the line.
/// Pi agrees on the context (it ignores unknown types).
#[test]
fn unknown_entry_types_are_tree_nodes_and_round_trip() {
    let path = temp_file("unknown-tree");
    let f1 = json!({"type": "future_thing", "id": "f1", "parentId": "a", "timestamp": TS,
        "payload": {"x": [1, 2]}, "note": "keep me"})
    .to_string();
    write_lines(
        &path,
        &[
            user_entry("a", None, "a").to_string(),
            f1.clone(),
            user_entry("b", Some("f1"), "b").to_string(),
        ],
    );
    let before = fs::read(&path).unwrap();
    let session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 0));
    assert!(!session.is_read_only());
    let path_entries = session.path_entries().unwrap();
    let kinds: Vec<&str> = path_entries.iter().map(Entry::kind).collect();
    assert_eq!(kinds, ["message", "future_thing", "message"]);
    assert!(matches!(session.entry("f1").unwrap(), Entry::Other(_)));
    assert_eq!(texts(&session), ["a", "b"], "the unknown entry contributes no messages");
    assert!(
        String::from_utf8(before.clone()).unwrap().lines().any(|l| l == f1),
        "the unknown line is kept byte for byte"
    );
    let ctx = serde_json::to_value(session.build_context().unwrap()).unwrap();
    if let Some(pi) = pi_context(&path) {
        assert_eq!(ctx, pi);
    }
    assert_eq!(fs::read(&path).unwrap(), before, "open never rewrites the file");

    odd_fields_stay_tree_nodes();
}

/// Known field names with other JSON types: still a tree node, and a message resumes through it.
fn odd_fields_stay_tree_nodes() {
    let odd = temp_file("unknown-odd-fields");
    let f2 = json!({"type": "future_thing", "id": "f2", "parentId": "a", "timestamp": TS,
        "message": "text", "provider": 5, "modelId": [1], "model": {}, "thinkingLevel": 3,
        "firstKeptEntryId": null, "customType": false});
    write_lines(&odd, &[user_entry("a", None, "a").to_string(), f2.to_string()]);
    let mut session = Session::open(&odd).unwrap();
    assert_eq!(
        (session.garbage_lines(), session.unknown_lines()),
        (0, 0),
        "the odd fields do not make the line bad"
    );
    assert!(!session.is_read_only());
    assert_eq!(session.leaf_id(), Some("f2"));
    assert!(
        matches!(session.entry("f2").unwrap(), Entry::Other(_)),
        "an unknown kind stays Other"
    );
    if let Some(pi) = pi_context(&odd) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }
    session.append_message(user("c")).unwrap();
    let reopened = Session::open(&odd).unwrap();
    let kinds: Vec<String> = reopened
        .path_entries()
        .unwrap()
        .iter()
        .map(|e| e.kind().to_owned())
        .collect();
    assert_eq!(kinds, ["message", "future_thing", "message"]);
    assert_eq!(texts(&reopened), ["a", "c"]);
}

/// A `parentId` that names no entry makes the entry a root: the path starts there, the file opens with no skipped
/// lines, and the session stays writable. Pi opens the same path.
#[test]
fn dangling_parent_opens_as_root_and_stays_writable() {
    let path = temp_file("dangling");
    write_lines(
        &path,
        &[
            user_entry("m1", Some("gone"), "orphan root").to_string(),
            user_entry("m2", Some("m1"), "second").to_string(),
        ],
    );
    let mut session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 0));
    assert!(!session.is_read_only());
    assert_eq!(session.leaf_id(), Some("m2"));
    let ids: Vec<String> = session
        .path_entries()
        .unwrap()
        .iter()
        .map(|e| e.id().to_owned())
        .collect();
    assert_eq!(ids, ["m1", "m2"]);
    assert_eq!(texts(&session), ["orphan root", "second"]);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(session.build_context().unwrap()).unwrap(), pi);
    }

    session.append_message(user("third")).unwrap();
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.len(), 3);
    assert_eq!(texts(&reopened), ["orphan root", "second", "third"]);
    if let Some(pi) = pi_context(&path) {
        assert_eq!(serde_json::to_value(reopened.build_context().unwrap()).unwrap(), pi);
    }

    // A single entry with a dangling parent is a root too, and takes an append.
    let lone = temp_file("dangling-lone");
    write_lines(&lone, &[user_entry("m1", Some("gone"), "only").to_string()]);
    let mut session = Session::open(&lone).unwrap();
    assert!(!session.is_read_only());
    assert_eq!(session.leaf_id(), Some("m1"));
    session.append_message(user("next")).unwrap();
    assert_eq!(texts(&Session::open(&lone).unwrap()), ["only", "next"]);
}

/// A leaf whose chain breaks at a parent the file does not hold opens on that branch, as Pi does, and says so: a
/// healthy file's leaf reaches the root.
#[test]
fn a_leaf_whose_chain_breaks_is_reported_and_its_branch_resumes() {
    let path = temp_file("broken-chain");
    write_session(
        &path,
        &[
            user_entry("u1", None, "one"),
            user_entry("u2", Some("u1"), "two"),
            // The entry an import dropped (omp's model_usage, say) is gone: its child still names it.
            user_entry("u3", Some("dropped"), "three"),
            user_entry("u4", Some("u3"), "four"),
        ],
    );
    let session = Session::open(&path).unwrap();
    assert_eq!(session.leaf_id(), Some("u4"));
    assert!(!session.leaf_reaches_root());
    assert_eq!(texts(&session), ["three", "four"], "the branch the leaf is on");
    assert_eq!(
        session.entries_off_path(),
        2,
        "what the host says is cut off: one and two"
    );

    let healthy = temp_file("healthy-chain");
    write_session(
        &healthy,
        &[user_entry("u1", None, "one"), user_entry("u2", Some("u1"), "two")],
    );
    let session = Session::open(&healthy).unwrap();
    assert!(session.leaf_reaches_root());
    assert_eq!(session.entries_off_path(), 0);
}

/// The log names a session that resumes on a cut-off branch, and only such a session.
#[test]
fn opening_a_session_whose_chain_breaks_is_logged() {
    static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    spidair_types::set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned()));
    let logged = |path: &Path| {
        let name = path.display().to_string();
        let lines = LINES.lock().unwrap();
        lines
            .iter()
            .filter(|line| line.contains(&name))
            .cloned()
            .collect::<Vec<_>>()
    };

    let broken = temp_file("logged-broken");
    write_session(
        &broken,
        &[
            user_entry("u1", None, "one"),
            user_entry("u3", Some("dropped"), "three"),
        ],
    );
    Session::open(&broken).unwrap();
    let lines = logged(&broken);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("u3 does not reach the root"), "{lines:?}");

    let healthy = temp_file("logged-healthy");
    write_session(
        &healthy,
        &[user_entry("u1", None, "one"), user_entry("u2", Some("u1"), "two")],
    );
    Session::open(&healthy).unwrap();
    assert_eq!(logged(&healthy), [] as [String; 0]);
}

/// `#N` counts the message entries that hold a message, as Node's pi-vcc does: an entry that lost its message takes no
/// number, so the messages after it keep the numbers the summaries cite.
#[test]
fn a_message_entry_without_a_message_takes_no_ref_number() {
    let path = temp_file("no-message");
    write_session(
        &path,
        &[
            user_entry("u1", None, "one"),
            json!({"type": "message", "id": "u2", "parentId": "u1", "timestamp": TS}),
            user_entry("u3", Some("u2"), "three"),
        ],
    );
    let session = Session::open(&path).unwrap();
    assert_eq!(session.path_refs_from(0), [Some(0), None, Some(1)]);
}

/// A `role: "system"` message in the body is a context message, not a bad line: it comes first in the context and
/// the session stays writable. Pi keeps it too.
#[test]
fn role_system_message_accepted() {
    let path = temp_file("system-role");
    let system = json!({"type": "message", "id": "s1", "parentId": null, "timestamp": TS,
        "message": {"role": "system", "content": "be brief", "timestamp": 1}});
    write_lines(
        &path,
        &[system.to_string(), user_entry("u1", Some("s1"), "hi").to_string()],
    );
    let mut session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 0));
    assert!(!session.is_read_only());
    let ctx = serde_json::to_value(session.build_context().unwrap()).unwrap();
    assert_eq!(ctx["messages"][0]["role"], "system");
    assert_eq!(ctx["messages"][0]["content"], "be brief");
    assert_eq!(ctx["messages"][1]["role"], "user");
    if let Some(pi) = pi_context(&path) {
        assert_eq!(ctx, pi);
    }
    session.append_message(user("next")).unwrap();
    assert_eq!(texts(&Session::open(&path).unwrap()), ["be brief", "hi", "next"]);
}

/// An assistant message without `usage` parses (usage defaults to zeros).
///
/// Divergence from Pi: Pi keeps the stored shape, so its context has no `usage` key for such a message. Our context
/// adds `usage` with zero counts and a zero `cost`. Everything else in the message agrees; the test checks that.
///
/// An assistant message whose `usage` has no `cost` also parses, with a zero cost. Same divergence: Pi's usage has no
/// `cost` key, ours adds one with zeros.
#[test]
fn missing_usage_and_cost_default_to_zero() {
    let path = temp_file("usage-missing");
    let no_usage = json!({"role": "assistant", "content": [{"type": "text", "text": "no usage"}],
        "api": "anthropic-messages", "provider": "anthropic", "model": "m", "stopReason": "stop", "timestamp": 2});
    let no_cost = json!({"role": "assistant", "content": [{"type": "text", "text": "no cost"}],
        "api": "anthropic-messages", "provider": "anthropic", "model": "m", "stopReason": "stop", "timestamp": 3,
        "usage": {"input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 3}});
    write_lines(
        &path,
        &[
            user_entry("u1", None, "hi").to_string(),
            json!({"type": "message", "id": "a1", "parentId": "u1", "timestamp": TS, "message": no_usage}).to_string(),
            json!({"type": "message", "id": "a2", "parentId": "a1", "timestamp": TS, "message": no_cost}).to_string(),
        ],
    );
    let session = Session::open(&path).unwrap();
    assert_eq!((session.garbage_lines(), session.unknown_lines()), (0, 0));
    let Entry::Message(m) = session.entry("a1").unwrap() else {
        panic!("a1 must be a message");
    };
    let spidair_types::Message::Assistant(a) = &m.message else {
        panic!("a1 must parse as an assistant message, got {:?}", m.message);
    };
    assert_eq!(a.usage.input, 0);
    assert_eq!(a.usage.cost.total, 0.0);
    let Entry::Message(m) = session.entry("a2").unwrap() else {
        panic!("a2 must be a message");
    };
    let spidair_types::Message::Assistant(a) = &m.message else {
        panic!("a2 must parse as an assistant message, got {:?}", m.message);
    };
    assert_eq!(a.usage.input, 1);
    assert_eq!(a.usage.cost.input, 0.0);
    assert_eq!(a.usage.cost.total, 0.0);

    let ctx = serde_json::to_value(session.build_context().unwrap()).unwrap();
    assert_eq!(ctx["messages"].as_array().unwrap().len(), 3);
    assert_usage_zeros(&ctx, &path);
}

/// The zero usage and cost of `ctx`'s messages 1 and 2 (see `missing_usage_and_cost_default_to_zero`), and Pi's
/// shape for them.
fn assert_usage_zeros(ctx: &Value, path: &Path) {
    let zero_cost = |usage: &Value| {
        ["input", "output", "cacheRead", "cacheWrite", "total"]
            .iter()
            .all(|k| usage["cost"][k].as_f64() == Some(0.0))
    };
    let ours_no_usage = &ctx["messages"][1];
    assert!(zero_cost(&ours_no_usage["usage"]), "zero usage added: {ours_no_usage}");
    assert_eq!(ours_no_usage["usage"]["totalTokens"].as_u64(), Some(0));
    let ours_no_cost = &ctx["messages"][2];
    assert!(zero_cost(&ours_no_cost["usage"]), "zero cost added: {ours_no_cost}");
    assert_eq!(ours_no_cost["usage"]["input"].as_u64(), Some(1));

    if let Some(pi) = pi_context(path) {
        let pi_no_usage = &pi["messages"][1];
        assert!(
            pi_no_usage.get("usage").is_none(),
            "Pi keeps the stored shape: {pi_no_usage}"
        );
        assert_eq!(without(ours_no_usage, "usage"), *pi_no_usage, "the rest agrees with Pi");
        let pi_no_cost = &pi["messages"][2];
        assert!(
            pi_no_cost["usage"].get("cost").is_none(),
            "Pi keeps the stored usage: {pi_no_cost}"
        );
        assert_eq!(
            without(&ours_no_cost["usage"], "cost"),
            pi_no_cost["usage"],
            "the usage fields agree with Pi"
        );
        assert_eq!(without(ours_no_cost, "usage"), without(pi_no_cost, "usage"));
    }
}

/// A copy of `v` without the key `key`.
fn without(v: &Value, key: &str) -> Value {
    let mut out = v.clone();
    out.as_object_mut().unwrap().remove(key);
    out
}

/// An inbox entry an older spidair reads as an unknown entry (its type, or its item, is newer than it): it stays a
/// tree node, the file stays writable, and the messages after it stay in the context.
#[test]
fn an_inbox_entry_an_older_build_does_not_know_stays_a_writable_tree_node() {
    let path = temp_file("inbox-tolerance");
    write_session(
        &path,
        &[
            json!({"type": "message", "id": "m1", "parentId": null, "timestamp": TS,
                "message": {"role": "user", "content": "hi", "timestamp": 1}}),
            json!({"type": "inbox", "id": "i1", "parentId": "m1", "timestamp": TS,
                "item": {"kind": "from-a-newer-build", "anything": [1, 2]}}),
            json!({"type": "inbox_v2", "id": "i2", "parentId": "i1", "timestamp": TS, "payload": {}}),
            json!({"type": "message", "id": "m2", "parentId": "i2", "timestamp": TS,
                "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}],
                    "stopReason": "stop", "timestamp": 2}}),
        ],
    );
    let mut session = Session::open(&path).unwrap();
    assert!(
        !session.is_read_only(),
        "an unknown inbox entry does not make the file read-only"
    );
    assert_eq!(session.unknown_lines(), 0);
    assert!(matches!(
        session.entry("i1").unwrap(),
        Entry::Other(_) | Entry::Inbox(_)
    ));
    // The context skips them and keeps the message chain through them.
    let ctx = serde_json::to_value(session.build_context().unwrap()).unwrap();
    assert_eq!(ctx["messages"].as_array().unwrap().len(), 2);
    // An inbox query reads only the items it knows: the unknown entry is not one of them.
    assert_eq!(session.inbox_items(None).unwrap(), Vec::new());
    session.append_message(user("after")).unwrap();
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.build_context().unwrap().messages.len(), 3);
}

/// A power cut, or a write cut right before its newline, leaves the last entry as whole JSON with no newline. The entry
/// is complete, so it is kept: the session opens with it, its context is built from it, and the next append seals the
/// newline and reads every entry back.
#[test]
fn an_entry_whose_newline_was_cut_off_resumes_and_is_kept() {
    let path = temp_file("unterminated_entry");
    let mut text = serde_json::to_string(&header()).unwrap();
    text.push('\n');
    text.push_str(&user_entry("u1", None, "one").to_string());
    text.push('\n');
    text.push_str(&user_entry("u2", Some("u1"), "two").to_string());
    fs::write(&path, &text).unwrap();

    let mut session = Session::open(&path).unwrap_or_else(|e| panic!("refused: {e}"));
    assert_eq!(texts(&session), ["one", "two"], "the unterminated entry is kept");
    session.append_message(user("three")).expect("append after the cut");
    drop(session);

    let reopened = Session::open(&path).unwrap();
    assert_eq!(texts(&reopened), ["one", "two", "three"], "the sealed entry reads back");
}

/// A write cut inside a multi-byte character of the first prompt leaves a line that is not UTF-8. The session's label (its
/// first user message) skips that line, as it skips any other garbage, and reads the next user message.
#[test]
fn a_first_prompt_cut_inside_a_character_does_not_break_the_label() {
    let path = temp_file("label_torn_utf8");
    let mut bytes = serde_json::to_string(&header()).unwrap().into_bytes();
    bytes.push(b'\n');
    // The first prompt, cut after the first byte of "\u{e9}" (0xC3 without its continuation byte), and no newline.
    bytes.extend_from_slice(br#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-13T00:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"ok "#);
    bytes.push(0xC3);
    bytes.push(b'\n');
    bytes.extend_from_slice(user_entry("u2", Some("u1"), "the next prompt").to_string().as_bytes());
    bytes.push(b'\n');
    fs::write(&path, &bytes).unwrap();

    let first = Session::first_user_text(&path).unwrap_or_else(|e| panic!("the label fails: {e}"));
    assert_eq!(first.as_deref(), Some("the next prompt"));
}

/// A power cut on a journalling filesystem can leave a run of NUL bytes where the last append was (the blocks were
/// allocated, the data was not written). The session opens with every entry before the run, the run is not an entry,
/// and the next append seals it with a newline: no earlier line is lost, and the NULs stay in the file as written.
#[test]
fn a_nul_run_after_the_last_entry_resumes_and_keeps_earlier_entries() {
    for tail in ["\0\0\0\0\0\0\0\0", "\0\0\0\0\n"] {
        let path = temp_file("nul_tail");
        let mut text = serde_json::to_string(&header()).unwrap();
        text.push('\n');
        text.push_str(&user_entry("u1", None, "one").to_string());
        text.push('\n');
        text.push_str(&user_entry("u2", Some("u1"), "two").to_string());
        text.push('\n');
        text.push_str(tail);
        fs::write(&path, &text).unwrap();
        let before = fs::read(&path).unwrap();

        let mut session = Session::open(&path).unwrap_or_else(|e| panic!("tail {tail:?} refused: {e}"));
        assert_eq!(
            texts(&session),
            ["one", "two"],
            "tail {tail:?}: earlier entries are kept"
        );
        assert!(
            !session.is_read_only(),
            "tail {tail:?}: a NUL run does not make the session read-only"
        );
        session.append_message(user("three")).expect("append after the NUL run");
        drop(session);

        let after = fs::read(&path).unwrap();
        assert!(
            after.starts_with(&before),
            "tail {tail:?}: the NUL bytes are kept, not truncated"
        );
        let reopened = Session::open(&path).unwrap();
        assert_eq!(
            texts(&reopened),
            ["one", "two", "three"],
            "tail {tail:?}: the new entry reads back"
        );
    }
}

/// Opens a session of three user messages whose second line is `odd`, and returns the texts of its context.
fn context_around(name: &str, odd: &str) -> Vec<String> {
    let path = temp_file(name);
    write_lines(
        &path,
        &[
            user_entry("u1", None, "before").to_string(),
            odd.to_owned(),
            user_entry("u3", Some("u2"), "after").to_string(),
        ],
    );
    let session = Session::open(&path).unwrap();
    assert_eq!(session.len(), 3, "the index takes the line as an entry");
    texts(&session)
}

/// A tool that cuts a string inside an emoji leaves half a surrogate pair, which JavaScript's `JSON.stringify` writes as
/// `\ud83d`. The index takes such a line; the session must open too, with the half shown as U+FFFD.
#[test]
fn half_an_emoji_in_a_message_does_not_make_the_session_unreadable() {
    let odd = user_entry("u2", Some("u1"), "cut CUT here").to_string();
    for half in ["\\ud83d", "\\uDE00", "\\ud83d\\ud83d", "\\ud83dx", "\\ud83d\\n"] {
        let got = context_around("half-emoji", &odd.replace("CUT", half));
        assert_eq!(got.len(), 3, "{half}: every message is in the context");
        assert!(got[1].starts_with("cut \u{fffd}"), "{half}: {:?}", got[1]);
        assert!(got[1].ends_with("here"), "{half}: {:?}", got[1]);
    }
    let whole = context_around("whole-emoji", &odd.replace("CUT", "\\ud83d\\ude00 \\\\ud83d"));
    assert_eq!(
        whole[1], "cut \u{1f600} \\ud83d here",
        "a pair and an escaped backslash stay"
    );
}

/// A line the index takes and the entry parser refuses (nesting past the parser's limit, a number no f64 holds) leaves
/// that one entry out; the rest of the conversation opens.
#[test]
fn an_entry_the_parser_refuses_leaves_the_rest_of_the_session_readable() {
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    for (name, value) in [("deep", deep.as_str()), ("huge-number", "1e999")] {
        let odd = user_entry("u2", Some("u1"), "odd")
            .to_string()
            .replacen('{', &format!("{{\"x\":{value},"), 1);
        let got = context_around(name, &odd);
        assert_eq!(got, ["before", "after"], "{name}");
    }
}

/// A session the engine wrote: a prompt, an answer that calls a tool with 125 nested arrays, and another prompt.
fn deep_arguments_session(name: &str) -> PathBuf {
    let mut deep = json!("x");
    for _ in 0..125 {
        deep = json!([deep]);
    }
    let path = temp_file(name);
    let mut session = Session::create_at(&path, &temp_dir()).unwrap();
    session.append_message(user("before")).unwrap();
    let call = json!({"role": "assistant", "content": [{"type": "toolCall", "id": "c1", "name": "t", "arguments": {"a": deep}}],
        "api": "a", "provider": "p", "model": "m", "stopReason": "toolUse", "timestamp": 1,
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2}});
    session.append_message(serde_json::from_value(call).unwrap()).unwrap();
    session.append_message(user("after")).unwrap();
    path
}

/// The deepest tool arguments a provider's answer can carry are saved inside the entry's own levels: the file the engine
/// wrote itself must open again.
#[test]
fn a_session_the_engine_wrote_with_deep_tool_arguments_opens_again() {
    let texts = texts(&Session::open(&deep_arguments_session("deep-arguments")).unwrap());
    assert_eq!(texts.first().map(String::as_str), Some("before"));
    assert_eq!(texts.last().map(String::as_str), Some("after"));
}

#[test]
#[ignore = "bug: the entry's own levels push the arguments past the parser's depth limit, so the answer is left out of the context"]
fn an_answer_with_deep_tool_arguments_is_in_the_context_after_a_reopen() {
    let path = deep_arguments_session("deep-arguments-context");
    let context = Session::open(&path).unwrap().build_context().unwrap();
    assert_eq!(
        context.messages.len(),
        3,
        "the prompt, the answer with the call, the next prompt"
    );
}

/// One entry of each kind, with every field its reader knows.
fn known_entries() -> Vec<Value> {
    let assistant = json!({"role": "assistant", "content": [{"type": "text", "text": "t"},
        {"type": "toolCall", "id": "c", "name": "n", "arguments": {"a": 1}}], "api": "a", "provider": "p", "model": "m",
        "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2, "cost": {"total": 0.1}},
        "stopReason": "stop", "timestamp": 1});
    vec![
        user_entry("e", Some("u0"), "text"),
        json!({"type": "message", "id": "e", "parentId": "u0", "timestamp": TS, "message": assistant}),
        json!({"type": "message", "id": "e", "parentId": "u0", "timestamp": TS, "message": {"role": "toolResult",
            "toolCallId": "c", "toolName": "n", "content": [{"type": "text", "text": "t"}], "isError": false, "timestamp": 1,
            "details": {"d": 1}}}),
        json!({"type": "model_change", "id": "e", "parentId": "u0", "timestamp": TS, "provider": "p", "modelId": "m"}),
        json!({"type": "thinking_level_change", "id": "e", "parentId": "u0", "timestamp": TS, "thinkingLevel": "high"}),
        json!({"type": "compaction", "id": "e", "parentId": "u0", "timestamp": TS, "summary": "s", "firstKeptEntryId": "u0",
            "tokensBefore": 5, "details": {}, "usage": {}, "fromHook": true}),
        json!({"type": "branch_summary", "id": "e", "parentId": "u0", "timestamp": TS, "fromId": "u0", "summary": "s"}),
        json!({"type": "custom", "id": "e", "parentId": "u0", "timestamp": TS, "customType": "c", "data": {"d": 1}}),
        json!({"type": "custom_message", "id": "e", "parentId": "u0", "timestamp": TS, "customType": "c", "content": "t",
            "display": true}),
        json!({"type": "context_edit", "id": "e", "parentId": "u0", "timestamp": TS, "targetId": "u0",
            "replacement": {"content": "r"}}),
        json!({"type": "repair", "id": "e", "parentId": "u0", "timestamp": TS, "targetId": "u0", "block": 0,
            "replacement": {"type": "text", "text": "r"}, "reason": "x"}),
        json!({"type": "session_info", "id": "e", "parentId": "u0", "timestamp": TS, "name": "n"}),
        json!({"type": "inbox", "id": "e", "parentId": "u0", "timestamp": TS, "item": {"id": "i"}}),
    ]
}

/// Every place in `value` (as JSON pointers), its own root left out.
fn places(value: &Value, at: &str, out: &mut Vec<String>) {
    let children: Vec<(String, &Value)> = match value {
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Array(items) => items.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        _ => Vec::new(),
    };
    for (key, child) in children {
        let pointer = format!("{at}/{key}");
        places(child, &pointer, out);
        out.push(pointer);
    }
}

/// Every reader reads the session at `path`, and with `write` a session that takes writes takes one that the next open reads
/// back. `what` names the case.
fn is_usable(path: &Path, write: bool, what: &str) {
    let mut session = Session::open(path).unwrap_or_else(|e| panic!("{what}: does not open: {e}"));
    session.entries().unwrap_or_else(|e| panic!("{what}: entries: {e}"));
    session
        .build_context()
        .unwrap_or_else(|e| panic!("{what}: context: {e}"));
    session
        .user_messages()
        .unwrap_or_else(|e| panic!("{what}: user messages: {e}"));
    session.stats().unwrap_or_else(|e| panic!("{what}: stats: {e}"));
    session.session_name().unwrap_or_else(|e| panic!("{what}: name: {e}"));
    Session::first_user_text(path).unwrap_or_else(|e| panic!("{what}: first text: {e}"));
    if !write || session.is_read_only() {
        return;
    }
    let before = session.len();
    session
        .append_message(user("next"))
        .unwrap_or_else(|e| panic!("{what}: append: {e}"));
    let again = Session::open(path).unwrap_or_else(|e| panic!("{what}: does not reopen: {e}"));
    assert_eq!(again.len(), before + 1, "{what}");
}

/// A session file that opens can be used: every reader reads it, and a file that takes writes takes one that the next open
/// reads back. Each field of each entry kind is replaced in turn by each value a foreign or damaged file can hold there. A write
/// waits for the disk, so one case in five writes: each field with three values, and each value in some field.
#[test]
fn a_session_that_opens_is_readable_whatever_one_field_of_one_entry_holds() {
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let odd = [
        "null",
        "true",
        "-1",
        "1.5",
        "1e999",
        "99999999999999999999999",
        "\"\"",
        "\"\\ud83d\"",
        "\"e\"",
        "\"u9\"",
        "[]",
        "[null]",
        "{}",
        "{\"type\":\"text\"}",
        deep.as_str(),
    ];
    let path = temp_file("one-odd-field");
    for entry in known_entries() {
        let mut pointers = Vec::new();
        places(&entry, "", &mut pointers);
        for (p, pointer) in pointers.iter().enumerate() {
            let mut marked = entry.clone();
            *marked.pointer_mut(pointer).unwrap() = json!("@odd@");
            for (v, value) in odd.into_iter().enumerate() {
                let line = marked.to_string().replace("\"@odd@\"", value);
                write_lines(
                    &path,
                    &[
                        user_entry("u0", None, "first").to_string(),
                        line.clone(),
                        user_entry("u9", Some("e"), "last").to_string(),
                    ],
                );
                is_usable(
                    &path,
                    (p + v) % 5 == 0,
                    &format!("{pointer} = {value:.40}: {line:.300}"),
                );
            }
        }
    }
}

/// Messages that hold only `role` and `content` (one real session held 176 of them): the model still gets all of them.
#[test]
fn messages_that_miss_fields_still_reach_the_model() {
    let path = temp_file("bare-messages");
    let entry = |id: &str, parent: Option<&str>, message: Value| json!({"type": "message", "id": id, "parentId": parent, "timestamp": TS, "message": message});
    write_session(
        &path,
        &[
            entry("u1", None, json!({"role": "user", "content": "first"})),
            entry(
                "a1",
                Some("u1"),
                json!({"role": "assistant", "content": [{"type": "toolCall", "id": "c1", "name": "read", "arguments": {}}]}),
            ),
            entry(
                "r1",
                Some("a1"),
                json!({"role": "toolResult", "toolCallId": "c1", "content": [{"type": "text", "text": "out"}]}),
            ),
            entry(
                "a2",
                Some("r1"),
                json!({"role": "assistant", "content": [{"type": "text", "text": "answer"}], "api": "x",
                    "provider": "p", "model": "m", "stopReason": "a reason of a newer Pi", "usage": {"input": "?"},
                    "timestamp": "never"}),
            ),
        ],
    );
    let session = Session::open(&path).unwrap();
    let sent = spidair_types::convert_to_llm(&session.build_context().unwrap().messages);
    let roles: Vec<&str> = sent.iter().map(spidair_types::Message::role).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    assert_eq!(sent[0].timestamp(), 1_795_824_001_000, "the entry's own time");
    let Some(spidair_types::Message::Assistant(last)) = sent.last() else {
        panic!("an answer");
    };
    assert_eq!(
        (last.model.as_str(), last.stop_reason),
        ("m", spidair_types::StopReason::Stop)
    );
}
