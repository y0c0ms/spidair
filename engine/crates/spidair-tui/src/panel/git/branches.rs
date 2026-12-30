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
    /// The remote `git push` would take it to (its own, or `remote.pushDefault`), when it is configured.
    pub(crate) push_remote: Option<String>,
    /// The remote of its upstream, `.` when that is a branch of this repository; `None` without an upstream.
    pub(crate) upstream_remote: Option<String>,
    /// Whether a plain `git push` has a place for it: not without an upstream, nor (by default) when the upstream has
    /// another name.
    pub(crate) pushes: bool,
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

    /// The remote a push of the local branch `branch` goes to: the configured one, else `origin`, else the first. Never
    /// simply the first: `fork` sorts before `origin`.
    pub(crate) fn push_remote(&self, branch: &str) -> String {
        let configured = self
            .local
            .iter()
            .find(|local| local.name == branch)
            .and_then(|local| local.push_remote.clone());
        let origin = self.remotes.iter().find(|remote| remote.name == "origin");
        configured
            .or_else(|| {
                origin
                    .or_else(|| self.remotes.first())
                    .map(|remote| remote.name.clone())
            })
            .unwrap_or_else(|| "origin".to_owned())
    }
}

/// `name` as git must be given it where it takes a revision: `refs/heads/<name>` for a local branch that a tag of the
/// same name shadows (git takes the tag for the short form); any other name (`origin/main`, a hash) as it is.
pub(crate) fn revision(repo: &Path, name: &str) -> String {
    let exists = |full: &str| status::git(repo, &["rev-parse", "--verify", "-q", full], TIMEOUT).is_ok();
    let branch = format!("refs/heads/{name}");
    if exists(&format!("refs/tags/{name}")) && exists(&branch) {
        branch
    } else {
        name.to_owned()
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
            // Not `refname:short`: it says `heads/x` when a tag is called `x` too, a name no branch verb takes.
            "--format=%(refname:lstrip=2)%09%(HEAD)%09%(upstream:track,nobracket)%09%(push:remotename)%09%(upstream:remotename)%09%(push)",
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

/// Parses the name, `HEAD`, track, push remote, upstream remote and push ref fields of a `refs/heads` call.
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
            // `.` is a branch of this repository: nothing to push to.
            let remote = |field: Option<&str>| field.map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned);
            let push_remote = remote(fields.next()).filter(|name| name != ".");
            let upstream_remote = remote(fields.next());
            let pushes = remote(fields.next()).is_some();
            Some(Branch {
                name: name.to_owned(),
                current: head == "*",
                ahead,
                behind,
                push_remote,
                upstream_remote,
                pushes,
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
