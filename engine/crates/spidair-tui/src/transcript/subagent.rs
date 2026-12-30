//! The rows of the subagent tool, a port of Node's `extensions/view-mode/subagent-row.ts`:
//!   ▸ name  task (cut to one line when collapsed; ctrl+o shows it whole)
//!   └ Started in background                          a spawn or a reply: its runs go on in a job
//!   └ Running in background (ID `<run id>`)          launch result of an async run (Node sessions)
//!   └ Done · 7 tools · 8k tok · 19s                 foreground result that carries progress
//! The completion of an async run arrives later as a notification, not on this row, so the row keeps its launch state.

use serde_json::Value;

use super::view::{CallState, Row, seg};
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::theme::Token;

/// Progress of a foreground run, from the result details (`results[0].progress`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Progress {
    pub(super) tool_count: Option<u64>,
    pub(super) tokens: Option<u64>,
    pub(super) duration_ms: Option<u64>,
}

/// Run id, async flag and progress of a subagent call, from its result.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct SubagentInfo {
    pub(super) run_id: Option<String>,
    pub(super) is_async: bool,
    /// The result was a job's receipt (every spawn and reply): the runs go on in the background.
    pub(super) job: bool,
    pub(super) progress: Option<Progress>,
}

fn object(v: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    v.and_then(Value::as_object)
}

/// A whole number argument or result field.
fn num(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}

/// Run id, async flag and progress from the subagent tool's result details. Missing fields are left out.
pub(super) fn subagent_info(details: Option<&Value>, args: &Value) -> SubagentInfo {
    let details = object(details);
    let get = |key: &str| details.and_then(|d| d.get(key));
    let run_id = get("runId")
        .and_then(Value::as_str)
        .or_else(|| get("asyncId").and_then(Value::as_str))
        .map(str::to_owned);
    let first = get("results")
        .and_then(Value::as_array)
        .and_then(|r| r.first())
        .and_then(Value::as_object);
    let p =
        object(first.and_then(|f| f.get("progress"))).or_else(|| object(first.and_then(|f| f.get("progressSummary"))));
    let progress = p.map(|p| Progress {
        tool_count: num(p.get("toolCount")),
        tokens: num(p.get("tokens")),
        duration_ms: num(p.get("durationMs")),
    });
    SubagentInfo {
        run_id,
        is_async: args.get("async").and_then(Value::as_bool) == Some(true) || get("asyncId").is_some(),
        job: false,
        progress,
    }
}

/// 8000 becomes "8k tok", 950 becomes "950 tok", 1200000 becomes "1.2M tok" (rounded as Math.round does).
pub(super) fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let tenths = (n + 50_000) / 100_000;
        format!("{}.{}M tok", tenths / 10, tenths % 10)
    } else if n >= 1000 {
        format!("{}k tok", (n + 500) / 1000)
    } else {
        format!("{n} tok")
    }
}

/// 19000 becomes "19s", 125000 becomes "2m 5s".
pub(super) fn fmt_duration(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m {}s", s / 60, s % 60)
    }
}

/// The longest task preview in the header, in characters. A task is often pages long; ctrl+o shows it whole.
pub(super) const TASK_PREVIEW: usize = 110;
/// Boilerplate first lines the spawner repeats in every task; the preview skips them for the line that differs.
const BOILERPLATE: [&str; 5] = [
    "you are in an isolated",
    "repo:",
    "you are a",
    "work only there",
    "commit on your branch",
];

/// A task's first useful line, cut to [`TASK_PREVIEW`] characters, and how many lines follow it.
pub(super) fn task_preview(task: &str) -> (String, usize) {
    let lines: Vec<&str> = task.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
    let is_boilerplate = |l: &str| {
        let lower = l.to_lowercase();
        BOILERPLATE.iter().any(|p| lower.starts_with(p))
    };
    let pick = lines
        .iter()
        .copied()
        .find(|l| !is_boilerplate(l))
        .or_else(|| lines.first().copied())
        .unwrap_or("");
    let line = if pick.chars().count() > TASK_PREVIEW {
        format!("{}…", pick.chars().take(TASK_PREVIEW - 1).collect::<String>())
    } else {
        pick.to_owned()
    };
    (line, lines.len().saturating_sub(1))
}

/// "claude-haiku-5-5" from "anthropic/claude-haiku-5-5".
fn short_model(m: Option<&Value>) -> Option<String> {
    let m = m.and_then(Value::as_str).filter(|m| !m.is_empty())?;
    let name = m.rsplit('/').next().unwrap_or(m);
    Some(name.strip_prefix("claude-").unwrap_or(name).to_owned())
}

