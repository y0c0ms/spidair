//! The host reads the away branches make: the bus payload's `running` count, the session's todo list, the session log
//! and subagent file scans, the async runs folder, and the transcript's message blocks. Each is a plain function the
//! port's `Extension` impl calls (see [`super`]).

use std::path::PathBuf;
use std::{env, fs};

use serde_json::Value;

use crate::logic::{TodoItem, TodoState, TodoStatus, js_number};
use crate::watch::WatchFile;

/// `running` of a bus payload: `Number(d?.running ?? 0)`.
pub(super) fn running(data: &Value) -> f64 {
    match data.get("running") {
        None | Some(Value::Null) => 0.0,
        Some(v) => js_number(v),
    }
}

/// The session's task list (`todo/list.ts` `TodoState`) from its JSON: the `items` the host read from the session
/// branch (`{"items": [{"id", "text", "status"}]}`). A status away does not know reads as `pending` and a missing id
/// as 0, so a malformed entry can hide progress but never invent it.
pub(super) fn todo_from_json(list: &Value) -> TodoState {
    let items = list
        .get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| TodoItem {
                    id: item.get("id").and_then(Value::as_u64).unwrap_or(0),
                    text: item.get("text").and_then(Value::as_str).unwrap_or_default().to_string(),
                    status: match item.get("status").and_then(Value::as_str) {
                        Some("in_progress") => TodoStatus::InProgress,
                        Some("done") => TodoStatus::Done,
                        Some("blocked") => TodoStatus::Blocked,
                        _ => TodoStatus::Pending,
                    },
                })
                .collect()
        })
        .unwrap_or_default();
    TodoState { items }
}

/// The bytes the files of a running job hold now. A file that cannot be read counts as none.
pub(super) fn log_bytes(logs: &[PathBuf]) -> u64 {
    logs.iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|meta| meta.len())
        .sum()
}

/// `put` on an insertion-ordered snapshot: a repeated label replaces its value in place, as an object key does.
pub(super) fn put(snap: &mut Vec<(String, String)>, label: &str, value: String) {
    match snap.iter_mut().find(|(l, _)| l == label) {
        Some((_, v)) => *v = value,
        None => snap.push((label.to_string(), value)),
    }
}

/// `Math.max(...files.map(f => f.mtime))`.
pub(super) fn newest(files: &[WatchFile]) -> f64 {
    files.iter().map(|f| f.mtime).fold(f64::NEG_INFINITY, f64::max)
}

/// `SUBAGENT_FILE`: a run's state file or one of its output logs.
pub(super) fn is_subagent_file(name: &str) -> bool {
    name == "status.json" || is_output_file(name)
}

