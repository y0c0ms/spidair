//! What a link of the conversation shows in the Files tab: one path selected in the tree, with the folders above it open, or
//! a search for a part of a path.

use std::path::Path;

use super::{FilesView, Focus, Mode};
use crate::panel::files::render::Edit;
use crate::panel::files::walk;

impl FilesView {
    /// Selects `path` in the tree. The folder shown stays when the path is below it, else the session's folder is shown, or
    /// for a path outside that one the folder it is in. A `folder` is selected and open. The disk is read on a thread, so
    /// the selection arrives with the rows. The session's own folder is only shown.
    pub(crate) fn reveal(&mut self, path: &Path, folder: bool) {
        self.close_menu();
        self.clear_query();
        self.focus = Focus::None;
        self.changed_only = false;
        if path == self.session {
            self.go(path);
            return;
        }
        let above = |top: &&Path| !top.as_os_str().is_empty() && path != *top && path.starts_with(top);
        let top = [self.dir.as_path(), self.session.as_path()]
            .into_iter()
            .find(above)
            .or_else(|| path.parent())
            .unwrap_or(path)
            .to_path_buf();
        let between = path
            .ancestors()
            .skip(usize::from(!folder))
            .take_while(|dir| *dir != top);
        self.open.extend(between.map(Path::to_path_buf));
        if self.dir == top {
            self.reload();
        } else if !self.go(top) {
            return;
        }
        self.wanted = Some(path.to_path_buf());
    }

    /// The rows are new: the path [`FilesView::reveal`] waits for is selected when it is among them. When it is not (a
    /// folder above it is spelled in another case, or cannot be opened in the tree), its own folder is shown instead, once.
    pub(super) fn select_wanted(&mut self) {
        let Some(path) = self.wanted.take() else {
            return;
        };
        let row = self.rows.iter().position(|&row| match self.listing.row(row) {
            Some(walk::Row::Entry(entry)) => same_path(&entry.path, &path),
            _ => false,
        });
        if let Some(row) = row {
            self.select_row(row);
        } else if self.read_again {
            // This read began before the folders were opened.
            self.wanted = Some(path);
        } else if let Some(parent) = path
            .parent()
            .filter(|parent| *parent != self.dir)
            .map(Path::to_path_buf)
            && self.go(parent)
        {
            self.wanted = Some(path);
        }
    }

    /// Searches the names below `base` for `text`, with the keys in the search field.
    pub(crate) fn search_for(&mut self, base: &Path, text: &str) {
        if self.dir != base {
            self.go(base);
        }
        self.changed_only = false;
        self.query = Edit::new(text.to_owned());
        self.set_mode(Mode::Name);
        self.focus = Focus::Search;
    }
}

#[cfg(test)]
impl FilesView {
    pub(crate) fn selected_path_for_test(&self) -> Option<std::path::PathBuf> {
        self.selected_path()
    }

    pub(crate) fn query_for_test(&self) -> &str {
        &self.query.text
    }
}

/// Whether both name one entry: Windows does not tell `Docs` from `docs`.
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(windows) && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase())
}

#[cfg(test)]
mod tests;
