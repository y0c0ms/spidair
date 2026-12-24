//! The `subagents` config namespace and the spawn budget.
//!
//! [`Settings::from_json`] reads the namespace like the Node harness does (`lib/subagents/config.mjs`): each key is
//! checked on its own and a missing or bad value falls back to its default. [`Budget`] enforces the depth limit, the
//! session spawn cap and the number of runs active at the same time.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use serde_json::Value;
use spidair_budget::Limits;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

use crate::model::{Error, Result};

/// Environment variable with the spawn depth of the current process (unset in the top-level session).
pub const DEPTH_ENV: &str = "SPIDAIR_SUBAGENT_DEPTH";
/// Environment variable with the run id of the current child process.
pub const RUN_ENV: &str = "SPIDAIR_SUBAGENT_RUN";
/// Environment variable with the MCP broker socket of the current child process. Set for every child by its parent
/// (empty when the parent gave it none), so a child never inherits its parent's socket.
pub const MCP_BROKER_ENV: &str = "SPIDAIR_MCP_BROKER";

/// Environment variable with the budget of the current child run: JSON `{"maxTurns", "maxTokens", "maxCost"}`, the
/// limits the child's own budget must enforce (already narrowed by its parent). Unset: no limits.
pub const BUDGET_ENV: &str = "SPIDAIR_SUBAGENT_BUDGET";
/// Whether this process is an engine a restart started over the previous one. Set once at start by the engine (which
/// takes `SPIDAIR_RESTARTED` out of its environment, so no child inherits it; see [`mark_restarted`]): the runs that the
/// previous engine owned are its own to adopt (see `Registry::adopt_after_restart`).
static RESTARTED: AtomicBool = AtomicBool::new(false);

/// Records that this process is a restart's engine (see [`restarted`]). Called once, at the start of the process.
pub fn mark_restarted() {
    RESTARTED.store(true, Ordering::SeqCst);
}

/// Whether this process is a restart's engine (see [`mark_restarted`]).
#[must_use]
pub fn restarted() -> bool {
    RESTARTED.load(Ordering::SeqCst)
}

/// Environment variable with the depth limit of the tree the current child belongs to: the limit its parent had when it
/// spawned the child (the session's swarm mode at that spawn). Unset in the top-level session.
pub const LIMIT_ENV: &str = "SPIDAIR_SUBAGENT_LIMIT";

/// Swarm mode of the config file (`subagents.mode`). `Lead` fixes the depth limit at 3; `Flat` leaves it to the
/// session's swarm mode (see [`Settings::depth_limit_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The session's swarm mode decides: Simple (manager and workers, depth limit 2) or Leads (depth limit 3).
    #[default]
    Flat,
    /// Manager, leads and workers (depth limit 3).
    Lead,
}

/// The `subagents` config namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Swarm mode.
    pub mode: Mode,
    /// Explicit depth limit; 0 = by mode (see [`Settings::depth_limit`]).
    pub max_depth: u32,
    /// Spawns allowed in one session; 0 = no cap.
    pub max_spawns_per_session: u32,
    /// Runs active at the same time; 0 = no cap.
    pub max_active_runs: usize,
    /// Time limit of a child run in minutes; 0 = no limit.
    pub timeout_minutes: u64,
    /// Command that starts a child; empty = the current executable.
    pub child_command: Vec<String>,
    /// Days a finished worktree is kept before it is pruned when it has no commit outside its base; 0 = never by age.
    pub worktree_retain_days: u32,
    /// The model a child runs on when neither the call nor its agent names one (`provider/id`), as the `/model` panel's
    /// subagent list sets it. `None`: the child picks its own default. Applied at the next session (the tools of a
    /// running session were built at start).
    pub default_model: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Flat,
            max_depth: 0,
            max_spawns_per_session: 0,
            max_active_runs: 4,
            timeout_minutes: 0,
            child_command: Vec::new(),
            worktree_retain_days: 7,
            default_model: None,
        }
    }
}

/// The integer at `key` when it lies in `0..=max`.
fn int_in<T: TryFrom<u64>>(v: &Value, key: &str, max: u64) -> Option<T> {
    v.get(key)?.as_u64().filter(|n| *n <= max)?.try_into().ok()
}