/// `SUBAGENT_OUTPUT`: `/^output-\d+\.log$/`.
pub(super) fn is_output_file(name: &str) -> bool {
    name.strip_prefix("output-")
        .and_then(|rest| rest.strip_suffix(".log"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// `defaultSubagentDirs()`: the async-runs root and the nested run folder, where they exist.
pub(super) fn default_subagent_dirs() -> Vec<String> {
    let runs = async_runs_root();
    let nested = runs
        .parent()
        .map(|p| p.join("nested-subagent-runs"))
        .unwrap_or_default();
    [runs, nested]
        .into_iter()
        .filter(|d| d.exists())
        .map(|d| d.to_string_lossy().into_owned())
        .collect()
}

/// `asyncRunsRoot()` (subagents-tree/model.ts). The uid comes from /proc on Linux (`process.getuid`, the real uid).
pub(super) fn async_runs_root() -> PathBuf {
    if let Some(configured) = env::var_os("PI_SUBAGENTS_TEMP_ROOT") {
        let configured = configured.to_string_lossy().trim().to_string();
        if !configured.is_empty() {
            return std::path::absolute(configured)
                .unwrap_or_default()
                .join("async-subagent-runs");
        }
    }
    let scope = if let Some(uid) = real_uid() {
        format!("uid-{uid}")
    } else {
        let name = ["USERNAME", "USER", "LOGNAME"]
            .iter()
            .find_map(|k| env::var(k).ok().filter(|v| !v.is_empty()));
        match name {
            Some(name) => format!("user-{}", clean_segment(&name)),
            None => match ["USERPROFILE", "HOME"]
                .iter()
                .find_map(|k| env::var(k).ok().filter(|v| !v.is_empty()))
            {
                Some(home) => format!("home-{}", clean_segment(&home)),
                None => "shared".to_string(),
            },
        }
    };
    env::temp_dir()
        .join(format!("pi-subagents-{scope}"))
        .join("async-subagent-runs")
}

/// `clean(v)` in asyncRunsRoot: runs of characters outside `[A-Za-z0-9._-]` become `-`, the ends lose their `-`.
pub(super) fn clean_segment(v: &str) -> String {
    let mut out = String::new();
    let mut in_gap = false;
    for c in v.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            in_gap = false;
        } else if !in_gap {
            out.push('-');
            in_gap = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The real uid from `/proc/self/status` (the first field of `Uid:`). `None` where /proc is absent.
pub(super) fn real_uid() -> Option<u32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// `blocksOf(m)`: the object items of a message's content array.
pub(super) fn blocks(message: &Value) -> Vec<&Value> {
    message
        .get("content")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|b| b.is_object()).collect())
        .unwrap_or_default()
}

/// `messageText(m)`: the content as text. A string content is returned as is; otherwise the text blocks, joined by newlines.
pub(super) fn message_text(message: &Value) -> String {
    if let Some(text) = message.get("content").and_then(Value::as_str) {
        return text.to_string();
    }
    blocks(message)
        .into_iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `hasToolCall(m)`: some content block is a tool call.
pub(super) fn has_tool_call(message: &Value) -> bool {
    blocks(message)
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_running_count_is_its_number_or_zero() {
        assert_eq!(running(&json!({"running": 3})), 3.0);
        assert_eq!(running(&json!({})), 0.0);
        assert_eq!(running(&json!({"running": null})), 0.0);
    }

    #[test]
    fn todo_statuses_read_as_their_states_and_an_unknown_one_is_pending() {
        let list = json!({"items": [
            {"id": 1, "text": "a", "status": "in_progress"},
            {"id": 2, "text": "b", "status": "done"},
            {"id": 3, "text": "c", "status": "blocked"},
            {"id": 4, "text": "d", "status": "weird"},
        ]});
        let items = todo_from_json(&list).items;
        assert!(matches!(items[0].status, TodoStatus::InProgress));
        assert!(matches!(items[1].status, TodoStatus::Done));
        assert!(matches!(items[2].status, TodoStatus::Blocked));
        assert!(matches!(items[3].status, TodoStatus::Pending));
        assert_eq!((items[0].id, items[0].text.as_str()), (1, "a"));
    }

    #[test]
    fn the_newest_file_has_the_largest_mtime() {
        let file = |mtime| WatchFile {
            path: PathBuf::new(),
            name: String::new(),
            mtime,
        };
        assert_eq!(newest(&[file(1.5), file(4.0), file(2.0)]), 4.0);
        assert_eq!(newest(&[]), f64::NEG_INFINITY);
    }

    #[test]
    fn subagent_files_are_the_state_file_and_numbered_output_logs() {
        assert!(is_subagent_file("status.json"));
        assert!(is_subagent_file("output-0.log"));
        assert!(!is_subagent_file("result.json"));
        assert!(is_output_file("output-12.log"));
        assert!(!is_output_file("output-.log"));
        assert!(!is_output_file("output-1a.log"));
        assert!(!is_output_file("notes.log"));
        assert!(!is_output_file("output-1.txt"));
    }

    #[test]
    fn a_path_segment_keeps_its_name_characters_and_gaps_become_dashes() {
        assert_eq!(clean_segment("a b/c"), "a-b-c");
        assert_eq!(clean_segment("a  b"), "a-b", "a run of gap characters is one dash");
        assert_eq!(clean_segment("--x--"), "x");
        assert_eq!(clean_segment("v1.2_x-y"), "v1.2_x-y");
        assert_eq!(clean_segment("!!!"), "unknown");
    }

    #[test]
    fn the_async_runs_folder_is_named_under_the_temp_dir() {
        assert!(async_runs_root().ends_with("async-subagent-runs"));
    }

    #[test]
    fn default_subagent_dirs_are_existing_directories() {
        for dir in default_subagent_dirs() {
            assert!(
                std::path::Path::new(&dir).is_dir(),
                "{dir} is listed but is not a directory"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_uid_is_the_uid_of_this_process() {
        let uid = fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(real_uid(), Some(uid));
    }
}
