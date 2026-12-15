//! The search log: one JSON object per line in `<agent_dir>/search/search.log`, one line per `web_search`,
//! `fetch_content` and `get_search_content` call. Best effort: a line that cannot be written is reported once on
//! stderr and never fails the call. Append-only, no rotation.
//!
//! `ts` is wall-clock epoch milliseconds (UTC), as in the `DuckDuckGo` state file. Never logged: query text (its
//! length only), headers, keys, cookies, bodies, page text, and error messages (their kind only). A URL is logged as
//! its host and path; userinfo, query and fragment are dropped.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::SearchError;
use crate::ddg_state::now_ms;

const DIR: &str = "search";
const FILE: &str = "search.log";

/// The outcome of a failed call: `blocked`, `timeout`, `cancelled`, or `error` for the rest.
pub(crate) fn error_outcome(e: &SearchError) -> &'static str {
    match e {
        SearchError::Blocked(_) => "blocked",
        SearchError::Timeout => "timeout",
        SearchError::Cancelled => "cancelled",
        SearchError::Http(_) | SearchError::Unreachable(_) | SearchError::Parse(_) | SearchError::Unavailable(_) => {
            "error"
        }
    }
}

/// The log entry for one URL of a fetch: its host and path, and what became of it.
pub(crate) fn target(url: &str, outcome: &str, bytes: usize, mime: &str) -> Value {
    let (host, path) = Url::parse(url).map_or((None, String::new()), |u| {
        (u.host_str().map(str::to_owned), u.path().to_owned())
    });
    json!({"host": host, "path": path, "outcome": outcome, "bytes": bytes, "mime": mime})
}

/// Appends one line for a call: `ts`, `tool`, `mode`, `outcome`, `duration_ms`, then the keys of `fields`. Nothing is
/// written when `agent_dir` is `None`.
pub(crate) fn write(agent_dir: Option<&Path>, tool: &str, mode: &str, outcome: &str, started: Instant, fields: Value) {
    let Some(dir) = agent_dir else { return };
    let mut line = Map::new();
    line.insert("ts".into(), json!(now_ms()));
    line.insert("tool".into(), json!(tool));
    line.insert("mode".into(), json!(mode));
    line.insert("outcome".into(), json!(outcome));
    line.insert(
        "duration_ms".into(),
        json!(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
    );
    if let Value::Object(extra) = fields {
        for (key, value) in extra {
            line.entry(key).or_insert(value);
        }
    }
    let Ok(mut text) = serde_json::to_string(&Value::Object(line)) else {
        return;
    };
    text.push('\n');
    // The error kind only: an io error message may name the path.
    if let Err(e) = append(dir, &text) {
        spidair_types::log_line(&format!("cannot write the search log ({:?})", e.kind()));
    }
}

/// One `write_all` of the whole line, so concurrent appends do not interleave within a line.
fn append(agent_dir: &Path, line: &str) -> std::io::Result<()> {
    let dir = agent_dir.join(DIR);
    std::fs::create_dir_all(&dir)?;
    let mut file = OpenOptions::new().create(true).append(true).open(dir.join(FILE))?;
    file.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_keeps_host_and_path_only() {
        let t = target(
            "https://user:hunter2@example.test:8443/a/b.html?token=SECRETQ#frag-SECRETF",
            "ok",
            12,
            "text/html",
        );
        assert_eq!(t["host"], "example.test");
        assert_eq!(t["path"], "/a/b.html");
        assert_eq!(t["bytes"], 12);
        let text = t.to_string();
        for secret in ["hunter2", "SECRETQ", "SECRETF", "token"] {
            assert!(!text.contains(secret), "{text}");
        }
        let bad = target("not a url?key=SECRETX", "error", 0, "");
        assert_eq!(bad["host"], Value::Null);
        assert!(!bad.to_string().contains("SECRETX"));
    }

    #[test]
    fn error_outcomes_name_the_kind() {
        assert_eq!(error_outcome(&SearchError::Blocked("x".into())), "blocked");
        assert_eq!(error_outcome(&SearchError::Timeout), "timeout");
        assert_eq!(error_outcome(&SearchError::Cancelled), "cancelled");
        assert_eq!(error_outcome(&SearchError::Http("x".into())), "error");
        assert_eq!(error_outcome(&SearchError::Parse("x".into())), "error");
        assert_eq!(error_outcome(&SearchError::Unavailable("x".into())), "error");
    }

    #[test]
    fn write_appends_one_json_line_and_creates_the_dir() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent-not-yet");
        write(
            Some(&agent),
            "web_search",
            "web",
            "ok",
            Instant::now(),
            json!({"results": 3}),
        );
        write(
            Some(&agent),
            "web_search",
            "web",
            "error",
            Instant::now(),
            json!({"results": 0}),
        );
        let text = std::fs::read_to_string(agent.join("search").join(FILE)).unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["tool"], "web_search");
        assert_eq!(lines[0]["mode"], "web");
        assert_eq!(lines[0]["outcome"], "ok");
        assert_eq!(lines[0]["results"], 3);
        assert!(lines[0]["ts"].as_u64().unwrap() > 0);
        assert!(lines[0]["duration_ms"].is_u64());
        assert_eq!(lines[1]["outcome"], "error");
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn fixed_keys_win_over_fields_and_none_skips() {
        let dir = tempfile::tempdir().unwrap();
        write(
            Some(dir.path()),
            "fetch_content",
            "raw",
            "ok",
            Instant::now(),
            json!({"tool": "other", "urls": 1}),
        );
        let text = std::fs::read_to_string(dir.path().join("search").join(FILE)).unwrap();
        let line: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(line["tool"], "fetch_content");
        assert_eq!(line["urls"], 1);
        write(None, "fetch_content", "raw", "ok", Instant::now(), json!({}));
    }

    #[test]
    fn a_write_failure_is_not_an_error() {
        // The search dir cannot be created: the agent dir is a file.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agent");
        std::fs::write(&file, "x").unwrap();
        write(Some(&file), "web_search", "web", "ok", Instant::now(), json!({}));
        assert!(!file.join("search").exists());
    }
}