impl Settings {
    /// Settings from the raw namespace value. Bad or missing keys fall back to their defaults.
    pub fn from_json(v: &Value) -> Settings {
        let d = Settings::default();
        let mode = match v.get("mode").and_then(Value::as_str) {
            Some("flat") => Mode::Flat,
            Some("lead") => Mode::Lead,
            _ => d.mode,
        };
        let child_command = v
            .get("childCommand")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .map(|s| s.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .unwrap_or(d.child_command);
        Settings {
            mode,
            max_depth: int_in(v, "maxDepth", 3).unwrap_or(d.max_depth),
            max_spawns_per_session: int_in(v, "maxSpawnsPerSession", 100_000).unwrap_or(d.max_spawns_per_session),
            max_active_runs: int_in(v, "maxActiveRuns", 1000).unwrap_or(d.max_active_runs),
            timeout_minutes: int_in(v, "timeoutMinutes", 35_791).unwrap_or(d.timeout_minutes),
            child_command,
            worktree_retain_days: int_in(v, "worktreeRetainDays", 36_500).unwrap_or(d.worktree_retain_days),
            default_model: v
                .get("defaultModel")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        }
    }

    /// The spawn depth limit when the session is in Leads mode (`leads`) or not: `max_depth` when set; else 3 in lead
    /// mode and in Leads mode; else 2 in Simple mode (a manager at depth 1 starts workers at depth 2).
    pub fn depth_limit_for(&self, leads: bool) -> u32 {
        match (self.max_depth, self.mode, leads) {
            (n, _, _) if n > 0 => n,
            (_, Mode::Lead, _) | (_, Mode::Flat, true) => 3,
            (_, Mode::Flat, false) => 2,
        }
    }

    /// The depth limit of a session in Simple mode: [`Settings::depth_limit_for`] with `leads` off.
    pub fn depth_limit(&self) -> u32 {
        self.depth_limit_for(false)
    }

    /// The time limit of a child run, `None` for no limit.
    pub fn timeout(&self) -> Option<Duration> {
        (self.timeout_minutes > 0).then(|| Duration::from_secs(self.timeout_minutes * 60))
    }
}

/// The settings in the `subagents` namespace of the config file at `path`. A missing, unreadable or invalid file, a
/// non-object file or one without the namespace: the defaults.
pub fn from_file(path: &Path) -> Settings {
    let namespace = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
        .and_then(|config| config.get("subagents").cloned());
    namespace.map_or_else(Settings::default, |ns| Settings::from_json(&ns))
}

impl Settings {
    /// Which subagent tools a process at spawn depth `depth` offers, as `(subagent, contact_supervisor)`: `subagent`
    /// below the depth limit (a process at the limit cannot spawn), `contact_supervisor` in any child.
    pub fn offered(&self, depth: u32) -> (bool, bool) {
        (depth < self.depth_limit(), depth > 0)
    }

