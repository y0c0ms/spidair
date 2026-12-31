//! Shared data types: agent definitions, runs, run tree nodes, child events and errors.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use spidair_budget::Limits;
use spidair_mcp::Allow;
use spidair_types::ThinkingLevel;

/// Id of one subagent run (`run-xxxxxxxx`).
pub type RunId = String;

/// A new run id: `run-` followed by 8 lowercase hex chars.
pub fn new_run_id() -> RunId {
    #[cfg(test)]
    if spidair_testkit::race::exploring() {
        return format!("run-{:08x}", spidair_testkit::race::number());
    }
    format!("run-{}", spidair_types::ids::new_entry_id())
}

/// The model a child run lands on, in the order the runner itself asks for it: the call's `model`, else the agent's own
/// `model:`, else `subagents.defaultModel` (what `/model --subagent` set). `None` means no model is named: the child is
/// launched without `--model` and resolves this process's own default, which is the model the parent's
/// `subagent` tool checks as the inherited one.
///
/// One function, so the model a run is launched with and the model the tool checks cannot drift apart.
pub fn child_model<'a>(
    call: Option<&'a str>,
    agent: Option<&'a AgentDef>,
    default_model: Option<&'a str>,
) -> Option<&'a str> {
    call.or_else(|| agent.and_then(|a| a.model.as_deref()))
        .or(default_model)
}

/// How an agent's prompt combines with the default system prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptMode {
    /// Append the agent prompt to the default system prompt.
    #[default]
    Append,
    /// Replace the default system prompt with the agent prompt.
    Replace,
}

/// An agent definition, read from a markdown file with frontmatter.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDef {
    /// Agent name, used by the `subagent` tool.
    pub name: String,
    /// One-line description shown to the model.
    pub description: String,
    /// Other names the `subagent` tool accepts for this agent (frontmatter `aliases:`), resolved after the real names.
    pub aliases: Vec<String>,
    /// Allowed tools; `None` means the default set.
    pub tools: Option<Vec<String>>,
    /// Model override (`provider/model`).
    pub model: Option<String>,
    /// The models this agent may run on, `provider/id` (front-matter `subagentModels`). `None` means any model the
    /// metadata marks subagent-capable; an empty list means none.
    pub subagent_models: Option<Vec<String>>,
    /// Thinking level override.
    pub thinking: Option<String>,
    /// Whether the prompt appends to or replaces the default system prompt.
    pub system_prompt_mode: PromptMode,
    /// Whether the child loads the project context files.
    pub inherit_project_context: bool,
    /// Whether the child loads the skills.
    pub inherit_skills: bool,
    /// `cache: long`: the child's prompt cache lives 1 h, not 5 min. For an agent whose runs wait longer than 5 min on
    /// their jobs, which otherwise pays for its whole prompt again after each wait. A 1 h write costs more, so it is not
    /// the default.
    pub long_cache: bool,
    /// The frontmatter `runner:` block of an agent that runs an external CLI (`runner: type: external-cli`), as the file
    /// writes it. `Some` means this engine cannot run the agent: it needs the adapter for `claude`, `codex` or
    /// `cursor-agent` that [`crate::child`] does not have.
    pub runner: Option<String>,
    /// The MCP servers the child may use, from `mcp:`; `None` when the key is absent (no servers, see the runner's
    /// broker hook). Not part of the serialized form: the parent's broker reads it when it starts the child.
    #[serde(skip)]
    pub mcp: Option<Allow>,
    /// Limits of a run of this agent (`budget` in the file, a JSON object with `maxTurns`, `maxTokens`, `maxCost`).
    /// A child run gets these narrowed by what its parent has left (see [`crate::runner::Runner::launch_with`]).
    pub budget: Limits,
    /// The markdown body: the agent's prompt.
    pub prompt: String,
    /// File the definition was read from.
    pub source: Option<PathBuf>,
    /// What `action=list` says about this definition besides its file: that it comes from the project's folder, or what
    /// of that folder was left out (see [`crate::agents::discover_for`]).
    #[serde(skip)]
    pub notes: Vec<String>,
}

