//! The folder a command of a command line runs in, as far as the text tells.
//!
//! A literal `cd` moves it, a subshell gives it back (see `Shell::command`), and a target known only at run time makes it
//! unknown. After `cd x; ...` the `cd` may have failed: the old folder stays possible, and a rule must hold in both. After
//! `cd x && ...` it did not.

use super::{Cmd, expand_home, normalize};
use std::path::{Path, PathBuf};

/// The most folders followed at once; past it the folder counts as unknown.
const MAX_KNOWN: usize = 8;

/// Where a command may run.
#[derive(Debug, Clone, Default)]
pub(super) struct Dirs {
    known: Vec<PathBuf>,
    /// It may also run somewhere the text does not name.
    unknown: bool,
    /// Where the commands stay when a `cd` before them failed. Not possible for one that follows it with `&&`.
    stayed: Vec<PathBuf>,
    /// What `pushd` left behind, for `popd`.
    stack: Vec<(Vec<PathBuf>, bool)>,
}

impl Dirs {
    pub(super) fn at(cwd: &Path) -> Self {
        Self {
            known: vec![cwd.to_path_buf()],
            ..Self::default()
        }
    }

    /// The folders a relative path may be in; `None` when one of them is not known.
    pub(super) fn known(&self) -> Option<&[PathBuf]> {
        (!self.unknown).then_some(&self.known[..])
    }

    /// The folder this one was only left for by a `cd` that may have failed.
    pub(super) fn is_doubtful(&self, base: &Path) -> bool {
        self.known.first().is_some_and(|first| first != base)
    }

    /// The folders to read a relative secret path in: the known ones, or `cwd` when there is none.
    pub(super) fn bases(&self, cwd: &Path) -> Vec<PathBuf> {
        if self.known.is_empty() {
            vec![cwd.to_path_buf()]
        } else {
            self.known.clone()
        }
    }

    /// The paths `word` may be: empty when it, or the folder it is in, is known only at run time.
    pub(super) fn resolve(&self, word: &str, home: &Path) -> Vec<PathBuf> {
        let word = expand_home(word, home);
        if word.is_empty() || word.contains(['$', '`']) || word.starts_with('~') {
            return Vec::new();
        }
        if Path::new(&word).has_root() {
            return vec![normalize(Path::new(&word))];
        }
        let bases = self.known().unwrap_or_default();
        bases.iter().map(|base| normalize(&base.join(&word))).collect()
    }

    /// The next command runs whether or not the `cd` before it worked.
    pub(super) fn may_have_stayed(&mut self) {
        for dir in std::mem::take(&mut self.stayed) {
            if !self.known.contains(&dir) {
                self.known.push(dir);
            }
        }
        if self.known.len() > MAX_KNOWN {
            self.known.truncate(MAX_KNOWN);
            self.unknown = true;
        }
    }

    /// The commands of a nested script start where the command that runs it is: whether a `cd` before that one may have failed is
    /// decided already.
    pub(super) fn settle(&mut self) {
        self.stayed.clear();
    }

    /// These folders after a move to `target`.
    pub(super) fn moved(&self, target: &str, home: &Path) -> Self {
        let target = expand_home(target, home);
        // `-` is the folder before, `~user` another home; a glob or a variable is known only at run time.
        let dynamic = target.contains(['$', '`', '*', '?', '[', '{']) || target.starts_with(['~', '-']);
        let known = if dynamic {
            Vec::new()
        } else if Path::new(&target).has_root() {
            vec![normalize(Path::new(&target))]
        } else {
            self.known.iter().map(|dir| normalize(&dir.join(&target))).collect()
        };
        Self {
            unknown: dynamic || (self.unknown && Path::new(&target).is_relative()),
            known,
            stayed: self.stayed.clone(),
            stack: self.stack.clone(),
        }
    }

    /// `cd`, `pushd` or `popd`; `expand` puts the known variables into the target.
    pub(super) fn change(&mut self, cmd: &Cmd<'_>, home: &Path, expand: impl Fn(&str) -> String) {
        let mut stayed = std::mem::take(&mut self.stayed);
        stayed.extend(self.known.iter().cloned());
        let before = (self.known.clone(), self.unknown);
        let target = cmd.args.iter().find(|a| !a.starts_with('-') || *a == "-");
        match (cmd.head, target) {
            ("cd", None) => *self = self.moved("~", home),
            ("popd", _) => {
                (self.known, self.unknown) = self.stack.pop().unwrap_or((Vec::new(), true));
            }
            (_, Some(target)) => {
                *self = self.moved(&expand(target), home);
                if cmd.head == "pushd" {
                    self.stack.push(before);
                }
            }
            // `pushd` alone swaps the two top folders.
            _ => (self.known, self.unknown) = (Vec::new(), true),
        }
        self.stayed = stayed;
    }
}
