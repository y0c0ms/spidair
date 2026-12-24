//! The `swarm_status` tool: the state of the subagent runs this session started, as Node's `swarm-watch` extension
//! answers it (`extensions/swarm-watch/index.ts`, `format.ts`). It reads the run registry ([`crate::tree::Registry`]),
//! the Rust engine's own source of truth for the run tree, instead of scanning the run folders of `pi-subagents`.
//!
//! Same name, description and parameters as Node, so the model's `swarm_status` calls carry over; the table is the same
//! one minus the `PID` column, which the registry does not keep: Node's states come from a live process scan, the
//! registry's from the child's own reports (`RunStatus`).

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::model::{RunNode, RunStatus};
use crate::tree::Registry;

/// The tool name the model calls (Node's `swarm_status`).
pub const TOOL_NAME: &str = "swarm_status";

/// Node's tool description, verbatim.
pub const DESCRIPTION: &str =
    "Show the state of sub agent runs (dead, stalled, working, idle, done) with their activity and ages.";

/// Node's description of the `root` parameter, verbatim.
pub const ROOT_DESCRIPTION: &str = "Run id or unique prefix of a run: only that run and its subtree are shown.";

/// Node's description of the `only` parameter, verbatim.
pub const ONLY_DESCRIPTION: &str =
    "problems: dead and stalled runs. active (default): runs in progress. all: every run.";

/// The rows Node's table has, in its order, without `PID` (the registry keeps no process id).
const HEADER: [&str; 8] = ["ID", "AGENT", "LABEL", "STATE", "ACTIVITY", "OWN", "SUBTREE", "TOKENS"];

/// How wide a label is shown before it is cut (Node's `LABEL_MAX`).
const LABEL_MAX: usize = 40;

/// How wide an agent name is shown before it is cut (Node's `AGENT_MAX`).
const AGENT_MAX: usize = 24;

/// Which runs the table shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Only {
    /// Runs that ended badly: failed or stopped.
    Problems,
    /// Runs in progress (the default, as in Node).
    #[default]
    Active,
    /// Every run, finished ones too.
    All,
}

#[derive(Debug, Deserialize)]
struct StatusArgs {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    only: Only,
}

/// `swarm_status`: the run tree of `registry` as a table.
pub struct SwarmStatusTool {
    registry: std::sync::Arc<Registry>,
    /// `Date.now` in milliseconds, for the ages.
    now: Box<dyn Fn() -> u64 + Send + Sync>,
}

impl SwarmStatusTool {
    /// The tool over `registry`, with the wall clock.
    pub fn new(registry: std::sync::Arc<Registry>) -> Self {
        Self::with_clock(registry, spidair_types::ids::now_ms)
    }

    /// The tool over `registry`, with `now` in place of the wall clock (milliseconds since the epoch).
    pub fn with_clock(registry: std::sync::Arc<Registry>, now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self {
            registry,
            now: Box::new(now),
        }
    }

    /// The table for `args`, or a message naming what was wrong with them (an unknown or ambiguous `root`).
    pub fn status(&self, args: &Value) -> std::result::Result<String, String> {
        let parsed: StatusArgs = serde_json::from_value(args.clone()).map_err(|e| format!("bad arguments: {e}"))?;
        let roots = self.registry.snapshot();
        Ok(format_table(&roots, parsed.root.as_deref(), parsed.only, (self.now)()))
    }
}

impl Tool for SwarmStatusTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "root": {"type": "string", "description": ROOT_DESCRIPTION},
                    "only": {
                        "type": "string",
                        "enum": ["problems", "active", "all"],
                        "description": ONLY_DESCRIPTION
                    }
                }
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let out = match self.status(&args) {
            Ok(text) => ToolOutput::text(text),
            Err(message) => ToolOutput::error(message),
        };
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(out))))
    }
}