/// State of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Waiting for a free slot.
    Queued,
    /// The child is working.
    Running,
    /// The child asked its supervisor and waits for a reply.
    Waiting,
    /// Finished with a report.
    Done,
    /// Ended with an error.
    Failed,
    /// Interrupted; can be resumed.
    Interrupted,
    /// Stopped by the user or the parent.
    Stopped,
}

impl RunStatus {
    /// Whether the run has ended for good.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Stopped)
    }
}

/// The git worktree a child runs in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    /// Worktree directory.
    pub path: PathBuf,
    /// Branch created for the child.
    pub branch: String,
    /// Commit or branch the worktree was created from.
    pub base: String,
}

/// One run in the run tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunNode {
    /// Run id.
    pub id: RunId,
    /// Parent run, `None` for runs started by the main session; informational, the tree is not built from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<RunId>,
    /// Agent name.
    pub agent: String,
    /// The run's own model override (`provider/id`), when it does not inherit the parent's model; `None` when the
    /// run was launched with no model of its own and so runs on its parent's. `None` is not "unknown provider": a
    /// run that inherits adds nothing to the footer's providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The thinking level the run's child runs with: the call's, always given for a spawn (see the `subagent` tool).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
    /// First line of the task, at most 200 chars.
    pub task: String,
    /// Current state.
    pub status: RunStatus,
    /// Nesting depth (0 for runs of the main session).
    pub depth: u32,
    /// Working directory of the child.
    pub cwd: PathBuf,
    /// Worktree of the child, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeInfo>,
    /// Process id of the run's child, from its spawn: the Jobs tab samples the process tree of a running run by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Output file of the run.
    pub output: PathBuf,
    /// Start time, unix ms.
    pub started_ms: u64,
    /// End time, unix ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<u64>,
    /// Turns so far.
    pub turns: u32,
    /// Tool calls so far.
    pub tool_calls: u32,
    /// Tokens this run has cost so far: output, fresh input and cache writes (cache reads are kept apart in `cache_read`).
    pub tokens: u64,
    /// Cache-read tokens so far: cheap, so they are not in `tokens`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_read: u64,
    /// Dollars this run's own model turns have cost so far (as the provider priced them).
    #[serde(default, skip_serializing_if = "is_no_cost")]
    pub cost_usd: f64,
    /// Tokens the run's subtree has cost beyond its own: its children's spent totals (see [`RunNode::spent_tokens`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub subtree_tokens: u64,
    /// Dollars the run's subtree has cost beyond its own.
    #[serde(default, skip_serializing_if = "is_no_cost")]
    pub subtree_cost_usd: f64,
    /// What the run may spend, its subtree included: reserved from the parent while the run is live (see
    /// [`crate::runner`]). `None`: no allocation on that axis.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_allocation"
    )]
    pub allocation: Option<Limits>,
    /// The last thing the child did.
    pub activity: String,
    /// Open question to the supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// Runs this run started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<RunNode>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Whether a dollar amount is nothing (not positive): kept out of the serialized form.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_no_cost(cost: &f64) -> bool {
    *cost <= 0.0
}

/// Reads a run's stored allocation. A zero axis is allowed: revoking an axis stores what the run has spent, which is
/// zero for a run that has spent nothing (see `SubagentTool::change_budget`), while [`Limits`] refuses zero for a new
/// allocation.
fn read_allocation<'de, D>(deserializer: D) -> std::result::Result<Option<Limits>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(serde::Deserialize)]
    struct Raw {
        #[serde(default, rename = "maxTurns")]
        turns: Option<u32>,
        #[serde(default, rename = "maxTokens")]
        tokens: Option<u64>,
        #[serde(default, rename = "maxCost")]
        cost: Option<f64>,
    }
    let raw = Option::<Raw>::deserialize(deserializer)?;
    Ok(raw.map(|raw| Limits {
        max_turns: raw.turns,
        max_tokens: raw.tokens,
        max_cost_usd: raw.cost,
    }))
}

