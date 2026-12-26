//! The operator's reminders in the app: the Todo tab's upper pane (see [`crate::panel::side::todo`]), where its file
//! comes from, and ctrl+n, which starts a new one from anywhere.

use std::time::Instant;

use spidair_todo::RemindersFile;

use super::App;
use crate::panel::side::todo::TodoView;
use crate::widgets::Level;

impl App {
    /// Shows the reminders of `file` in the Todo tab: the host gives the agent directory's file.
    #[must_use]
    pub fn with_reminders(mut self, file: RemindersFile) -> Self {
        if let Some(todo) = self.side.view_mut::<TodoView>() {
            todo.set_reminders(file);
        }
        self.dirty = true;
        self
    }

    /// Ctrl+N from anywhere but the edit pane: shows the Todo tab and opens the row for a new reminder. The tab keeps
    /// the keys, so the text is typed into that row and never into the prompt.
    pub(super) fn new_reminder(&mut self, now: Instant) {
        if self.side.view_mut::<TodoView>().is_some_and(TodoView::new_reminder) {
            self.side.set_collapsed(false);
            self.select_view("todo");
            self.side.set_focused(true);
            self.dirty = true;
        } else {
            self.widgets.notify("No reminders file in this run", Level::Info, now);
        }
    }
}

#[cfg(test)]
#[path = "reminders_tests.rs"]
mod tests;
