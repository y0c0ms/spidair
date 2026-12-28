//! Holding the model requests while a thinking level is being saved.

use std::sync::Arc;

use spidair_types::CancelToken;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::Agent;

impl Agent {
    /// No model request is made while the guard lives (an abort does not wait for it). A host takes it around a change of
    /// the thinking level that it still has to save: a request sent meanwhile would fix the session's effort at a level that
    /// is then not saved, and going back would re-read the cached prompt (operator rule #53).
    pub async fn hold_requests(&self) -> OwnedMutexGuard<()> {
        let gate: Arc<Mutex<()>> = Arc::clone(&self.lock().level_gate);
        gate.lock_owned().await
    }

    /// The turn's side of [`Agent::hold_requests`]: waits until nobody holds the requests, or until the run is aborted
    /// (`None`).
    pub(crate) async fn requests_free(&self, cancel: &CancelToken) -> Option<OwnedMutexGuard<()>> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            free = self.hold_requests() => Some(free),
        }
    }
}