impl RunNode {
    /// The run's spend against its allocation, one `tokens spent/limit` and `$spent/limit` per limited axis, `None`
    /// without an allocation.
    #[must_use]
    pub fn budget_line(&self) -> Option<String> {
        let limits = self.allocation?;
        let mut parts = Vec::new();
        if let Some(max) = limits.max_tokens {
            parts.push(format!("tokens {}/{max}", self.spent_tokens()));
        }
        if let Some(max) = limits.max_cost_usd {
            parts.push(format!("cost ${:.2}/${max:.2}", self.spent_cost()));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Tokens the run and its subtree have cost: its own plus [`RunNode::subtree_tokens`]. What its allocation bounds.
    #[must_use]
    pub fn spent_tokens(&self) -> u64 {
        self.tokens.saturating_add(self.subtree_tokens)
    }

    /// Dollars the run and its subtree have cost.
    #[must_use]
    pub fn spent_cost(&self) -> f64 {
        self.cost_usd + self.subtree_cost_usd
    }
}

/// The file a run's child keeps its conversation in, beside its output file (`runs_dir/<id>/session.jsonl`).
pub const SESSION_FILE: &str = "session.jsonl";

impl RunNode {
    /// The run's session file: the child's conversation as Pi writes it (one JSON entry per line).
    #[must_use]
    pub fn session_file(&self) -> PathBuf {
        self.output.with_file_name(SESSION_FILE)
    }
}

/// What a child reports to its owner's inbox: a question (`contact_supervisor` needing a decision or a budget, or its
/// `ask` tool) or a milestone (`progress_update`, or its `progress` tool).
#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    /// A question; answering it replies to the run.
    Question {
        /// The question.
        text: String,
        /// The options, in order (empty for a free-text question).
        options: Vec<String>,
        /// The option taken when the run ends unanswered (`ask` only).
        default: Option<String>,
        /// The option the agent recommends (`ask` only).
        recommended: Option<String>,
    },
    /// A milestone.
    Progress {
        /// The milestone.
        text: String,
        /// The track it belongs to, if any.
        track: Option<String>,
    },
}

/// Something a child process reported.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildEvent {
    /// Short description of what the child is doing.
    Activity(String),
    /// Tokens of one assistant message that cost (output, fresh input, cache writes); the run's total is their sum.
    Usage {
        /// Token count.
        tokens: u64,
        /// Cache-read tokens of the message.
        cache_read: u64,
        /// Dollars the message cost, as the provider reported them (0 when it did not).
        cost_usd: f64,
    },
    /// A turn ended.
    TurnEnd,
    /// The child called a tool.
    ToolCall,
    /// The child's own run tree.
    Subtree(Vec<RunNode>),
    /// The child printed something: said at most once a minute. A call's job passes it on, so whoever waits for that job
    /// knows the run is at work.
    Heard,
    /// The child asked its supervisor.
    Question(String),
    /// A message of the supervisor joined the child's conversation: an open question is answered.
    Answered,
    /// What the child reports to its owner's inbox (see [`Report`]).
    Report(Report),
    /// The child is idle after its last message.
    Idle {
        /// Final assistant text.
        text: String,
        /// Whether the turn ended in an error.
        is_error: bool,
    },
    /// The child process exited.
    Exited {
        /// Exit code, `None` when killed by a signal.
        code: Option<i32>,
        /// Last lines of stderr.
        stderr_tail: String,
    },
}

/// The end of one stretch of a run: final report, a question (status `Waiting`), interruption or failure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    /// Run id.
    pub id: RunId,
    /// Status at the end of the segment.
    pub status: RunStatus,
    /// Report, question or error text.
    pub text: String,
}

