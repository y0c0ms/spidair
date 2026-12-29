//! `!command` in the app: Enter hands the command to the host, which runs it, and the card follows what the host says of it.
//! The prompt stays free meanwhile: the next message can be typed and sent.

use std::time::Instant;

use spidair_types::BashExecutionMessage;

use super::{App, AppCommand};
use crate::commands::shell_line;
use crate::widgets::Level;

/// Why a second `!command` does not start.
pub const SHELL_BUSY: &str = "Your last command still runs: esc stops it, then enter runs this one.";

/// What the host says of the user's own command. `id` is the time it started, which its message carries too.
#[derive(Debug, Clone, PartialEq)]
pub enum ShellUpdate {
    /// It runs.
    Started {
        /// The command's start, in Unix ms.
        id: u64,
        /// The command as it is shown (its secrets hidden).
        command: String,
        /// The model is not told of it (`!!command`).
        hidden: bool,
    },
    /// The output so far.
    Output {
        /// Which command.
        id: u64,
        /// The whole output so far, or its tail.
        output: String,
    },
    /// It ended, as the session records it.
    Ended(Box<BashExecutionMessage>),
}

impl App {
    /// Enter on a `!command` line. A line that cannot run now stays in the editor, with a notice of why.
    pub(super) fn run_shell_line(&mut self, line: &str, now: Instant) -> Option<AppCommand> {
        self.last_typed = None;
        let shell = shell_line(line);
        let why = if shell.command.is_empty() {
            Some("Type a command after the !, as in !git status")
        } else if self.user_shell.is_some() {
            Some(SHELL_BUSY)
        } else {
            None
        };
        if let Some(why) = why {
            self.widgets.notify(why, Level::Info, now);
        }
        if why.is_some() || self.run_tab_read_only(now) {
            self.editor.set_text(line);
            return None;
        }
        // The card comes at the end of the chat, and the user asked for it.
        self.transcript.scroll_to_bottom();
        Some(AppCommand::Shell {
            command: shell.command,
            hidden: shell.hidden,
        })
    }

    /// A message goes out while the user's own command still runs: what it prints comes too late for this one.
    pub(super) fn say_shell_goes_later(&mut self, now: Instant) {
        if self.user_shell.is_some() {
            let text = "Your command still runs: its output goes with the message after this one.";
            self.widgets.notify(text, Level::Info, now);
        }
    }

    pub(super) fn user_shell_update(&mut self, update: ShellUpdate, now: Instant) {
        match update {
            ShellUpdate::Started { id, command, hidden } => {
                self.user_shell = Some(id);
                self.transcript.user_shell_started(id, &command, hidden, now);
            }
            ShellUpdate::Output { id, output } => self.transcript.user_shell_output(id, &output, now),
            ShellUpdate::Ended(message) => {
                self.user_shell = None;
                self.transcript.user_shell_ended(&message, now);
                // Any file may have changed, as after a command of the agent.
                self.bash_ended();
            }
        }
        self.dirty = true;
    }
}
