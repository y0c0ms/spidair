//! Questions the agent asks the user, forwarded to the app's dialog. `ask_user_question` hands its questionnaires to
//! [`forward_asks`]; the approval gate's questions go to the same UI channel through `spidair_tui::app::approval_bridge`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use spidair_approve::{Answer, AskBridge};
use spidair_ask::AskRequest;
use spidair_plan::{Approval, PlanApproval};
use spidair_tui::app::UiRequest;
use spidair_types::BoxFuture;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

/// How many dialogs wait for the operator right now: the agent's (approval, question, plan) and the engine's own questions
/// about the cost of a request (`interactive::money_question`). While one does, the
/// herdr pane says `blocked`: the session waits for them.
#[derive(Clone, Default)]
pub(crate) struct Waits(Arc<AtomicUsize>);

/// One dialog waiting; dropping it ends the wait.
pub(crate) struct Waiting(Arc<AtomicUsize>);

impl Waits {
    /// Whether a dialog waits for the operator.
    pub(crate) fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }

    /// Counts one more dialog until the returned value is dropped.
    pub(crate) fn begin(&self) -> Waiting {
        self.0.fetch_add(1, Ordering::SeqCst);
        Waiting(Arc::clone(&self.0))
    }

    /// The approval bridge `inner`, each of its questions counted while it waits.
    pub(crate) fn approvals(&self, inner: Arc<dyn AskBridge>) -> Arc<dyn AskBridge> {
        Arc::new(Counted(inner, self.clone()))
    }

    /// The plan approver `inner`, counted while it waits.
    pub(crate) fn plans(&self, inner: Arc<dyn PlanApproval>) -> Arc<dyn PlanApproval> {
        Arc::new(Counted(inner, self.clone()))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Counted<T: ?Sized>(Arc<T>, Waits);

impl AskBridge for Counted<dyn AskBridge> {
    fn ask(&self, request: spidair_approve::AskRequest) -> BoxFuture<'_, Answer> {
        Box::pin(async move {
            let _waiting = self.1.begin();
            self.0.ask(request).await
        })
    }
}

impl PlanApproval for Counted<dyn PlanApproval> {
    fn approve(&self, plan: &str) -> Approval {
        let _waiting = self.1.begin();
        self.0.approve(plan)
    }
}

/// `request`, counted as waiting until the app answers it or the tool stops waiting.
fn counted(mut request: AskRequest, waits: &Waits) -> AskRequest {
    let (reply, answer) = oneshot::channel();
    let mut tool = std::mem::replace(&mut request.reply, reply);
    let waiting = waits.begin();
    tokio::spawn(async move {
        let _waiting = waiting;
        tokio::select! {
            answers = answer => {
                if let Ok(answers) = answers {
                    tool.send(answers).ok();
                }
            }
            // The run was aborted: the app sees its reply closed too.
            () = tool.closed() => {}
        }
    });
    request
}

/// Hands each questionnaire of the `ask_user_question` tool to the app as a dialog, until `stop` fires (the agent's
/// tool holds the sender, so the channel itself does not end with the agent).
pub(crate) async fn forward_asks(
    mut asks: UnboundedReceiver<AskRequest>,
    ui: UnboundedSender<UiRequest>,
    waits: Waits,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            request = asks.recv() => match request {
                Some(request) => {
                    if ui.send(UiRequest::Ask(counted(request, &waits))).is_err() {
                        break;
                    }
                }
                None => break,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    async fn released(waits: &Waits) {
        while waits.any() {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn questionnaires_reach_the_ui_until_stopped() {
        let (ask_tx, ask_rx) = unbounded_channel();
        let (ui_tx, mut ui_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let waits = Waits::default();
        let forwarding = tokio::spawn(forward_asks(ask_rx, ui_tx, waits.clone(), stop_rx));
        let questionnaire = spidair_ask::Questionnaire::from_args(serde_json::json!({"questions": [{
            "question": "Which?", "header": "Pick",
            "options": [{"label": "a", "description": "first"}, {"label": "b", "description": "second"}],
        }]}))
        .unwrap();
        let (reply, answers) = oneshot::channel();
        ask_tx.send(AskRequest { questionnaire, reply }).unwrap();
        let shown = tokio::time::timeout(std::time::Duration::from_secs(5), ui_rx.recv()).await;
        let Ok(Some(UiRequest::Ask(asked))) = shown else {
            panic!("the questionnaire is handed to the UI");
        };
        assert!(waits.any(), "the operator is waited for");
        asked.reply.send(None).unwrap();
        assert_eq!(answers.await, Ok(None), "the answer reaches the tool");
        tokio::time::timeout(std::time::Duration::from_secs(5), released(&waits))
            .await
            .expect("an answered dialog waits for nobody");
        // The tool keeps its sender after the agent stops: the stop signal, not the channel's end, ends the forwarder.
        stop_tx.send(()).unwrap();
        forwarding.await.unwrap();
        assert!(ui_rx.recv().await.is_none(), "nothing after the stop");
    }
}
