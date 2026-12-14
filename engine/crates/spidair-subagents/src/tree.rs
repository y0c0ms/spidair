//! The run registry and the run tree for the TUI side panel, per-run output files.
//!
//! One [`Registry`] per process holds the runs started here (local runs). All of them are started by this process's
//! own agent, so local runs never nest: each is a root whose children are the remote subtree its child process
//! reported ([`ChildEvent::Subtree`], that child's own snapshot). [`RunNode::parent`] is informational only.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use spidair_types::ids::{now_iso, now_ms};
use spidair_types::{ThinkingLevel, log_line};
use tokio::sync::watch;

use crate::model::{ChildEvent, Error, Result, RunId, RunNode, RunStatus, SESSION_FILE, WorktreeInfo, new_run_id};
use crate::platform;
use spidair_budget::Limits;

/// A local run: its node without children, plus the subtree its child process reported.
struct Entry {
    node: RunNode,
    remote: Vec<RunNode>,
}

/// The file of a run's node and owner: `runs_dir/<id>/run.json`. A run whose owner is gone is adopted at startup.
const RECORD_FILE: &str = "run.json";
/// The output file of a run: `runs_dir/<id>/output.md`.
const OUTPUT_FILE: &str = "output.md";

/// The process that owns a run: the spidair process that started or revived it. `start` is its start time where the
/// platform keeps one, so a process that reused the pid is not taken for the owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Owner {
    pid: u32,
    start: Option<u64>,
}

impl Owner {
    fn current() -> Self {
        let pid = std::process::id();
        Self {
            pid,
            start: platform::process_start(pid),
        }
    }

    /// Whether the owner still runs: its pid is alive and, when a start time is recorded, is the same process.
    fn alive(&self) -> bool {
        platform::pid_alive(self.pid)
            && self
                .start
                .is_none_or(|start| platform::process_start(self.pid) == Some(start))
    }
}

/// What `run.json` holds: the run's node and its owner.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    owner: Owner,
    node: RunNode,
}

/// Registry of the runs started by this process; the source of the run tree.
pub struct Registry {
    runs_dir: PathBuf,
    runs: Mutex<HashMap<RunId, Entry>>,
    changes: watch::Sender<u64>,
}

impl Registry {
    /// A registry whose runs keep their files under `runs_dir/<id>/`.
    pub fn new(runs_dir: PathBuf) -> Arc<Registry> {
        Arc::new(Registry {
            runs_dir,
            runs: Mutex::new(HashMap::new()),
            changes: watch::channel(0).0,
        })
    }

