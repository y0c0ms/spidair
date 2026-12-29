//! The user's own commands: `!command` in the prompt runs in the run's folder, shows as a card, and its output goes with the
//! user's next message; `!!command` runs the same way and the model is not told (Pi's `!` and `!!`).
//!
//! The command is the user's, as one typed into the Jobs tab's shell is: neither the command guard nor the approval gate is
//! asked. What the guard does here is hide secrets, in the command and in its output, before either is shown, saved or sent.
//! One command runs at a time. It has no time limit; Esc stops it, and so does leaving its session (another session, a
//! restart, the exit), which keeps what it printed until then.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use spidair::guard::GuardHook;
use spidair_agent::Agent;
use spidair_tools::{UserRun, run_user};
use spidair_tui::app::{ShellUpdate, UiRequest};
use spidair_types::{BashExecutionMessage, CancelToken, ToolUpdates, blocks_text, ids};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::Controls;

/// The exit code a shell gives for a command it cannot run: what a command that did not start is recorded with.
const CANNOT_RUN: i64 = 126;

/// The user's command that runs now, if one does.
#[derive(Default)]
pub(crate) struct UserShell {
    running: Mutex<Option<Running>>,
}

struct Running {
    cancel: CancelToken,
    /// Its sender is dropped once the command's result is in the conversation.
    done: watch::Receiver<()>,
}

impl UserShell {
    fn lock(&self) -> MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether no command runs.
    #[cfg(test)]
    pub(super) fn is_free(&self) -> bool {
        self.lock().is_none()
    }

    /// Stops the command that runs, with everything it started (Esc). Its result comes as that of any other.
    pub(super) fn cancel(&self) {
        if let Some(running) = &*self.lock() {
            running.cancel.cancel();
        }
    }

    /// Stops the command that runs and returns once its result is in the conversation: before the conversation is left.
    pub(crate) async fn stop(&self) {
        let done = self.lock().as_ref().map(|running| {
            running.cancel.cancel();
            running.done.clone()
        });
        if let Some(mut done) = done {
            // It ends with an error, when the sender is dropped.
            while done.changed().await.is_ok() {}
        }
    }
}

/// Runs the user's `command` in the background. `hidden`: the model is not told of it (`!!`). False when another one still
/// runs: then nothing is started.
pub(super) fn run(controls: &Controls, command: String, hidden: bool) -> bool {
    let shell = Arc::clone(&controls.shell);
    let cancel = CancelToken::new();
    let (finished, done) = watch::channel(());
    {
        let mut running = shell.lock();
        if running.is_some() {
            return false;
        }
        *running = Some(Running {
            cancel: cancel.clone(),
            done,
        });
    }
    let run = Run {
        guard: controls.guard.clone(),
        ui: controls.ui.clone(),
        agent: controls.agent.clone(),
    };
    let cwd = controls.cwd();
    tokio::spawn(async move {
        let id = ids::now_ms();
        let shown = run.hide_all(&command, &command);
        run.show(ShellUpdate::Started {
            id,
            command: shown.clone(),
            hidden,
        });
        let (updates, mut partials) = ToolUpdates::channel();
        let ran = run_user(&command, &cwd, &cancel, &updates);
        tokio::pin!(ran);
        let ran = loop {
            tokio::select! {
                biased;
                ran = &mut ran => break ran,
                Some(partial) = partials.recv() => {
                    let output = run.hide(&blocks_text(&partial.content));
                    run.show(ShellUpdate::Output { id, output });
                }
            }
        };
        let ran = ran.unwrap_or_else(|why| UserRun {
            output: why,
            exit_code: i32::try_from(CANNOT_RUN).ok(),
            ..UserRun::default()
        });
        let message = BashExecutionMessage {
            command: shown,
            output: run.hide_all(&command, &ran.output),
            exit_code: ran.exit_code.map(i64::from),
            cancelled: ran.cancelled,
            truncated: ran.truncated,
            full_output_path: ran.full_output_path,
            full_output_error: ran.full_output_error,
            timestamp: id,
            exclude_from_context: hidden.then_some(true),
            ..BashExecutionMessage::default()
        };
        run.show(ShellUpdate::Ended(Box::new(message.clone())));
        run.agent.tell_with_next(spidair_types::Message::BashExecution(message));
        *shell.lock() = None;
        drop(finished);
    });
    true
}

/// What one command needs of the host while it runs.
struct Run {
    guard: Option<Arc<GuardHook>>,
    ui: UnboundedSender<UiRequest>,
    agent: Agent,
}

impl Run {
    fn show(&self, update: ShellUpdate) {
        self.ui.send(UiRequest::UserShell(update)).ok();
    }

    /// `text` with its secrets hidden, the values of the secret files `command` names among them.
    fn hide_all(&self, command: &str, text: &str) -> String {
        match &self.guard {
            Some(guard) => guard.redact_run(command, text),
            None => text.to_owned(),
        }
    }

    /// `text` with the secrets known by now hidden.
    fn hide(&self, text: &str) -> String {
        match &self.guard {
            Some(guard) => guard.redact(text),
            None => text.to_owned(),
        }
    }
}