/// The tasks of a parallel call, also when the model sent the list as a JSON string.
fn task_list(args: &Value) -> Vec<Value> {
    let parsed;
    let tasks = match args.get("tasks").or_else(|| args.get("chain")) {
        Some(Value::String(s)) => {
            parsed = serde_json::from_str::<Value>(s).ok();
            parsed.as_ref()
        }
        other => other,
    };
    tasks
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|t| t.is_object()).cloned().collect())
        .unwrap_or_default()
}

fn unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// The header: ▸ agent · model  first line of the task (+N lines · ctrl+o). Expanded: the task in full. A parallel
/// call's header counts its tasks.
pub(super) fn subagent_header_row(args: &Value, state: CallState, pulse: bool, expanded: bool, icons: IconMode) -> Row {
    let arrow = glyphs(icons).closed;
    let glyph = match state {
        CallState::Error => Token::Error,
        CallState::Ok => Token::Success,
        CallState::Running if pulse => Token::Muted,
        CallState::Running => Token::Accent,
    };
    if let Some(action) = args.get("action").and_then(Value::as_str) {
        let mut row: Row = vec![seg(format!("{arrow} "), glyph), seg(action, Token::Text).bold()];
        if let Some(id) = args.get("id").and_then(Value::as_str) {
            row.push(seg(format!(" {id}"), Token::Muted));
        }
        return row;
    }
    let tasks = task_list(args);
    if !tasks.is_empty() {
        let agents = unique(
            tasks
                .iter()
                .map(|t| t.get("agent").and_then(Value::as_str).unwrap_or("subagent").to_owned()),
        );
        let models = unique(
            tasks
                .iter()
                .filter_map(|t| short_model(t.get("model")).or_else(|| short_model(args.get("model")))),
        );
        let mut row: Row = vec![
            seg(format!("{arrow} "), glyph),
            seg(
                format!(
                    "{} {}",
                    tasks.len(),
                    if args.get("tasks").is_some() { "tasks" } else { "steps" }
                ),
                Token::Text,
            )
            .bold(),
        ];
        row.push(seg(format!(" · {}", agents.join(", ")), Token::Muted));
        if !models.is_empty() {
            row.push(seg(format!(" · {}", models.join(", ")), Token::Dim));
        }
        return row;
    }
    let task = args.get("task").and_then(Value::as_str).unwrap_or("");
    let agent = args
        .get("agent")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .unwrap_or("subagent");
    let mut row: Row = vec![seg(format!("{arrow} "), glyph), seg(agent, Token::Text).bold()];
    if let Some(model) = short_model(args.get("model")) {
        row.push(seg(format!(" · {model}"), Token::Dim));
    }
    if expanded {
        row.push(seg("  ", Token::Text));
        row.push(seg(task, Token::Text));
        return row;
    }
    let (line, more) = task_preview(task);
    row.push(seg("  ", Token::Text));
    row.push(seg(line, Token::Text));
    if more > 0 {
        row.push(seg(format!("  (+{more} lines · ctrl+o)"), Token::Dim));
    }
    row
}

/// One short line per task of a parallel call, under the header. Expanded: each task in full.
pub(super) fn subagent_task_rows(args: &Value, expanded: bool) -> Vec<Row> {
    task_list(args)
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let task = t.get("task").and_then(Value::as_str).unwrap_or("");
            let agent = t.get("agent").and_then(Value::as_str).unwrap_or("subagent");
            let body = if expanded {
                task.to_owned()
            } else {
                task_preview(task).0
            };
            vec![
                seg(format!("  {}. ", i + 1), Token::Dim),
                seg(agent, Token::Muted),
                seg("  ", Token::Text),
                seg(body, Token::Text),
            ]
        })
        .collect()
}