    /// Registers a new queued run and creates its directory; the task is cut to its first line, at most 200 chars.
    /// `parent` is informational (the run of this process in its parent's registry); it does not nest the run.
    /// `model` is the run's own model override (`provider/id`), `None` when it runs on its parent's model; `thinking`
    /// is the level the child runs with.
    #[expect(
        clippy::too_many_arguments,
        reason = "a registry entry is its fields; one call per run"
    )]
    pub fn add(
        &self,
        parent: Option<RunId>,
        agent: &str,
        task: &str,
        depth: u32,
        cwd: PathBuf,
        model: Option<String>,
        thinking: Option<ThinkingLevel>,
    ) -> Result<RunNode> {
        let id = new_run_id();
        let dir = self.runs_dir.join(&id);
        std::fs::create_dir_all(&dir)?;
        let node = RunNode {
            pid: None,
            id: id.clone(),
            parent,
            agent: agent.to_owned(),
            model,
            thinking,
            task: task.lines().next().unwrap_or_default().chars().take(200).collect(),
            status: RunStatus::Queued,
            depth,
            cwd,
            worktree: None,
            output: dir.join("output.md"),
            started_ms: now_ms(),
            ended_ms: None,
            turns: 0,
            tool_calls: 0,
            tokens: 0,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: String::new(),
            question: None,
            children: Vec::new(),
        };
        let entry = Entry {
            node: node.clone(),
            remote: Vec::new(),
        };
        write_record(&dir, Owner::current(), &node)?;
        self.lock().insert(id, entry);
        self.bump();
        Ok(node)
    }

    /// The JSON-lines event log of a run: `runs_dir/<id>/events.jsonl`.
    pub fn events_path(&self, id: &str) -> PathBuf {
        self.runs_dir.join(id).join("events.jsonl")
    }

    /// The child's session file of a run: `runs_dir/<id>/session.jsonl`. A finished run is revived from it.
    pub fn session_path(&self, id: &str) -> PathBuf {
        self.runs_dir.join(id).join(SESSION_FILE)
    }

    /// Sets the run's allocation: what it may spend, its subtree included (`None`: no allocation). Persisted, so a
    /// restart keeps it.
    pub fn set_allocation(&self, id: &str, allocation: Option<Limits>) -> Result<()> {
        self.update(id, |e| e.node.allocation = allocation)?;
        self.persist(id)
    }

    /// Writes the run's record (its node and this process as owner), so its spend and allocation survive a restart.
    fn persist(&self, id: &str) -> Result<()> {
        let node = self
            .lock()
            .get(id)
            .map(|e| e.node.clone())
            .ok_or_else(|| Error::UnknownRun(id.into()))?;
        write_record(&self.runs_dir.join(id), Owner::current(), &node)
    }

    /// Sets the status; a final status records the end time, any status but `Waiting` clears the open question.
    pub fn set_status(&self, id: &str, status: RunStatus) -> Result<()> {
        self.update(id, |e| {
            let n = &mut e.node;
            n.status = status;
            n.ended_ms = if status.is_final() {
                Some(n.ended_ms.unwrap_or_else(now_ms))
            } else {
                None
            };
            if status != RunStatus::Waiting {
                n.question = None;
            }
        })?;
        self.persist(id)
    }

    /// Records the git worktree the run works in.
    pub fn set_worktree(&self, id: &str, worktree: WorktreeInfo) -> Result<()> {
        self.update(id, |e| e.node.worktree = Some(worktree))
    }

    /// Records the process id of the run's child.
    pub fn set_pid(&self, id: &str, pid: u32) -> Result<()> {
        self.update(id, |e| e.node.pid = Some(pid))
    }

    /// Applies something the run's child process reported.
    pub fn apply(&self, id: &str, event: &ChildEvent) -> Result<()> {
        self.update(id, |e| match event {
            ChildEvent::Activity(a) => e.node.activity.clone_from(a),
            ChildEvent::Usage {
                tokens,
                cache_read,
                cost_usd,
            } => {
                e.node.tokens += tokens;
                e.node.cache_read += cache_read;
                e.node.cost_usd += cost_usd;
            }
            ChildEvent::TurnEnd => e.node.turns += 1,
            ChildEvent::ToolCall => e.node.tool_calls += 1,
            ChildEvent::Subtree(nodes) => {
                // The child's roots carry their own subtrees, so their spent totals are the subtree's.
                e.node.subtree_tokens = nodes.iter().map(RunNode::spent_tokens).sum();
                e.node.subtree_cost_usd = nodes.iter().map(RunNode::spent_cost).sum();
                e.remote.clone_from(nodes);
            }
            ChildEvent::Question(q) => e.node.question = Some(q.clone()),
            ChildEvent::Idle { .. } | ChildEvent::Exited { .. } => {}
        })?;
        // Spend is persisted as it changes, so a restart reads it back (the subtree is only known from the child's
        // snapshots, which a restart does not keep otherwise).
        if matches!(event, ChildEvent::Usage { .. } | ChildEvent::Subtree(_)) {
            self.persist(id)?;
        }
        Ok(())
    }

    /// Appends a section `## <status> <timestamp>` with `text` to the run's output file.
    pub fn write_output(&self, id: &str, status: RunStatus, text: &str) -> Result<()> {
        let path = self
            .lock()
            .get(id)
            .map(|e| e.node.output.clone())
            .ok_or_else(|| Error::UnknownRun(id.into()))?;
        append_section(&path, status, text)
    }

    /// Makes this process the owner of run `id` (a reply revives the run here), so a later process does not adopt it as
    /// an orphan while this one runs it.
    pub fn claim(&self, id: &str) -> Result<()> {
        let node = self
            .lock()
            .get(id)
            .map(|e| e.node.clone())
            .ok_or_else(|| Error::UnknownRun(id.into()))?;
        write_record(&self.runs_dir.join(id), Owner::current(), &node)
    }

    /// Adopts the runs whose owner process is gone (a crash, a kill, a power cut). A run with no final output (`done`,
    /// `failed` or `stopped`) becomes `interrupted`: its output file gets a section with the reason, which is also its
    /// last activity, and a reply revives it from its session. A run whose owner is alive belongs to another process and
    /// is left alone; a finished run is not listed. Runs without a record (made before records existed) are left alone.
    pub fn adopt_orphans(&self) {
        self.adopt(false);
    }

    /// [`Registry::adopt_orphans`] for an engine a restart started over the previous one (see `RESTARTED_ENV`): the
    /// runs that process owned are adopted too. An `exec` keeps the pid, so their owner looks alive, and it is this
    /// process's own predecessor.
    pub fn adopt_after_restart(&self) {
        self.adopt(true);
    }

    fn adopt(&self, restarted: bool) {
        let Ok(entries) = std::fs::read_dir(&self.runs_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let Some(record) = std::fs::read_to_string(dir.join(RECORD_FILE))
                .ok()
                .and_then(|text| serde_json::from_str::<Record>(&text).ok())
            else {
                continue;
            };
            let predecessor = restarted && record.owner.pid == std::process::id();
            if (record.owner.alive() && !predecessor) || entry.file_name().to_str() != Some(record.node.id.as_str()) {
                continue;
            }
            let output_path = dir.join(OUTPUT_FILE);
            let output = std::fs::read_to_string(&output_path).unwrap_or_default();
            let last = last_section_status(&output);
            if matches!(last, Some(RunStatus::Done | RunStatus::Failed | RunStatus::Stopped)) {
                continue;
            }
            let reason = if predecessor {
                "interrupted: the engine restarted while the run was working; reply resumes it from its session"
                    .to_owned()
            } else {
                format!(
                    "interrupted: the spidair process that ran it (pid {}) ended before the run did; reply resumes it from its session",
                    record.owner.pid
                )
            };
            if last != Some(RunStatus::Interrupted)
                && let Err(e) = append_section(&output_path, RunStatus::Interrupted, &reason)
            {
                log_line(&format!("could not record run {} as interrupted: {e}", record.node.id));
            }
            let mut node = record.node;
            node.status = RunStatus::Interrupted;
            node.activity = reason;
            node.question = None;
            let id = node.id.clone();
            self.lock().insert(
                id,
                Entry {
                    node,
                    remote: Vec::new(),
                },
            );
        }
        self.bump();
    }

    /// A local run with its remote subtree as children.
    pub fn get(&self, id: &str) -> Option<RunNode> {
        self.lock().get(id).map(build)
    }

    /// The whole run tree: every local run as a root, oldest first, each with its remote subtree.
    pub fn snapshot(&self) -> Vec<RunNode> {
        let runs = self.lock();
        let mut roots: Vec<&Entry> = runs.values().collect();
        roots.sort_by(|a, b| (a.node.started_ms, &a.node.id).cmp(&(b.node.started_ms, &b.node.id)));
        roots.into_iter().map(build).collect()
    }

    /// Ids of the local runs that have not ended for good.
    pub fn active(&self) -> Vec<RunId> {
        self.lock()
            .values()
            .filter(|e| !e.node.status.is_final())
            .map(|e| e.node.id.clone())
            .collect()
    }

    /// A receiver whose value is bumped on every change of the registry.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RunId, Entry>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        f(self.lock().get_mut(id).ok_or_else(|| Error::UnknownRun(id.into()))?);
        self.bump();
        Ok(())
    }
}

