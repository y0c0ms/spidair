//! `#N` numbering parity with Node's pi-vcc extension: the recall index counts the entries pi-vcc counts, in the
//! order it counts them, so a compaction summary written by either engine cites the same entry to the other one.
//!
//! The expected numbering is not restated here: it comes from the extension itself, run under node (pi-tuck, the
//! renamed pi-vcc, `dist/src/tuck/core/global-indices.js`), the way `spidair/tests/it/support/pi.rs` runs Pi for its
//! parity tests. Without node or the package the test is skipped.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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

/// The pi-vcc extension's numbering module, or `None` (skip): `SPIDAIR_PI_TUCK`, when set, is the only candidate
/// (its path); otherwise the package under the repo's `node_modules`, else under the operator checkout (worktrees
/// have no `node_modules`).
fn pi_vcc_index() -> Option<PathBuf> {
    let rel = "node_modules/pi-tuck/dist/src/tuck/core/global-indices.js";
    if let Some(explicit) = std::env::var_os("SPIDAIR_PI_TUCK") {
        let explicit = PathBuf::from(explicit);
        return explicit.is_file().then_some(explicit);
    }
    let repo =
        Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../../")
            .join(rel);
    let mut candidates = vec![repo];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("projects/spidair-dev").join(rel));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// The session's numbering as pi-vcc computes it: `counted` (the entries it numbers) and `refs`, the `{index, id}` of
/// each numbered entry with an id, in index order. Its own JS runs the count; nothing here restates the rule.
const NUMBERING: &str = r#"
const { pathToFileURL } = await import("node:url");
const { readFileSync } = await import("node:fs");
const pi_vcc = await import(pathToFileURL(process.env.PI_VCC_INDEX).href);
const entries = readFileSync(process.env.PI_VCC_SESSION, "utf8").split("\n").filter((line) => line.trim())
  .map((line) => JSON.parse(line));
const refs = [...pi_vcc.buildGlobalIndexById(entries)].map(([id, index]) => ({ id, index }));
refs.sort((a, b) => a.index - b.index);
const counted = entries.filter((entry) => pi_vcc.isCountedMessageEntry(entry)).length;
console.log(JSON.stringify({ counted, refs }));
"#;

/// pi-vcc's numbering of the session at `session`, computed by running the extension under node.
fn node_numbering(module: &Path, session: &Path) -> Result<Value, Box<dyn Error>> {
    let out = Command::new("node")
        .args(["--input-type=module", "-e", NUMBERING])
        .env("PI_VCC_INDEX", module)
        .env("PI_VCC_SESSION", session)
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "node could not run pi-vcc's numbering: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn every_ref_names_the_entry_node_pi_vcc_numbers() -> Result<(), Box<dyn Error>> {
    let Some(module) = pi_vcc_index() else {
        eprintln!("skipped: pi-tuck's global-indices.js is not installed (set SPIDAIR_PI_TUCK to its path)");
        return Ok(());
    };
    let path = write_session("pi-vcc-numbering")?;
    let expected = node_numbering(&module, &path)?;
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