    /// The settings of a child process: when its parent set [`LIMIT_ENV`] (`limit` is that variable's value), that limit
    /// (the parent's swarm mode at the spawn) replaces the limit this process's own config would give.
    #[must_use]
    pub fn with_inherited_limit(mut self, limit: Option<&str>) -> Self {
        if let Some(limit) = parse_limit(limit) {
            self.max_depth = limit;
        }
        self
    }
}

/// The spawn depth from the value of [`DEPTH_ENV`]; 0 when unset or bad.
pub fn depth_of(value: Option<&str>) -> u32 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// A depth limit from its text: a positive integer; `None` when unset, empty, zero or not a number.
fn parse_limit(v: Option<&str>) -> Option<u32> {
    v?.trim().parse::<u32>().ok().filter(|n| *n > 0)
}

/// The limits of this child run from the value of [`BUDGET_ENV`]: no limits when unset.
///
/// # Errors
/// The JSON is not a valid [`Limits`] (unknown key, zero or bad cost): a child must not run with a limit it cannot read.
pub fn budget_of(value: Option<&str>) -> std::result::Result<Limits, serde_json::Error> {
    value.map_or(Ok(Limits::NONE), serde_json::from_str)
}

/// A launch's place in the queue for an active-run slot (see [`Budget::request_slot`]). Dropping it leaves the queue.
pub struct SlotRequest(SlotState);

enum SlotState {
    Held(OwnedSemaphorePermit),
    Queued(Pin<Box<dyn Future<Output = std::result::Result<OwnedSemaphorePermit, AcquireError>> + Send>>),
}

impl SlotRequest {
    /// Waits until the requested slot is granted; the run holds the permit until it ends.
    pub async fn wait(self) -> OwnedSemaphorePermit {
        match self.0 {
            SlotState::Held(permit) => permit,
            SlotState::Queued(acquire) => admitted(acquire.await),
        }
    }
}

/// The permit of a semaphore that is never closed.
fn admitted(permit: std::result::Result<OwnedSemaphorePermit, AcquireError>) -> OwnedSemaphorePermit {
    let Ok(permit) = permit else {
        unreachable!("the budget semaphore is never closed")
    };
    permit
}

/// The spawn budget of one session: depth limit, session spawn cap and active-run slots.
#[derive(Debug)]
pub struct Budget {
    depth: u32,
    settings: Settings,
    /// The session's Leads flag. Read at every spawn: a switch of the swarm mode sets the limit of the children started
    /// after it (see [`Budget::limit`]).
    leads: Arc<AtomicBool>,
    cap: u32,
    spawned: AtomicU32,
    slots: Arc<Semaphore>,
}

impl Budget {
    /// A budget for a process at spawn depth `depth`, in Simple mode until [`Budget::leads`] is set.
    pub fn new(settings: &Settings, depth: u32) -> Self {
        let permits = match settings.max_active_runs {
            0 => Semaphore::MAX_PERMITS,
            n => n,
        };
        Self {
            depth,
            settings: settings.clone(),
            leads: Arc::new(AtomicBool::new(false)),
            cap: settings.max_spawns_per_session,
            spawned: AtomicU32::new(0),
            slots: Arc::new(Semaphore::new(permits)),
        }
    }

    /// The session's Leads flag: store the swarm mode here when it switches.
    pub fn leads(&self) -> &Arc<AtomicBool> {
        &self.leads
    }

    /// The depth limit now, for the session's current swarm mode.
    pub fn limit(&self) -> u32 {
        self.settings.depth_limit_for(self.leads.load(Ordering::SeqCst))
    }

    /// Whether a process at spawn depth `depth` may start children now.
    pub fn may_spawn(&self, depth: u32) -> bool {
        depth < self.limit()
    }

    /// Reserves `n` spawns, all or nothing. Fails at the depth limit or when the session cap would be exceeded.
    pub fn reserve(&self, n: u32) -> Result<()> {
        if !self.may_spawn(self.depth) {
            return Err(Error::Budget(format!("depth limit {} reached", self.limit())));
        }
        let cap = self.cap;
        let mut s = self.spawned.load(Ordering::SeqCst);
        loop {
            let next = s
                .checked_add(n)
                .filter(|next| cap == 0 || *next <= cap)
                .ok_or_else(|| {
                    Error::Budget(format!("session spawn cap {cap} reached ({s} spawned, {n} requested)"))
                })?;
            match self
                .spawned
                .compare_exchange_weak(s, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Ok(()),
                Err(now) => s = now,
            }
        }
    }

    /// Gives back `n` reserved spawns that were never launched (saturating at zero).
    pub fn release(&self, n: u32) {
        let mut s = self.spawned.load(Ordering::SeqCst);
        while let Err(now) =
            self.spawned
                .compare_exchange_weak(s, s.saturating_sub(n), Ordering::SeqCst, Ordering::SeqCst)
        {
            s = now;
        }
    }

    /// Waits for a free active-run slot; the run holds the permit until it ends.
    pub async fn slot(&self) -> OwnedSemaphorePermit {
        admitted(Arc::clone(&self.slots).acquire_owned().await)
    }