/// The state line under the header. Its wording follows the call state and the result the call carries.
pub(super) fn subagent_state_row(state: CallState, info: Option<&SubagentInfo>) -> Row {
    let arrow = |text: String, tone: Token| vec![seg("└ ", Token::Muted), seg(text, tone)];
    match state {
        CallState::Error => return arrow("Failed".into(), Token::Error),
        CallState::Running => return arrow("Running".into(), Token::Muted),
        CallState::Ok => {}
    }
    // Not "running": the line stays on screen after the runs ended, and the tree under it says where each run stands.
    if let Some(info) = info.filter(|i| i.job) {
        let ids = info.run_id.as_ref().map(|id| format!(" ({id})")).unwrap_or_default();
        return arrow(format!("Started in background{ids}"), Token::Muted);
    }
    if let Some(info) = info.filter(|i| i.is_async) {
        let id = info.run_id.as_ref().map(|id| format!(" (ID {id})")).unwrap_or_default();
        return arrow(format!("Running in background{id}"), Token::Muted);
    }
    match info.and_then(|i| i.progress) {
        Some(Progress {
            tool_count: Some(tools),
            tokens: Some(tokens),
            duration_ms: Some(ms),
        }) => {
            let count = format!("{tools} tool{}", if tools == 1 { "" } else { "s" });
            arrow(
                format!("Done · {count} · {} · {}", fmt_tokens(tokens), fmt_duration(ms)),
                Token::Success,
            )
        }
        _ => arrow("Done".into(), Token::Success),
    }
}

