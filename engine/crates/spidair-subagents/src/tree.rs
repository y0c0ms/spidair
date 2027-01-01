//! The run registry and the run tree for the TUI side panel, per-run output files.
//!
//! One [`Registry`] per process holds the runs started here (local runs). All of them are started by this process's
//! own agent, so local runs never nest: each is a root whose children are the remote subtree its child process
//! reported ([`ChildEvent::Subtree`], that child's own snapshot). [`RunNode::parent`] is informational only.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use spidair_types::ids::{now_iso, now_ms, parse_iso_timestamp};
use spidair_types::{ThinkingLevel, ToolOutput, log_line};
use tokio::sync::watch;

use crate::model::{ChildEvent, Error, Result, RunId, RunNode, RunStatus, SESSION_FILE, WorktreeInfo, new_run_id};
use crate::platform;
use spidair_budget::Limits;
use spidair_types::{open_shared, replace_file, try_lock_for_write};

/// A local run: its node without children, plus the subtree its child process reported.
struct Entry {
    node: RunNode,
    /// The runs the run's child processes started: the last snapshot of its child, and the runs of the children before it
    /// (a reply revives a run with a new process, which lists only its own; see [`merge_runs`]).
    remote: Vec<RunNode>,
    /// The session the run was launched from (see [`Registry::set_session`]).
    parent_session: Option<String>,
    /// Whether the run's result has reached its session (see [`Registry::expect_delivery`]).
    delivered: bool,
    /// Whether the run was launched in a worktree (see [`Registry::add`]).
    worktree_requested: bool,
    /// How often its child said it printed something (see [`ChildEvent::Heard`]).
    heard: u64,
    /// Whether the run is revived by itself if its process goes away now (see [`Registry::hold_for_resume`]).
    resume: bool,
}

/// The file of a run's node and owner: `runs_dir/<id>/run.json`. A run whose owner is gone is adopted at startup.
const RECORD_FILE: &str = "run.json";
/// The full task of a run: `runs_dir/<id>/task.md`, written when the run is registered (see [`Registry::add`]).
const TASK_FILE: &str = "task.md";
/// The output file of a run: `runs_dir/<id>/output.md`.
const OUTPUT_FILE: &str = "output.md";
/// How long a legacy run (no `parent_session`) that has not ended is adopted: measured from its start. An older one is left
/// on disk and not listed, so the runs of an old project do not show up in every session that shares their runs dir.
const LEGACY_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;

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

/// What `run.json` holds: the run's node, its owner, the session it was launched from, whether its result was
/// delivered and whether it was launched in a worktree. A record without `parent_session` predates sessions: no session
/// takes its result.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    owner: Owner,
    node: RunNode,
    #[serde(default)]
    parent_session: Option<String>,
    #[serde(default)]
    delivered: bool,
    #[serde(default)]
    worktree_requested: bool,
    /// The runs the run's children started (see [`Entry::remote`]), so their spend and rows survive a restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remote: Vec<RunNode>,
    /// The run was working when this was written, or when its engine ended by a restart or a stop signal: the next
    /// process of its session revives it (see [`Registry::take_resumable`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    resume: bool,
}

/// Which orphans a registry adopts (see [`Registry::adopt_orphans`]): the runs of `session`, which are the runs whose
/// `parent_session` is that session; and, when `top_level`, the legacy runs: those with no `parent_session` (a record from
/// before sessions, or a run of no session), but only in `cwd`, the working directory of the session the process serves,
/// and only while they are younger than [`LEGACY_WINDOW_MS`] unless they have ended. A child process adopts only its own
/// session's runs, so it never takes another session's runs into its tree or its budget.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    /// The session the process serves; `None` when it serves none.
    pub session: Option<&'a str>,
    /// Whether the process is the top level (it has no parent run).
    pub top_level: bool,
    /// The working directory of the session the process serves.
    pub cwd: &'a Path,
}

impl Scope<'_> {
    /// Whether the scope takes `record` at time `now` (unix ms).
    fn takes(self, record: &Record, now: u64) -> bool {
        match record.parent_session.as_deref() {
            Some(parent) => self.session == Some(parent),
            None => {
                self.top_level
                    && record.node.cwd == self.cwd
                    && (record.node.status.is_final() || legacy_young(record, now))
            }
        }
    }

    /// Logs a legacy run of this scope's directory that has not ended and that [`Scope::takes`] refused: it is older than
    /// the window, and its record stays on disk. Other records are not logged: they belong to another folder.
    fn log_if_stale_legacy(self, record: &Record) {
        if self.top_level
            && record.parent_session.is_none()
            && record.node.cwd == self.cwd
            && !record.node.status.is_final()
        {
            log_line(&format!(
                "legacy run {} ({}) is older than 24 h: not listed, its record is left on disk",
                record.node.id,
                status_name(record.node.status)
            ));
        }
    }
}

/// Whether a legacy record (no `parent_session`) started less than [`LEGACY_WINDOW_MS`] before `now`.
fn legacy_young(record: &Record, now: u64) -> bool {
    now.saturating_sub(record.node.started_ms) < LEGACY_WINDOW_MS
}

/// Registry of the runs started by this process; the source of the run tree.
pub struct Registry {
    runs_dir: PathBuf,
    runs: Mutex<HashMap<RunId, Entry>>,
    /// The session the runs this process starts belong to.
    session: Mutex<Option<String>>,
    /// The background jobs whose results are the results of runs: job id → those runs.
    jobs: Mutex<HashMap<String, Vec<RunId>>>,
    /// Held while a record is read for writing and written, so records land on disk in the order they were read.
    record_writes: Mutex<()>,
    /// Set for good once the engine ends by a restart or a stop signal (see [`Registry::hold_for_resume`]).
    held: AtomicBool,
    /// The runs this process adopted that were working when theirs ended, until [`Registry::take_resumable`].
    resumable: Mutex<Vec<RunId>>,
    changes: watch::Sender<u64>,
}

impl Registry {
    /// A registry whose runs keep their files under `runs_dir/<id>/`.
    pub fn new(runs_dir: PathBuf) -> Arc<Registry> {
        Arc::new(Registry {
            runs_dir,
            runs: Mutex::new(HashMap::new()),
            session: Mutex::new(None),
            jobs: Mutex::new(HashMap::new()),
            record_writes: Mutex::new(()),
            held: AtomicBool::new(false),
            resumable: Mutex::new(Vec::new()),
            changes: watch::channel(0).0,
        })
    }

    /// The session run `id` belongs to, when that is not the one open now.
    pub fn elsewhere(&self, id: &str) -> Option<String> {
        let parent = self.lock().get(id)?.parent_session.clone()?;
        (self.open_session().as_ref() != Some(&parent)).then_some(parent)
    }

    /// The session run `id` was launched from; `Some(None)` for a run of no session, `None` when the run is unknown.
    pub fn run_session(&self, id: &str) -> Option<Option<String>> {
        self.lock().get(id).map(|entry| entry.parent_session.clone())
    }

    /// The session open now.
    pub fn open_session(&self) -> Option<String> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Sets the session the runs started from now on belong to; their results are delivered to that session only.
    pub fn set_session(&self, session: Option<String>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = session;
    }

