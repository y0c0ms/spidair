//! Who holds the keys, and what Esc does with them. Esc goes back toward the prompt from any depth: a press that another box
//! or panel has the keys for is theirs, and it is consumed there, so it never reaches the prompt's stop. Only an Esc the
//! prompt itself gets reaches a run, on an empty editor: the first one interrupts the running tool calls and shows
//! `esc again to stop the run` on the prompt frame; a second one within [`STOP_WINDOW`] stops the run.

use std::time::Instant;

use super::{App, AppCommand, DOUBLE_ESCAPE, STOP_WINDOW};
use crate::keyboard::KeyOwner;

impl App {
    /// Whether something else than the prompt has the keys: a dialog, an overlay or the find bar in front, the file pane, or
    /// the side column (the browser in it too).
    pub(super) fn keys_elsewhere(&self) -> bool {
        !self.dialogs.is_empty()
            || self.overlay.is_some()
            || self.find_takes_keys()
            || !self.keyboard.is(KeyOwner::Prompt)
    }

    /// Who holds the keys when it is not the prompt, as the prompt frame names it: `editor` or `side panel · Git`. `None` while
    /// the prompt has them.
    pub(super) fn key_owner(&self) -> Option<String> {
        if let Some(owner) = self.links_owner() {
            return Some(owner);
        }
        match self.keyboard.owner() {
            KeyOwner::Prompt => None,
            KeyOwner::File => Some("editor".to_owned()),
            KeyOwner::Side => {
                let title = self.side.current_title().unwrap_or("side panel");
                let pane = self.side.current_pane().map(|pane| format!(" · {pane}"));
                Some(format!("side panel · {title}{}", pane.unwrap_or_default()))
            }
        }
    }

    /// Esc the prompt gets (it has already closed a command list if one was open). While a command of the user's own runs
    /// (`!command`), one press stops it, whatever else goes on and whatever is typed. While the run's request waits for a
    /// usage window or a refusal, one press ends the wait, as its notice says; the text in the editor stays. While idle
    /// with a planned resume, one press on an empty editor cancels it. Otherwise, with text in the editor it does
    /// nothing. Otherwise: while a run goes on, the first Esc interrupts the running tool calls and shows the stop hint,
    /// and a second within [`STOP_WINDOW`] stops the run; while idle, a second within [`DOUBLE_ESCAPE`] opens `/tree`.
    pub(super) fn escape(&mut self, now: Instant) -> Option<AppCommand> {
        if self.user_shell.is_some() {
            self.last_escape = None;
            return Some(AppCommand::StopShell);
        }
        // Esc while a reply is read out ends the reading and does nothing else (operator, 2026-12-28).
        if let Some(command) = self.end_reading(now) {
            return Some(command);
        }
        if self.running && self.prompt.waiting() {
            self.last_escape = None;
            self.prompt.clear_stop();
            return Some(AppCommand::EndWait);
        }
        if !self.running && self.footer.data.resume_pending && self.editor.text().trim().is_empty() {
            self.last_escape = None;
            return Some(AppCommand::EndWait);
        }
        if !self.editor.text().trim().is_empty() {
            return None;
        }
        let running = self.running;
        let window = if running { STOP_WINDOW } else { DOUBLE_ESCAPE };
        let second = self
            .last_escape
            .take()
            .is_some_and(|(t, was_running)| was_running == running && now.duration_since(t) < window);
        if !second {
            self.last_escape = Some((now, running));
            if running {
                self.prompt.arm_stop(now);
                // One Esc interrupts the tool call the run waits for; a second one stops the run.
                return Some(AppCommand::InterruptTools);
            }
            return None;
        }
        if running {
            self.prompt.clear_stop();
            return Some(AppCommand::Abort);
        }
        self.run_command("/tree", now)
    }
}
