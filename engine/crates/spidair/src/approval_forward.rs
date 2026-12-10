//! Questions the agent asks the user, forwarded to the app's dialog. `ask_user_question` hands its questionnaires to
//! [`forward_asks`]; the approval gate's questions go to the same UI channel through `spidair_tui::app::approval_bridge`.

use spidair_ask::AskRequest;
use spidair_tui::app::UiRequest;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

/// Hands each questionnaire of the `ask_user_question` tool to the app as a dialog, until `stop` fires (the agent's
/// tool holds the sender, so the channel itself does not end with the agent).
pub(crate) async fn forward_asks(
    mut asks: UnboundedReceiver<AskRequest>,
    ui: UnboundedSender<UiRequest>,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            request = asks.recv() => match request {
                Some(request) => {
                    if ui.send(UiRequest::Ask(request)).is_err() {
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

    #[tokio::test]
    async fn questionnaires_reach_the_ui_until_stopped() {
        let (ask_tx, ask_rx) = unbounded_channel();
        let (ui_tx, mut ui_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let forwarding = tokio::spawn(forward_asks(ask_rx, ui_tx, stop_rx));
        let questionnaire = spidair_ask::Questionnaire::from_args(serde_json::json!({"questions": [{
            "question": "Which?", "header": "Pick",
            "options": [{"label": "a", "description": "first"}, {"label": "b", "description": "second"}],
        }]}))
        .unwrap();
        let (reply, _answers) = oneshot::channel();
        ask_tx.send(AskRequest { questionnaire, reply }).unwrap();
        let shown = tokio::time::timeout(std::time::Duration::from_secs(5), ui_rx.recv()).await;
        assert!(
            matches!(shown, Ok(Some(UiRequest::Ask(_)))),
            "the questionnaire is handed to the UI"
        );
        // The tool keeps its sender after the agent stops: the stop signal, not the channel's end, ends the forwarder.
        stop_tx.send(()).unwrap();
        forwarding.await.unwrap();
        assert!(ui_rx.recv().await.is_none(), "nothing after the stop");
    }
}
