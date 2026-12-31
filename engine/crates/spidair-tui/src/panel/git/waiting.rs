//! What waits between the checked-out branch and its remote: the commits a push would send and the ones a pull would
//! bring, and where a push goes. Reads only, with the conventions of [`super::status`], on the tab's read thread.
//!
//! A branch *follows* its upstream when `git push` sends it there. One without an upstream does not, nor does one made
//! from `origin/main` under another name (git refuses that push), nor one whose upstream is a branch of this repository:
//! its commits are on this PC only, and the way out is to publish it under its own name.

use std::path::Path;

use super::branches::Branches;
use super::status::{self, Status, TIMEOUT};

/// Most commits listed on each side; the rest is counted in the last row.
pub(super) const LISTED: usize = 200;

/// A commit that waits, as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Commit {
    /// The full hash, which opens its diff.
    pub(super) hash: String,
    /// The abbreviated hash of the row.
    pub(super) short: String,
    /// When it was committed, in Unix seconds.
    pub(super) when: i64,
    /// The subject line.
    pub(super) subject: String,
}

/// The commits on one side, newest first: at most [`LISTED`], and how many there are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Commits {
    /// The listed ones.
    pub(super) listed: Vec<Commit>,
    /// All of them.
    pub(super) count: usize,
}

/// What `HEAD` is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Head {
    /// A branch with a commit.
    #[default]
    Branch,
    /// A branch without a commit yet.
    Unborn,
    /// A commit, no branch.
    Detached,
}

/// What waits for a push or a pull.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Waiting {
    /// The commits a push would send.
    pub(super) push: Commits,
    /// The commits a pull would bring.
    pub(super) pull: Commits,
    /// What `HEAD` is on.
    pub(super) head: Head,
    /// `git push` alone does not send this branch to its upstream (see the module docs).
    pub(super) apart: bool,
    /// Where such a branch would be published; `None` when the repository has no remote.
    pub(super) remote: Option<String>,
    /// That remote has a branch of this name already.
    pub(super) known: bool,
}

/// Reads what waits. A git call that fails leaves its side empty: the status read of the same poll reports the reason.
pub(super) fn read(status: &Status, branches: &Branches) -> Waiting {
    let repo = status.repo.as_path();
    let Some(branch) = branches.current().and_then(|index| branches.local.get(index)) else {
        let detached = status.branch == "HEAD";
        return Waiting {
            head: if detached { Head::Detached } else { Head::Unborn },
            ..Waiting::default()
        };
    };
    let follows = status.upstream.is_some() && branch.pushes && branch.upstream_remote.as_deref() != Some(".");
    let mut waiting = Waiting {
        apart: !follows,
        ..Waiting::default()
    };
    if waiting.apart {
        let remotes = status::git(repo, &["remote"], TIMEOUT).unwrap_or_default();
        let remotes: Vec<&str> = remotes.lines().map(str::trim).collect();
        let has = |name: &&str| remotes.contains(name);
        waiting.remote = branch
            .push_remote
            .as_deref()
            .filter(has)
            .or_else(|| Some("origin").filter(has))
            .or_else(|| remotes.first().copied())
            .map(str::to_owned);
        waiting.known = waiting.remote.as_ref().is_some_and(|remote| {
            let there = format!("{remote}/{}", branch.name);
            branches.remotes.iter().any(|group| group.branches.contains(&there))
        });
    }
    if status.behind > 0 {
        waiting.pull = commits(repo, &["HEAD..@{upstream}"]);
    }
    if !waiting.apart && status.ahead > 0 {
        waiting.push = commits(repo, &["@{upstream}..HEAD"]);
    } else if waiting.apart
        && let Some(remote) = &waiting.remote
    {
        waiting.push = commits(repo, &unpublished(remote).each_ref().map(String::as_str));
    }
    waiting
}

/// The revisions of the commits that no branch of `remote` has.
pub(super) fn unpublished(remote: &str) -> [String; 3] {
    ["HEAD".to_owned(), "--not".to_owned(), format!("--remotes={remote}")]
}

