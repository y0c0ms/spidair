//! Git rules: commands that discard work or delete history (cc-safety-net `git.*`).

use super::{Check, long, short};

/// Global options that take a value (`git -C dir`, `git -c key=value`).
const VALUED: [&str; 5] = ["-c", "-C", "--git-dir", "--work-tree", "--namespace"];

/// Checks `git <args>`.
pub(super) fn check(args: &[String]) -> Check {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if VALUED.contains(&a.as_str()) { 2 } else { 1 };
    }
    let Some(sub) = args.get(i) else { return Ok(()) };
    let rest = &args[i + 1..];
    let (flags, pos) = super::Cmd {
        head: sub,
        args: rest,
        dir: None,
        script: None,
    }
    .split_opts();
    let dd = rest.iter().position(|a| a == "--");
    let before_dd = dd.map(|k| rest[..k].iter().filter(|a| !a.starts_with('-')).count());
    let o = Opts { flags, pos, before_dd };
    rule(sub, &o).map_or(Ok(()), |rule| Err(rule.into()))
}

/// Options and positional arguments of a git subcommand.
struct Opts<'a> {
    flags: Vec<&'a str>,
    pos: Vec<&'a str>,
    /// Number of positional arguments before `--`, when `--` is present.
    before_dd: Option<usize>,
}

impl Opts<'_> {
    /// A long option or a short letter.
    fn has(&self, name: &str, letter: char) -> bool {
        long(&self.flags, name) || short(&self.flags, letter)
    }
}

fn rule(sub: &str, o: &Opts<'_>) -> Option<&'static str> {
    let force = o.has("--force", 'f');
    let id = match sub {
        "reset" if long(&o.flags, "--hard") => "git.reset-hard",
        "reset" if long(&o.flags, "--merge") => "git.reset-merge",
        "checkout" => checkout(o, force)?,
        "switch" if long(&o.flags, "--discard-changes") => "git.switch-discard-changes",
        "switch" if force => "git.switch-force",
        "restore" if o.has("--worktree", 'W') => "git.restore-worktree",
        "restore" if !o.has("--staged", 'S') => "git.restore-unstaged",
        "clean" if force && !o.has("--dry-run", 'n') => "git.clean-force",
        "rm" if force && !long(&o.flags, "--cached") && !o.has("--dry-run", 'n') => "git.rm-force",
        "push" if force || o.pos.iter().any(|p| p.starts_with('+')) => "git.push-force",
        "push" if o.has("--delete", 'd') || o.pos.iter().any(|p| p.starts_with(':')) => "git.push-delete",
        "push" if long(&o.flags, "--mirror") => "git.push-mirror",
        _ => history(sub, o, force)?,
    };
    Some(id)
}

/// Rules that delete branches, stashes or worktrees.
fn history(sub: &str, o: &Opts<'_>, force: bool) -> Option<&'static str> {
    Some(match sub {
        "branch" if short(&o.flags, 'D') || (force && o.has("--delete", 'd')) => "git.branch-force-delete",
        "stash" if o.pos.first() == Some(&"drop") => "git.stash-drop",
        "stash" if o.pos.first() == Some(&"clear") => "git.stash-clear",
        "worktree" if o.pos.first() == Some(&"remove") && force => "git.worktree-remove-force",
        _ => return None,
    })
}

/// `git checkout` forms that overwrite files; switching or creating a branch is fine.
fn checkout(o: &Opts<'_>, force: bool) -> Option<&'static str> {
    let create = o.has("--orphan", 'b') || short(&o.flags, 'B');
    Some(if force {
        "git.checkout-force"
    } else if o.before_dd.is_some_and(|n| n > 0) {
        "git.checkout-ref-path"
    } else if o.before_dd.is_some() || o.pos == ["."] {
        "git.checkout-double-dash"
    } else if o.pos.len() >= 2 && !create {
        "git.checkout-ambiguous"
    } else {
        return None;
    })
}
