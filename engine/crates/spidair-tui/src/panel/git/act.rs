//! The Git tab's writes: the only place in the crate that runs git with a write verb.
//!
//! An [`Act`] is one operator keypress — stage, unstage, commit, push, pull, switch. The tab's keys build it, [`spawn`]
//! runs it on its own thread and [`Done`] comes back over a channel the view drains in its tick, so no keypress ever
//! blocks the UI thread. One write runs at a time (the view keeps a single slot for it and the button says
//! `working…`).
//!
//! Every call keeps the read conventions of [`super::status`] (`GIT_PAGER=cat`, `-c color.ui=never`,
//! `-c core.quotepath=off`, git's own environment dropped, the repository's top directory). A write gets [`HOOKED`],
//! since it may run the repository's hooks; a fetch runs none and gets [`LONG`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use super::{branches, said, stash, status};

/// Upper bound for the small git calls around a write: a probe, one patch.
pub(crate) const SHORT: Duration = Duration::from_secs(30);
/// Upper bound for a fetch.
pub(crate) const LONG: Duration = Duration::from_mins(2);
/// Upper bound for a write that runs hooks or rewrites the tree: a hook that runs a repository's tests takes minutes.
pub(crate) const HOOKED: Duration = Duration::from_mins(10);

/// One write verb, with what it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// `git add -A -- <paths>`: stage these repository-relative paths (deletions included).
    Stage(Vec<String>),
    /// `git add -A`: stage everything.
    StageAll,
    /// `git restore --staged -- <paths>`: unstage these paths.
    Unstage(Vec<String>),
    /// `git restore --staged .`: unstage everything.
    UnstageAll,
    /// `git commit`: commit the index with the message (`--no-edit` for an amend with none), optionally amending the
    /// last commit and adding the `Signed-off-by` line.
    Commit {
        /// The message; empty only for an amend that keeps the last one.
        message: String,
        /// `--amend`: replace the last commit.
        amend: bool,
        /// `--signoff`: add the `Signed-off-by` trailer.
        signoff: bool,
    },
    /// `git add -A -- <paths>` and then the commit: nothing was staged, and the operator said yes to all of these.
    CommitAll {
        /// The changed files, as they were asked about.
        paths: Vec<String>,
        /// The message.
        message: String,
        /// `--signoff`: add the `Signed-off-by` trailer.
        signoff: bool,
    },
    /// `git fetch`: fetch every remote, without touching the branch.
    Fetch,
    /// `git init`: make the folder the tab was asked about a repository (the empty state's `I`, after its confirm).
    Init,
    /// `git restore --worktree -- <paths>`: discard the working tree's changes to these tracked paths.
    Discard(Vec<String>),
    /// `git clean -f -- <paths>`: delete these untracked files.
    Clean(Vec<String>),
    /// `git push`: push the branch to its upstream.
    Push,
    /// `git pull --ff-only`: fast-forward only, so no merge editor can ever come up.
    Pull,
    /// `git switch <branch>`: move to another local branch.
    Switch(String),
    /// `git merge --no-edit <branch>`: merge another local branch into the current one (no editor comes up).
    Merge(String),
    /// `git rebase <branch>`: put the current branch on top of another one.
    Rebase(String),
    /// `git switch -c <name>`: create a branch at HEAD and move to it.
    CreateBranch(String),
    /// `git switch -c <name> <hash>`: create a branch at a commit and move to it (the graph's `branch here`).
    CreateBranchAt {
        /// The new branch's name.
        name: String,
        /// The commit it starts at.
        hash: String,
    },
    /// `git switch --detach <hash>`: check out a commit with no branch (the graph's `checkout detached`).
    SwitchDetached(String),
    /// `git cherry-pick <hash>`: apply a commit's change onto the current branch.
    CherryPick(String),
    /// `git revert --no-edit <hash>`: a commit that undoes another (no editor comes up).
    Revert(String),
    /// `git branch -m <from> <to>`: rename a local branch.
    Rename(String, String),
    /// `git branch -d <name>`: delete a local branch (git refuses one that is not merged).
    Delete(String),
    /// `git push [-u] <remote> <branch>`: push a branch that is not necessarily the current one.
    PushBranch {
        /// The remote the branch goes to.
        remote: String,
        /// The local branch.
        branch: String,
        /// `-u`: the branch has no upstream yet, and this remote becomes it.
        set_upstream: bool,
    },
    /// `git stash push --include-untracked`: stash everything the tree holds.
    StashPush,
    /// `git stash apply <ref>`: apply a stash and keep it. The three stash verbs name the stash by its commit: its place
    /// in the list (`stash@{0}`) is another stash's once one is made or dropped, so [`run_output`] looks it up.
    StashApply(String),
    /// `git stash pop <ref>`: apply a stash and drop it.
    StashPop(String),
    /// `git stash drop <ref>`: drop a stash.
    StashDrop(String),
    /// Stashes everything and then switches to the branch: the dirty tree's "stash and switch" choice.
    StashSwitch(String),
}

