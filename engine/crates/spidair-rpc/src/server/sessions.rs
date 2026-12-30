//! Sessions and queues: `new_session`, `set_session_name` and `clear_queue`.
//!
//! `new_session` is Pi's `newSession` (`core/agent-session-runtime.js`, `teardownCurrent`): the active run is aborted
//! and settled first, so its last messages are written to the old session; then the host starts the new session; then
//! the conversation and the queues are cleared. The model and the thinking level are kept.

use serde_json::json;

use super::Context;

/// `new_session`: starts a new session, empty, with the model and thinking level kept. Never refused while a run is
/// active: the run is aborted, as in Pi.
pub(crate) async fn new_session(cx: &Context, id: Option<&str>) {
    // Held until the conversation is the new session's: a job that ends meanwhile would start a run between the two.
    let held = cx.agent.take_over().await;
    match cx.host.new_session().await {
        Ok(mut info) => {
            info.session_name = None;
            let session = info.session_id.clone();
            let saved = info.session_file.is_some();
            cx.update_info(|current| *current = info);
            cx.agent.clear_queues();
            // The id every request names its session with (cache affinity, the provider's session header), with the
            // empty conversation in one step: a job that ends now stays with the session it was started in.
            cx.agent.switch_conversation(Some(session), Vec::new(), saved);
            cx.ok(id, "new_session", Some(json!({"cancelled": false})));
        }
        Err(message) => cx.fail(id, "new_session", &message),
    }
    drop(held);
}

/// `set_session_name`: names the session (Pi's `setSessionName`). The name is trimmed; an empty one is refused.
pub(crate) async fn set_session_name(cx: &Context, id: Option<&str>, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return cx.fail(id, "set_session_name", "Session name cannot be empty");
    }
    match cx.host.record_session_name(name).await {
        Ok(stored) => {
            let stored = (!stored.is_empty()).then_some(stored);
            cx.update_info(|info| info.session_name = stored);
            cx.ok(id, "set_session_name", None);
        }
        Err(message) => cx.fail(id, "set_session_name", &message),
    }
}

/// `clear_queue`: drops the queued steering and follow-up messages and returns their texts (Pi's `clearQueue`).
pub(crate) fn clear_queue(cx: &Context, id: Option<&str>) {
    let (steering, follow_up) = cx.agent.clear_queues();
    cx.ok(
        id,
        "clear_queue",
        Some(json!({"steering": steering, "followUp": follow_up})),
    );
}
