//! Extension dialogs over the RPC wire: a host's questions as Pi's `extension_ui_request` lines, answered by
//! `extension_ui_response` lines (`rpc-types.d.ts` in `@earendil-works/pi-coding-agent`).
//!
//! Each `ask_user_question` call arrives as an [`AskRequest`]. A task per request walks the questionnaire (see
//! [`questionnaire`]), one dialog at a time: it writes a request line with a fresh id, registers a waiter under that
//! id, and waits. The command loop hands each `extension_ui_response` to its waiter. A response with an unknown or
//! finished id is dropped, as Pi drops it. When the tool gives up (abort, or the end of the run) its reply receiver is
//! dropped and the walk stops; nothing more is written for it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use spidair_ask::{Answers, AskRequest};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use super::questionnaire;

/// The dialogs of one server: where request lines go, and the waiters of the requests still open.
pub(crate) struct Dialogs {
    out: mpsc::UnboundedSender<Value>,
    waiting: Mutex<HashMap<String, oneshot::Sender<Value>>>,
}

impl Dialogs {
    pub(crate) fn new(out: mpsc::UnboundedSender<Value>) -> Self {
        Self {
            out,
            waiting: Mutex::new(HashMap::new()),
        }
    }

    /// Writes one `extension_ui_request` with `fields` (its `method` and the method's fields) and waits for the
    /// response line with the same id. `None` only if the waiter was dropped unanswered, which does not happen while
    /// the server runs.
    pub(crate) async fn request(&self, fields: Value) -> Option<Value> {
        let id = spidair_types::ids::new_uuid_v4();
        let (tx, rx) = oneshot::channel();
        self.waiters().insert(id.clone(), tx);
        // Whatever ends this wait (an answer, or the walk being dropped), the waiter is removed.
        let _open = Open {
            dialogs: self,
            id: id.clone(),
        };
        let mut line = json!({"type": "extension_ui_request", "id": id});
        if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), fields) {
            line.extend(fields);
        }
        let _ = self.out.send(line);
        rx.await.ok()
    }

    /// Hands an `extension_ui_response` line to the waiter of its id. Unknown and late ids are ignored.
    pub(crate) fn answer(&self, response: &Value) {
        let Some(id) = response.get("id").and_then(Value::as_str) else {
            return;
        };
        if let Some(waiter) = self.waiters().remove(id) {
            let _ = waiter.send(response.clone());
        }
    }

    fn waiters(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<Value>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Removes a waiter when its request ends, however it ends.
struct Open<'a> {
    dialogs: &'a Dialogs,
    id: String,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.dialogs.waiters().remove(&self.id);
    }
}

/// The text of a dialog response as Pi's `select` and `input` read it: `None` when cancelled (or when there is no
/// `value` string), the value otherwise.
pub(crate) fn response_value(response: &Value) -> Option<String> {
    if response.get("cancelled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    response.get("value").and_then(Value::as_str).map(str::to_owned)
}

/// Serves the questionnaires of `asks` until `stop` fires. Each questionnaire walks on its own task, so the command
/// loop is never held by a dialog. On stop, the walks still open are aborted and waited for.
pub(crate) async fn serve_asks(
    mut asks: mpsc::UnboundedReceiver<AskRequest>,
    dialogs: Arc<Dialogs>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut walks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            request = asks.recv() => match request {
                Some(request) => {
                    walks.spawn(walk(request, Arc::clone(&dialogs)));
                }
                None => break,
            },
            Some(_) = walks.join_next(), if !walks.is_empty() => {}
        }
    }
    walks.abort_all();
    while walks.join_next().await.is_some() {}
}

/// Walks one questionnaire and sends its outcome to the tool. The tool dropping its receiver (abort, end of the run)
/// ends the walk without a reply.
async fn walk(request: AskRequest, dialogs: Arc<Dialogs>) {
    let AskRequest {
        questionnaire,
        mut reply,
    } = request;
    let outcome: Option<Option<Answers>> = tokio::select! {
        () = reply.closed() => None,
        answers = questionnaire::run(&questionnaire, &dialogs) => Some(answers),
    };
    if let Some(answers) = outcome {
        let _ = reply.send(answers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tool gave up on its question: what it waited for is forgotten, or every abort would leave one behind for the rest
    /// of the session.
    #[tokio::test]
    async fn a_question_that_is_given_up_is_not_waited_for_any_more() {
        let (out, mut lines) = mpsc::unbounded_channel();
        let dialogs = Dialogs::new(out);
        let asked = dialogs.request(json!({"method": "input"}));
        let answered = tokio::time::timeout(std::time::Duration::ZERO, asked).await;
        assert!(answered.is_err(), "nobody answered");
        assert_eq!(lines.try_recv().unwrap()["method"], "input");
        assert_eq!(dialogs.waiters().len(), 0);
    }
}