impl Act {
    /// The git arguments of the verb, the subcommand first.
    pub(crate) fn args(&self) -> Vec<String> {
        let list = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>();
        match self {
            Self::Stage(paths) => [list(&["add", "-A", "--"]), paths.clone()].concat(),
            Self::StageAll => list(&["add", "-A"]),
            Self::Unstage(paths) => [list(&["restore", "--staged", "--"]), paths.clone()].concat(),
            Self::UnstageAll => list(&["restore", "--staged", "."]),
            Self::Commit {
                message,
                amend,
                signoff,
            } => {
                let mut args = list(&["commit"]);
                if *amend {
                    args.push("--amend".to_owned());
                }
                if *signoff {
                    args.push("--signoff".to_owned());
                }
                if message.is_empty() {
                    args.push("--no-edit".to_owned());
                } else {
                    args.extend(list(&["-m"]));
                    args.push(message.clone());
                }
                args
            }
            Self::CommitAll { message, signoff, .. } => Self::Commit {
                message: message.clone(),
                amend: false,
                signoff: *signoff,
            }
            .args(),
            Self::Fetch => list(&["fetch"]),
            Self::Init => list(&["init"]),
            Self::Discard(paths) => [list(&["restore", "--worktree", "--"]), paths.clone()].concat(),
            Self::Clean(paths) => [list(&["clean", "-f", "--"]), paths.clone()].concat(),
            Self::Push => list(&["push"]),
            Self::Pull => list(&["pull", "--ff-only"]),
            Self::Switch(branch) => vec!["switch".to_owned(), branch.clone()],
            Self::Merge(branch) => vec!["merge".to_owned(), "--no-edit".to_owned(), branch.clone()],
            Self::Rebase(branch) => vec!["rebase".to_owned(), branch.clone()],
            Self::CreateBranch(name) => vec!["switch".to_owned(), "-c".to_owned(), name.clone()],
            Self::CreateBranchAt { name, hash } => {
                vec!["switch".to_owned(), "-c".to_owned(), name.clone(), hash.clone()]
            }
            Self::SwitchDetached(hash) => vec!["switch".to_owned(), "--detach".to_owned(), hash.clone()],
            Self::CherryPick(hash) => vec!["cherry-pick".to_owned(), hash.clone()],
            Self::Revert(hash) => vec!["revert".to_owned(), "--no-edit".to_owned(), hash.clone()],
            Self::Rename(from, to) => vec!["branch".to_owned(), "-m".to_owned(), from.clone(), to.clone()],
            Self::Delete(name) => vec!["branch".to_owned(), "-d".to_owned(), name.clone()],
            Self::PushBranch {
                remote,
                branch,
                set_upstream,
            } => {
                let mut args = list(&["push"]);
                if *set_upstream {
                    args.push("-u".to_owned());
                }
                args.extend([remote.clone(), branch.clone()]);
                args
            }
            Self::StashPush | Self::StashSwitch(_) => list(&["stash", "push", "--include-untracked"]),
            Self::StashApply(reference) => vec!["stash".to_owned(), "apply".to_owned(), reference.clone()],
            Self::StashPop(reference) => vec!["stash".to_owned(), "pop".to_owned(), reference.clone()],
            Self::StashDrop(reference) => vec!["stash".to_owned(), "drop".to_owned(), reference.clone()],
        }
    }

    /// How long the verb may take: [`HOOKED`], and [`LONG`] for a fetch.
    pub(crate) fn timeout(&self) -> Duration {
        match self {
            Self::Fetch => LONG,
            _ => HOOKED,
        }
    }

    /// The branch name the verb takes, which must not read as an option (`-x`); `None` for verbs without one.
    pub(crate) fn branch_arg(&self) -> Option<&str> {
        match self {
            Self::Switch(name)
            | Self::Merge(name)
            | Self::Rebase(name)
            | Self::CreateBranch(name)
            | Self::CreateBranchAt { name, .. }
            | Self::Delete(name)
            | Self::StashSwitch(name)
            | Self::PushBranch { branch: name, .. } => Some(name),
            Self::Rename(_, to) => Some(to),
            _ => None,
        }
    }