    /// Registers a new queued run and creates its directory. The full task is written to `task.md` in it (a run that
    /// never started is revived from that file, see [`Registry::task_of`]); the node keeps the task's first line, at most
    /// 200 chars. `parent` is informational (the run of this process in its parent's registry); it does not nest the run.
    /// `model` is the run's own model override (`provider/id`), `None` when it runs on its parent's model; `thinking`
    /// is the level the child runs with; `worktree` says whether the run works in a worktree of its own.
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
        worktree: bool,
    ) -> Result<RunNode> {
        let id = new_run_id();
        let dir = self.runs_dir.join(&id);
        std::fs::create_dir_all(&dir)?;
        write_atomic(&dir.join(TASK_FILE), task.as_bytes())?;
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
        let parent_session = self.session.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let entry = Entry {
            node: node.clone(),
            remote: Vec::new(),
            parent_session: parent_session.clone(),
            delivered: true,
            worktree_requested: worktree,
            heard: 0,
            resume: true,
        };
        let order = self.record_writes_lock();
        let record = Record {
            owner: Owner::current(),
            node: node.clone(),
            parent_session,
            delivered: true,
            worktree_requested: worktree,
            remote: Vec::new(),
            resume: true,
        };
        write_record(&dir, &record)?;
        self.lock().insert(id, entry);
        drop(order);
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

    /// The full task of a run as it was launched, from its `task.md`; `None` when the file is missing or unreadable.
    pub fn task_of(&self, id: &str) -> Option<String> {
        std::fs::read_to_string(self.runs_dir.join(id).join(TASK_FILE)).ok()
    }

    /// Whether run `id` was launched in a worktree of its own (its worktree is made when it starts, see `Runner`).
    pub fn worktree_requested(&self, id: &str) -> bool {
        self.lock().get(id).is_some_and(|e| e.worktree_requested)
    }

    /// Sets the run's allocation: what it may spend, its subtree included (`None`: no allocation). Persisted, so a
    /// restart keeps it.
    pub fn set_allocation(&self, id: &str, allocation: Option<Limits>) -> Result<()> {
        self.update(id, |e| e.node.allocation = allocation)?;
        self.persist(id)
    }

    /// Writes the run's record (its node and this process as owner), so its spend and allocation survive a restart.
    fn persist(&self, id: &str) -> Result<()> {
        self.write_record_of(id)
    }

    /// Reads the run's record as this process holds it and writes it; the read and the write are one step under the
    /// record lock, so a later write never lands before an earlier one with an older snapshot.
    fn write_record_of(&self, id: &str) -> Result<()> {
        let order = self.record_writes_lock();
        let result = write_record(&self.runs_dir.join(id), &self.record_of(id)?);
        drop(order);
        result
    }

    fn record_writes_lock(&self) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.record_writes);
        self.record_writes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The run's record as this process holds it, owned by this process.
    fn record_of(&self, id: &str) -> Result<Record> {
        self.lock()
            .get(id)
            .map(|e| Record {
                owner: Owner::current(),
                node: e.node.clone(),
                parent_session: e.parent_session.clone(),
                delivered: e.delivered,
                worktree_requested: e.worktree_requested,
                remote: e.remote.clone(),
                resume: e.resume,
            })
            .ok_or_else(|| Error::UnknownRun(id.into()))
    }

    /// Sets the status; a final status records the end time, a run that works or has ended has no open question.
    pub fn set_status(&self, id: &str, status: RunStatus) -> Result<()> {
        self.update(id, |e| {
            let n = &mut e.node;
            n.status = status;
            n.ended_ms = if status.is_final() {
                Some(n.ended_ms.unwrap_or_else(now_ms))
            } else {
                None
            };
            // `Queued`: a reply waits for a slot, and one that is aborted leaves the question open.
            if !matches!(status, RunStatus::Waiting | RunStatus::Queued) {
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
                merge_runs(&mut e.remote, nodes);
                // The child's roots carry their own subtrees, so their spent totals are the subtree's.
                e.node.subtree_tokens = e.remote.iter().map(RunNode::spent_tokens).sum();
                e.node.subtree_cost_usd = e.remote.iter().map(RunNode::spent_cost).sum();
            }
            ChildEvent::Question(q) => e.node.question = Some(q.clone()),
            ChildEvent::Answered => e.node.question = None,
            ChildEvent::Heard => e.heard += 1,
            ChildEvent::Idle { .. } | ChildEvent::Exited { .. } | ChildEvent::Report(_) => {}
        })?;
        // Spend is persisted as it changes, so a restart reads it back (the subtree is only known from the child's
        // snapshots, which a restart does not keep otherwise).
        if matches!(event, ChildEvent::Usage { .. } | ChildEvent::Subtree(_)) {
            self.persist(id)?;
        }
        Ok(())
    }

    /// How often run `id` was heard from (see [`ChildEvent::Heard`]); 0 for an unknown run.
    pub(crate) fn heard(&self, id: &str) -> u64 {
        self.lock().get(id).map_or(0, |e| e.heard)
    }

    /// The run's child process has stopped, and every run it started with it: the ones its last snapshot shows as going on
    /// are shown stopped. Nobody reports them any more, so they would stay `running` in the tree for good. A reply that
    /// revives the run brings their real state back with the new child's first snapshot.
    pub fn child_stopped(&self, id: &str) {
        let now = now_ms();
        let _ = self.update(id, |e| stop_runs(&mut e.remote, now));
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
        self.write_record_of(id)
    }

    /// Makes runs `ids` the runs of background job `job_id`, which is about to start: the runs are not delivered until the
    /// job's result reaches the conversation (see [`Registry::mark_delivered`]), so a start before that delivers them (see
    /// [`Registry::undelivered`]). A failed write is logged: the run is then delivered at most once more.
    pub fn expect_delivery(&self, ids: &[RunId], job_id: &str) {
        for id in ids {
            self.owe(id);
        }
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        // A run that was revived brings its next result under this id: the job that started it has only the one before.
        for runs in jobs.values_mut() {
            runs.retain(|run| !ids.contains(run));
        }
        jobs.insert(job_id.to_owned(), ids.to_vec());
    }

    /// Adds run `id` to the runs of job `job_id`, which runs already: a chain step it has just launched.
    pub(crate) fn expect_also(&self, id: &RunId, job_id: &str) {
        self.owe(id);
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        jobs.entry(job_id.to_owned()).or_default().push(id.clone());
    }

    /// Records that run `id` has a result its session has not been given. A failed write is logged: the run is then
    /// delivered at most once more.
    fn owe(&self, id: &str) {
        if let Err(e) = self.update(id, |e| e.delivered = false).and_then(|()| self.persist(id)) {
            log_line(&format!("could not record run {id} as undelivered: {e}"));
        }
    }

    /// Records that the result of job `job_id` reached the conversation: its runs are delivered. A job no run was made
    /// for (a `bash` job, say) is ignored.
    pub fn mark_delivered(&self, job_id: &str) {
        let ids = self.jobs.lock().unwrap_or_else(PoisonError::into_inner).remove(job_id);
        for id in ids.iter().flatten() {
            if let Err(e) = self.update(id, |e| e.delivered = true).and_then(|()| self.persist(id)) {
                log_line(&format!("could not record run {id} as delivered: {e}"));
            }
        }
    }

    /// The finished runs of `session` whose result no job delivered: an earlier process of the session launched them and
    /// ended before the result reached the conversation. Each is loaded as a run of this process, under the job id that is
    /// its own id, with the result to deliver (a failed run's is an error). A final output is required; a run whose owner
    /// is another live process is left to it.
    pub fn undelivered(&self, session: &str) -> Vec<(RunNode, ToolOutput)> {
        let mut found = Vec::new();
        for (dir, record) in load_records(&self.runs_dir) {
            let id = record.node.id.clone();
            let other_live_owner = record.owner.alive() && record.owner.pid != std::process::id();
            if record.parent_session.as_deref() != Some(session)
                || record.delivered
                || other_live_owner
                || dir.file_name().and_then(|n| n.to_str()) != Some(id.as_str())
                || self.lock().contains_key(&id)
            {
                continue;
            }
            let output = std::fs::read_to_string(dir.join(OUTPUT_FILE)).unwrap_or_default();
            let Some(status) = last_section_status(&output).filter(|s| s.is_final()) else {
                continue;
            };
            let text = last_section_text(&output);
            let result = if status == RunStatus::Failed {
                ToolOutput::error(text)
            } else {
                ToolOutput::text(text)
            };
            let mut node = record.node;
            // The record's status can lag behind a crash between the output write and the status write: the output says.
            node.status = status;
            let mut remote = record.remote;
            stop_runs(&mut remote, now_ms());
            self.lock().insert(
                id.clone(),
                Entry {
                    node: node.clone(),
                    remote,
                    parent_session: record.parent_session,
                    delivered: false,
                    worktree_requested: record.worktree_requested,
                    heard: 0,
                    resume: false,
                },
            );
            self.jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id.clone(), vec![id]);
            found.push((node, result));
        }
        self.bump();
        found
    }

    /// Adopts the runs of `scope` whose owner process is gone (a crash, a kill, a power cut). A run with no final output
    /// (`done`, `failed` or `stopped`) becomes `interrupted`: its output file gets a section with the reason, which is also
    /// its last activity, and a reply revives it from its session. A run whose owner is alive belongs to another process and
    /// is left alone; a finished run is not listed. Runs without a record (made before records existed) are left alone, and
    /// so are the runs of other sessions (see [`Scope`]). A run already in the registry is not adopted again.
    pub fn adopt_orphans(&self, scope: Scope<'_>) {
        self.adopt(scope, false);
    }

    /// [`Registry::adopt_orphans`] for an engine a restart started over the previous one (see `RESTARTED_ENV`): the
    /// runs that process owned are adopted too. An `exec` keeps the pid, so their owner looks alive, and it is this
    /// process's own predecessor.
    pub fn adopt_after_restart(&self, scope: Scope<'_>) {
        self.adopt(scope, true);
    }

    fn adopt(&self, scope: Scope<'_>, restarted: bool) {
        let now = now_ms();
        for (dir, record) in load_records(&self.runs_dir) {
            let predecessor = restarted && record.owner.pid == std::process::id();
            if record.owner.alive() && !predecessor {
                continue;
            }
            if !scope.takes(&record, now) {
                scope.log_if_stale_legacy(&record);
                continue;
            }
            if dir.file_name().and_then(|n| n.to_str()) != Some(record.node.id.as_str())
                || self.lock().contains_key(&record.node.id)
            {
                continue;
            }
            let output_path = dir.join(OUTPUT_FILE);
            let output = std::fs::read_to_string(&output_path).unwrap_or_default();
            let last = last_section_status(&output);
            if matches!(last, Some(RunStatus::Done | RunStatus::Failed | RunStatus::Stopped)) {
                continue;
            }
            // Only a run of this very session is revived by itself, and only by the one process that claims it.
            let mut record = record;
            let resume = record.resume && record.parent_session.is_some();
            if resume {
                match claim_record(&dir, restarted) {
                    Some(claimed) => record = claimed,
                    None => continue,
                }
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
            let mut remote = record.remote;
            stop_runs(&mut remote, now);
            self.lock().insert(
                id,
                Entry {
                    node,
                    remote,
                    parent_session: record.parent_session,
                    delivered: record.delivered,
                    worktree_requested: record.worktree_requested,
                    heard: 0,
                    resume,
                },
            );
            if resume {
                self.resumable
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned());
            }
        }
        self.bump();
    }

    /// The engine is ending by a restart or a stop signal, not because the operator stopped it: from here on a working run
    /// that ends `interrupted` stays one the next process revives. Called before anything is cancelled for the exit.
    pub fn hold_for_resume(&self) {
        self.held.store(true, Ordering::SeqCst);
    }

    /// The adopted runs of the open session that were working when their process ended, oldest first; each is given once.
    pub fn take_resumable(&self) -> Vec<RunNode> {
        let open = self.open_session();
        let runs = self.lock();
        let mut taken = Vec::new();
        self.resumable
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|id| match runs.get(id) {
                Some(entry) if entry.parent_session == open => {
                    if entry.resume && entry.node.status == RunStatus::Interrupted {
                        taken.push(entry.node.clone());
                    }
                    false
                }
                _ => true,
            });
        taken.sort_by(|a, b| (a.started_ms, &a.id).cmp(&(b.started_ms, &b.id)));
        taken
    }

    /// Run `id` is not revived by itself any more: it could not be, and that was said.
    pub fn give_up_resume(&self, id: &str) {
        if let Err(e) = self.update(id, |e| e.resume = false).and_then(|()| self.persist(id)) {
            log_line(&format!("could not record run {id} as not to be resumed: {e}"));
        }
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
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.runs);
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Entry)) -> Result<()> {
        {
            let mut runs = self.lock();
            let entry = runs.get_mut(id).ok_or_else(|| Error::UnknownRun(id.into()))?;
            let before = entry.node.status;
            f(entry);
            let after = entry.node.status;
            if after != before {
                entry.resume = match after {
                    RunStatus::Queued | RunStatus::Running => true,
                    RunStatus::Interrupted => entry.resume && self.held.load(Ordering::SeqCst),
                    _ => false,
                };
            }
        }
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

/// Brings `runs` up to date with a child's snapshot `latest`: its runs replace the ones of the same id, and the ones it does
/// not list stay (the runs of a child process before it).
fn merge_runs(runs: &mut Vec<RunNode>, latest: &[RunNode]) {
    runs.retain(|run| latest.iter().all(|node| node.id != run.id));
    runs.extend_from_slice(latest);
}

/// Shows the runs of `nodes` that have not ended, and those under them, as stopped at `now`.
fn stop_runs(nodes: &mut [RunNode], now: u64) {
    for node in nodes {
        if !node.status.is_final() {
            node.status = RunStatus::Stopped;
            node.ended_ms = Some(now);
            node.question = None;
        }
        stop_runs(&mut node.children, now);
    }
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

/// Writes `record` to the run's record file in `dir`.
fn write_record(dir: &Path, record: &Record) -> Result<()> {
    // The race tests explore what is in memory; thousands of schedules would spend their time on this file.
    #[cfg(test)]
    if spidair_testkit::race::exploring() {
        return Ok(());
    }
    let text = serde_json::to_string(record).map_err(|e| Error::Io(std::io::Error::other(e)))?;
    write_atomic(&dir.join(RECORD_FILE), text.as_bytes())
}

/// Takes over the run in `dir` whose process is gone: under the write lock of its record (see [`try_lock_for_write`]), its
/// record is read again and, if nobody else took it meanwhile, written with this process as owner. `None` when another
/// process has it.
fn claim_record(dir: &Path, restarted: bool) -> Option<Record> {
    let Ok(Some(_claim)) = try_lock_for_write(&dir.join(RECORD_FILE)) else {
        return None;
    };
    let mut record = read_record(dir).ok().flatten()?;
    let predecessor = restarted && record.owner.pid == std::process::id();
    if !record.resume || (record.owner.alive() && !predecessor) {
        return None;
    }
    record.owner = Owner::current();
    write_record(dir, &record).ok()?;
    Some(record)
}

/// Writes `bytes` to `path` through a temp file renamed over it (see [`replace_file`]): a crash or a power cut leaves
/// the old file or the new one, never a part of either.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = spidair_types::temp_beside(path);
    let written = std::fs::write(&tmp, bytes).and_then(|()| replace_file(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(written?)
}

/// The records of the runs under `runs_dir`, each with its run directory. A record that exists but cannot be read is
/// flagged in the log and its run is left out (see [`read_record`]).
fn load_records(runs_dir: &Path) -> Vec<(PathBuf, Record)> {
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter_map(|dir| match read_record(&dir) {
            Ok(Some(record)) => Some((dir, record)),
            Ok(None) => None,
            Err(flag) => {
                log_line(&flag);
                None
            }
        })
        .collect()
}

/// The record of the run in `dir`: `Ok(None)` when there is none, `Err` with the flag to log when the file exists but does
/// not parse (a torn write from before records were written atomically, or a damaged disk). Such a run is not listed.
fn read_record(dir: &Path) -> std::result::Result<Option<Record>, String> {
    let path = dir.join(RECORD_FILE);
    let text = match open_shared(&path).and_then(std::io::read_to_string) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "run record {} cannot be read, its run is not listed: {e}",
                path.display()
            ));
        }
    };
    serde_json::from_str::<Record>(&text).map(Some).map_err(|e| {
        format!(
            "run record {} is unreadable, its run is not listed: {e}",
            path.display()
        )
    })
}