/// Errors of the subagents crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No agent with this name.
    #[error("unknown agent {0}")]
    UnknownAgent(String),
    /// An agent file could not be parsed.
    #[error("bad agent file {path}: {reason}")]
    BadAgent {
        /// The agent file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// No run with this id.
    #[error("unknown run {0}")]
    UnknownRun(RunId),
    /// The spawn budget does not allow the run.
    #[error("spawn budget: {0}")]
    Budget(String),
    /// The child process failed.
    #[error("child: {0}")]
    Child(String),
    /// A git command failed.
    #[error("git: {0}")]
    Git(String),
    /// I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Result with the crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The model a run is launched on is asked for in one order — the call's, the agent's, `subagents.defaultModel` —
    /// by the runner (to pass `--model`) and by the tool (to check it), so the checked model is the one that runs.
    #[test]
    fn the_child_model_is_the_calls_then_the_agents_then_the_default() {
        let agent = AgentDef {
            model: Some("a/agent".into()),
            ..AgentDef::default()
        };
        let bare = AgentDef::default();
        assert_eq!(
            child_model(Some("a/call"), Some(&agent), Some("a/default")),
            Some("a/call")
        );
        assert_eq!(child_model(None, Some(&agent), Some("a/default")), Some("a/agent"));
        assert_eq!(child_model(None, Some(&bare), Some("a/default")), Some("a/default"));
        assert_eq!(
            child_model(None, Some(&bare), None),
            None,
            "nothing names a model: the child resolves this process's own"
        );
        assert_eq!(child_model(Some("a/call"), None, None), Some("a/call"));
    }

    /// Revoking an axis stores what the run has spent, zero for a run that has spent nothing: that stored allocation
    /// reads back instead of failing the whole run list and record.
    #[test]
    fn a_revoked_zero_allocation_is_read_back() {
        let mut n = node();
        n.allocation = Some(Limits {
            max_turns: None,
            max_tokens: Some(0),
            max_cost_usd: Some(0.0),
        });
        let text = serde_json::to_string(&n).expect("serializes");
        let back: RunNode = serde_json::from_str(&text).expect("a stored zero limit reads back");
        assert_eq!(back.allocation, n.allocation);
    }

    fn node() -> RunNode {
        RunNode {
            pid: None,
            id: "run-0000000a".into(),
            parent: Some("run-0000000b".into()),
            agent: "worker".into(),
            model: Some("opencode-go/deepseek-v4.1-flash".into()),
            thinking: None,
            task: "do it".into(),
            status: RunStatus::Waiting,
            depth: 1,
            cwd: PathBuf::from("/w"),
            worktree: Some(WorktreeInfo {
                path: "/w".into(),
                branch: "b".into(),
                base: "main".into(),
            }),
            output: PathBuf::from("/o.md"),
            started_ms: 5,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            ended_ms: None,
            turns: 2,
            tool_calls: 3,
            tokens: 40,
            cache_read: 0,
            activity: "bash".into(),
            question: Some("why?".into()),
            children: vec![],
        }
    }

    #[test]
    fn run_node_round_trips_with_camel_case_keys() {
        let n = node();
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(
            v,
            json!({
                "id": "run-0000000a", "parent": "run-0000000b", "agent": "worker",
                "model": "opencode-go/deepseek-v4.1-flash", "task": "do it",
                "status": "waiting", "depth": 1, "cwd": "/w",
                "worktree": {"path": "/w", "branch": "b", "base": "main"},
                "output": "/o.md", "startedMs": 5, "turns": 2, "toolCalls": 3, "tokens": 40,
                "activity": "bash", "question": "why?"
            })
        );
        assert_eq!(serde_json::from_value::<RunNode>(v).unwrap(), n);
        let mut parent = node();
        parent.children.push(n);
        let back: RunNode = serde_json::from_str(&serde_json::to_string(&parent).unwrap()).unwrap();
        assert_eq!(back, parent);
    }

    #[test]
    fn a_run_node_without_its_own_model_has_no_model_key() {
        let mut n = node();
        n.model = None;
        let v = serde_json::to_value(&n).unwrap();
        assert!(v.get("model").is_none(), "an inherited model is not serialized: {v}");
        assert_eq!(
            serde_json::from_value::<RunNode>(v).unwrap(),
            n,
            "a node without the key runs on its parent's model"
        );
    }

    #[test]
    fn final_statuses() {
        use RunStatus::*;
        for s in [Done, Failed, Stopped] {
            assert!(s.is_final());
        }
        for s in [Queued, Running, Waiting, Interrupted] {
            assert!(!s.is_final());
        }
    }

    #[test]
    fn run_ids_have_format_and_differ() {
        let ids: Vec<RunId> = (0..100).map(|_| new_run_id()).collect();
        for id in &ids {
            let hex = id.strip_prefix("run-").unwrap();
            assert_eq!(hex.len(), 8);
            assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        }
        let mut uniq = ids.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), ids.len());
    }
}