    /// The verb as the red row names it (`commit`, `push`).
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Stage(_) | Self::StageAll => "add",
            Self::Unstage(_) | Self::UnstageAll | Self::Discard(_) => "restore",
            Self::Commit { .. } | Self::CommitAll { .. } => "commit",
            Self::Fetch => "fetch",
            Self::Init => "init",
            Self::Clean(_) => "clean",
            Self::Push | Self::PushBranch { .. } => "push",
            Self::Pull => "pull",
            Self::Switch(_)
            | Self::StashSwitch(_)
            | Self::CreateBranch(_)
            | Self::CreateBranchAt { .. }
            | Self::SwitchDetached(_) => "switch",
            Self::CherryPick(_) => "cherry-pick",
            Self::Revert(_) => "revert",
            Self::Merge(_) => "merge",
            Self::Rebase(_) => "rebase",
            Self::Rename(..) | Self::Delete(_) => "branch",
            Self::StashPush | Self::StashApply(_) | Self::StashPop(_) | Self::StashDrop(_) => "stash",
        }
    }
}

/// A finished write: the verb and how it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Done {
    /// The repository it ran in: what follows the write (the push after a commit) goes there, whatever the tab shows.
    pub(crate) repo: PathBuf,
    /// The verb that ran.
    pub(crate) act: Act,
    /// git's stdout, or its message as the error.
    pub(crate) result: Result<String, String>,
    /// What git wrote to stderr while it succeeded (a CRLF notice, say): shown dimmed, never as a failure.
    pub(crate) warnings: String,
    /// What the verb did, in words (`Pushed 2 commits to origin/main`); `None` where the list shows it.
    pub(crate) said: Option<String>,
}

/// Runs `act` in the repository at `repo` and blocks until it is done: the timeout of the verb at most.
///
/// # Errors
///
/// git's own message when the verb fails or times out, and a refusal for a branch name that could be read as an
/// option.
pub(crate) fn run(repo: &Path, act: &Act) -> Result<String, String> {
    run_output(repo, act).map(|output| output.stdout)
}

/// [`run`] that keeps what a successful verb wrote to stderr (see [`status::Output`]).
///
/// # Errors
///
/// The same as [`run`].
pub(crate) fn run_output(repo: &Path, act: &Act) -> Result<status::Output, String> {
    if let Some(branch) = act.branch_arg()
        && (branch.is_empty() || branch.starts_with('-'))
    {
        return Err(format!("not a branch name: {branch:?}"));
    }
    match act {
        Act::StashSwitch(branch) => stash_and_switch(repo, branch, act.timeout()),
        Act::StashApply(hash) => call(repo, &Act::StashApply(stash::reference_of(repo, hash)?)),
        Act::StashPop(hash) => call(repo, &Act::StashPop(stash::reference_of(repo, hash)?)),
        Act::StashDrop(hash) => call(repo, &Act::StashDrop(stash::reference_of(repo, hash)?)),
        // `git restore --staged` reads the last commit, which a repository without one does not have.
        Act::UnstageAll if unborn(repo) => status::git_output(repo, &["reset", "-q"], act.timeout()),
        Act::Unstage(paths) if unborn(repo) => in_batches(paths, |batch| {
            let args: Vec<&str> = ["reset", "-q", "--"]
                .into_iter()
                .chain(batch.iter().map(String::as_str))
                .collect();
            status::git_output(repo, &args, act.timeout())
        }),
        Act::Stage(paths) => in_batches(paths, |batch| call(repo, &Act::Stage(batch.to_vec()))),
        Act::CommitAll { paths, .. } => {
            let staged = in_batches(paths, |batch| call(repo, &Act::Stage(batch.to_vec())))?;
            let output = call(repo, act)?;
            let warnings = [staged.warnings, output.warnings].join("\n").trim().to_owned();
            Ok(status::Output { warnings, ..output })
        }
        Act::Unstage(paths) => in_batches(paths, |batch| call(repo, &Act::Unstage(batch.to_vec()))),
        Act::Discard(paths) => in_batches(paths, |batch| call(repo, &Act::Discard(batch.to_vec()))),
        Act::Clean(paths) => in_batches(paths, |batch| call(repo, &Act::Clean(batch.to_vec()))),
        Act::Merge(branch) => merge(repo, branch, act.timeout()),
        Act::Rebase(branch) => call(repo, &Act::Rebase(branches::revision(repo, branch))),
        Act::PushBranch {
            remote,
            branch,
            set_upstream,
        } => call(
            repo,
            &Act::PushBranch {
                remote: remote.clone(),
                branch: branches::revision(repo, branch),
                set_upstream: *set_upstream,
            },
        ),
        _ => call(repo, act),
    }
}