/// The commits of `revisions`, newest first.
fn commits(repo: &Path, revisions: &[&str]) -> Commits {
    let most = format!("--max-count={LISTED}");
    let log = [
        &["log", "--no-color", "--format=%H%x1f%h%x1f%ct%x1f%s", &most],
        revisions,
        &["--"],
    ]
    .concat();
    let listed = status::git(repo, &log, TIMEOUT).map_or_else(|_| Vec::new(), |out| parse(&out));
    let count = total_count(listed.len(), || count(repo, revisions));
    Commits { listed, count }
}

/// How many commits there are in all: a list shorter than [`LISTED`] is all of them, and no second git call is made.
fn total_count(listed: usize, count: impl FnOnce() -> Option<usize>) -> usize {
    if listed < LISTED {
        listed
    } else {
        count().unwrap_or(listed)
    }
}

/// How many commits `revisions` name.
pub(super) fn count(repo: &Path, revisions: &[&str]) -> Option<usize> {
    let args = [&["rev-list", "--count"], revisions, &["--"]].concat();
    status::git(repo, &args, TIMEOUT).ok()?.trim().parse().ok()
}

/// Parses the `%H`, `%h`, `%ct` and `%s` fields of `git log`, one commit a line.
fn parse(out: &str) -> Vec<Commit> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\u{1f}');
            Some(Commit {
                hash: fields.next()?.to_owned(),
                short: fields.next()?.to_owned(),
                when: fields.next()?.parse().ok()?,
                subject: fields.next()?.trim().to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod waiting_tests {
    use super::super::tests::{cloned_repo, git, repo, write};
    use super::super::{branches, status};
    use super::*;

    fn read_waiting(dir: &Path, tweak: impl FnOnce(&mut Status)) -> Waiting {
        let mut st = status::read(dir).expect("status");
        tweak(&mut st);
        let br = branches::read(&st.repo).expect("branches");
        read(&st, &br)
    }

    #[test]
    fn an_apart_branch_lists_the_commits_no_remote_has() {
        let (_origin, dir) = cloned_repo();
        git(dir.path(), &["checkout", "-q", "-b", "topic"]);
        write(dir.path(), "t.txt", "x\n");
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "only here"]);
        let waiting = read_waiting(dir.path(), |_| {});
        assert!(waiting.apart, "a new branch with no upstream is apart");
        assert_eq!(waiting.push.count, 1, "its commit waits: {waiting:?}");
        assert_eq!(waiting.push.listed[0].subject, "only here");
    }

    #[test]
    fn the_status_counts_guard_the_git_reads_for_ahead_and_behind() {
        // Behind: one commit on the remote, fetched.
        let (origin, dir) = cloned_repo();
        write(origin.path(), "o.txt", "o\n");
        git(origin.path(), &["add", "-A"]);
        git(origin.path(), &["commit", "-q", "-m", "theirs"]);
        git(dir.path(), &["fetch", "-q"]);
        assert_eq!(read_waiting(dir.path(), |_| {}).pull.count, 1);
        assert_eq!(
            read_waiting(dir.path(), |st| st.behind = 0).pull.count,
            0,
            "behind 0: the pull side is not read"
        );
        // Ahead: one local commit.
        let (_origin, ahead) = cloned_repo();
        write(ahead.path(), "l.txt", "l\n");
        git(ahead.path(), &["add", "-A"]);
        git(ahead.path(), &["commit", "-q", "-m", "mine"]);
        assert_eq!(read_waiting(ahead.path(), |_| {}).push.count, 1);
        assert_eq!(
            read_waiting(ahead.path(), |st| st.ahead = 0).push.count,
            0,
            "ahead 0: the push side is not read"
        );
    }

    #[test]
    fn a_short_list_needs_no_second_count() {
        assert_eq!(total_count(3, || panic!("a list shorter than LISTED is the count")), 3);
        assert_eq!(total_count(LISTED, || Some(LISTED + 5)), LISTED + 5);
        assert_eq!(total_count(LISTED, || None), LISTED);
        let d = repo();
        assert_eq!(commits(d.path(), &["HEAD"]).count, 1);
    }
}
