//! The Git tab's writes: the only place in the crate that runs git with a write verb.
//!
//! An [`Act`] is one operator keypress — stage, unstage, commit, push, pull, switch. The tab's keys build it, [`spawn`]
//! runs it on its own thread and [`Done`] comes back over a channel the view drains in its tick, so no keypress ever
//! blocks the UI thread. One write runs at a time (the view keeps a single slot for it and the button says
//! `working…`).
//!
//! Every call keeps the read conventions of [`super::status`] (`GIT_PAGER=cat`, `-c color.ui=never`,
//! `-c core.quotepath=off`, git's own environment dropped, the repository's top directory) and gets the longer timeout
//! of the two here: [`SHORT`] for the local verbs and [`LONG`] for the ones that talk to a remote.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use super::{stash, status};

/// Upper bound for a local write: add, restore, commit, switch.
pub(crate) const SHORT: Duration = Duration::from_secs(30);
/// Upper bound for a write that talks to a remote: push, pull.
pub(crate) const LONG: Duration = Duration::from_mins(2);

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
    /// `git push -u <remote> <branch>`: push a branch that is not necessarily the current one, and set its upstream.
    PushBranch {
        /// The remote the branch goes to.
        remote: String,
        /// The local branch.
        branch: String,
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
            Self::PushBranch { remote, branch } => {
                vec!["push".to_owned(), "-u".to_owned(), remote.clone(), branch.clone()]
            }
            Self::StashPush | Self::StashSwitch(_) => list(&["stash", "push", "--include-untracked"]),
            Self::StashApply(reference) => vec!["stash".to_owned(), "apply".to_owned(), reference.clone()],
            Self::StashPop(reference) => vec!["stash".to_owned(), "pop".to_owned(), reference.clone()],
            Self::StashDrop(reference) => vec!["stash".to_owned(), "drop".to_owned(), reference.clone()],
        }
    }

    /// How long the verb may take: [`LONG`] for the two that talk to a remote.
    pub(crate) fn timeout(&self) -> Duration {
        match self {
            Self::Push | Self::Pull | Self::Fetch | Self::PushBranch { .. } => LONG,
            _ => SHORT,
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
            Self::Commit { .. } => "commit",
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
    /// The verb that ran.
    pub(crate) act: Act,
    /// git's stdout, or its message as the error.
    pub(crate) result: Result<String, String>,
    /// What git wrote to stderr while it succeeded (a CRLF notice, say): shown dimmed, never as a failure.
    pub(crate) warnings: String,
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
        Act::Unstage(paths) => in_batches(paths, |batch| call(repo, &Act::Unstage(batch.to_vec()))),
        Act::Discard(paths) => in_batches(paths, |batch| call(repo, &Act::Discard(batch.to_vec()))),
        Act::Clean(paths) => in_batches(paths, |batch| call(repo, &Act::Clean(batch.to_vec()))),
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

/// Whether the repository has no commit yet.
fn unborn(repo: &Path) -> bool {
    status::git(repo, &["rev-parse", "--verify", "-q", "HEAD"], SHORT).is_err()
}

/// Stashes everything and switches to `branch`. A switch git refuses (the branch is checked out in another worktree)
/// puts the changes back: otherwise the tree reads clean and the work sits in a stash nobody asked to keep.
fn stash_and_switch(repo: &Path, branch: &str, timeout: Duration) -> Result<status::Output, String> {
    let newest = || status::git(repo, &["rev-parse", "--verify", "-q", "refs/stash"], timeout).ok();
    let before = newest();
    status::git(repo, &["stash", "push", "--include-untracked"], timeout)?;
    let stashed = newest() != before;
    status::git_output(repo, &["switch", branch], timeout).map_err(|error| {
        if !stashed || status::git(repo, &["stash", "pop", "--index"], timeout).is_ok() {
            return error;
        }
        format!("{error}\nthe changes are kept in stash@{{0}}")
    })
}

/// Stages (`cached`) or discards (`git apply -R` into the working tree) one hunk of a unified diff with `-U0`. The
/// patch is the file's header and the hunk, as [`crate::panel::edit`]'s marks write it.
///
/// # Errors
///
/// git's own message when the patch does not apply (the lines it changes are no longer there) or the verb times out.
pub(crate) fn apply_hunk(repo: &Path, patch: &str, cached: bool) -> Result<String, String> {
    let mut args = vec!["apply", "--unidiff-zero"];
    if cached {
        args.push("--cached");
    } else {
        args.push("-R");
    }
    args.push("-");
    status::git_input(repo, &args, patch, SHORT)
}

/// Runs `act` on its own thread and sends the result to `tx`; the caller keeps its loop and drains `tx` in its tick.
pub(crate) fn spawn(repo: PathBuf, act: Act, tx: Sender<Done>) {
    thread::spawn(move || {
        let done = match run_output(&repo, &act) {
            Ok(output) => Done {
                act,
                result: Ok(output.stdout),
                warnings: output.warnings,
            },
            Err(error) => Done {
                act,
                result: Err(error),
                warnings: String::new(),
            },
        };
        let _ = tx.send(done);
    });
}
