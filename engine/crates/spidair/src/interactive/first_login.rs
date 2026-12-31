//! A start without any credentials: there is no model yet. The operator is asked whether to open the list of providers
//! (`/login`); after a no they are in the prompt, with one line that names the command. A message sent before a provider is
//! connected goes back into the prompt, with the same question. The first login picks the model as an ordinary start would
//! have (operator, 2026-12-28: not an error, and nothing opened without asking).

use std::sync::PoisonError;

use spidair_config::Config;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::widgets::Level;
use tokio::sync::oneshot;

use super::{Controls, Shared, lock_state};

/// Whether a provider is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Connection {
    Connected,
    /// Nobody has signed in yet; `asked`: the question is on the screen.
    None {
        asked: bool,
    },
}

const QUESTION: &str = "No provider is connected yet. Open the list to connect one?\nspidair needs a provider to answer you: \
                        a subscription you sign in to, an API key, or a model on this computer.";
const CHOICES: [&str; 2] = ["Yes, show the providers", "Not now"];
const LATER: &str = "No provider is connected. /login shows the list";

impl Controls {
    /// The start: says that no provider is connected and asks. Nothing with one.
    pub(super) fn welcome_without_a_provider(&self) {
        if lock_state(&self.state).connection != Connection::Connected {
            self.footer(no_model);
            self.ask_for_a_provider();
        }
    }

    /// Gives a message back that no provider can answer yet, and asks. False when `command` is to be done.
    pub(super) fn kept_until_login(&self, command: &AppCommand) -> bool {
        let (AppCommand::Prompt(text) | AppCommand::Steer(text) | AppCommand::FollowUp(text)) = command else {
            return false;
        };
        if lock_state(&self.state).connection == Connection::Connected {
            return false;
        }
        self.ui.send(UiRequest::Dequeued(vec![text.clone()])).ok();
        self.ask_for_a_provider();
        true
    }

    /// The question is off the screen. False when a provider was connected meanwhile: the answer says nothing then.
    fn question_answered(&self) -> bool {
        let mut state = lock_state(&self.state);
        if state.connection == Connection::Connected {
            return false;
        }
        state.connection = Connection::None { asked: false };
        true
    }

    /// Asks once at a time, in a task of its own: the commands go on.
    fn ask_for_a_provider(&self) {
        let before = std::mem::replace(
            &mut lock_state(&self.state).connection,
            Connection::None { asked: true },
        );
        if before == (Connection::None { asked: true }) {
            return;
        }
        let (reply, answer) = oneshot::channel();
        self.ui
            .send(UiRequest::Select {
                title: QUESTION.to_owned(),
                items: CHOICES.map(str::to_owned).to_vec(),
                reply,
            })
            .ok();
        let controls = self.clone();
        tokio::spawn(async move {
            let answer = answer.await.ok().flatten();
            if !controls.question_answered() {
                return;
            }
            if answer == Some(0) {
                controls.ui.send(UiRequest::OpenLogin).ok();
            } else {
                controls.notify(LATER.to_owned(), Level::Info);
            }
        });
    }
}

/// The footer without a model: what the session stands on until the first login is nobody's choice.
fn no_model(footer: &mut FooterData) {
    footer.model = None;
    footer.provider = None;
    footer.thinking_level = None;
}

/// The model to go on with after a login: after the first one what an ordinary start picks, else `None` (the current one).
pub(super) fn model_after_login(state: &std::sync::Mutex<Shared>, config: &Config) -> Option<(String, String)> {
    if state.lock().unwrap_or_else(PoisonError::into_inner).connection == Connection::Connected {
        return None;
    }
    let model = config.resolve(None).ok()?.model;
    Some((model.provider, model.id))
}