/// The node of a local run with its remote subtree as children.
fn build(entry: &Entry) -> RunNode {
    let mut node = entry.node.clone();
    node.children.clone_from(&entry.remote);
    node
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Waiting => "waiting",
        RunStatus::Done => "done",
        RunStatus::Failed => "failed",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Stopped => "stopped",
    }
}

/// Writes `node` and its owner to the run's record file in `dir`.
fn write_record(dir: &Path, owner: Owner, node: &RunNode) -> Result<()> {
    let record = Record {
        owner,
        node: node.clone(),
    };
    let text = serde_json::to_string(&record).map_err(|e| Error::Io(std::io::Error::other(e)))?;
    std::fs::write(dir.join(RECORD_FILE), text)?;
    Ok(())
}

/// Appends a section `## <status> <timestamp>` with `text` to an output file.
fn append_section(path: &Path, status: RunStatus, text: &str) -> Result<()> {
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    write!(
        file,
        "## {} {}\n\n{}\n\n",
        status_name(status),
        now_iso(),
        text.trim_end()
    )?;
    Ok(())
}

/// The status named by the last section header of an output file. A line of the report that starts with `## ` is a
/// header only when it names a status and has a timestamp after it.
fn last_section_status(output: &str) -> Option<RunStatus> {
    output.lines().rev().find_map(|line| {
        let mut words = line.strip_prefix("## ")?.split_whitespace();
        let status = status_from_name(words.next()?)?;
        words.next().is_some().then_some(status)
    })
}

