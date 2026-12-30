//! The Git tab's branches: every local branch with the `*` of the current one and its ahead/behind, and the remote
//! branches grouped under their remote (`▸ origin (3)`, collapsed until the operator expands it).
//!
//! Reads only, on the same conventions as [`super::status`]: one `for-each-ref` per kind, in the repository's top
//! directory, with the pager and the colours off.

use std::path::Path;

use super::status::{self, TIMEOUT};

/// One local branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Branch {
    /// The branch name (`main`, `feat/edit-view`).
    pub(crate) name: String,
    /// Whether this is the branch `HEAD` is on.
    pub(crate) current: bool,
    /// Commits ahead of its upstream.
    pub(crate) ahead: u32,
    /// Commits behind its upstream.
    pub(crate) behind: u32,
}

/// The remote branches of one remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Remote {
    /// The remote's name (`origin`).
    pub(crate) name: String,
    /// The branch names as git prints them (`origin/main`), sorted.
    pub(crate) branches: Vec<String>,
}

/// Every branch the tab lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Branches {
    /// The local branches, in `for-each-ref` order (by name).
    pub(crate) local: Vec<Branch>,
    /// The remotes that have branches, in the order they are first seen.
    pub(crate) remotes: Vec<Remote>,
}

impl Branches {
    /// The index of the current branch in [`Branches::local`].
    pub(crate) fn current(&self) -> Option<usize> {
        self.local.iter().position(|branch| branch.current)
    }

    /// The first remote, the one the local branches track by convention (`origin`).
    pub(crate) fn first_remote(&self) -> Option<&Remote> {
        self.remotes.first()
    }
}

/// Reads the branches of the repository at `repo` (its top directory).
///
/// # Errors
///
/// When git fails or times out; a repository without local branches reads as an empty list.
pub(crate) fn read(repo: &Path) -> Result<Branches, String> {
    let local = status::git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(HEAD)%09%(upstream:track,nobracket)",
            "refs/heads",
        ],
        TIMEOUT,
    )?;
    let remote = status::git(
        repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/remotes"],
        TIMEOUT,
    )
    .unwrap_or_default();
    Ok(Branches {
        local: parse_branches(&local),
        remotes: parse_remotes(&remote),
    })
}

/// Parses the `%(refname:short)\t%(HEAD)\t%(upstream:track)` output of a `refs/heads` call.
///
/// A `*` in the second field marks the current branch; the third field is git's `ahead 2, behind 0`, `behind 1`,
/// `gone` or empty (no upstream).
pub(crate) fn parse_branches(out: &str) -> Vec<Branch> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let head = fields.next().unwrap_or("").trim();
            let track = fields.next().unwrap_or("");
            let (ahead, behind) = parse_track(track);
            Some(Branch {
                name: name.to_owned(),
                current: head == "*",
                ahead,
                behind,
            })
        })
        .collect()
}

/// The `(ahead, behind)` of a `%(upstream:track,nobracket)` value.
pub(crate) fn parse_track(track: &str) -> (u32, u32) {
    let mut ahead = 0;
    let mut behind = 0;
    let mut words = track.split_whitespace();
    while let Some(word) = words.next() {
        let count = words
            .next()
            .and_then(|n| n.trim_end_matches(',').parse().ok())
            .unwrap_or(0);
        match word {
            "ahead" => ahead = count,
            "behind" => behind = count,
            _ => {}
        }
    }
    (ahead, behind)
}

/// Parses the short names of a `refs/remotes` call into one group per remote.
///
/// The remote's own `HEAD` (`origin/HEAD`, printed as `origin`) is skipped, and so is a name with no `<remote>/`
/// prefix; the groups keep the order the names come in and their branches are sorted.
pub(crate) fn parse_remotes(out: &str) -> Vec<Remote> {
    let mut remotes: Vec<Remote> = Vec::new();
    for line in out.lines() {
        let name = line.trim();
        let Some((remote, branch)) = name.split_once('/') else {
            continue;
        };
        if remote.is_empty() || branch.is_empty() || branch == "HEAD" {
            continue;
        }
        match remotes.iter_mut().find(|group| group.name == remote) {
            Some(group) => group.branches.push(name.to_owned()),
            None => remotes.push(Remote {
                name: remote.to_owned(),
                branches: vec![name.to_owned()],
            }),
        }
    }
    for remote in &mut remotes {
        remote.branches.sort();
    }
    remotes
}