/// The tree as Node's table: problems first, then work in progress, then the finished runs (`only == All`).
fn format_table(roots: &[RunNode], root: Option<&str>, only: Only, now: u64) -> String {
    let mut top: Vec<&RunNode> = roots.iter().collect();
    if let Some(name) = root {
        match resolve_root(roots, name) {
            Ok(node) => top = vec![node],
            Err(message) => return message,
        }
    }
    // Node's `subtreeActive`/`subtreeProblem`: a parent is shown when a run under it is, since it is the way to it.
    let keep = |node: &RunNode| match only {
        Only::All => true,
        Only::Active => subtree_active(node),
        Only::Problems => subtree_problem(node),
    };
    let mut rows: Vec<Vec<String>> = Vec::new();
    rows_of(&top, &keep, "", true, now, &mut rows);
    if rows.is_empty() {
        return empty_message(only).to_string();
    }
    let table: Vec<Vec<String>> = std::iter::once(HEADER.iter().map(|h| (*h).to_string()).collect())
        .chain(rows)
        .collect();
    let widths: Vec<usize> = (0..HEADER.len())
        .map(|c| table.iter().map(|row| row[c].chars().count()).max().unwrap_or(0))
        .collect();
    table
        .iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(c, cell)| {
                    if c + 1 == row.len() {
                        cell.clone()
                    } else {
                        format!("{cell:width$}", width = widths[c])
                    }
                })
                .collect();
            cells.join("  ").trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The run `name` is, a unique prefix of, or the message saying which runs the prefix matched (Node's `resolveRoot`).
fn resolve_root<'a>(roots: &'a [RunNode], name: &str) -> std::result::Result<&'a RunNode, String> {
    let all: Vec<&RunNode> = roots.iter().flat_map(|node| flatten(node)).collect();
    if let Some(exact) = all.iter().find(|node| node.id == name) {
        return Ok(exact);
    }
    let matches: Vec<&&RunNode> = all.iter().filter(|node| node.id.starts_with(name)).collect();
    match matches.as_slice() {
        [] => Err(format!("no run matches {name}")),
        [one] => Ok(**one),
        many => {
            let mut lines = vec![format!("ambiguous run prefix {name}:")];
            lines.extend(many.iter().map(|node| {
                format!(
                    "  {} {} {} ({})",
                    node.id,
                    node.agent,
                    activity_or_dash(node),
                    state(node)
                )
            }));
            Err(lines.join("\n"))
        }
    }
}

/// `node` and every run under it, parents first.
fn flatten(node: &RunNode) -> Vec<&RunNode> {
    let mut all = vec![node];
    for child in &node.children {
        all.extend(flatten(child));
    }
    all
}

/// The rows of `nodes`, children marked `├─`/`└─` and indented under their parent (Node's `rowsOf`).
fn rows_of(
    nodes: &[&RunNode],
    keep: &dyn Fn(&RunNode) -> bool,
    base: &str,
    top: bool,
    now: u64,
    out: &mut Vec<Vec<String>>,
) {
    let shown: Vec<&&RunNode> = nodes.iter().filter(|node| keep(node)).collect();
    for (index, node) in shown.iter().enumerate() {
        let last = index + 1 == shown.len();
        let marker = if top {
            ""
        } else if last {
            "└─ "
        } else {
            "├─ "
        };
        out.push(row(node, &format!("{base}{marker}"), now));
        let child_base = if top {
            String::new()
        } else {
            format!("{base}{}", if last { "   " } else { "│  " })
        };
        let children: Vec<&RunNode> = node.children.iter().collect();
        rows_of(&children, keep, &child_base, false, now, out);
    }
}

/// One table row: Node's columns, with the registry's facts.
fn row(node: &RunNode, prefix: &str, now: u64) -> Vec<String> {
    let elapsed = node.ended_ms.unwrap_or(now).saturating_sub(node.started_ms);
    vec![
        format!("{prefix}{}", node.id),
        clip(&node.agent, AGENT_MAX),
        clip(&label(node), LABEL_MAX),
        state(node).to_string(),
        activity_or_dash(node).to_string(),
        format_age(elapsed),
        format_age(subtree_elapsed(node, now)),
        format_tokens(node.tokens),
    ]
}

/// The run's label: Node's `label ?? task`; the registry has the task.
fn label(node: &RunNode) -> String {
    if node.task.is_empty() {
        "-".to_string()
    } else {
        node.task.clone()
    }
}

/// The state as the table shows it (the registry's [`RunStatus`] in words).
fn state(node: &RunNode) -> &'static str {
    match node.status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "working",
        RunStatus::Waiting => "waiting",
        RunStatus::Done => "done",
        RunStatus::Failed => "failed",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Stopped => "stopped",
    }
}

/// The run's activity, or `asks: <question>` while it waits for its supervisor; `-` when it has neither.
fn activity_or_dash(node: &RunNode) -> &str {
    match &node.question {
        Some(question) => question,
        None if node.activity.is_empty() => "-",
        None => &node.activity,
    }
}

/// A run that has not ended for good, or one waiting for its supervisor.
fn is_active(node: &RunNode) -> bool {
    !node.status.is_final()
}

/// A run that ended badly: failed, or stopped by the user or its parent.
fn is_problem(node: &RunNode) -> bool {
    matches!(node.status, RunStatus::Failed | RunStatus::Stopped)
}

/// Node's `subtreeActive`: the run or one under it is in progress.
fn subtree_active(node: &RunNode) -> bool {
    is_active(node) || node.children.iter().any(subtree_active)
}