/// One git call with the arguments of `act`.
fn call(repo: &Path, act: &Act) -> Result<status::Output, String> {
    let args = act.args();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    status::git_output(repo, &refs, act.timeout())
}

/// The most bytes of paths one git call gets. A Windows command line holds 32,767 characters in all, a Linux one about
/// 2 MB: the group header of a folder nobody ignored yet did not start git at all ("argument list too long").
pub(super) const BATCH_BYTES: usize = if cfg!(windows) { 24_000 } else { 100_000 };

/// Runs `call` on `paths`, split so that no call gets more than [`BATCH_BYTES`]; the first failure ends it.
pub(super) fn in_batches(
    paths: &[String],
    mut call: impl FnMut(&[String]) -> Result<status::Output, String>,
) -> Result<status::Output, String> {
    let mut all = status::Output::default();
    let mut rest = paths;
    while !rest.is_empty() {
        let mut bytes = 0;
        let fits = rest
            .iter()
            .take_while(|path| {
                bytes += path.len() + 1;
                bytes <= BATCH_BYTES
            })
            .count();
        let (batch, after) = rest.split_at(fits.max(1));
        let output = call(batch)?;
        all.stdout.push_str(&output.stdout);
        if !all.warnings.is_empty() && !output.warnings.is_empty() {
            all.warnings.push('\n');
        }
        all.warnings.push_str(&output.warnings);
        rest = after;
    }
    Ok(all)
}

/// `git merge` of the local branch `branch`. A branch a tag shadows goes by its full name, which git would write into
/// the merge's subject: the subject is given then.
fn merge(repo: &Path, branch: &str, timeout: Duration) -> Result<status::Output, String> {
    let revision = branches::revision(repo, branch);
    if revision == branch {
        return call(repo, &Act::Merge(revision));
    }
    let subject = format!("Merge branch '{branch}'");
    status::git_output(repo, &["merge", "--no-edit", "-m", &subject, &revision], timeout)
}

/// Whether the repository has no commit yet.
fn unborn(repo: &Path) -> bool {
    status::git(repo, &["rev-parse", "--verify", "-q", "HEAD"], SHORT).is_err()
}

/// Stashes everything and switches to `branch`. A switch git refuses (the branch is checked out in another worktree)
/// puts the changes back: otherwise the tree reads clean and the work sits in a stash nobody asked to keep.
fn stash_and_switch(repo: &Path, branch: &str, timeout: Duration) -> Result<status::Output, String> {
    let newest = || status::git(repo, &["rev-parse", "--verify", "-q", "refs/stash"], timeout).ok();
    let before = newest();
    let pushed = status::git(repo, &["stash", "push", "--include-untracked"], timeout);
    // Also after a failed push: git can have made the stash and then failed or run out of time.
    let stashed = newest() != before;
    let switched = pushed.and_then(|_| status::git_output(repo, &["switch", branch], timeout));
    switched.map_err(|error| {
        if !stashed || status::git(repo, &["stash", "pop", "--index"], timeout).is_ok() {
            return error;
        }
        format!("{error}\nthe changes are kept in stash@{{0}}")
    })
}

/// Stages one hunk of a unified diff with `-U0` into the index. The patch is the file's header and the hunk, byte for
/// byte as git diffed them.
///
/// # Errors
///
/// git's own message when the patch does not apply (the lines it changes are no longer there) or the verb times out.
pub(crate) fn stage_hunk(repo: &Path, patch: &[u8]) -> Result<String, String> {
    apply(repo, patch, "--cached")
}

/// The lines one hunk covers: where it starts and how many it has in the working file, and how many it had before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// The first line in the working file (the line before the hunk when `new_count` is zero).
    pub(crate) new_start: usize,
    /// Lines in the working file.
    pub(crate) new_count: usize,
    /// Lines the discard puts back.
    pub(crate) old_count: usize,
}

