//! `#N` numbering parity with Node's pi-vcc extension: the recall index counts the entries pi-vcc counts, in the
//! order it counts them, so a compaction summary written by either engine cites the same entry to the other one.
//!
//! The expected numbering is a fixture (`tests/fixtures/pi-vcc-numbering.json`): pi-tuck's own `global-indices.js` run
//! under node on this test's session, recorded once. The test needs neither node nor the package.

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use spidair_compact::RecallIndex;

/// A session with an entry of every kind: header, model change, user and assistant messages, tool calls and their
/// results, a custom message, a compaction summary, a branch (two replies to one parent, the older abandoned) and a
/// bash execution. Every message entry's text carries `MARK <id>`, so a rendered entry names its own line.
fn session() -> Vec<Value> {
    let call = |id: &str, name: &str, args: Value, text: &str| {
        json!({"role": "assistant", "content": [{"type": "text", "text": text},
               {"type": "toolCall", "id": id, "name": name, "arguments": args}], "timestamp": 1})
    };
    let result = |call: &str, name: &str, text: &str| {
        json!({"role": "toolResult", "toolCallId": call, "toolName": name, "isError": false,
               "content": [{"type": "text", "text": text}], "timestamp": 1})
    };
    let message = |id: &str, parent: &str, message: Value| {
        json!({"type": "message", "id": id, "parentId": parent, "timestamp": "2026-12-04T10:00:00.000Z",
               "message": message})
    };
    vec![
        json!({"type": "session", "version": 3, "id": "s1", "cwd": "/repo"}),
        json!({"type": "model_change", "id": "e0", "parentId": null, "timestamp": "2026-12-04T10:00:00.000Z",
               "provider": "p", "modelId": "m"}),
        message(
            "m1",
            "e0",
            json!({"role": "user", "content": [{"type": "text", "text": "MARK m1 what is the codename"}], "timestamp": 1}),
        ),
        message(
            "m2",
            "m1",
            call(
                "c1",
                "read",
                json!({"path": "/repo/src/x.rs"}),
                "MARK m2 the read decides it",
            ),
        ),
        message("m3", "m2", result("c1", "read", "MARK m3 the file body")),
        json!({"type": "custom_message", "id": "c1", "parentId": "m3", "customType": "note", "display": false,
               "timestamp": "2026-12-04T10:00:00.000Z",
               "content": [{"type": "text", "text": "MARK c1 an injected note"}]}),
        message(
            "m4",
            "m3",
            call(
                "c2",
                "bash",
                json!({"command": "cargo test -p x"}),
                "MARK m4 run the tests",
            ),
        ),
        message("m5", "m4", result("c2", "bash", "MARK m5 the tests pass")),
        json!({"type": "compaction", "id": "k1", "parentId": "m5", "timestamp": "2026-12-04T10:05:00.000Z",
               "summary": "MARK k1 earlier: the codename is on (#0)", "firstKeptEntryId": "m6", "tokensBefore": 52000}),
        message(
            "m6",
            "k1",
            json!({"role": "user", "content": [{"type": "text", "text": "MARK m6 after the compaction"}], "timestamp": 1}),
        ),
        message(
            "b1",
            "m6",
            json!({"role": "assistant", "content": [{"type": "text", "text": "MARK b1 the abandoned reply"}], "timestamp": 1}),
        ),
        message(
            "m7",
            "m6",
            json!({"role": "assistant", "content": [{"type": "text", "text": "MARK m7 the kept reply"}], "timestamp": 1}),
        ),
        message(
            "m8",
            "m7",
            json!({"role": "bashExecution", "command": "echo MARK m8 shell", "output": "MARK m8 shell", "exitCode": 0,
                   "timestamp": 1}),
        ),
    ]
}

/// The session as a file in a directory of its own (the recall index is written next to it).
fn write_session(name: &str) -> Result<PathBuf, Box<dyn Error>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("numbering").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let path = dir.join("s.jsonl");
    let mut jsonl = String::new();
    for entry in session() {
        jsonl.push_str(&entry.to_string());
        jsonl.push('\n');
    }
    fs::write(&path, jsonl)?;
    Ok(path)
}

#[test]
fn every_ref_names_the_entry_node_pi_vcc_numbers() -> Result<(), Box<dyn Error>> {
    let path = write_session("pi-vcc-numbering")?;
    let expected: Value = serde_json::from_str(include_str!("../fixtures/pi-vcc-numbering.json"))?;
    let index = RecallIndex::open(&path)?;
    let counted = expected["counted"].as_u64().ok_or("no counted")?;
    assert_eq!(
        counted,
        index.ref_count(),
        "the engine must count the entries pi-vcc counts"
    );
    let refs = expected["refs"].as_array().ok_or("no refs")?;
    assert_eq!(
        refs.len() as u64,
        counted,
        "the fixture has no repeated entry id, so every counted entry is in the map"
    );
    for numbered in refs {
        let n = numbered["index"].as_u64().ok_or("no index")?;
        let id = numbered["id"].as_str().ok_or("no id")?;
        let text = index.entry(n)?.unwrap_or_default();
        assert!(
            text.contains(&format!("MARK {id}")),
            "#{n} is {id} in pi-vcc; the engine reads {text:?}"
        );
    }
    // What pi-vcc does not number carries no ref here either: the custom message and the compaction summary.
    for n in 0..counted {
        let text = index.entry(n)?.unwrap_or_default();
        assert!(
            !text.contains("MARK c1") && !text.contains("MARK k1"),
            "#{n} must not name an entry outside the ref space: {text:?}"
        );
    }
    Ok(())
}