fn status_from_name(name: &str) -> Option<RunStatus> {
    Some(match name {
        "queued" => RunStatus::Queued,
        "running" => RunStatus::Running,
        "waiting" => RunStatus::Waiting,
        "done" => RunStatus::Done,
        "failed" => RunStatus::Failed,
        "interrupted" => RunStatus::Interrupted,
        "stopped" => RunStatus::Stopped,
        _ => return None,
    })
}

/// The run tree as text, one line per run, children indented by two spaces per level:
/// `<id> <agent> <status> <turns>t <tool calls> tools <tokens> <elapsed> - <activity or "asks: <question>">`;
/// the line ends after `<elapsed>` while there is neither activity nor a question.
pub fn render(nodes: &[RunNode]) -> String {
    let mut out = String::new();
    render_into(&mut out, nodes, 0, now_ms());
    out
}

fn render_into(out: &mut String, nodes: &[RunNode], level: usize, now: u64) {
    for n in nodes {
        let elapsed = n.ended_ms.unwrap_or(now).saturating_sub(n.started_ms);
        let what = match &n.question {
            Some(q) => format!(" - asks: {q}"),
            None if n.activity.is_empty() => String::new(),
            None => format!(" - {}", n.activity),
        };
        let _ = writeln!(
            out,
            "{:indent$}{} {} {} {}t {} tools {} {}{what}",
            "",
            n.id,
            n.agent,
            status_name(n.status),
            n.turns,
            n.tool_calls,
            fmt_tokens(n.tokens),
            fmt_elapsed(elapsed),
            indent = level * 2
        );
        if let Some(budget) = n.budget_line() {
            let _ = writeln!(out, "{:indent$}  budget {budget}", "", indent = level * 2);
        }
        render_into(out, &n.children, level + 1, now);
    }
}