/// Appends a section `## <status> <timestamp>` with `text` to an output file. A line of `text` that reads as such a header
/// (a report that quotes another run's output) is written with a `\` before it, which [`last_section_text`] takes off.
fn append_section(path: &Path, status: RunStatus, text: &str) -> Result<()> {
    #[cfg(test)]
    if spidair_testkit::race::exploring() {
        return Ok(());
    }
    let text: Vec<String> = text
        .trim_end()
        .split('\n')
        .map(|line| {
            if is_escapable(line) {
                format!("\\{line}")
            } else {
                line.to_owned()
            }
        })
        .collect();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    write!(
        file,
        "## {} {}\n\n{}\n\n",
        status_name(status),
        now_iso(),
        text.join("\n")
    )?;
    Ok(())
}

/// The status named by the last section header of an output file. A line of the report that starts with `## ` is a
/// header only when it names a status and has a timestamp after it.
fn last_section_status(output: &str) -> Option<RunStatus> {
    output.lines().rev().find_map(section_status)
}

/// The status a section header line (`## <status> <timestamp>`) names, `None` for any other line: a report's own heading
/// may start with a status word (`## failed tests`).
fn section_status(line: &str) -> Option<RunStatus> {
    let mut words = line.strip_prefix("## ")?.split_whitespace();
    let status = status_from_name(words.next()?)?;
    parse_iso_timestamp(words.next()?)?;
    words.next().is_none().then_some(status)
}

