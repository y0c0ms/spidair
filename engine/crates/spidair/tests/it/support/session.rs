//! Entries of session files, matched by their JSON form. A bare substring is not an entry: `engine_restart` is also in
//! the `engine_restart_state` entry the old engine writes before a hand-over spawns the new one, so a wait for the new
//! engine's marker that matched the name ended before the new engine existed (the 2026-12-19 Windows CI failure, see
//! docs/engine/changes/2026-12-19-away-restart-stale.md). The gate's `session-waits` check refuses that form.

use serde_json::Value;
#[cfg(windows)]
use std::{fs, path::Path};

/// Whether `session_text` (the lines of a session file) holds an entry whose `type` or `customType` is `kind`: a
/// `message`, a `compaction`, or the name of a custom entry (`engine_restart`).
pub(crate) fn holds_entry(session_text: &str, kind: &str) -> bool {
    session_text.lines().any(|line| {
        serde_json::from_str::<Value>(line).is_ok_and(|entry| {
            entry.get("type").and_then(Value::as_str) == Some(kind)
                || entry.get("customType").and_then(Value::as_str) == Some(kind)
        })
    })
}

/// The text of every session file under `agent`'s `sessions` folder (the Windows console tests read them).
#[cfg(windows)]
pub(crate) fn session_files_text(agent: &Path) -> String {
    let mut out = String::new();
    collect(&agent.join("sessions"), &mut out);
    out
}

#[cfg(windows)]
fn collect(dir: &Path, out: &mut String) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push_str(&fs::read_to_string(&path).unwrap_or_default());
        }
    }
}
