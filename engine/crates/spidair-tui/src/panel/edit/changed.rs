//! The session's changed files as the pane knows them: the list, the folder its paths are relative to, which of them
//! the open file is, and the diff of that one.

use std::path::{Path, PathBuf};

use super::jobs::{Reply, diff_rows};
use super::{DIFF_LINES, EditView, Mode};
use crate::panel::changes::{self, Change};
use crate::panel::changes_local::{EditBaselines, real_path};

impl EditView {
    /// The session's changed files: the source of the `+N -M` counts, of `[`/`]` and of the diff.
    pub fn set_changes(&mut self, changes: Vec<Change>) {
        let before = self.change().cloned();
        let path = self.path.clone();
        self.changes = changes;
        self.index = path.as_deref().and_then(|path| self.index_of(path));
        if self.change() == before.as_ref() || self.mode != Mode::Diff {
            return;
        }
        // A file that left the list (committed, or put back) has no diff any more; the old one must not stay.
        if self.change().is_none() && self.base_index == 0 {
            self.diff = Some(Vec::new());
        } else {
            self.start_diff();
        }
    }

    /// Where the list came from: the folder its paths are relative to (the repository's top, which may be above the
    /// session's folder) and, outside a repository, the recorded contents its diffs are made from.
    pub(crate) fn set_change_source(&mut self, root: PathBuf, baselines: Option<EditBaselines>) {
        self.change_root = Some(root);
        self.baselines = baselines;
        let path = self.path.clone();
        self.index = path.as_deref().and_then(|path| self.index_of(path));
    }

    /// The folder the changed paths are relative to.
    pub(super) fn changes_root(&self) -> Option<&Path> {
        self.change_root.as_deref().or(self.repo.as_deref())
    }

    /// The `Change` the open file is, when it is a changed file.
    pub(super) fn change(&self) -> Option<&Change> {
        self.index.and_then(|index| self.changes.get(index))
    }

    /// The index in `changes` of the changed file at `path`. Whole paths are compared: `docs/README.md` is not the
    /// changed `README.md` at the top.
    pub(super) fn index_of(&self, path: &Path) -> Option<usize> {
        let root = self.changes_root()?;
        let at = |root: &Path, path: &Path| self.changes.iter().position(|c| root.join(&c.path) == path);
        if self.changes.is_empty() {
            return None;
        }
        // Else both in one spelling: the session's folder may be reached through a symlink.
        at(root, path).or_else(|| {
            let (dir, name) = (path.parent()?, path.file_name()?);
            at(&real_path(root), &real_path(dir).join(name))
        })
    }

    /// Starts a background diff of the open file, when it is one of the changed files.
    pub(super) fn start_diff(&mut self) {
        if let Some(rev) = self.base_rev().map(str::to_owned) {
            self.start_base_diff(rev);
            return;
        }
        let root = self.changes_root().map(Path::to_path_buf);
        let (Some(root), Some(change)) = (root, self.change().cloned()) else {
            return;
        };
        let baselines = self.baselines.clone();
        let id = self.job;
        let jobs = self.tx.clone();
        let _ = std::thread::Builder::new().name("edit-diff".to_owned()).spawn(move || {
            let lines = match &baselines {
                Some(baselines) => baselines.diff(&root, &change, DIFF_LINES),
                None => changes::diff(&root, &change, DIFF_LINES),
            };
            let _ = jobs.send(Reply::Diffed {
                id,
                rows: diff_rows(lines),
            });
        });
    }
}