/// The rows of a subagent call: header, one row per task, and the state line.
/// The compact lines of a subagent call's exchanges, in order, each with its tone: what the call sent (`asked <agent>:`
/// for a task, `steer to <id>:` and `reply to <id>:` for the actions that write to a run), then, once the result is in
/// (`details`), what each run answered: `<agent> asks:` for a question, `<agent> done:` for its report, `<agent>
/// failed:` for an error. A run is labelled by its agent's name; a reply or steer by the run's id, which is what it
/// names.
pub(super) fn exchange_lines(args: &Value, details: Option<&Value>) -> Vec<(String, Token)> {
    let mut lines = Vec::new();
    let default_agent = args.get("agent").and_then(Value::as_str).unwrap_or("delegate");
    let steps = args
        .get("tasks")
        .and_then(Value::as_array)
        .or_else(|| args.get("chain").and_then(Value::as_array))
        .map_or_else(|| vec![args], |steps| steps.iter().collect());
    if args.get("action").is_none() {
        for step in steps.into_iter().filter(|s| s.get("task").is_some()) {
            let agent = step.get("agent").and_then(Value::as_str).unwrap_or(default_agent);
            let task = step.get("task").and_then(Value::as_str).unwrap_or_default();
            lines.push((format!("asked {agent}: {}", task_preview(task).0), Token::Muted));
        }
    }
    let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
    let message = args.get("message").and_then(Value::as_str).unwrap_or_default();
    match args.get("action").and_then(Value::as_str) {
        Some("reply") => lines.push((format!("reply to {id}: {}", task_preview(message).0), Token::Muted)),
        Some("steer") => lines.push((format!("steer to {id}: {}", task_preview(message).0), Token::Muted)),
        _ => {}
    }
    let segments = object(details)
        .and_then(|d| d.get("segments"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for segment in segments {
        let agent = segment.get("agent").and_then(Value::as_str).unwrap_or_default();
        let text = segment.get("text").and_then(Value::as_str).unwrap_or_default();
        let first = task_preview(text).0;
        match segment.get("status").and_then(Value::as_str) {
            Some("waiting") => lines.push((format!("{agent} asks: {first}"), Token::Accent)),
            Some("done") => lines.push((format!("{agent} done: {first}"), Token::Accent)),
            Some("failed") => lines.push((format!("{agent} failed: {first}"), Token::Error)),
            _ => {}
        }
    }
    lines
}

pub(super) fn subagent_call_rows(
    args: &Value,
    state: CallState,
    info: Option<&SubagentInfo>,
    pulse: bool,
    expanded: bool,
    icons: IconMode,
) -> Vec<Row> {
    let mut rows = vec![subagent_header_row(args, state, pulse, expanded, icons)];
    rows.extend(subagent_task_rows(args, expanded));
    rows.push(subagent_state_row(state, info));
    rows
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Plain text of a row.
    fn row_text(row: &Row) -> String {
        row.iter().map(|s| s.text.as_str()).collect()
    }

    fn text(rows: &[Row]) -> Vec<String> {
        rows.iter().map(row_text).collect()
    }

    // Port of subagent-row.test.ts: "the header is the arrow, the agent, the model, and the first useful line of the
    // task; ctrl+o shows it whole".
    #[test]
    fn the_header_is_the_arrow_the_agent_the_model_and_the_first_useful_line() {
        let task = "You are in an isolated git worktree. Work only there.\nFix the effort ladder default for headless runs.\nRun only its tests.";
        let rows = subagent_call_rows(
            &json!({ "agent": "spidair-worker", "model": "anthropic/claude-haiku-5-5", "task": task }),
            CallState::Running,
            None,
            false,
            false,
            IconMode::Nerd,
        );
        assert_eq!(
            row_text(&rows[0]),
            "▸ spidair-worker · haiku-5-5  Fix the effort ladder default for headless runs.  (+2 lines · ctrl+o)"
        );
        let long = "x".repeat(400);
        let collapsed = subagent_call_rows(
            &json!({ "agent": "scout", "task": long }),
            CallState::Running,
            None,
            false,
            false,
            IconMode::Nerd,
        );
        assert!(row_text(&collapsed[0]).ends_with('…'));
        let full = subagent_call_rows(
            &json!({ "agent": "scout", "task": long }),
            CallState::Running,
            None,
            false,
            true,
            IconMode::Nerd,
        );
        assert_eq!(row_text(&full[0]), format!("▸ scout  {long}"));
    }

    // Port of subagent-row.test.ts: "a parallel call is one header and one short line per task, also when tasks came as
    // a JSON string".
    #[test]
    fn a_parallel_call_is_one_header_and_one_short_line_per_task() {
        let tasks = json!([
            { "agent": "w", "model": "anthropic/claude-haiku-5-5", "task": "Do A.\nmore" },
            { "agent": "w", "model": "anthropic/claude-haiku-5-5", "task": "Do B." }
        ]);
        for arg in [tasks.clone(), Value::String(tasks.to_string())] {
            let rows = text(&subagent_call_rows(
                &json!({ "tasks": arg }),
                CallState::Running,
                None,
                false,
                false,
                IconMode::Nerd,
            ));
            assert_eq!(
                rows[..3],
                ["▸ 2 tasks · w · haiku-5-5", "  1. w  Do A.", "  2. w  Do B."]
            );
        }
    }

    /// A chain shows its steps as a parallel call shows its tasks, and an action says what it does and to which run.
    #[test]
    fn a_chain_lists_its_steps_and_an_action_is_named() {
        let rows = |args: Value| {
            text(&subagent_call_rows(
                &args,
                CallState::Running,
                None,
                false,
                false,
                IconMode::Nerd,
            ))
        };
        let chain = json!({ "chain": [{ "agent": "w", "task": "Do A." }, { "agent": "v", "task": "Check A." }] });
        assert_eq!(
            rows(chain)[..3],
            ["▸ 2 steps · w, v", "  1. w  Do A.", "  2. v  Check A."]
        );
        let reply = json!({ "action": "reply", "id": "r-1", "message": "go on" });
        assert_eq!(rows(reply)[0], "▸ reply r-1");
        assert_eq!(rows(json!({ "action": "status" }))[0], "▸ status");
    }

    // Port of subagent-row.test.ts: "a running spawn shows Running, then the async launch shows the run id".
    #[test]
    fn a_running_spawn_shows_running_then_the_async_launch_shows_the_run_id() {
        assert_eq!(
            text(&subagent_call_rows(
                &json!({ "agent": "scout", "task": "t" }),
                CallState::Running,
                None,
                false,
                false,
                IconMode::Nerd
            )),
            ["▸ scout  t", "└ Running"]
        );
        let info = subagent_info(
            Some(&json!({ "runId": "abc123", "asyncId": "abc123" })),
            &json!({ "agent": "scout", "task": "t", "async": true }),
        );
        assert!(info.is_async);
        assert_eq!(
            text(&subagent_call_rows(
                &json!({ "agent": "scout", "task": "t", "async": true }),
                CallState::Ok,
                Some(&info),
                false,
                false,
                IconMode::Nerd
            )),
            ["▸ scout  t", "└ Running in background (ID abc123)"]
        );
    }

    // Port of subagent-row.test.ts: "a foreground result with progress shows Done with tools, tokens and time".
    #[test]
    fn a_foreground_result_with_progress_shows_done_with_tools_tokens_and_time() {
        let details = json!({ "results": [{ "progress": { "toolCount": 7, "tokens": 8200, "durationMs": 19_400 } }] });
        let info = subagent_info(Some(&details), &json!({ "agent": "scout", "task": "t" }));
        assert!(!info.is_async);
        let rows = text(&subagent_call_rows(
            &json!({ "agent": "scout", "task": "t" }),
            CallState::Ok,
            Some(&info),
            false,
            false,
            IconMode::Nerd,
        ));
        assert_eq!(rows.last().map(String::as_str), Some("└ Done · 7 tools · 8k tok · 19s"));
    }

    // Port of subagent-row.test.ts: "an error shows Failed and the arrow in the error tone".
    #[test]
    fn an_error_shows_failed_and_the_arrow_in_the_error_tone() {
        let rows = subagent_call_rows(
            &json!({ "agent": "scout", "task": "t" }),
            CallState::Error,
            None,
            false,
            false,
            IconMode::Nerd,
        );
        assert_eq!(rows.last().map(row_text).as_deref(), Some("└ Failed"));
        assert_eq!(rows[0][0].tone, Some(Token::Error));
    }

    // Port of subagent-row.test.ts: "missing progress falls back to Done without numbers, never a made-up figure".
    #[test]
    fn missing_progress_falls_back_to_done_without_numbers() {
        let rows = subagent_call_rows(
            &json!({ "agent": "scout", "task": "t" }),
            CallState::Ok,
            None,
            false,
            false,
            IconMode::Nerd,
        );
        assert_eq!(rows.last().map(row_text).as_deref(), Some("└ Done"));
        // Progress that lacks a figure gives no figures at all.
        let args = json!({ "agent": "scout", "task": "t" });
        let details = json!({ "results": [{ "progress": { "toolCount": 1, "durationMs": 5 } }] });
        let info = subagent_info(Some(&details), &args);
        let rows = subagent_call_rows(&args, CallState::Ok, Some(&info), false, false, IconMode::Nerd);
        assert_eq!(rows.last().map(row_text).as_deref(), Some("└ Done"));
    }

    // Port of subagent-row.test.ts: "formatting: tokens and durations".
    #[test]
    fn formatting_tokens_and_durations() {
        assert_eq!(fmt_tokens(950), "950 tok");
        assert_eq!(fmt_tokens(8200), "8k tok");
        assert_eq!(fmt_tokens(1_200_000), "1.2M tok");
        assert_eq!(fmt_duration(19_400), "19s");
        assert_eq!(fmt_duration(125_000), "2m 5s");
    }

    // Port of subagent-row.test.ts: "the arrow takes the state colour: accent while running, success when done".
    #[test]
    fn the_arrow_takes_the_state_colour() {
        assert_eq!(
            subagent_call_rows(
                &json!({ "agent": "a", "task": "t" }),
                CallState::Running,
                None,
                false,
                false,
                IconMode::Nerd
            )[0][0]
                .tone,
            Some(Token::Accent)
        );
        assert_eq!(
            subagent_call_rows(
                &json!({ "agent": "a", "task": "t" }),
                CallState::Ok,
                None,
                false,
                false,
                IconMode::Nerd
            )[0][0]
                .tone,
            Some(Token::Success)
        );
    }

    /// The exchange of a call, in order: what it sent, then what each run answered (its question, then its report).
    /// A reply names the run it goes to.
    #[test]
    fn a_subagent_call_shows_its_exchanges_in_order() {
        let launch = json!({"tasks": [{"agent": "worker", "task": "fix the parser\nin detail", "model": "a/m", "thinking": "off"}]});
        let details = json!({"segments": [
            {"id": "run-1", "agent": "worker", "status": "waiting", "text": "Which branch?\nmain or release"},
            {"id": "run-1", "agent": "worker", "status": "done", "text": "parser fixed\nall tests pass"},
        ]});
        let lines = exchange_lines(&launch, Some(&details));
        assert_eq!(
            lines,
            [
                ("asked worker: fix the parser".to_owned(), Token::Muted),
                ("worker asks: Which branch?".to_owned(), Token::Accent),
                ("worker done: parser fixed".to_owned(), Token::Accent),
            ]
        );
        let reply = json!({"action": "reply", "id": "run-1", "message": "use the release branch\nplease"});
        assert_eq!(
            exchange_lines(&reply, None),
            [("reply to run-1: use the release branch".to_owned(), Token::Muted)]
        );
        // A failed run is labelled as failed, and a result that is not in yet shows only what was sent.
        let failed = json!({"segments": [{"id": "run-2", "agent": "scout", "status": "failed", "text": "boom"}]});
        assert_eq!(
            exchange_lines(&json!({"task": "look"}), Some(&failed)).last(),
            Some(&("scout failed: boom".to_owned(), Token::Error))
        );
        assert_eq!(exchange_lines(&launch, None).len(), 1);
    }
}
