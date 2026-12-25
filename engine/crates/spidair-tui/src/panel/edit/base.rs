//! The diff base of the edit pane's diff and marked views (`b`): `HEAD`, the default branch (`main` or `master`) and the
//! merge-base of the branch with it. The list is read by a background job when a file opens, and the pane opens on the
//! merge-base when the worktree is clean and the branch is not the default branch, else on `HEAD`. A base other than
//! `HEAD` diffs the file against that revision, so a file the branch changed in its commits shows them even though
//! the worktree no longer differs from `HEAD`.

use std::fs;
use std::path::{Path, PathBuf};

use super::jobs::{DiffRow, Reply, diff_rows};
use super::{DIFF_LINES, EditView, Mode};
use crate::panel::changes_local::strip_verbatim;
use crate::panel::git::status::{self, TIMEOUT};
use crate::widgets::Level;

/// The default branch names, in the order they are looked for.
const DEFAULT_BRANCHES: [&str; 2] = ["main", "master"];

/// One revision the diff can compare to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Base {
    /// What the title calls it: `HEAD`, `main`, `merge-base main`.
    pub(crate) label: String,
    /// The revision git diffs against.
    pub(crate) rev: String,
}

/// The bases of one repository, `HEAD` first, and the position of the one the pane opens on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bases {
    /// The bases in cycling order.
    pub(crate) list: Vec<Base>,
    /// The index of the default base in `list`.
    pub(crate) default: usize,
}

/// The bases of the repository `dir` sits in; `None` outside a repository.
pub(crate) fn read(dir: &Path) -> Option<Bases> {
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let mut list = vec![Base {
        label: "HEAD".to_owned(),
        rev: "HEAD".to_owned(),
    }];
    let Some(name) = DEFAULT_BRANCHES.into_iter().find(|name| {
        git(
            dir,
            &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")],
        )
        .is_some()
    }) else {
        return Some(Bases { list, default: 0 });
    };
    list.push(Base {
        label: name.to_owned(),
        rev: name.to_owned(),
    });
    let mut default = 0;
    let tip = git(dir, &["rev-parse", name]);
    let merge_base = git(dir, &["merge-base", "HEAD", name]);
    if let (Some(merge_base), Some(tip)) = (merge_base, tip)
        && merge_base != tip
    {
        list.push(Base {
            label: format!("merge-base {name}"),
            rev: merge_base,
        });
        let clean = git(dir, &["status", "--porcelain"]).is_some_and(|out| out.is_empty());
        if clean && branch != name {
            default = list.len() - 1;
        }
    }
    Some(Bases { list, default })
}

/// `git` in `dir`, trimmed, when it succeeds.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    status::git(dir, args, TIMEOUT).ok().map(|out| out.trim().to_owned())
}

/// The lines of `git diff <rev>` for `file`, at most `max` (then a note of the rest); one line saying why when git
/// cannot give the diff.
pub(crate) fn diff_lines(file: &Path, rev: &str, max: usize) -> Vec<String> {
    let text = match diff_text(file, rev) {
        Ok(text) => text,
        Err(err) => return vec![format!("could not show the diff of {}: {err}", file.display())],
    };
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let total = lines.len();
    let mut shown: Vec<String> = lines.into_iter().take(max).collect();
    if total > max {
        shown.push(format!("... {} more lines not shown", total - max));
    }
    shown
}

/// The unified diff of `file` against `rev`, from the top of its repository.
fn diff_text(file: &Path, rev: &str) -> Result<String, String> {
    let file = fs::canonicalize(file).map_err(|err| err.to_string())?;
    let file = PathBuf::from(strip_verbatim(&file.to_string_lossy()));
    let dir = file.parent().unwrap_or(Path::new("."));
    let top = status::toplevel(dir)?.ok_or_else(|| "not in a git repository".to_owned())?;
    let rel = file
        .strip_prefix(&top)
        .map_err(|_| "outside the repository".to_owned())?
        .to_string_lossy()
        .replace('\\', "/");
    status::git(
        &top,
        &["diff", "--no-color", "--no-ext-diff", "-U3", rev, "--", &rel],
        TIMEOUT,
    )
}

