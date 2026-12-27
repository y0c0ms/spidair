//! Where typed text in a file buffer could be lost, and the question in front of it: the discard of a tab, quitting
//! while a file has unsaved text, and a save over a file that changed on disk since it was read.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{App, AppCommand, Reply};
use crate::dialog::{Confirm, Dialog, DialogOutcome, Select};
use crate::panel::edit::fit_left;
use crate::panel::tabs::Current;

/// Most unsaved files the quit question names; the rest are counted.
const NAMED: usize = 5;
/// Columns a path in a question takes, so its end is on screen in a narrow terminal.
const PATH_ROOM: usize = 56;
/// The conflict question's answers, in the order shown: the first is what `enter` picks.
const KEEP_EDITING: &str = "Keep editing, write nothing";
const OVERWRITE: &str = "Write my text over the file";
const RELOAD: &str = "Read the file again and drop my text";

impl App {
    /// `/quit`, ctrl+d and the second ctrl+c: quits, unless a file has unsaved text. Then it asks, once, with "No"
    /// first, and only a yes quits.
    pub(super) fn quit_request(&mut self) -> Option<AppCommand> {
        let files: Vec<String> = self
            .edit
            .unsaved()
            .map(|path| fit_left(&self.edit.display_path(path), PATH_ROOM))
            .collect();
        if files.is_empty() {
            return Some(self.sent(AppCommand::Quit));
        }
        if !self.dialogs.iter().any(|(_, reply)| matches!(reply, Reply::Quit)) {
            let mut message = String::from("Unsaved changes in:");
            for file in files.iter().take(NAMED) {
                message.push_str("\n  ");
                message.push_str(file);
            }
            if files.len() > NAMED {
                let _ = write!(message, "\n  and {} more", files.len() - NAMED);
            }
            let confirm = Confirm::new_default_no("Quit and lose the unsaved changes?", message);
            // In front: a question behind an approval would not be seen, and the quit would look ignored.
            self.dialogs.push_front((Dialog::Confirm(confirm), Reply::Quit));
        }
        self.dirty = true;
        None
    }

    /// Asks what to do about a save that was held back: the file at `path` changed after its buffer was read.
    pub(super) fn ask_save_conflict(&mut self, path: PathBuf) {
        let what = fit_left(&self.edit.display_path(&path), PATH_ROOM);
        let select = Select::new("The file changed on disk", [KEEP_EDITING, OVERWRITE, RELOAD])
            .with_description(format!("{what}\nNothing is saved yet."));
        self.dialogs
            .push_back((Dialog::Select(select), Reply::SaveConflict(path)));
        self.dirty = true;
    }

    /// The answer to [`App::ask_save_conflict`]; anything but the two writing answers keeps the buffer as it is.
    pub(super) fn answer_save_conflict(&mut self, path: &Path, outcome: &DialogOutcome, now: Instant) {
        let Some(view) = self.edit.view_of(path) else {
            return;
        };
        match outcome {
            DialogOutcome::Selected(1) => view.overwrite(now),
            DialogOutcome::Selected(2) => view.reload_dropping(),
            _ => {}
        }
        self.dirty = true;
    }

    /// The yes of a discard question: drops the tab of `asked`, the file the question named, whatever is on show by
    /// now. Nothing is dropped when `target`, the file to open instead, is not there.
    pub(super) fn discard_tab(&mut self, asked: &Path, target: Option<&Path>) {
        if target.is_none_or(Path::exists) && self.edit.is_dirty(asked) {
            self.close_file_tab(asked, Current::Agent);
        }
    }

    /// The edit pane's `[`/`]` ([`EditView::take_switch`](crate::panel::edit::EditView::take_switch)). A clean buffer
    /// goes on to `path` at once. A dirty one asks first ("Discard the changes to `<file>` and open `<file>`?"), so the
    /// text typed into it is never lost to a walk. The side column is left exactly as the operator has it.
    pub(super) fn switch_edit_view(&mut self, path: PathBuf) {
        if self.edit.dirty()
            && let Some(discard) = self.edit.path().map(Path::to_path_buf)
        {
            let what = self.edit.display_path(&path);
            self.ask_discard(&what, Reply::SwitchEdit { path, discard });
            return;
        }
        self.walk_edit_view(path);
    }

    /// The file `[`/`]` asked for, opened after the confirm dialog (see [`App::switch_edit_view`]).
    pub(super) fn switch_edit_discarding(&mut self, path: PathBuf, discard: &Path) {
        self.discard_tab(discard, None);
        self.walk_edit_view(path);
    }

    /// Moves the view on to `path`, with the tab strip following it.
    fn walk_edit_view(&mut self, path: PathBuf) {
        let opened = self.edit.walk_to(path);
        self.show_main(Current::File(opened));
    }

    /// Puts "Discard the changes to `<open file>` and open `<what>`?" in front of the operator, with `reply` answering it.
    /// Enter is "no": the buffer is the thing that cannot be got back.
    pub(super) fn ask_discard(&mut self, what: &str, reply: Reply) {
        let open = self.edit.title_text();
        let confirm = Confirm::new_default_no(
            "Discard the changes?",
            format!("Discard the changes to {open} and open {what}?"),
        );
        self.dialogs.push_back((Dialog::Confirm(confirm), reply));
        self.dirty = true;
    }
}
