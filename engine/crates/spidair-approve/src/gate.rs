//! The approver: the session's mode and grants, and the one call that decides a tool call and, when asked, waits for
//! the user's answer through an [`AskBridge`].

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

use serde_json::Value;
use spidair_types::BoxFuture;

use crate::decide::{Answer, AskRequest, Decision, Grants, Key, decide, key, no_bridge};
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

/// The approval state of one session: the mode (switchable while it runs) and the grants.
#[derive(Debug)]
pub struct Approver {
    cwd: RwLock<PathBuf>,
    state: Mutex<State>,
}

impl Approver {
    /// An approver for a session in `cwd` starting in `mode`, with no grants.
    pub fn new(cwd: impl Into<PathBuf>, mode: Mode) -> Self {
        Self {
            cwd: RwLock::new(cwd.into()),
            state: Mutex::new(State {
                mode,
                grants: Grants::default(),
            }),
        }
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
        let risk = classify(tool, args);
        let key = key(tool, &risk, &self.cwd());
        let state = self.state();
        decide(state.mode, &risk, &key, &state.grants)
    }

    /// Checks a call: `Ok` to run it, `Err(message)` to refuse it (the model gets the message). An `ask` decision goes
    /// to `bridge`; without one it is refused. `AllowSession` stores the key where grants are consulted; a refusal is
    /// not stored.
    pub async fn check(&self, tool: &str, args: &Value, bridge: Option<&dyn AskBridge>) -> Result<(), String> {
        let req = match self.decide(tool, args) {
            Decision::Allow => return Ok(()),
            Decision::Deny(message) => return Err(message),
            Decision::Ask(req) => req,
        };
        let req = AskRequest {
            detail: detail(&self.cwd(), &req.summary, tool, args),
            ..req
        };
        let Some(bridge) = bridge else {
            return Err(no_bridge(self.mode(), &req));
        };
        let summary = req.summary.clone();
        let session_key = Key {
            tool: req.tool.clone(),
            pattern: req.pattern.clone(),
        };
        let offers_session = req.offers_session;
        match bridge.ask(req).await {
            Answer::AllowOnce => Ok(()),
            // Only a mode that consults grants keeps one; an answer of `ask` mode runs this call alone.
            Answer::AllowSession => {
                if offers_session {
                    self.state().grants.grant(session_key);
                }
                Ok(())
            }
            Answer::Deny => Err(format!(
                "Denied by the user: {summary}. Do not retry it; ask the user how to proceed."
            )),
        }
    }
}
