//! The feedback file: where it lives, how one report is appended, how the last reports are read back.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::report::{FEEDBACK_FILE, FeedbackEntry, ListedReport};

/// `feedbackFile()`: `$SPIDAIR_AGENT_DIR` when set and not empty, else `~/.config/spidair/agent`, plus `feedback.jsonl`.
pub(crate) fn feedback_path() -> PathBuf {
    let agent_dir = std::env::var_os("SPIDAIR_AGENT_DIR").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    path_under(agent_dir, &home)
}

/// The rule behind `feedback_path`, with the environment passed in. An empty agent directory counts as unset.
pub(crate) fn path_under(agent_dir: Option<PathBuf>, home: &Path) -> PathBuf {
    let dir = match agent_dir {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => home.join(".config").join("spidair").join("agent"),
    };
    dir.join(FEEDBACK_FILE)
}

/// Appends one report as one JSON line, creating the directory and the file when missing.
pub(crate) fn append_entry(file: &Path, entry: &FeedbackEntry) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
    let mut out = OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(out, "{line}")
}

/// The last `n` valid reports, oldest first. A missing or unreadable file gives none. A bad line (hand edit, torn
/// write) is skipped, and so is a line with no string `target`.
pub(crate) fn read_entries(file: &Path, n: usize) -> Vec<ListedReport> {
    let Ok(text) = fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut out: Vec<ListedReport> = text.lines().filter_map(listed).collect();
    let keep_from = out.len().saturating_sub(n);
    out.drain(..keep_from);
    out
}

/// One stored line as `/feedback` reads it. A missing cost reads as `undefined`, as the TypeScript string does.
fn listed(line: &str) -> Option<ListedReport> {
    if line.trim().is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(line).ok()?;
    let target = value.get("target")?.as_str()?.to_string();
    let cost = value
        .get("cost")
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_string();
    Some(ListedReport { target, cost })
}