/// Token count as `950`, `12.3k` or `1.2M`.
#[expect(clippy::cast_precision_loss, reason = "display only, one decimal")]
fn fmt_tokens(tokens: u64) -> String {
    match tokens {
        0..1000 => tokens.to_string(),
        1000..1_000_000 => format!("{:.1}k", tokens as f64 / 1e3),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

/// Elapsed time as `42s`, `3m07s` or `1h05m`.
fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s / 60 % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pid of a process that has exited and been reaped: no live process has it.
    #[cfg(unix)]
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// Makes run `id`'s record name `pid` as its owner, as the run of a process that has since exited.
    #[cfg(unix)]
    fn owned_by(r: &Registry, id: &str, pid: u32) {
        let path = r.runs_dir.join(id).join(RECORD_FILE);
        let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        record["owner"] = serde_json::json!({"pid": pid, "start": null});
        std::fs::write(&path, record.to_string()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn adopts_a_run_whose_owner_is_gone() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans();
        let adopted = fresh.get(&node.id).unwrap();
        assert_eq!(
            (adopted.status, adopted.agent.as_str()),
            (RunStatus::Interrupted, "worker")
        );
        assert!(
            adopted
                .activity
                .starts_with("interrupted: the spidair process that ran it"),
            "{}",
            adopted.activity
        );
        let output = std::fs::read_to_string(&node.output).unwrap();
        assert!(output.starts_with("## interrupted "), "{output}");
    }

    #[test]
    fn keeps_a_run_whose_owner_is_alive() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans();
        assert!(fresh.get(&node.id).is_none(), "this process owns the run");
    }

    #[test]
    fn a_restarted_engine_adopts_the_runs_its_predecessor_owned() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_after_restart();
        let adopted = fresh.get(&node.id).expect("adopted after the restart");
        assert_eq!(adopted.status, RunStatus::Interrupted);
        assert!(
            adopted.activity.contains("the engine restarted"),
            "{}",
            adopted.activity
        );
        assert!(
            adopted.activity.ends_with("reply resumes it from its session"),
            "{}",
            adopted.activity
        );
    }

    #[cfg(unix)]
    #[test]
    fn leaves_a_finished_run_alone() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        r.write_output(&node.id, RunStatus::Done, "report").unwrap();
        owned_by(&r, &node.id, dead_pid());
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans();
        assert!(fresh.get(&node.id).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn adopting_twice_writes_one_interrupted_section() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        Registry::new(dir.path().join("runs")).adopt_orphans();
        let again = Registry::new(dir.path().join("runs"));
        again.adopt_orphans();
        assert_eq!(again.get(&node.id).unwrap().status, RunStatus::Interrupted);
        let output = std::fs::read_to_string(&node.output).unwrap();
        assert_eq!(output.matches("## interrupted ").count(), 1, "{output}");
    }

    fn reg() -> (tempfile::TempDir, Arc<Registry>) {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().join("runs"));
        (dir, r)
    }

    fn add(r: &Registry, parent: Option<&str>, agent: &str) -> RunNode {
        let n = r
            .add(parent.map(Into::into), agent, "task", 0, "/w".into(), None, None)
            .unwrap();
        // distinct start times keep the ordering deterministic
        std::thread::sleep(std::time::Duration::from_millis(2));
        n
    }

    #[test]
    fn restart_keeps_allocations_and_spend() {
        let (dir, r) = reg();
        let id = add(&r, None, "worker").id;
        let allocation = Limits {
            max_tokens: Some(500),
            max_cost_usd: Some(1.0),
            max_turns: None,
        };
        r.set_allocation(&id, Some(allocation)).unwrap();
        r.apply(
            &id,
            &ChildEvent::Usage {
                tokens: 120,
                cache_read: 0,
                cost_usd: 0.05,
            },
        )
        .unwrap();
        let mut child = remote("run-c", vec![]);
        child.tokens = 30;
        child.cost_usd = 0.01;
        r.apply(&id, &ChildEvent::Subtree(vec![child])).unwrap();
        drop(r);
        // The next process adopts the run it owned: its allocation and its spend, subtree included, are read back.
        let after = Registry::new(dir.path().join("runs"));
        after.adopt_after_restart();
        let node = after.get(&id).unwrap();
        assert_eq!(node.allocation, Some(allocation));
        assert_eq!(node.spent_tokens(), 150);
        assert_eq!(node.budget_line().as_deref(), Some("tokens 150/500 · cost $0.06/$1.00"));
    }

    fn remote(id: &str, children: Vec<RunNode>) -> RunNode {
        RunNode {
            pid: None,
            id: id.into(),
            parent: None,
            agent: "worker".into(),
            model: None,
            thinking: None,
            task: "t".into(),
            status: RunStatus::Done,
            depth: 1,
            cwd: "/r".into(),
            worktree: None,
            output: "/r/o.md".into(),
            started_ms: 1_000,
            ended_ms: Some(126_000),
            turns: 3,
            tool_calls: 7,
            tokens: 12_345,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "bash".into(),
            question: None,
            children,
        }
    }

    #[test]
    fn set_pid_puts_the_child_process_on_the_run_node() {
        let (_dir, r) = reg();
        let n = add(&r, None, "explore");
        assert_eq!(r.get(&n.id).and_then(|node| node.pid), None, "no child yet");
        r.set_pid(&n.id, 4242).unwrap();
        assert_eq!(r.get(&n.id).and_then(|node| node.pid), Some(4242));
        assert!(
            r.set_pid("run-missing", 1).is_err(),
            "an unknown run has no child to name"
        );
    }

    #[test]
    fn add_creates_queued_run_with_files() {
        let (dir, r) = reg();
        let task = format!("{}\nsecond line", "x".repeat(300));
        let n = r
            .add(None, "lead", &task, 2, "/w".into(), Some("a/m1".into()), None)
            .unwrap();
        assert!(n.id.starts_with("run-"));
        assert_eq!(n.task, "x".repeat(200));
        assert_eq!(n.model.as_deref(), Some("a/m1"), "the run's own model is kept");
        assert_eq!((n.status, n.depth, n.agent.as_str()), (RunStatus::Queued, 2, "lead"));
        let run_dir = dir.path().join("runs").join(&n.id);
        assert!(run_dir.is_dir());
        assert_eq!(n.output, run_dir.join("output.md"));
        assert_eq!(r.events_path(&n.id), run_dir.join("events.jsonl"));
        assert!(n.started_ms > 0 && n.ended_ms.is_none());
        assert_eq!(r.get(&n.id).unwrap(), n);
        let short = r.add(None, "a", "", 0, "/w".into(), None, None).unwrap();
        assert_eq!(short.task, "");
        assert_eq!(short.model, None, "a run without its own model inherits its parent's");
    }

    #[test]
    fn lifecycle_status_events_and_active() {
        let (_d, r) = reg();
        let id = add(&r, None, "lead").id;
        r.set_status(&id, RunStatus::Running).unwrap();
        r.apply(&id, &ChildEvent::Activity("read src".into())).unwrap();
        r.apply(
            &id,
            &ChildEvent::Usage {
                tokens: 100,
                cache_read: 0,
                cost_usd: 0.0,
            },
        )
        .unwrap();
        r.apply(
            &id,
            &ChildEvent::Usage {
                tokens: 50,
                cache_read: 0,
                cost_usd: 0.0,
            },
        )
        .unwrap();
        r.apply(&id, &ChildEvent::TurnEnd).unwrap();
        r.apply(&id, &ChildEvent::ToolCall).unwrap();
        r.apply(&id, &ChildEvent::ToolCall).unwrap();
        let idle = ChildEvent::Idle {
            text: "x".into(),
            is_error: false,
        };
        r.apply(&id, &idle).unwrap();
        let exited = ChildEvent::Exited {
            code: Some(0),
            stderr_tail: String::new(),
        };
        r.apply(&id, &exited).unwrap();
        let n = r.get(&id).unwrap();
        assert_eq!(
            (n.activity.as_str(), n.tokens, n.turns, n.tool_calls),
            ("read src", 150, 1, 2)
        );
        assert_eq!(r.active(), vec![id.clone()]);

        r.apply(&id, &ChildEvent::Question("which branch?".into())).unwrap();
        r.set_status(&id, RunStatus::Waiting).unwrap();
        assert_eq!(r.get(&id).unwrap().question.as_deref(), Some("which branch?"));
        r.set_status(&id, RunStatus::Running).unwrap();
        assert_eq!(r.get(&id).unwrap().question, None);

        let wt = WorktreeInfo {
            path: "/wt".into(),
            branch: "b".into(),
            base: "main".into(),
        };
        r.set_worktree(&id, wt.clone()).unwrap();
        assert_eq!(r.get(&id).unwrap().worktree, Some(wt));

        r.set_status(&id, RunStatus::Done).unwrap();
        let ended = r.get(&id).unwrap().ended_ms.unwrap();
        assert!(ended >= r.get(&id).unwrap().started_ms);
        r.set_status(&id, RunStatus::Failed).unwrap();
        assert_eq!(r.get(&id).unwrap().ended_ms, Some(ended));
        assert_eq!(r.active(), Vec::<RunId>::new());
        r.set_status(&id, RunStatus::Interrupted).unwrap();
        assert_eq!(r.get(&id).unwrap().ended_ms, None);
    }

    #[test]
    fn local_runs_are_roots_in_start_order() {
        let (_d, r) = reg();
        let first = add(&r, None, "lead").id;
        let second = add(&r, Some("run-own00000"), "worker").id;
        let third = add(&r, Some(&first), "scout").id;
        let snap = r.snapshot();
        let ids: Vec<&str> = snap.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, [first.as_str(), &second, &third]);
        assert!(snap.iter().all(|n| n.children.is_empty()));
        assert_eq!(snap[1].parent.as_deref(), Some("run-own00000"));
        assert_eq!(r.get(&third).unwrap().parent, Some(first));
        assert_eq!(r.get("run-nope0000"), None);
    }

    #[test]
    fn remote_subtree_becomes_the_children() {
        let (_d, r) = reg();
        let lead = add(&r, None, "lead").id;
        let other = add(&r, None, "worker").id;
        let tree = vec![remote("run-r1", vec![remote("run-r2", vec![])])];
        r.apply(&lead, &ChildEvent::Subtree(tree.clone())).unwrap();
        assert_eq!(r.get(&lead).unwrap().children, tree);
        assert_eq!(r.get(&other).unwrap().children, Vec::<RunNode>::new());
        // a new report replaces the old one
        r.apply(&lead, &ChildEvent::Subtree(vec![remote("run-r3", vec![])]))
            .unwrap();
        let snap = r.snapshot();
        let ids: Vec<&str> = snap[0].children.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["run-r3"]);
        assert_eq!(snap[1].id, other);
    }

    #[test]
    fn output_sections_are_appended() {
        let (_d, r) = reg();
        let n = add(&r, None, "worker");
        r.write_output(&n.id, RunStatus::Waiting, "which branch?").unwrap();
        r.write_output(&n.id, RunStatus::Done, "all good\n").unwrap();
        let text = std::fs::read_to_string(&n.output).unwrap();
        let heads: Vec<&str> = text.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(heads.len(), 2);
        assert!(
            heads[0].starts_with("## waiting 2") && heads[0].ends_with('Z'),
            "{}",
            heads[0]
        );
        assert!(heads[1].starts_with("## done "));
        assert!(text.contains("\n\nwhich branch?\n\n## done"));
        assert!(text.ends_with("all good\n\n"));
    }

    #[test]
    fn subscribe_bumps_on_every_change() {
        let (_d, r) = reg();
        let mut rx = r.subscribe();
        assert_eq!(*rx.borrow_and_update(), 0);
        let id = add(&r, None, "w").id;
        assert!(rx.has_changed().unwrap());
        assert_eq!(*rx.borrow_and_update(), 1);
        r.set_status(&id, RunStatus::Running).unwrap();
        r.apply(&id, &ChildEvent::TurnEnd).unwrap();
        assert_eq!(*rx.borrow_and_update(), 3);
        assert!(r.set_status("run-x", RunStatus::Done).is_err());
        assert!(!rx.has_changed().unwrap());
    }

    #[test]
    fn unknown_runs_are_errors() {
        let (_d, r) = reg();
        let wt = WorktreeInfo {
            path: "/wt".into(),
            branch: "b".into(),
            base: "main".into(),
        };
        let errs = [
            r.set_status("run-x", RunStatus::Done).unwrap_err(),
            r.set_worktree("run-x", wt).unwrap_err(),
            r.apply("run-x", &ChildEvent::TurnEnd).unwrap_err(),
            r.write_output("run-x", RunStatus::Done, "t").unwrap_err(),
        ];
        for e in errs {
            assert!(matches!(&e, Error::UnknownRun(id) if id == "run-x"), "{e}");
        }
    }

    #[test]
    fn render_indents_and_formats() {
        let mut child = remote("run-c", vec![remote("run-g", vec![])]);
        child.status = RunStatus::Waiting;
        child.question = Some("ok?".into());
        child.tokens = 950;
        child.ended_ms = Some(43_000);
        let mut root = remote("run-a", vec![child]);
        root.tokens = 2_500_000;
        root.ended_ms = Some(1_000 + 3_725_000);
        let text = render(&[root]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "run-a worker done 3t 7 tools 2.5M 1h02m - bash",
                "  run-c worker waiting 3t 7 tools 950 42s - asks: ok?",
                "    run-g worker done 3t 7 tools 12.3k 2m05s - bash",
            ]
        );
        let (_d, r) = reg();
        add(&r, None, "live");
        assert!(render(&r.snapshot()).ends_with(" live queued 0t 0 tools 0 0s\n"));
    }
}
