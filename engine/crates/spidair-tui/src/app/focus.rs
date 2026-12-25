//! Who holds the keys, and what Esc does with them. Esc goes back toward the prompt from any depth: a press that another box
//! or panel has the keys for is theirs, and it is consumed there, so it never reaches the prompt's stop. Only an Esc the
//! prompt itself gets reaches a run, on an empty editor: the first one interrupts the running tool calls and shows
//! `esc again to stop the run` on the prompt frame; a second one within [`STOP_WINDOW`] stops the run.

use std::time::Instant;

use super::run_keys::Focus;
use super::{App, AppCommand, DOUBLE_ESCAPE, STOP_WINDOW};

impl App {
    /// Whether a box or a panel has the keys instead of the prompt: a dialog, an overlay, the find bar, the edit pane, the
    /// side column, the run panel's focus, or the browser's page or URL line.
    pub(super) fn keys_elsewhere(&self) -> bool {
        !self.dialogs.is_empty()
            || self.overlay.is_some()
            || self.find_takes_keys()
            || self.edit.is_focused()
            || self.side.focused()
            || self.rail.focus == Focus::Panel
            || self.browser_takes_keys()
    }

    /// Who holds the keys when it is not the prompt, as the prompt frame names it: `editor`, `side panel · Git`,
    /// `run panel` or `browser`. `None` while the prompt has them.
    pub(super) fn key_owner(&self) -> Option<String> {
        if self.edit.is_open() && self.edit.is_focused() {
            return Some("editor".to_owned());
        }
        if self.side.focused() {
            let title = self.side.current_title().unwrap_or("side panel");
            let pane = self
                .side
                .current_pane()
                .map(|pane| format!(" · {pane}"))
                .unwrap_or_default();
            return Some(format!("side panel · {title}{pane}"));
        }
        if self.rail.focus == Focus::Panel {
            return Some("run panel".to_owned());
        }
        self.browser_takes_keys().then(|| "browser".to_owned())
    }

    /// Esc the prompt gets (it has already closed a command list if one was open). While the run's request waits for a
    /// usage window or a refusal, one press ends the wait, as its notice says; the text in the editor stays. While idle
    /// with a planned resume, one press on an empty editor cancels it. Otherwise, with text in the editor it does
    /// nothing. Otherwise: while a run goes on, the first Esc interrupts the running tool calls and shows the stop hint,
    /// and a second within [`STOP_WINDOW`] stops the run; while idle, a second within [`DOUBLE_ESCAPE`] opens `/tree`.
    pub(super) fn escape(&mut self, now: Instant) -> Option<AppCommand> {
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
