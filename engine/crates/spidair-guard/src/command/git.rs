//! Git rules: commands that discard work or delete history (cc-safety-net `git.*`).

use super::{Check, abbreviated, fs, long, secret, short};
use std::path::{Path, PathBuf};

/// Global options that take a value (`git -C dir`, `git -c key=value`).
const VALUED: [&str; 5] = ["-c", "-C", "--git-dir", "--work-tree", "--namespace"];

/// Where `git` runs: the folders it may be in (`None`: one is not known), and the known variables.
pub(super) struct At<'a> {
    pub(super) bases: Option<&'a [PathBuf]>,
    pub(super) vars: &'a secret::Known,
}

/// The index of the subcommand, past the global options.
pub(super) fn subcommand(args: &[String]) -> usize {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += if VALUED.contains(&a.as_str()) { 2 } else { 1 };
    }
    i
}

/// The folders git reads a relative path in, after its global options: `-C` moves them, and with another repository or
/// work tree they are not known.
fn folders(global: &[String], at: &At<'_>) -> Option<Vec<PathBuf>> {
    let mut bases = at.bases?.to_vec();
    let mut words = global.iter();
    while let Some(word) = words.next() {
        if word.starts_with("--git-dir") || word.starts_with("--work-tree") {
            return None;
        }
        if word == "-C" {
            let dir = secret::expand(words.next()?, at.vars);
            if dir.contains(['$', '`', '~']) {
                return None;
            }
            for base in &mut bases {
                base.push(&dir);
            }
        }
    }
    Some(bases)
}

/// Checks `git <args>`.
pub(super) fn check(args: &[String], at: &At<'_>) -> Check {
    let i = subcommand(args);
    let Some(sub) = args.get(i) else { return Ok(()) };
    let rest = &args[i + 1..];
    let (flags, pos) = super::Cmd {
        head: sub,
        args: rest,
        dir: None,
        script: None,
        more: &[],
        bare: true,
    }
    .split_opts();
    let dd = rest.iter().position(|a| a == "--");
    let before_dd = dd.map(|k| rest[..k].iter().filter(|a| !a.starts_with('-')).count());
    let o = Opts { flags, pos, before_dd };
    let found = if sub == "checkout" {
        checkout(&o, &args[..i.min(args.len())], at)
    } else {
        rule(sub, &o)
    };
    found.map_or(Ok(()), |rule| Err(rule.into()))
}

/// The command lines that git runs: after the commits of a `rebase` (`-x`, `--exec`), in each submodule (`submodule foreach`), and
/// for each step of a `bisect run`.
pub(super) fn exec_scripts(args: &[String]) -> Vec<String> {
    let i = subcommand(args);
    let words: Vec<&str> = args.iter().skip(i).map(String::as_str).collect();
    match &words[..] {
        ["rebase", ..] => rebase_scripts(args, i).into_iter().map(str::to_owned).collect(),
        // One word is a line for a shell, several are the words of the command.
        ["submodule", rest @ ..] => {
            let mut rest = rest.iter().skip_while(|a| a.starts_with('-'));
            let runs = rest.next() == Some(&"foreach");
            let command: Vec<&str> = rest.skip_while(|a| a.starts_with('-')).copied().collect();
            match &command[..] {
                [line] if runs => vec![(*line).to_owned()],
                [_, ..] if runs => vec![super::quoted(command)],
                _ => Vec::new(),
            }
        }
        ["bisect", "run", command @ ..] if !command.is_empty() => vec![super::quoted(command)],
        _ => Vec::new(),
    }
}

/// The scripts of `git rebase`, which is at `args[i]`.
fn rebase_scripts(args: &[String], i: usize) -> Vec<&str> {
    let mut scripts = Vec::new();
    let mut words = args[i..].iter();
    while let Some(word) = words.next() {
        let attached = if let Some(long) = word.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            // Git takes a long option by any beginning that names only it.
            if !(name.starts_with("ex") && "exec".starts_with(name)) {
                continue;
            }
            value
        } else {
            // The first letter of a group that takes a value ends it.
            let letters = word.strip_prefix('-').unwrap_or_default();
            let Some(at) = letters.find(['x', 's', 'X', 'C', 'S', 'r']) else {
                continue;
            };
            let Some(value) = letters[at..].strip_prefix('x') else {
                continue;
            };
            Some(value).filter(|v| !v.is_empty())
        };
        scripts.extend(attached.or_else(|| words.next().map(String::as_str)));
    }
    scripts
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
        "reset" if abbreviated(&o.flags, "--hard") => "git.reset-hard",
        "reset" if abbreviated(&o.flags, "--merge") => "git.reset-merge",
        "switch" if abbreviated(&o.flags, "--discard-changes") => "git.switch-discard-changes",
        "switch" if force => "git.switch-force",
        "restore" if o.has("--worktree", 'W') => "git.restore-worktree",
        "restore" if !o.has("--staged", 'S') => "git.restore-unstaged",
        "clean" if force && !dry_clean(&o.flags) => "git.clean-force",
        "rm" if force && !long(&o.flags, "--cached") && !o.has("--dry-run", 'n') => "git.rm-force",
        "push" if force || o.pos.iter().any(|p| p.starts_with('+')) => "git.push-force",
        "push" if o.has("--delete", 'd') || o.pos.iter().any(|p| p.starts_with(':')) => "git.push-delete",
        "push" if abbreviated(&o.flags, "--mirror") => "git.push-mirror",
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

