//! `compact`: manual compaction of the conversation (Pi's `session.compact()`).
//!
//! The compaction runs on its own task, so the command loop keeps reading: `get_state` reports `isCompacting` while
//! it runs, and `abort` cancels it. While it runs the agent counts as busy, as during a run: prompts need a
//! `streamingBehavior`, and `steer` or `follow_up` queue.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use serde_json::json;
use tokio::task::JoinHandle;

use super::Context;
use crate::protocol;

/// Pi's `compact` takes `customInstructions`; the engine's compaction has no such input yet.
const NO_INSTRUCTIONS: &str = "compact: customInstructions is not supported by the spidair engine yet";
/// No `Compaction` is configured for the agent (the host decides, see the settings).
const NOT_CONFIGURED: &str = "compact is not available: no compaction is configured";
/// A run is active: compaction needs an idle agent.
const BUSY: &str = "compact is not available: the agent is busy";

/// The compaction state the command loop shares with the compaction task: whether one runs (for `get_state`) and the
/// task, which the loop awaits at shutdown so the entry is written before the process exits.
#[derive(Default)]
pub(crate) struct Compacting {
    running: AtomicBool,
    /// A prompt was queued behind the running compaction.
    prompted: AtomicBool,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Compacting {
    /// True from the `compact` command until its response is queued.
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Notes that a prompt waits for the compaction to end: a run starts with it then.
    pub(crate) fn prompted(&self) {
        self.prompted.store(true, Ordering::SeqCst);
    }

    /// Waits for the last compaction task, if any (after the agent has been shut down, so it is cancelled or done).
    pub(crate) async fn finish(&self) {
        let task = self.task.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

/// `compact`: checks the request, then starts the compaction. The response follows when it ends.
pub(crate) fn start(cx: &Context, id: Option<&str>, custom_instructions: Option<&String>) {
    if custom_instructions.is_some() {
        cx.fail(id, "compact", NO_INSTRUCTIONS);
        return;
    }
    if cx.agent.config().compaction.is_none() {
        cx.fail(id, "compact", NOT_CONFIGURED);
        return;
    }
    if !cx.agent.is_idle() {
        cx.fail(id, "compact", BUSY);
        return;
    }
    // Set here, not in the task, so a `get_state` sent right after `compact` already sees `isCompacting`.
    cx.compacting.running.store(true, Ordering::SeqCst);
    let agent = cx.agent.clone();
    let out = cx.out.clone();
    let compacting = cx.compacting.clone();
    let id = id.map(str::to_owned);
    let task = tokio::spawn(async move {
        let result = agent.compact().await;
        compacting.running.store(false, Ordering::SeqCst);
        let line = match result {
            Ok(outcome) => protocol::success(
                id.as_deref(),
                "compact",
                // Pi's `CompactionResult`. The engine has no estimate after compaction and no usage: omitted.
                Some(json!({
                    "summary": outcome.summary,
                    "firstKeptEntryId": outcome.first_kept_entry_id,
                    "tokensBefore": outcome.tokens_before,
                })),
            ),
            Err(e) => protocol::failure(id.as_deref(), "compact", &e.to_string()),
        };
        let _ = out.send(line);
        if compacting.prompted.swap(false, Ordering::SeqCst) {
            agent.start_queued();
        }
    });
    *cx.compacting.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
}