impl EditView {
    /// The revision the diff compares to, `None` for `HEAD` (the changes the session made, as they always were).
    pub(super) fn base_rev(&self) -> Option<&str> {
        if self.base_index == 0 {
            return None;
        }
        self.bases.get(self.base_index).map(|base| base.rev.as_str())
    }

    /// The title's name for the base in use, once the bases are read and a base other than `HEAD` is chosen.
    pub(super) fn base_label(&self) -> Option<&str> {
        self.bases.get(self.base_index).map(|base| base.label.as_str())
    }

    /// Whether the open file has something to compare: a changed file, or any file once a base is chosen.
    pub(super) fn compared(&self) -> bool {
        self.index.is_some() || self.base_index > 0
    }

    /// Reads the bases of the open file's repository on a background thread; the reply opens the default base.
    pub(super) fn start_bases(&mut self) {
        let Some(dir) = self.path.as_deref().and_then(Path::parent).map(Path::to_path_buf) else {
            return;
        };
        let id = self.job;
        let jobs = self.tx.clone();
        let _ = std::thread::Builder::new()
            .name("edit-bases".to_owned())
            .spawn(move || {
                let bases = read(&dir);
                let _ = jobs.send(Reply::Bases { id, bases });
            });
    }

    /// Takes the bases a reply names: the pane moves to the default base, and a diff or marked view already open is
    /// taken again against it.
    pub(super) fn adopt_bases(&mut self, bases: Option<Bases>) -> bool {
        let Some(bases) = bases else {
            return false;
        };
        self.base_index = bases.default;
        self.bases = bases.list;
        // A file opened from the compare view is marked against that branch already: the title names it, not the
        // default base, and `b` goes on from it.
        if let Some(rev) = &self.marks_base {
            self.base_index = self.bases.iter().position(|base| &base.rev == rev).unwrap_or_else(|| {
                self.bases.push(Base {
                    label: rev.clone(),
                    rev: rev.clone(),
                });
                self.bases.len() - 1
            });
        }
        if self.base_index == 0 {
            return true;
        }
        match self.mode {
            Mode::Diff => self.start_diff(),
            Mode::Marked if self.marks_base.is_none() => {
                self.marks_base = self.base_rev().map(str::to_owned);
                self.start_marks();
            }
            _ => {}
        }
        true
    }

    /// `b` in the diff or marked view: the next base, HEAD after the last one.
    pub(super) fn cycle_base(&mut self) -> bool {
        if self.bases.is_empty() {
            self.notice = Some(("the diff base is not read yet".to_owned(), Level::Info));
            return true;
        }
        if self.bases.len() < 2 {
            self.notice = Some((
                "no default branch (main or master) to compare with".to_owned(),
                Level::Info,
            ));
            return true;
        }
        self.base_index = (self.base_index + 1) % self.bases.len();
        if let Some(label) = self.base_label() {
            self.notice = Some((format!("diff against {label}"), Level::Info));
        }
        match self.mode {
            Mode::Diff => {
                // A file the base does not change has no rows: the pane says so, not the previous base's diff.
                self.diff = None;
                self.start_diff();
            }
            Mode::Marked => {
                self.marks_base = self.base_rev().map(str::to_owned);
                self.start_marks();
            }
            _ => {}
        }
        true
    }

    /// Starts the diff against the base in use, on a thread: the rows come back as a [`Reply::Diffed`].
    pub(super) fn start_base_diff(&mut self, rev: String) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let id = self.job;
        let jobs = self.tx.clone();
        let _ = std::thread::Builder::new().name("edit-diff".to_owned()).spawn(move || {
            let rows: Vec<DiffRow> = diff_rows(diff_lines(&path, &rev, DIFF_LINES));
            let _ = jobs.send(Reply::Diffed { id, rows });
        });
    }
}
