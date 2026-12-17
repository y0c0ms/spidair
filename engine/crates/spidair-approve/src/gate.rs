//! The approver: the session's mode and grants, and the one call that decides a tool call and, when asked, waits for
//! the user's answer through an [`AskBridge`].

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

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
}

#[derive(Debug)]
struct State {
    mode: Mode,
    grants: Grants,
}

/// The approval state of one session: the mode (switchable while it runs), the grants, and the agent's own files (see
/// [`Approver::with_agent_dir`]).
#[derive(Debug)]
pub struct Approver {
    cwd: RwLock<PathBuf>,
    files: Option<AgentFiles>,
    state: Mutex<State>,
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
            }),
        }
    }

    /// The approver with the agent dir `dir` of the session: a call that changes its `models.json`, `models-store.json`,
    /// `settings.json` or `auth.json` asks in every mode (rule `config.models-write`), and is refused with nobody to ask.
    /// `home` is what `~` and `$HOME` in such a call stand for.
    #[must_use]
    pub fn with_agent_dir(mut self, dir: impl Into<PathBuf>, home: Option<PathBuf>) -> Self {
        self.files = Some(AgentFiles::new(dir.into(), home));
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

    /// Forgets every grant of the session (`/new` and `/resume` start a session that grants nothing yet).
    pub fn clear_grants(&self) {
        self.state().grants = Grants::default();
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
            };
            return (Decision::Ask(req), true);
        }
        let state = self.state();
        (decide(state.mode, &risk, &key, &state.grants), false)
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
        let req = AskRequest {
            detail: detail(&self.cwd(), &req.summary, tool, args),
            ..req
        };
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
        let (offers_session, summary) = (req.offers_session, req.summary.clone());
        let answer = bridge.ask(req).await;
        self.answered(answer, &key, offers_session, &summary)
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
        }
    }
}
