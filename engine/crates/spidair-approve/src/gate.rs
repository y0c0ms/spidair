//! The approver: the session's mode and grants, and the one call that decides a tool call and, when asked, waits for
//! the user's answer through an [`AskBridge`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use serde_json::Value;
use spidair_types::BoxFuture;

use crate::config::{self, AgentFiles};
use crate::decide::{Answer, AskRequest, Decision, Grants, Key, decide, key, no_bridge, summary};
use crate::detail::detail;
use crate::mode::Mode;
use crate::risk::classify;

/// Asks the user about a call. The interactive bridge shows the question; print and rpc have none.
pub trait AskBridge: Send + Sync {
    /// Shows `req` and resolves with the user's answer.
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer>;

    /// Shows `req` like [`AskBridge::ask`]. The bridge of a screen sends true on `front` while the question's own dialog
    /// is the one in front, false when it is not.
    fn ask_shown(&self, req: AskRequest, front: tokio::sync::watch::Sender<bool>) -> BoxFuture<'_, Answer> {
        drop(front);
        self.ask(req)
    }
}

#[derive(Debug)]
struct State {
    mode: Mode,
    grants: Grants,
    /// The command guard's attempts per normalised call this session (see [`Approver::count_attempt`]).
    attempts: HashMap<String, u32>,
}

/// The approval state of one session: the mode (switchable while it runs), the grants, the agent's own files (see
/// [`Approver::with_agent_dir`]), and whether away mode is on (see [`Approver::away_latch`]).
#[derive(Debug)]
pub struct Approver {
    cwd: RwLock<PathBuf>,
    files: Option<AgentFiles>,
    state: Mutex<State>,
    away: Arc<AtomicBool>,
}