/// Node's `subtreeProblem`: the run or one under it ended badly.
fn subtree_problem(node: &RunNode) -> bool {
    is_problem(node) || node.children.iter().any(subtree_problem)
}

/// The message of an empty table (Node's `emptyMessage`).
fn empty_message(only: Only) -> &'static str {
    match only {
        Only::Problems => "no swarm problems",
        Only::All => "no swarm runs",
        Only::Active => "no active swarm runs",
    }
}

/// `s` cut to `max` characters, with `…` as the last one when it was longer (Node's `clip`).
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// An age as Node's `formatAge`: `45s`, `12m`, `2h05m`, `1d3h`.
pub fn format_age(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        return format!("{s}s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h{:02}m", m % 60);
    }
    format!("{}d{}h", h / 24, h % 24)
}

/// A token count as Node's `formatTokens`: `812`, `81k`, `1.2M`.
pub fn format_tokens(tokens: u64) -> String {
    if tokens < 1000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        // Rounded to the nearest thousand, in integers: `81_400` is `81k`, not a float cast.
        format!("{}k", (tokens + 500) / 1000)
    } else {
        let whole = tokens / 1_000_000;
        let tenths = (tokens % 1_000_000) / 100_000;
        format!("{whole}.{tenths}M")
    }
}

/// How long `node`'s own work took (or has taken): its start to its end, or to `now`.
fn subtree_elapsed(node: &RunNode, now: u64) -> u64 {
    node.children
        .iter()
        .map(|child| subtree_elapsed(child, now))
        .fold(node.ended_ms.unwrap_or(now).saturating_sub(node.started_ms), u64::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn node(id: &str, agent: &str, status: RunStatus, started: u64, ended: Option<u64>) -> RunNode {
        RunNode {
            pid: None,
            id: id.into(),
            parent: None,
            agent: agent.into(),
            model: None,
            thinking: None,
            task: "do the thing".into(),
            status,
            depth: 1,
            cwd: PathBuf::from("/w"),
            worktree: None,
            output: PathBuf::from("/o.md"),
            started_ms: started,
            ended_ms: ended,
            turns: 2,
            tool_calls: 3,
            tokens: 12_345,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "bash".into(),
            question: None,
            children: Vec::new(),
        }
    }

    /// A registry with no runs (its directory is only made by `add`, so nothing is written).
    fn registry() -> Arc<Registry> {
        Registry::new(std::env::temp_dir().join("spidair-swarm-status-tests"))
    }

    #[test]
    fn the_definition_is_node_s_name_description_and_schema() {
        let tool = SwarmStatusTool::with_clock(registry(), || 0);
        let def = tool.definition();
        assert_eq!(def.name, "swarm_status");
        assert_eq!(
            def.description,
            "Show the state of sub agent runs (dead, stalled, working, idle, done) with their activity and ages."
        );
        assert_eq!(
            def.parameters,
            json!({
                "type": "object",
                "properties": {
                    "root": {
                        "type": "string",
                        "description": "Run id or unique prefix of a run: only that run and its subtree are shown."
                    },
                    "only": {
                        "type": "string",
                        "enum": ["problems", "active", "all"],
                        "description": "problems: dead and stalled runs. active (default): runs in progress. all: every run."
                    }
                }
            })
        );
    }

    #[test]
    fn the_table_lists_the_active_runs_with_their_state_activity_and_ages() {
        let mut working = node("run-0000000a", "worker", RunStatus::Running, 0, None);
        working.activity = "bash".into();
        let done = node("run-0000000b", "reviewer", RunStatus::Done, 0, Some(90_000));
        let table = format_table(&[working, done], None, Only::Active, 3_600_000);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(
            lines[0].split_whitespace().collect::<Vec<_>>(),
            ["ID", "AGENT", "LABEL", "STATE", "ACTIVITY", "OWN", "SUBTREE", "TOKENS"]
        );
        assert_eq!(lines.len(), 2, "the finished run is left out: {table}");
        let row = lines[1];
        assert!(row.starts_with("run-0000000a  worker"), "{row}");
        assert!(row.contains(" do the thing  "), "{row}");
        assert!(row.contains(" working  bash  "), "{row}");
        assert!(row.contains(" 1h00m  "), "the age since the start: {row}");
        assert!(row.ends_with(" 12k"), "the token count: {row}");
    }

    #[test]
    fn every_run_and_the_problems_are_two_views_of_the_same_tree() {
        let failed = node("run-0000000a", "worker", RunStatus::Failed, 0, Some(1_000));
        let done = node("run-0000000b", "reviewer", RunStatus::Done, 0, Some(1_000));
        assert_eq!(
            format_table(&[failed.clone(), done.clone()], None, Only::All, 0)
                .lines()
                .count(),
            3
        );
        let problems = format_table(&[failed, done], None, Only::Problems, 0);
        assert!(problems.contains("run-0000000a"), "{problems}");
        assert!(!problems.contains("run-0000000b"), "{problems}");
        assert_eq!(format_table(&[], None, Only::Problems, 0), "no swarm problems");
        assert_eq!(format_table(&[], None, Only::Active, 0), "no active swarm runs");
        assert_eq!(format_table(&[], None, Only::All, 0), "no swarm runs");
    }

    #[test]
    fn a_parent_of_a_shown_run_is_shown_and_children_are_drawn_under_it() {
        let mut parent = node("run-0000000a", "manager", RunStatus::Done, 0, Some(60_000));
        parent.children = vec![node("run-0000000b", "worker", RunStatus::Running, 0, None)];
        let table = format_table(&[parent], None, Only::Active, 120_000);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3, "the parent is the way to the running child: {table}");
        assert!(lines[1].starts_with("run-0000000a"), "{}", lines[1]);
        assert!(lines[2].starts_with("└─ run-0000000b"), "{}", lines[2]);
        assert!(lines[2].contains(" working  "), "{}", lines[2]);
    }

    #[test]
    fn root_takes_a_run_a_unique_prefix_or_names_what_matched() {
        let first = node("run-0000000a", "worker", RunStatus::Running, 0, None);
        let second = node("run-0000000b", "worker", RunStatus::Running, 0, None);
        let roots = [first, second];
        assert_eq!(
            format_table(&roots, Some("run-0000000b"), Only::Active, 0)
                .lines()
                .count(),
            2,
            "the header and that one run"
        );
        assert!(
            format_table(&roots, Some("run-0000000"), Only::All, 0).starts_with("ambiguous run prefix run-0000000:")
        );
        assert_eq!(
            format_table(&roots, Some("run-ffff"), Only::All, 0),
            "no run matches run-ffff"
        );
    }

    #[tokio::test]
    async fn a_call_answers_with_the_table_and_bad_arguments_are_an_error() {
        let tool = SwarmStatusTool::with_clock(registry(), || 0);
        let ToolOutcome::Done(out) = tool
            .execute("c1".into(), json!({}), ToolContext::default())
            .await
            .unwrap()
        else {
            panic!("a finished result")
        };
        assert_eq!(spidair_types::blocks_text(&out.content), "no active swarm runs");
        assert!(!out.is_error);
        let ToolOutcome::Done(out) = tool
            .execute("c2".into(), json!({"only": "everything"}), ToolContext::default())
            .await
            .unwrap()
        else {
            panic!("a finished result")
        };
        assert!(out.is_error, "an unknown only value is refused");
        assert!(spidair_types::blocks_text(&out.content).starts_with("bad arguments: "));
    }

    #[test]
    fn ages_and_token_counts_are_node_s() {
        assert_eq!(format_age(45_000), "45s");
        assert_eq!(format_age(12 * 60_000), "12m");
        assert_eq!(format_age(125 * 60_000), "2h05m");
        assert_eq!(format_age(27 * 3_600_000), "1d3h");
        assert_eq!(format_tokens(812), "812");
        assert_eq!(format_tokens(81_400), "81k");
        assert_eq!(format_tokens(1_240_000), "1.2M");
    }

    #[test]
    fn the_columns_line_up_and_a_parent_shows_the_longest_time_under_it() {
        let mut parent = node("run-0000000a", "manager", RunStatus::Done, 0, Some(60_000));
        parent.activity = String::new();
        let mut child = node("run-0000000b", "w", RunStatus::Waiting, 60_000, None);
        child.question = Some("left or right?".into());
        parent.children = vec![child];
        assert_eq!(
            format_table(&[parent], None, Only::All, 360_000),
            "\
ID               AGENT    LABEL         STATE    ACTIVITY        OWN  SUBTREE  TOKENS
run-0000000a     manager  do the thing  done     -               1m   5m       12k
└─ run-0000000b  w        do the thing  waiting  left or right?  5m   5m       12k"
        );
    }

    #[test]
    fn ages_and_token_counts_change_unit_at_the_full_unit() {
        assert_eq!(format_age(59_999), "59s");
        assert_eq!(format_age(60_000), "1m");
        assert_eq!(format_age(3_600_000), "1h00m");
        assert_eq!(format_age(86_399_999), "23h59m");
        assert_eq!(format_age(86_400_000), "1d0h");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1000), "1k");
        assert_eq!(format_tokens(1_000_000), "1.0M");
    }
}