/// `-n` of `git clean`. In a group of short options, what follows `e` is the pattern it excludes, not more options.
fn dry_clean(flags: &[&str]) -> bool {
    let mut groups = flags.iter().filter(|f| !f.starts_with("--"));
    long(flags, "--dry-run") || groups.any(|f| f.split('e').next().is_some_and(|read| read.contains('n')))
}

/// `git checkout` forms that overwrite files; switching or creating a branch is fine. `global`: the options before the
/// subcommand.
fn checkout(o: &Opts<'_>, global: &[String], at: &At<'_>) -> Option<&'static str> {
    let force = o.has("--force", 'f');
    let create = o.has("--orphan", 'b') || short(&o.flags, 'B');
    // With these, git takes no path.
    let switches = create || o.has("--detach", 'd') || o.has("--track", 't');
    let from_elsewhere = o.has("--patch", 'p') || long(&o.flags, "--pathspec-from-file");
    Some(if force {
        "git.checkout-force"
    } else if o.before_dd.is_some_and(|n| n > 0) {
        "git.checkout-ref-path"
    } else if o.before_dd.is_some() || o.pos == ["."] {
        "git.checkout-double-dash"
    } else if o.pos.len() >= 2 && !create {
        "git.checkout-ambiguous"
    } else if from_elsewhere || (!switches && names_a_path(o, global, at)) {
        "git.checkout-path"
    } else {
        return None;
    })
}

/// Whether a word of `git checkout` is, or may be, a path: what it would write over.
fn names_a_path(o: &Opts<'_>, global: &[String], at: &At<'_>) -> bool {
    let bases = folders(global, at);
    let mut words = o
        .pos
        .iter()
        .flat_map(|w| fs::expand_braces(&secret::expand(w, at.vars)));
    words.any(|word| {
        // No branch is written like this: a path, a pathspec, a glob, or a word known only at run time.
        let written = word.starts_with(['.', '/', ':', '~'])
            || word.ends_with('/')
            || word.split('/').any(|part| part == "..")
            || word.contains(['$', '`', '*', '?', '['])
            || (word.contains("{}") && !word.contains("^{}"));
        // A plain word is a path when such a file is there and no branch or tag has its name.
        let is_file = |dir: &PathBuf| dir.join(&word).symlink_metadata().is_ok() && !is_ref(dir, &word);
        written || bases.as_ref().is_none_or(|bases| bases.iter().any(is_file))
    })
}

/// Whether `name` is a branch or a tag of the repository that holds `dir`: git then reads the word as that.
fn is_ref(dir: &Path, name: &str) -> bool {
    let Some(git) = dir.ancestors().map(|d| d.join(".git")).find(|git| git.exists()) else {
        return false;
    };
    let read = |file: PathBuf| std::fs::read_to_string(file).ok();
    // A worktree has a file that names its own folder, and that one names the shared one.
    let own = read(git.clone())
        .and_then(|text| Some(git.parent()?.join(text.trim().strip_prefix("gitdir: ")?)))
        .unwrap_or_else(|| git.clone());
    let common = read(own.join("commondir")).map_or_else(|| own.clone(), |text| own.join(text.trim()));
    let refs = [format!("refs/heads/{name}"), format!("refs/tags/{name}")];
    let packed = read(common.join("packed-refs")).unwrap_or_default();
    refs.iter().any(|r| common.join(r).is_file())
        || packed.lines().any(|line| {
            line.split_once(' ')
                .is_some_and(|(_, named)| refs.iter().any(|r| r == named))
        })
}

#[cfg(test)]
mod tests {
    use super::exec_scripts;

    #[test]
    fn only_the_commands_that_git_runs_are_scripts() {
        let scripts = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
            exec_scripts(&args)
        };
        assert_eq!(scripts("submodule foreach ls"), ["ls"]);
        assert_eq!(scripts("submodule --quiet foreach --recursive ls -l"), ["'ls' '-l'"]);
        assert_eq!(scripts("bisect run ls -l"), ["'ls' '-l'"]);
        assert_eq!(scripts("rebase -x ls main"), ["ls"]);
        for line in [
            "submodule update a",
            "submodule add a b",
            "submodule",
            "submodule foreach",
            "bisect run",
            "bisect good a",
        ] {
            assert_eq!(scripts(line), Vec::<String>::new(), "{line}");
        }
    }
}
