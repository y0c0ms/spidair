//! What a write did, in the operator's words: `Pushed 2 commits to origin/main`, not git's `c9148db..f98d284`. The counts
//! are read from the repository before and after the verb, on its own thread; git's words are not parsed (they follow the
//! operator's language and git's version).

use std::path::Path;

use super::act::{Act, SHORT};
use super::step::counted;
use super::{status, waiting};

/// What the tab says about the last action, above its list.
#[derive(Debug, Default)]
pub(super) struct News {
    /// What it did, in words, until the next action or until the repository moves on.
    pub(super) note: Option<String>,
    /// It left the tab on another branch: the next read names it, with the state it is in. True when the changes were
    /// stashed on the way.
    pub(super) arrived: Option<bool>,
    /// It is newer than the last read: the next read's changes are its own.
    pub(super) fresh: bool,
}

/// What the repository was before a verb that says what it changed.
#[derive(Debug, Default)]
pub(super) struct Before {
    /// `HEAD`, or the newest stash for `git stash push`.
    at: Option<String>,
    /// The upstream's name.
    upstream: Option<String>,
    /// The commits that waited for the push, or for the pull before a fetch.
    waiting: usize,
}

/// The hash `name` stands for.
fn hash(repo: &Path, name: &str) -> Option<String> {
    let out = status::git(repo, &["rev-parse", "--verify", "-q", name], SHORT).ok()?;
    Some(out.trim().to_owned())
}

/// The first seven characters of a hash.
fn short(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

impl Before {
    /// Reads what `act` needs to say later; most verbs need nothing.
    pub(super) fn of(repo: &Path, act: &Act) -> Self {
        let waits = match act {
            Act::Push => "@{upstream}..HEAD",
            Act::Pull | Act::Fetch => "HEAD..@{upstream}",
            Act::Merge(_) | Act::Rebase(_) => {
                return Self {
                    at: hash(repo, "HEAD"),
                    ..Self::default()
                };
            }
            Act::StashPush => {
                return Self {
                    at: hash(repo, "refs/stash"),
                    ..Self::default()
                };
            }
            _ => return Self::default(),
        };
        let name = ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"];
        Self {
            at: hash(repo, "HEAD"),
            upstream: status::git(repo, &name, SHORT).ok().map(|name| name.trim().to_owned()),
            waiting: waiting::count(repo, &[waits]).unwrap_or(0),
        }
    }

    /// What `act` did, once it succeeded. `None` for a verb whose result the list shows (a staged file, a commit) and for a
    /// switch, which is named with the state it arrives in.
    pub(super) fn said(&self, repo: &Path, act: &Act) -> Option<String> {
        let upstream = self.upstream.as_deref().unwrap_or("the remote");
        let commits = |count: usize| counted(count, "commit");
        Some(match act {
            Act::Push if self.waiting == 0 => format!("Nothing new to push to {upstream}"),
            Act::Push => format!("Pushed {} to {upstream}", commits(self.waiting)),
            Act::PushBranch {
                remote,
                branch,
                set_upstream: true,
            } => format!("Published {branch} to {remote}"),
            Act::PushBranch { remote, branch, .. } => format!("Pushed {branch} to {remote}"),
            Act::Pull => match self.brought(repo) {
                0 => format!("Already up to date with {upstream}"),
                count => format!("Pulled {} from {upstream}", commits(count)),
            },
            Act::Fetch => match waiting::count(repo, &["HEAD..@{upstream}"]).unwrap_or(0) {
                0 => "Fetched: nothing to pull".to_owned(),
                count if count == self.waiting => format!("Fetched: nothing newer, {} to pull", commits(count)),
                count => format!("Fetched: {} to pull", commits(count)),
            },
            Act::Merge(branch) if self.at == hash(repo, "HEAD") => format!("Nothing to merge from {branch}"),
            Act::Merge(branch) => format!("Merged {branch}"),
            Act::Rebase(branch) if self.at == hash(repo, "HEAD") => format!("Already on top of {branch}"),
            Act::Rebase(branch) => format!("Rebased onto {branch}"),
            Act::CherryPick(commit) => format!("Cherry-picked {}", short(commit)),
            Act::Revert(commit) => format!("Reverted {}", short(commit)),
            Act::Rename(from, to) => format!("Renamed {from} to {to}"),
            Act::Delete(branch) => format!("Deleted the branch {branch}"),
            Act::StashPush if self.at == hash(repo, "refs/stash") => "Nothing to stash".to_owned(),
            Act::StashPush => "Stashed the changes".to_owned(),
            Act::StashApply(_) => "Applied the stash and kept it".to_owned(),
            Act::StashPop(_) => "Applied the stash and dropped it".to_owned(),
            Act::StashDrop(_) => "Dropped the stash".to_owned(),
            Act::Init => "Made a git repository".to_owned(),
            Act::Stage(_)
            | Act::StageAll
            | Act::Unstage(_)
            | Act::UnstageAll
            | Act::Commit { .. }
            | Act::CommitAll { .. }
            | Act::Discard(_)
            | Act::Clean(_)
            | Act::Switch(_)
            | Act::StashSwitch(_)
            | Act::CreateBranch(_)
            | Act::CreateBranchAt { .. }
            | Act::SwitchDetached(_) => return None,
        })
    }

    /// How many commits `HEAD` gained.
    fn brought(&self, repo: &Path) -> usize {
        self.at
            .as_ref()
            .and_then(|before| waiting::count(repo, &[&format!("{before}..HEAD")]))
            .unwrap_or(0)
    }
}

/// Whether `act` leaves the tab on another branch or commit.
pub(super) fn moves(act: &Act) -> bool {
    matches!(
        act,
        Act::Switch(_)
            | Act::StashSwitch(_)
            | Act::CreateBranch(_)
            | Act::CreateBranchAt { .. }
            | Act::SwitchDetached(_)
    )
}

/// What of git's stderr is worth a dim note. A verb that is said in words keeps only git's warnings: the rest is its
/// progress (`To ../remote.git`, `Switched to branch 'x'`). The others keep all of it: a hook's words, a CRLF notice.
pub(super) fn notices(act: &Act, stderr: String) -> String {
    match act {
        Act::Stage(_)
        | Act::StageAll
        | Act::Unstage(_)
        | Act::UnstageAll
        | Act::Commit { .. }
        | Act::CommitAll { .. }
        | Act::Discard(_)
        | Act::Clean(_) => stderr,
        _ => stderr
            .lines()
            .filter(|line| line.trim_start().starts_with("warning:"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[cfg(test)]
mod before_tests {
    use super::super::tests::{git, repo, write};
    use super::*;

    #[test]
    fn a_stash_push_reads_the_newest_stash_and_says_when_it_stayed() {
        let dir = repo();
        write(dir.path(), "a.txt", "changed\n");
        git(dir.path(), &["stash", "push", "-q", "-m", "one"]);
        let before = Before::of(dir.path(), &Act::StashPush);
        assert_eq!(
            before.at,
            hash(dir.path(), "refs/stash"),
            "the newest stash's hash is kept"
        );
        assert!(before.at.is_some(), "a stash exists");
        assert_eq!(
            before.said(dir.path(), &Act::StashPush).as_deref(),
            Some("Nothing to stash"),
            "unchanged, nothing was stashed"
        );
        write(dir.path(), "a.txt", "changed again\n");
        git(dir.path(), &["stash", "push", "-q", "-m", "two"]);
        assert_eq!(
            before.said(dir.path(), &Act::StashPush).as_deref(),
            Some("Stashed the changes")
        );
    }
}