impl Approver {
    /// An approver for a session in `cwd` starting in `mode`, with no grants.
    pub fn new(cwd: impl Into<PathBuf>, mode: Mode) -> Self {
        Self {
            cwd: RwLock::new(cwd.into()),
            files: None,
            state: Mutex::new(State {
                mode,
                grants: Grants::default(),
                attempts: HashMap::new(),
            }),
            away: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The latch that is set while away mode is on: nobody can answer a question then. The host gives it to the
    /// away extension (`Extension::set_away_latch`), which stores the state in it.
    pub fn away_latch(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.away)
    }

    /// Whether away mode is on: the operator is away, and nobody can answer.
    pub fn away(&self) -> bool {
        self.away.load(Ordering::SeqCst)
    }

    /// The approver with the agent dir `dir` of the session: a call that changes its `models.json`, `models-store.json`,
    /// `settings.json` or `auth.json` asks in every mode (rule `config.models-write`), and is refused with nobody to ask.
    /// `home` is what `~` and `$HOME` in such a call stand for.
    #[must_use]
    pub fn with_agent_dir(mut self, dir: impl Into<PathBuf>, home: Option<PathBuf>) -> Self {
        self.files = Some(AgentFiles::new(dir.into(), home));
        self
    }

    /// Counts `files` as the agent's own too: config files elsewhere that may loosen the command guard. A change to one
    /// asks as a change to `settings.json` does. Call it after [`Approver::with_agent_dir`].
    #[must_use]
    pub fn protecting(mut self, files: Vec<PathBuf>) -> Self {
        if let Some(agent) = &mut self.files {
            agent.protect(files);
        }
        self
    }

    fn cwd(&self) -> PathBuf {
        self.cwd.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Moves the session to `cwd`: the keys of its edits and the details of its asks are relative to the folder in place.
    /// The grants are the caller's to clear (`/new`, `/resume` and a folder switch do).
    pub fn set_cwd(&self, cwd: impl Into<PathBuf>) {
        *self.cwd.write().unwrap_or_else(PoisonError::into_inner) = cwd.into();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current mode.
    pub fn mode(&self) -> Mode {
        self.state().mode
    }

    /// Switches the mode; grants are kept.
    pub fn set_mode(&self, mode: Mode) {
        self.state().mode = mode;
    }

    /// Forgets every grant of the session, and the command guard's attempt counts (`/new` and `/resume` start a session
    /// that grants and has tried nothing yet).
    pub fn clear_grants(&self) {
        let mut state = self.state();
        state.grants = Grants::default();
        state.attempts.clear();
    }

    /// Counts one attempt of the command guard's call `key` (its normalised form) in this session, and returns the count
    /// including this attempt.
    pub fn count_attempt(&self, key: &str) -> u32 {
        let mut state = self.state();
        let count = state.attempts.entry(key.to_owned()).or_insert(0);
        *count += 1;
        *count
    }

    /// Asks the operator about a call the command guard blocked, and returns the answer for the guard to act on. A session
    /// grant under `key` (an earlier "allow for this session" of the same rule and command) answers [`Answer::AllowOnce`]
    /// without asking. "Allow for this session" is stored under `key`, and only where `req.offers_session`.
    pub async fn guard_ask(&self, key: Key, req: AskRequest, bridge: &dyn AskBridge) -> Answer {
        if self.state().grants.contains(&key) {
            return Answer::AllowOnce;
        }
        let offers_session = req.offers_session;
        let answer = bridge.ask(req).await;
        if answer == Answer::AllowSession && offers_session {
            self.state().grants.grant(key);
        }
        answer
    }

    /// The session's grants as `(tool, pattern)` pairs, in a stable order: what an engine that hands this session over
    /// to a rebuilt binary carries into it (see [`Approver::restore_grants`]).
    pub fn grants(&self) -> Vec<(String, String)> {
        let state = self.state();
        state
            .grants
            .keys()
            .into_iter()
            .map(|key| (key.tool.clone(), key.pattern.clone()))
            .collect()
    }

    /// Grants `(tool, pattern)` pairs again, keeping the ones this approver already has: the new engine of a restart is
    /// the same session, so the answers the user gave as "always this session" still hold in it.
    pub fn restore_grants(&self, grants: &[(String, String)]) {
        let mut state = self.state();
        for (tool, pattern) in grants {
            state.grants.grant(Key {
                tool: tool.clone(),
                pattern: pattern.clone(),
            });
        }
    }

    /// The decision for the call to `tool` with `args` in the current mode, without asking anyone.
    pub fn decide(&self, tool: &str, args: &Value) -> Decision {
        self.judge(tool, args).0
    }

    /// The decision for the call, and whether it changes one of the agent's own files (see [`Approver::with_agent_dir`]).
    /// Such a call asks whatever the mode and the grants, and offers no session grant: it is allowed by one answer only.
    fn judge(&self, tool: &str, args: &Value) -> (Decision, bool) {
        let risk = classify(tool, args);
        let cwd = self.cwd();
        let key = key(tool, &risk, &cwd);
        if let Some(files) = &self.files
            && config::changes_file(files, &cwd, &risk)
        {
            let base = summary(&risk, tool);
            let req = AskRequest {
                tool: key.tool,
                pattern: key.pattern,
                summary: config::summary(&base),
                detail: String::new(),
                offers_session: false,
                deny_focused: false,
                rule: None,
            };
            return (Decision::Ask(req), true);
        }
        let state = self.state();
        (decide(state.mode, &risk, &key, &state.grants), false)
    }

    /// Whether the call changes one of the agent's own files, which takes an answer of its own in every mode.
    pub fn changes_agent_file(&self, tool: &str, args: &Value) -> bool {
        self.judge(tool, args).1
    }

    /// Checks a call: `Ok` to run it, `Err(message)` to refuse it (the model gets the message). An `ask` decision goes
    /// to `bridge`; without one it is refused. `AllowSession` stores the key where grants are consulted; a refusal is
    /// not stored.
    pub async fn check(&self, tool: &str, args: &Value, bridge: Option<&dyn AskBridge>) -> Result<(), String> {
        let (decision, agent_file) = self.judge(tool, args);
        let req = match decision {
            Decision::Allow => return Ok(()),
            Decision::Deny(message) => return Err(message),
            Decision::Ask(req) => req,
        };
        if self.away() {
            return Err(away_refusal(&req.summary));
        }
        let Some(bridge) = bridge else {
            return Err(if agent_file {
                config::refusal(&req.summary)
            } else {
                no_bridge(self.mode(), &req)
            });
        };
        let key = Key {
            tool: req.tool.clone(),
            pattern: req.pattern.clone(),
        };
        let mut req = AskRequest {
            detail: detail(&self.cwd(), &self.home(), &req.summary, tool, args),
            ..req
        };
        // The dialog draws the detail alone: without this line it looks like any other question, and a stray Enter
        // would allow it.
        if agent_file {
            req.detail = format!("{}\n{}", config::WHY, req.detail);
            req.deny_focused = true;
        }
        let (offers_session, summary) = (req.offers_session, req.summary.clone());
        let answer = bridge.ask(req).await;
        self.answered(answer, &key, offers_session, &summary)
    }

    /// The home folder that `~` stands for in the paths of a question.
    fn home(&self) -> PathBuf {
        let set = self.files.as_ref().and_then(AgentFiles::home);
        set.map_or_else(|| std::env::home_dir().unwrap_or_default(), Path::to_path_buf)
    }

    /// Asks the user about `req` in every mode, and runs the call only on an answer that allows it. A session grant of
    /// the same tool and pattern (an earlier "allow for this session") runs without asking. "Allow for this session" is
    /// stored, and offered, only when `req.offers_session`. The host builds `req` for a question the approver does not
    /// classify (a subagent on a model the operator has not marked).
    pub async fn confirm(&self, req: AskRequest, bridge: &dyn AskBridge) -> Result<(), String> {
        let key = Key {
            tool: req.tool.clone(),
            pattern: req.pattern.clone(),
        };
        if req.offers_session && self.state().grants.contains(&key) {
            return Ok(());
        }
        if self.away() {
            return Err(away_refusal(&req.summary));
        }
        let (offers_session, summary) = (req.offers_session, req.summary.clone());
        let answer = bridge.ask(req).await;
        self.answered(answer, &key, offers_session, &summary)
    }

    /// The outcome of an answer: `Ok` to run the call. Only a session answer stores a grant, and only where it is offered;
    /// a refusal is not stored.
    fn answered(&self, answer: Answer, key: &Key, offers_session: bool, summary: &str) -> Result<(), String> {
        match answer {
            Answer::AllowOnce => Ok(()),
            // Only a mode that consults grants keeps one; an answer of `ask` mode runs this call alone.
            Answer::AllowSession => {
                if offers_session {
                    self.state().grants.grant(key.clone());
                }
                Ok(())
            }
            Answer::Deny => Err(format!(
                "Denied by the user: {summary}. Do not retry it; ask the user how to proceed."
            )),
            Answer::TimedOut(wait) => Err(format!(
                "no answer within {} s: {summary}. Do not retry it; ask the user how to proceed.",
                wait.as_secs()
            )),
        }
    }
}

/// The refusal of a call that would ask while away mode is on: at once, not after the dialog's wait.
fn away_refusal(summary: &str) -> String {
    format!(
        "Away mode is on and nobody can answer: {summary} needs approval and did not run. Do not retry it; go on with \
         other work and ask the user when they are back."
    )
}