    /// Joins the queue for a free active-run slot now, in the caller's order, and returns the place in it. A launch
    /// takes its place here, not in its driver task: tokio starts spawned tasks in no fixed order, so the tasks would
    /// otherwise queue for the slot in scheduler order, not launch order (issue y0c0ms/spidair-private#25).
    pub fn request_slot(&self) -> SlotRequest {
        let mut acquire: Pin<Box<dyn Future<Output = std::result::Result<OwnedSemaphorePermit, AcquireError>> + Send>> =
            Box::pin(Arc::clone(&self.slots).acquire_owned());
        // One poll registers the waiter in the semaphore's queue; a free slot is taken at once.
        match acquire.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(permit) => SlotRequest(SlotState::Held(admitted(permit))),
            Poll::Pending => SlotRequest(SlotState::Queued(acquire)),
        }
    }

    /// Spawns reserved so far.
    pub fn spawned(&self) -> u32 {
        self.spawned.load(Ordering::SeqCst)
    }

    /// The spawn depth of this process.
    pub fn depth(&self) -> u32 {
        self.depth
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_json_reads_good_values() {
        let s = Settings::from_json(&json!({
            "mode": "lead", "maxDepth": 2, "maxSpawnsPerSession": 100_000, "maxActiveRuns": 0,
            "timeoutMinutes": 35791, "childCommand": ["spidair", "--rpc"], "worktreeRetainDays": 0,
            "defaultModel": "anthropic/claude-sonnet-4"
        }));
        assert_eq!(
            s,
            Settings {
                mode: Mode::Lead,
                max_depth: 2,
                max_spawns_per_session: 100_000,
                max_active_runs: 0,
                timeout_minutes: 35_791,
                child_command: vec!["spidair".into(), "--rpc".into()],
                worktree_retain_days: 0,
                default_model: Some("anthropic/claude-sonnet-4".into()),
            }
        );
        assert_eq!(Settings::from_json(&json!({"mode": "flat"})).mode, Mode::Flat);
    }

    #[test]
    fn from_json_falls_back_per_key() {
        let d = Settings::default();
        assert_eq!(Settings::from_json(&json!(null)), d);
        assert_eq!(Settings::from_json(&json!([1, 2])), d);
        assert_eq!(Settings::from_json(&json!({})), d);
        let bad = [
            json!({"mode": "deep"}),
            json!({"mode": 1}),
            json!({"maxDepth": 4}),
            json!({"maxDepth": -1}),
            json!({"maxDepth": 1.5}),
            json!({"maxDepth": "2"}),
            json!({"maxSpawnsPerSession": 100_001}),
            json!({"maxActiveRuns": 1001}),
            json!({"timeoutMinutes": 35_792}),
            json!({"childCommand": "spidair"}),
            json!({"childCommand": ["spidair", ""]}),
            json!({"childCommand": ["spidair", 1]}),
            json!({"worktreeRetainDays": 36_501}),
            json!({"worktreeRetainDays": -1}),
        ];
        for v in bad {
            assert_eq!(Settings::from_json(&v), d, "{v}");
        }
        let s = Settings::from_json(&json!({"mode": "x", "maxDepth": 3}));
        assert_eq!((s.mode, s.max_depth), (Mode::Flat, 3));
    }

    #[test]
    fn depth_limit_by_mode_or_explicit() {
        let mut s = Settings::default();
        assert_eq!(
            s.depth_limit(),
            2,
            "Simple: a manager at depth 1 starts workers at depth 2"
        );
        assert_eq!(s.depth_limit_for(true), 3, "Leads mode, as the session sets it");
        s.mode = Mode::Lead;
        assert_eq!(s.depth_limit(), 3);
        assert_eq!(s.depth_limit_for(false), 3, "lead mode fixes the limit");
        s.max_depth = 2;
        assert_eq!(s.depth_limit(), 2);
        assert_eq!(s.depth_limit_for(true), 2, "an explicit limit wins over the swarm mode");
    }

    #[test]
    fn the_limit_read_at_a_spawn_follows_the_leads_flag() {
        let s = Settings::default();
        let manager = Budget::new(&s, 1);
        let worker = Budget::new(&s, 2);
        assert!(manager.may_spawn(1), "a manager starts workers in Simple mode");
        assert!(!worker.may_spawn(2), "a worker starts nothing in Simple mode");
        let err = worker.reserve(1).unwrap_err();
        assert!(err.to_string().contains("depth limit 2 reached"), "{err}");
        worker.leads().store(true, Ordering::SeqCst);
        assert_eq!(worker.limit(), 3);
        worker
            .reserve(1)
            .expect("after a switch to Leads the worker's level may spawn");
    }

    #[test]
    fn a_limit_from_the_environment_is_a_positive_number() {
        assert_eq!(parse_limit(Some(" 3 ")), Some(3));
        assert_eq!(parse_limit(Some("0")), None);
        assert_eq!(parse_limit(Some("x")), None);
        assert_eq!(parse_limit(None), None);
    }

    #[test]
    fn worktree_retain_days_default_and_zero() {
        assert_eq!(Settings::default().worktree_retain_days, 7);
        assert_eq!(
            Settings::from_json(&json!({"worktreeRetainDays": 0})).worktree_retain_days,
            0
        );
        assert_eq!(
            Settings::from_json(&json!({"worktreeRetainDays": 30})).worktree_retain_days,
            30
        );
    }

    #[test]
    fn timeout_zero_is_none() {
        let mut s = Settings::default();
        assert_eq!(s.timeout(), None);
        s.timeout_minutes = 2;
        assert_eq!(s.timeout(), Some(Duration::from_mins(2)));
    }

    #[test]
    fn depth_of_values() {
        assert_eq!(depth_of(None), 0);
        assert_eq!(depth_of(Some("")), 0);
        assert_eq!(depth_of(Some("x")), 0);
        assert_eq!(depth_of(Some("-1")), 0);
        assert_eq!(depth_of(Some(" 2 ")), 2);
    }

    #[test]
    fn reserve_fails_at_depth_limit() {
        let s = Settings::default();
        let b = Budget::new(&s, 0);
        assert_eq!(b.depth(), 0);
        b.reserve(5).unwrap();
        assert_eq!(b.spawned(), 5);
        let child = Budget::new(&s, 2);
        let err = child.reserve(1).unwrap_err();
        assert!(err.to_string().contains("depth limit 2 reached"), "{err}");
        assert_eq!(child.spawned(), 0);
    }

    #[test]
    fn reserve_session_cap_all_or_nothing() {
        let s = Settings {
            max_spawns_per_session: 3,
            ..Settings::default()
        };
        let b = Budget::new(&s, 0);
        b.reserve(2).unwrap();
        assert!(matches!(b.reserve(2), Err(Error::Budget(_))));
        assert_eq!(b.spawned(), 2);
        b.reserve(1).unwrap();
        assert_eq!(b.spawned(), 3);
        assert!(b.reserve(1).is_err());
        let open = Budget::new(&Settings::default(), 0);
        open.reserve(u32::MAX).unwrap();
        assert!(open.reserve(1).is_err(), "overflow is refused");
    }

    #[test]
    fn release_gives_back_saturating() {
        let s = Settings {
            max_spawns_per_session: 3,
            ..Settings::default()
        };
        let b = Budget::new(&s, 0);
        b.reserve(3).unwrap();
        b.release(2);
        assert_eq!(b.spawned(), 1);
        b.reserve(2).unwrap();
        b.release(10);
        assert_eq!(b.spawned(), 0);
    }

    #[tokio::test]
    async fn slot_limits_active_runs() {
        let s = Settings {
            max_active_runs: 1,
            ..Settings::default()
        };
        let b = Budget::new(&s, 0);
        let first = b.slot().await;
        let wait = Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, b.slot()).await.is_err(), "second slot waits");
        drop(first);
        assert!(tokio::time::timeout(wait, b.slot()).await.is_ok());
    }

    /// Waits for a slot request, then reports the request's name; the permit ends with the task.
    async fn grant_then_report(
        request: SlotRequest,
        name: &'static str,
        tx: tokio::sync::mpsc::UnboundedSender<&'static str>,
    ) {
        let _permit = request.wait().await;
        let _ = tx.send(name);
    }

    #[tokio::test]
    async fn slot_requests_are_granted_in_the_order_they_were_made() {
        let s = Settings {
            max_active_runs: 1,
            ..Settings::default()
        };
        let b = Budget::new(&s, 0);
        let held = b.slot().await;
        // Requested in this order, and the tasks that wait for them are spawned in the reverse order.
        let (first, second, third) = (b.request_slot(), b.request_slot(), b.request_slot());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for (name, request) in [("third", third), ("second", second), ("first", first)] {
            tokio::spawn(grant_then_report(request, name, tx.clone()));
        }
        drop(tx);
        drop(held);
        // Each task holds its permit until it has sent its name, so the next request is granted only then.
        let mut granted = Vec::new();
        while let Some(name) = rx.recv().await {
            granted.push(name);
        }
        assert_eq!(granted, ["first", "second", "third"]);
    }

    #[tokio::test]
    async fn slot_unlimited_when_zero() {
        let s = Settings {
            max_active_runs: 0,
            ..Settings::default()
        };
        let b = Budget::new(&s, 0);
        let _a = b.slot().await;
        let _b = b.slot().await;
    }

    #[test]
    fn settings_come_from_the_subagents_namespace_of_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spidair.config.json");
        std::fs::write(&file, r#"{"subagents": {"mode": "lead", "maxActiveRuns": 2}}"#).unwrap();
        let s = from_file(&file);
        assert_eq!(s.mode, Mode::Lead);
        assert_eq!(s.max_active_runs, 2);
        assert_eq!(s.depth_limit(), 3);
    }

    #[test]
    fn missing_bad_or_non_object_config_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.json");
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "{not json").unwrap();
        let array = dir.path().join("array.json");
        std::fs::write(&array, r#"[{"subagents": {"mode": "lead"}}]"#).unwrap();
        let no_namespace = dir.path().join("other.json");
        std::fs::write(&no_namespace, r#"{"models": {}}"#).unwrap();
        for path in [missing, bad, array, no_namespace] {
            assert_eq!(from_file(&path), Settings::default(), "{}", path.display());
        }
    }

    #[test]
    fn depth_decides_which_subagent_tools_are_offered() {
        let flat = Settings::default();
        let lead = Settings {
            mode: Mode::Lead,
            ..Settings::default()
        };
        assert_eq!(flat.offered(0), (true, false), "top level: spawn, no supervisor");
        assert_eq!(
            flat.offered(1),
            (true, true),
            "Simple child (a manager): may spawn the workers"
        );
        assert_eq!(flat.offered(2), (false, true), "Simple worker: at the limit");
        assert_eq!(lead.offered(1), (true, true), "lead child may spawn");
        assert_eq!(lead.offered(3), (false, true), "at the lead limit");
        let capped = Settings {
            max_depth: 2,
            ..Settings::default()
        };
        assert_eq!(capped.offered(1), (true, true));
    }

    #[test]
    fn the_limit_of_the_parent_replaces_only_the_depth_limit_of_the_child() {
        let own = || Settings {
            max_depth: 1,
            max_active_runs: 9,
            ..Settings::default()
        };
        let inherited = Settings {
            max_depth: 3,
            max_active_runs: 9,
            ..Settings::default()
        };
        assert_eq!(own().with_inherited_limit(Some("3")), inherited);
        assert_eq!(own().with_inherited_limit(None), own());
        assert_eq!(own().with_inherited_limit(Some("x")), own());
    }

    /// A child must not run without the limits its parent gave it.
    #[test]
    fn the_budget_from_the_environment_is_read_or_refused() {
        assert_eq!(budget_of(None).unwrap(), Limits::NONE);
        assert_eq!(
            budget_of(Some(r#"{"maxTurns": 5, "maxTokens": 300, "maxCost": 0.5}"#)).unwrap(),
            Limits {
                max_turns: Some(5),
                max_tokens: Some(300),
                max_cost_usd: Some(0.5),
            }
        );
        for bad in ["", "no json", r#"{"maxTurn": 5}"#, r#"{"maxTokens": 0}"#] {
            assert!(budget_of(Some(bad)).is_err(), "{bad}");
        }
    }
}