/// Discards one hunk of the working file `rel`, and no other byte. `git apply` writes the whole file anew through the
/// repository's line end conversion, so what it wrote is compared with what was there, and put back when anything
/// outside the hunk differs.
///
/// # Errors
///
/// As [`stage_hunk`], and when the discard would change lines outside the hunk.
pub(crate) fn discard_hunk(repo: &Path, rel: &str, patch: &[u8], span: Span) -> Result<String, String> {
    let file = repo.join(rel);
    let failed = |err: io::Error| format!("{}: {err}", file.display());
    let before = fs::read(&file).map_err(failed)?;
    let out = apply(repo, patch, "-R")?;
    if only_the_hunk_changed(&before, &fs::read(&file).map_err(failed)?, span) {
        return Ok(out);
    }
    fs::write(&file, &before).map_err(failed)?;
    Err("it would change line ends in the whole file; edit the file by hand".to_owned())
}

/// Whether `after` is `before` with only the lines of `span` replaced.
fn only_the_hunk_changed(before: &[u8], after: &[u8], span: Span) -> bool {
    let lines = |bytes: &[u8]| {
        bytes
            .split_inclusive(|&byte| byte == b'\n')
            .map(<[u8]>::to_vec)
            .collect::<Vec<_>>()
    };
    let (before, after) = (lines(before), lines(after));
    let head = if span.new_count == 0 {
        span.new_start
    } else {
        span.new_start.saturating_sub(1)
    };
    let tail = head + span.new_count;
    tail <= before.len()
        && after.len() + span.new_count == before.len() + span.old_count
        && after[..head] == before[..head]
        && after[head + span.old_count..] == before[tail..]
}

/// `git apply` of `patch` with `mode` (`--cached` or `-R`). The operator's `apply.*` settings are overridden: they
/// rewrite whitespace.
fn apply(repo: &Path, patch: &[u8], mode: &str) -> Result<String, String> {
    let args = [
        "apply",
        "--unidiff-zero",
        "--whitespace=nowarn",
        "--no-ignore-whitespace",
        mode,
        "-",
    ];
    status::git_input(repo, &args, patch, SHORT)
}

/// Runs `act` on its own thread and sends the result to `tx`; the caller keeps its loop and drains `tx` in its tick.
pub(crate) fn spawn(repo: PathBuf, act: Act, tx: Sender<Done>) {
    thread::spawn(move || {
        let before = said::Before::of(&repo, &act);
        let (result, warnings, said) = match run_output(&repo, &act) {
            Ok(output) => {
                let said = before.said(&repo, &act);
                (Ok(output.stdout), said::notices(&act, output.warnings), said)
            }
            Err(error) => (Err(error), String::new(), None),
        };
        let done = Done {
            repo,
            act,
            result,
            warnings,
            said,
        };
        let _ = tx.send(done);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(new_start: usize, new_count: usize, old_count: usize) -> Span {
        Span {
            new_start,
            new_count,
            old_count,
        }
    }

    #[test]
    fn only_the_lines_of_the_hunk_may_differ_after_a_discard() {
        // A replaced line, an added one taken out, a removed one put back.
        assert!(only_the_hunk_changed(b"a\nX\nc\n", b"a\nb\nc\n", span(2, 1, 1)));
        assert!(only_the_hunk_changed(b"a\nX\nc\n", b"a\nc\n", span(2, 1, 0)));
        assert!(only_the_hunk_changed(b"a\nc\n", b"a\nb\nc\n", span(1, 0, 1)));
        // A line above or below that changed its end, one line too many, and lines that are not there.
        assert!(!only_the_hunk_changed(b"a\r\nX\nc\n", b"a\nb\nc\n", span(2, 1, 1)));
        assert!(!only_the_hunk_changed(b"a\nX\nc\r\n", b"a\nb\nc\n", span(2, 1, 1)));
        assert!(!only_the_hunk_changed(b"a\nX\nc\n", b"a\nb\nc\nd\n", span(2, 1, 1)));
        assert!(!only_the_hunk_changed(b"a\n", b"a\n", span(3, 1, 1)));
    }

    #[test]
    fn a_write_that_runs_hooks_has_minutes_and_a_fetch_two() {
        let commit = Act::Commit {
            message: "m".to_owned(),
            amend: false,
            signoff: false,
        };
        assert_eq!(commit.timeout(), Duration::from_mins(10));
        assert_eq!(Act::Push.timeout(), Duration::from_mins(10));
        assert_eq!(Act::Fetch.timeout(), Duration::from_mins(2));
    }
}