/// Whether `line` is a section header with any number of `\` before it (see [`append_section`]).
fn is_escapable(line: &str) -> bool {
    section_status(line.trim_start_matches('\\')).is_some()
}

/// The text under the last section header of an output file, trimmed: the run's last report.
fn last_section_text(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let Some(header) = lines.iter().rposition(|line| section_status(line).is_some()) else {
        return String::new();
    };
    let text: Vec<&str> = lines[header + 1..]
        .iter()
        .map(|line| {
            line.strip_prefix('\\')
                .filter(|rest| is_escapable(rest))
                .unwrap_or(line)
        })
        .collect();
    text.join("\n").trim().to_owned()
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

    /// The scope of a top-level process that serves no session, in the directory the test runs record (`add` gives).
    fn top_scope() -> Scope<'static> {
        Scope {
            session: None,
            top_level: true,
            cwd: Path::new("/w"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn adopts_a_run_whose_owner_is_gone() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans(top_scope());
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

    /// A registry that serves session `s` over `dir`, and a working run of it whose record says `pid` owns it.
    #[cfg(unix)]
    fn working_run(dir: &Path, pid: u32) -> (Arc<Registry>, RunId) {
        let r = Registry::new(dir.to_owned());
        r.set_session(Some("s".into()));
        let id = add(&r, None, "worker").id;
        r.set_status(&id, RunStatus::Running).unwrap();
        owned_by(&r, &id, pid);
        (r, id)
    }

    /// What the next process of session `s` over `dir` would revive by itself.
    #[cfg(unix)]
    fn resumable(dir: &Path, restarted: bool) -> Vec<RunId> {
        let next = Registry::new(dir.to_owned());
        next.set_session(Some("s".into()));
        let scope = Scope {
            session: Some("s"),
            ..top_scope()
        };
        if restarted {
            next.adopt_after_restart(scope);
        } else {
            next.adopt_orphans(scope);
        }
        next.take_resumable().into_iter().map(|n| n.id).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_run_working_when_its_process_was_killed_is_resumable_once_by_one_process() {
        let dir = tempfile::tempdir().unwrap();
        let (_, id) = working_run(dir.path(), dead_pid());
        assert_eq!(resumable(dir.path(), false), vec![id]);
        // That process (this one) is alive and has claimed it: no other takes it.
        assert_eq!(resumable(dir.path(), false), Vec::<RunId>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_run_of_a_live_process_is_not_resumed_by_another() {
        let dir = tempfile::tempdir().unwrap();
        let (_owner, _) = working_run(dir.path(), std::process::id());
        assert_eq!(resumable(dir.path(), false), Vec::<RunId>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_run_suspended_by_an_exit_is_resumed_only_when_it_was_held_for_it() {
        for held in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (r, id) = working_run(dir.path(), std::process::id());
            if held {
                r.hold_for_resume();
            }
            r.set_status(&id, RunStatus::Interrupted).unwrap();
            let expected = if held { vec![id] } else { Vec::new() };
            assert_eq!(resumable(dir.path(), true), expected, "held: {held}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_stopped_interrupted_waiting_or_finished_run_is_not_resumed() {
        for status in [
            RunStatus::Stopped,
            RunStatus::Interrupted,
            RunStatus::Waiting,
            RunStatus::Done,
            RunStatus::Failed,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (r, id) = working_run(dir.path(), std::process::id());
            r.set_status(&id, status).unwrap();
            assert_eq!(resumable(dir.path(), true), Vec::<RunId>::new(), "{status:?}");
        }
    }

    /// A resumable run is taken by its own session only, and only while it is still interrupted.
    #[cfg(unix)]
    #[test]
    fn a_resumable_run_is_taken_only_by_its_session_and_only_while_interrupted() {
        let dir = tempfile::tempdir().unwrap();
        let (_, id) = working_run(dir.path(), dead_pid());
        let next = Registry::new(dir.path().to_owned());
        next.set_session(Some("s".into()));
        next.adopt_orphans(Scope {
            session: Some("s"),
            ..top_scope()
        });
        next.set_session(Some("other".into()));
        assert!(next.take_resumable().is_empty(), "another session's run");
        next.set_session(Some("s".into()));
        next.set_status(&id, RunStatus::Running).unwrap();
        assert!(next.take_resumable().is_empty(), "a run that works again");
    }

    /// A run given up is recorded as not to be resumed, so the next process does not take it.
    #[cfg(unix)]
    #[test]
    fn a_run_given_up_is_recorded_as_not_to_be_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let (_, id) = working_run(dir.path(), dead_pid());
        let next = Registry::new(dir.path().to_owned());
        next.set_session(Some("s".into()));
        next.adopt_orphans(Scope {
            session: Some("s"),
            ..top_scope()
        });
        next.give_up_resume(&id);
        let record = std::fs::read_to_string(dir.path().join(&id).join(RECORD_FILE)).unwrap();
        assert!(!record.contains("\"resume\""), "{record}");
    }

    /// A process takes a run's record only when it is resumable and its owner is gone, or was this process's own
    /// predecessor (see [`Registry::adopt_after_restart`]).
    #[cfg(unix)]
    #[test]
    fn a_record_is_claimed_only_when_resumable_and_its_owner_is_gone_or_a_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let (_live, live) = working_run(dir.path(), std::process::id());
        assert!(claim_record(&dir.path().join(&live), false).is_none(), "a live owner");
        let (stopped_by, stopped) = working_run(dir.path(), dead_pid());
        stopped_by.set_status(&stopped, RunStatus::Stopped).unwrap();
        assert!(
            claim_record(&dir.path().join(&stopped), false).is_none(),
            "not resumable"
        );
        let (_gone, gone) = working_run(dir.path(), dead_pid());
        let claimed = claim_record(&dir.path().join(&gone), false).unwrap();
        assert_eq!(claimed.owner.pid, std::process::id());
    }

    #[test]
    fn keeps_a_run_whose_owner_is_alive() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none(), "this process owns the run");
        // The same for another process that is still running. `cat` runs until its stdin closes.
        #[cfg(unix)]
        {
            let mut other = std::process::Command::new("cat")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            owned_by(&r, &node.id, other.id());
            fresh.adopt_orphans(top_scope());
            let adopted = fresh.get(&node.id);
            drop(other.stdin.take());
            other.wait().unwrap();
            assert!(adopted.is_none(), "another live process owns the run");
            assert!(!node.output.exists(), "nothing is written to its output");
        }
    }

    #[test]
    fn a_restarted_engine_adopts_the_runs_its_predecessor_owned() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_after_restart(top_scope());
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
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn adopting_twice_writes_one_interrupted_section() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        Registry::new(dir.path().join("runs")).adopt_orphans(top_scope());
        let again = Registry::new(dir.path().join("runs"));
        again.adopt_orphans(top_scope());
        assert_eq!(again.get(&node.id).unwrap().status, RunStatus::Interrupted);
        let output = std::fs::read_to_string(&node.output).unwrap();
        assert_eq!(output.matches("## interrupted ").count(), 1, "{output}");
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_run_is_delivered_once_to_its_session_at_the_next_start() {
        let (dir, r) = reg();
        r.set_session(Some("sess-a".into()));
        let node = add(&r, None, "worker");
        r.expect_delivery(std::slice::from_ref(&node.id), "job-1");
        r.write_output(&node.id, RunStatus::Done, "the report").unwrap();
        r.set_status(&node.id, RunStatus::Done).unwrap();
        // The engine ends before the result reaches the conversation.
        owned_by(&r, &node.id, dead_pid());
        let runs = dir.path().join("runs");
        let fresh = Registry::new(runs.clone());
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none(), "a finished run is not adopted");
        assert_eq!(Registry::new(runs.clone()).undelivered("sess-b").len(), 0);
        let found = fresh.undelivered("sess-a");
        assert_eq!(found.len(), 1);
        let (run, result) = &found[0];
        assert_eq!(run.id, node.id);
        assert_eq!(spidair_types::blocks_text(&result.content), "the report");
        assert!(!result.is_error);
        assert_eq!(fresh.undelivered("sess-a").len(), 0, "loaded once");
        // Until the job's result reaches the conversation, the next start delivers it again.
        assert_eq!(Registry::new(runs.clone()).undelivered("sess-a").len(), 1);
        fresh.mark_delivered(&node.id);
        assert!(
            Registry::new(runs).undelivered("sess-a").is_empty(),
            "delivered: not again"
        );
    }

    /// A run of a job was revived by an answer: the job's result marked it delivered while its new report was still to come, and
    /// an engine that ended in between lost that report.
    #[test]
    fn a_revived_run_is_delivered_by_its_own_result_and_not_by_the_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().join("runs"));
        let (revived, other) = (add(&r, None, "worker").id, add(&r, None, "worker").id);
        let delivered = |id: &str| {
            let record = std::fs::read_to_string(r.runs_dir.join(id).join("run.json")).unwrap();
            serde_json::from_str::<serde_json::Value>(&record).unwrap()["delivered"] == true
        };
        r.expect_delivery(&[revived.clone(), other.clone()], "job-1");
        r.expect_delivery(std::slice::from_ref(&revived), &revived);
        r.mark_delivered("job-1");
        assert!(delivered(&other) && !delivered(&revived));
        r.mark_delivered(&revived);
        assert!(delivered(&revived));
    }

    #[cfg(unix)]
    #[test]
    fn a_run_with_no_session_or_an_old_record_is_delivered_to_no_session() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        r.write_output(&node.id, RunStatus::Done, "report").unwrap();
        owned_by(&r, &node.id, dead_pid());
        let runs = dir.path().join("runs");
        assert_eq!(Registry::new(runs.clone()).undelivered("sess-a").len(), 0);
        // A record that predates `parent_session` and `delivered`, of a run that had a session.
        r.set_session(Some("sess-a".into()));
        let older = add(&r, None, "worker");
        r.write_output(&older.id, RunStatus::Done, "old report").unwrap();
        owned_by(&r, &older.id, dead_pid());
        let path = runs.join(&older.id).join(RECORD_FILE);
        let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        record
            .as_object_mut()
            .unwrap()
            .retain(|k, _| k == "owner" || k == "node");
        std::fs::write(&path, record.to_string()).unwrap();
        assert_eq!(Registry::new(runs).undelivered("sess-a").len(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_run_of_another_live_process_is_left_to_it() {
        let (dir, r) = reg();
        r.set_session(Some("sess-a".into()));
        let node = add(&r, None, "worker");
        r.write_output(&node.id, RunStatus::Done, "report").unwrap();
        // pid 1 is alive and is not this process.
        owned_by(&r, &node.id, 1);
        assert_eq!(Registry::new(dir.path().join("runs")).undelivered("sess-a").len(), 0);
    }

    fn reg() -> (tempfile::TempDir, Arc<Registry>) {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().join("runs"));
        (dir, r)
    }

    fn add(r: &Registry, parent: Option<&str>, agent: &str) -> RunNode {
        let n = r
            .add(parent.map(Into::into), agent, "task", 0, "/w".into(), None, None, false)
            .unwrap();
        // distinct start times keep the ordering deterministic
        std::thread::sleep(std::time::Duration::from_millis(2));
        n
    }

    #[cfg(unix)]
    #[test]
    fn two_sessions_sharing_a_dir_adopt_only_their_own_runs() {
        let (dir, r) = reg();
        r.set_session(Some("sess-a".into()));
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let runs = dir.path().join("runs");
        let top_of_b = Registry::new(runs.clone());
        top_of_b.adopt_orphans(Scope {
            session: Some("sess-b"),
            top_level: true,
            cwd: Path::new("/w"),
        });
        assert!(top_of_b.get(&node.id).is_none(), "another session's run is not listed");
        let own = Registry::new(runs);
        own.adopt_orphans(Scope {
            session: Some("sess-a"),
            top_level: false,
            cwd: Path::new("/w"),
        });
        assert_eq!(own.get(&node.id).unwrap().status, RunStatus::Interrupted);
    }

    #[cfg(unix)]
    #[test]
    fn a_child_adopts_no_run_of_no_session() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let runs = dir.path().join("runs");
        let child = Registry::new(runs.clone());
        child.adopt_orphans(Scope {
            session: Some("sess-b"),
            top_level: false,
            cwd: Path::new("/w"),
        });
        assert!(child.get(&node.id).is_none(), "a child takes no run of another session");
        let child_of_none = Registry::new(runs.clone());
        child_of_none.adopt_orphans(Scope {
            session: None,
            top_level: false,
            cwd: Path::new("/w"),
        });
        assert!(
            child_of_none.get(&node.id).is_none(),
            "a child takes no run of no session"
        );
        let top = Registry::new(runs);
        top.adopt_orphans(top_scope());
        assert_eq!(
            top.get(&node.id).unwrap().status,
            RunStatus::Interrupted,
            "the top level takes it"
        );
    }

    /// Rewrites run `id`'s record of a dead owner: its directory, its start time and, when `legacy`, no `parent_session`
    /// (a record from before sessions).
    #[cfg(unix)]
    fn rewrite_record(r: &Registry, id: &str, cwd: &str, started_ms: u64, legacy: bool) {
        let path = r.runs_dir.join(id).join(RECORD_FILE);
        let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        if legacy {
            record.as_object_mut().unwrap().remove("parent_session");
        }
        record["owner"] = serde_json::json!({"pid": dead_pid(), "start": null});
        record["node"]["cwd"] = cwd.into();
        record["node"]["startedMs"] = started_ms.into();
        std::fs::write(&path, record.to_string()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn two_sessions_in_different_cwds_adopt_only_their_own_legacy_runs() {
        let (dir, r) = reg();
        let in_a = add(&r, None, "worker").id;
        let in_b = add(&r, None, "worker").id;
        rewrite_record(&r, &in_a, "/proj-a", now_ms(), true);
        rewrite_record(&r, &in_b, "/proj-b", now_ms(), true);
        let runs = dir.path().join("runs");
        let session_a = Registry::new(runs.clone());
        session_a.adopt_orphans(Scope {
            session: Some("sess-a"),
            top_level: true,
            cwd: Path::new("/proj-a"),
        });
        assert!(
            session_a.get(&in_a).is_some(),
            "its own directory's legacy run is listed"
        );
        assert!(session_a.get(&in_b).is_none(), "another directory's legacy run is not");
        let session_b = Registry::new(runs);
        session_b.adopt_orphans(Scope {
            session: Some("sess-b"),
            top_level: true,
            cwd: Path::new("/proj-b"),
        });
        assert!(session_b.get(&in_b).is_some());
        assert!(session_b.get(&in_a).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_legacy_queued_run_older_than_a_day_is_not_listed() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let two_days_ago = now_ms() - 2 * 24 * 60 * 60 * 1000;
        rewrite_record(&r, &node.id, "/w", two_days_ago, true);
        let record_path = dir.path().join("runs").join(&node.id).join(RECORD_FILE);
        let before = std::fs::read_to_string(&record_path).unwrap();
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none(), "an old legacy run is not listed");
        assert_eq!(
            std::fs::read_to_string(&record_path).unwrap(),
            before,
            "its record is left as it was"
        );
        assert!(!node.output.exists(), "no interrupted section is written for it");
    }

    #[cfg(unix)]
    #[test]
    fn a_run_with_a_parent_session_keeps_its_scope_whatever_its_age_or_directory() {
        let (dir, r) = reg();
        r.set_session(Some("sess-a".into()));
        let node = add(&r, None, "worker");
        rewrite_record(&r, &node.id, "/elsewhere", now_ms() - 2 * 24 * 60 * 60 * 1000, false);
        let runs = dir.path().join("runs");
        let child = Registry::new(runs);
        child.adopt_orphans(Scope {
            session: Some("sess-a"),
            top_level: false,
            cwd: Path::new("/w"),
        });
        assert_eq!(child.get(&node.id).unwrap().status, RunStatus::Interrupted);
    }

    /// Everything logged in this test process: the hook can be set only once, so the tests share it.
    fn logged_lines() -> &'static Mutex<Vec<String>> {
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        static SET: std::sync::Once = std::sync::Once::new();
        SET.call_once(|| spidair_types::set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned())));
        &LINES
    }

    #[test]
    fn a_truncated_run_record_is_flagged_and_its_run_is_not_listed_silently() {
        let log = logged_lines();
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let run_dir = dir.path().join("runs").join(&node.id);
        let text = std::fs::read_to_string(run_dir.join(RECORD_FILE)).unwrap();
        std::fs::write(run_dir.join(RECORD_FILE), &text[..text.len() / 2]).unwrap();
        let flag = read_record(&run_dir).unwrap_err();
        assert!(flag.contains("is unreadable") && flag.contains(&node.id), "{flag}");
        let fresh = Registry::new(dir.path().join("runs"));
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none());
        let logged = log.lock().unwrap();
        assert!(
            logged
                .iter()
                .any(|l| l.contains(&node.id) && l.contains("is unreadable")),
            "{logged:?}"
        );
    }

    #[test]
    fn records_and_tasks_are_replaced_through_a_temp_file() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let run_dir = dir.path().join("runs").join(&node.id);
        // A second name for the old record's file: a write into that file would show here, a rename over it does not.
        let old = dir.path().join("old-record");
        std::fs::hard_link(run_dir.join(RECORD_FILE), &old).unwrap();
        let before = std::fs::read_to_string(&old).unwrap();
        r.set_status(&node.id, RunStatus::Running).unwrap();
        assert_eq!(
            std::fs::read_to_string(&old).unwrap(),
            before,
            "replaced, not rewritten"
        );
        assert_ne!(std::fs::read_to_string(run_dir.join(RECORD_FILE)).unwrap(), before);
        let mut names: Vec<String> = std::fs::read_dir(&run_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [RECORD_FILE, TASK_FILE], "no temp file is left behind");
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
        after.adopt_after_restart(top_scope());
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
            .add(None, "lead", &task, 2, "/w".into(), Some("a/m1".into()), None, false)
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
        let short = r.add(None, "a", "", 0, "/w".into(), None, None, false).unwrap();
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
        // a new report brings its runs up to date; one it does not list was a child's before it, and stays
        r.apply(&lead, &ChildEvent::Subtree(vec![remote("run-r3", vec![])]))
            .unwrap();
        let snap = r.snapshot();
        let ids: Vec<&str> = snap[0].children.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["run-r1", "run-r3"]);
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

    #[test]
    fn concurrent_record_writes_to_one_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.json");
        let write = |t: usize, i: usize| {
            write_atomic(&path, format!("{t}-{i}").as_bytes()).expect("a concurrent write");
        };
        std::thread::scope(|s| {
            let write = &write;
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
        // The file holds what one thread wrote last, whole, and the temp files are gone.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!((0..8).any(|t| text == format!("{t}-49")), "{text}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A child's run as its snapshots carry it.
    fn remote_run(id: &str, status: RunStatus, tokens: u64) -> RunNode {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().to_path_buf());
        let node = r.add(None, "w", "t", 2, "/w".into(), None, None, false).unwrap();
        RunNode {
            id: id.into(),
            status,
            tokens,
            ..node
        }
    }

    #[test]
    fn a_report_heading_that_starts_with_a_status_word_is_not_a_section() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().to_path_buf());
        r.set_session(Some("s".into()));
        let id = r.add(None, "w", "t", 1, "/w".into(), None, None, false).unwrap().id;
        r.expect_delivery(std::slice::from_ref(&id), "job-1");
        let report = "Two of nine fail.\n\n## failed tests\n\n- a\n- b\n\n## done 2026-12-23T10:00:00.000Z\n\nquoted";
        r.write_output(&id, RunStatus::Done, report).unwrap();
        r.set_status(&id, RunStatus::Done).unwrap();
        // The engine ended before the result reached the conversation: the next one delivers it from the file.
        let found = Registry::new(dir.path().to_path_buf()).undelivered("s");
        assert_eq!(found.len(), 1);
        assert!(!found[0].1.is_error, "the run is done, not failed");
        assert_eq!(spidair_types::blocks_text(&found[0].1.content), report);
    }

    #[test]
    fn a_revived_runs_subtree_spend_is_added_to_what_it_spent_before() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().to_path_buf());
        let id = r.add(None, "lead", "t", 1, "/w".into(), None, None, false).unwrap().id;
        r.apply(
            &id,
            &ChildEvent::Subtree(vec![remote_run("run-1", RunStatus::Done, 100)]),
        )
        .unwrap();
        r.set_status(&id, RunStatus::Done).unwrap();
        // The revived child is a new process: its snapshots list the runs it starts, not the ones before.
        r.set_status(&id, RunStatus::Running).unwrap();
        r.apply(
            &id,
            &ChildEvent::Subtree(vec![remote_run("run-2", RunStatus::Running, 10)]),
        )
        .unwrap();
        let node = r.get(&id).unwrap();
        assert_eq!(node.spent_tokens(), 110);
        let ids: Vec<&str> = node.children.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["run-1", "run-2"]);
    }

    #[test]
    fn the_runs_of_a_stopped_child_do_not_stay_running() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().to_path_buf());
        let id = r.add(None, "lead", "t", 1, "/w".into(), None, None, false).unwrap().id;
        let mut lead = remote_run("run-1", RunStatus::Running, 1);
        lead.children = vec![
            remote_run("run-2", RunStatus::Waiting, 1),
            remote_run("run-3", RunStatus::Done, 1),
        ];
        r.apply(&id, &ChildEvent::Subtree(vec![lead])).unwrap();
        r.child_stopped(&id);
        let lead = &r.get(&id).unwrap().children[0];
        assert_eq!(lead.status, RunStatus::Stopped);
        assert!(lead.ended_ms.is_some(), "its age stops too");
        assert_eq!(lead.children[0].status, RunStatus::Stopped);
        assert_eq!(lead.children[1].status, RunStatus::Done, "an ended run keeps its end");
    }

    #[cfg(unix)]
    #[test]
    fn a_restart_keeps_the_runs_of_an_interrupted_run_and_their_spend() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path().to_path_buf());
        r.set_session(Some("s".into()));
        let id = r.add(None, "lead", "t", 1, "/w".into(), None, None, false).unwrap().id;
        r.apply(
            &id,
            &ChildEvent::Subtree(vec![remote_run("run-1", RunStatus::Running, 100)]),
        )
        .unwrap();
        owned_by(&r, &id, dead_pid());
        let later = Registry::new(dir.path().to_path_buf());
        later.adopt_orphans(Scope {
            session: Some("s"),
            top_level: true,
            cwd: Path::new("/w"),
        });
        assert_eq!(later.get(&id).unwrap().children[0].status, RunStatus::Stopped);
        // The revived child adopts the run it had started and starts another: the first is counted once.
        let snapshot = vec![
            remote_run("run-1", RunStatus::Interrupted, 100),
            remote_run("run-2", RunStatus::Running, 10),
        ];
        later.apply(&id, &ChildEvent::Subtree(snapshot)).unwrap();
        assert_eq!(later.get(&id).unwrap().spent_tokens(), 110);
    }

    const HOUR_MS: u64 = 3_600_000;

    /// Runs this process owned, as a process that starts later over the same files finds them.
    fn later(dir: &tempfile::TempDir) -> Arc<Registry> {
        Registry::new(dir.path().join("runs"))
    }

    #[test]
    fn cache_reads_add_up_over_the_messages() {
        let (_dir, r) = reg();
        let id = add(&r, None, "worker").id;
        for cache_read in [5, 7] {
            let usage = ChildEvent::Usage {
                tokens: 0,
                cache_read,
                cost_usd: 0.0,
            };
            r.apply(&id, &usage).unwrap();
        }
        assert_eq!(r.get(&id).unwrap().cache_read, 12);
    }

    /// A pid is used again after its process ended: a run whose recorded owner started at another time has no owner.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_reused_the_owners_pid_is_not_taken_for_the_owner() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let path = dir.path().join("runs").join(&node.id).join(RECORD_FILE);
        let mut record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let start = record["owner"]["start"]
            .as_u64()
            .expect("the owner's start time is recorded");
        let fresh = later(&dir);
        fresh.adopt_orphans(top_scope());
        assert!(fresh.get(&node.id).is_none(), "the owner is alive");
        record["owner"]["start"] = (start - 1).into();
        std::fs::write(&path, record.to_string()).unwrap();
        fresh.adopt_orphans(top_scope());
        assert_eq!(fresh.get(&node.id).unwrap().status, RunStatus::Interrupted);
    }

    #[test]
    fn a_run_of_no_session_is_adopted_for_24_hours_after_its_start() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        let record = read_record(&dir.path().join("runs").join(&node.id)).unwrap().unwrap();
        let start = record.node.started_ms;
        assert!(top_scope().takes(&record, start + 23 * HOUR_MS));
        assert!(top_scope().takes(&record, start + 86_399_999));
        assert!(!top_scope().takes(&record, start + 86_400_000), "24 h old");
    }

    /// The log says why an old run of this folder is not listed. The runs of other sessions and folders, and all of them in
    /// a child process, are not this process's to report.
    #[cfg(unix)]
    #[test]
    fn only_an_old_run_of_this_folder_is_logged_as_not_listed() {
        let log = logged_lines();
        let logged = |id: &str| -> Vec<String> {
            let lines = log.lock().unwrap();
            lines.iter().filter(|l| l.contains(id)).cloned().collect()
        };
        let (dir, r) = reg();
        let two_days_ago = now_ms() - 48 * HOUR_MS;
        let here = add(&r, None, "worker").id;
        rewrite_record(&r, &here, "/w", two_days_ago, true);
        let elsewhere = add(&r, None, "worker").id;
        rewrite_record(&r, &elsewhere, "/other", two_days_ago, true);
        r.set_session(Some("sess-a".into()));
        let of_a_session = add(&r, None, "worker").id;
        rewrite_record(&r, &of_a_session, "/w", two_days_ago, false);

        let child = Scope {
            top_level: false,
            ..top_scope()
        };
        later(&dir).adopt_orphans(child);
        assert_eq!(logged(&here), Vec::<String>::new(), "a child process reports nothing");
        later(&dir).adopt_orphans(top_scope());
        assert_eq!(
            logged(&here),
            [format!(
                "legacy run {here} (queued) is older than 24 h: not listed, its record is left on disk"
            )]
        );
        assert_eq!(logged(&elsewhere), Vec::<String>::new());
        assert_eq!(logged(&of_a_session), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_claimed_run_is_not_adopted_by_a_later_process() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let fresh = later(&dir);
        fresh.adopt_orphans(top_scope());
        fresh.claim(&node.id).unwrap();
        let next = later(&dir);
        next.adopt_orphans(top_scope());
        assert!(next.get(&node.id).is_none(), "this process owns it now");
        assert!(matches!(fresh.claim("run-x"), Err(Error::UnknownRun(id)) if id == "run-x"));
    }

    /// A process adopts at its start and again when its session is known: a run it lists already is left as it is.
    #[cfg(unix)]
    #[test]
    fn a_run_adopted_already_is_not_adopted_again() {
        let (dir, r) = reg();
        let node = add(&r, None, "worker");
        owned_by(&r, &node.id, dead_pid());
        let fresh = later(&dir);
        fresh.adopt_orphans(top_scope());
        fresh.apply(&node.id, &ChildEvent::Activity("reading".into())).unwrap();
        fresh.adopt_orphans(top_scope());
        assert_eq!(fresh.get(&node.id).unwrap().activity, "reading");
    }

    /// Makes `r`'s run a finished one of session `sess-a` whose result was not delivered.
    fn finished_undelivered(r: &Registry, status: RunStatus, report: &str) -> RunNode {
        r.set_session(Some("sess-a".into()));
        let node = add(r, None, "worker");
        r.expect_delivery(std::slice::from_ref(&node.id), "job-1");
        r.write_output(&node.id, status, report).unwrap();
        r.set_status(&node.id, status).unwrap();
        node
    }

    #[test]
    fn an_undelivered_failure_or_stop_is_delivered_with_its_text() {
        for (status, is_error) in [(RunStatus::Failed, true), (RunStatus::Stopped, false)] {
            let (dir, r) = reg();
            let node = finished_undelivered(&r, status, "how it ended");
            // The engine restarted over itself: the run is recorded under the pid of this process.
            let found = later(&dir).undelivered("sess-a");
            assert_eq!(found.len(), 1, "{status:?}");
            assert_eq!(found[0].0.id, node.id);
            assert_eq!(spidair_types::blocks_text(&found[0].1.content), "how it ended");
            assert_eq!(found[0].1.is_error, is_error, "{status:?}");
        }
    }

    /// The record said running (the engine died between the output write and the status write): the delivered node
    /// carries the status its output ends in.
    #[test]
    fn an_undelivered_run_is_listed_with_the_status_of_its_output() {
        let (dir, r) = reg();
        let node = finished_undelivered(&r, RunStatus::Done, "the report");
        r.set_status(&node.id, RunStatus::Running).unwrap();
        let found = later(&dir).undelivered("sess-a");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.status, RunStatus::Done);
    }

    #[cfg(unix)]
    #[test]
    fn an_undelivered_result_is_left_to_its_live_owner_and_a_copied_folder_delivers_nothing() {
        let (dir, r) = reg();
        let node = finished_undelivered(&r, RunStatus::Done, "report");
        let mut owner = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        owned_by(&r, &node.id, owner.id());
        assert_eq!(later(&dir).undelivered("sess-a").len(), 0, "its owner is alive");
        // `wait` closes the owner's stdin, which ends it.
        owner.wait().unwrap();
        assert_eq!(later(&dir).undelivered("sess-a").len(), 1, "its owner is gone");
        let runs = dir.path().join("runs");
        std::fs::rename(runs.join(&node.id), runs.join("a-copy")).unwrap();
        assert_eq!(later(&dir).undelivered("sess-a").len(), 0, "not the folder of the run");
    }

    /// A finished run that a reply revived has not ended when its process dies while it works (the revival's own section is
    /// the last one then) or waits for an answer: it is listed again.
    #[cfg(unix)]
    #[test]
    fn the_last_section_of_the_output_says_whether_a_run_ended() {
        let (dir, r) = reg();
        for (last, ended) in [
            (RunStatus::Running, false),
            (RunStatus::Waiting, false),
            (RunStatus::Failed, true),
            (RunStatus::Stopped, true),
        ] {
            let node = add(&r, None, "worker");
            let first = if ended { RunStatus::Waiting } else { RunStatus::Done };
            r.write_output(&node.id, first, "before").unwrap();
            r.write_output(&node.id, last, "after").unwrap();
            owned_by(&r, &node.id, dead_pid());
            let fresh = later(&dir);
            fresh.adopt_orphans(top_scope());
            assert_eq!(fresh.get(&node.id).is_none(), ended, "{last:?}");
        }
    }

    /// Runs made before records existed have none, which is not worth a line in the log; a record that cannot be read is.
    #[test]
    fn a_missing_record_is_not_flagged_and_an_unreadable_one_is() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(read_record(dir.path()), Ok(None)));
        std::fs::create_dir(dir.path().join(RECORD_FILE)).unwrap();
        let flag = read_record(dir.path()).unwrap_err();
        assert!(flag.contains("cannot be read, its run is not listed"), "{flag}");
    }
}
