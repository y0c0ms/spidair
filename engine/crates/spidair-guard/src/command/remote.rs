//! What a command does on another computer: `ssh HOST COMMAND`.
//!
//! Most of what an agent runs there is its own clean-up, and nothing is known about that computer. So the operator is asked
//! only about what nobody can take back (his choice, 28 Dec 2026): a recursive delete of a home folder, of the root or of a
//! system folder, and `git push --force`. The rest of the command is not judged, also when it cannot be read.

use super::split::{self, Stage};
use super::wrap::Valued;
use super::{Blocked, Cmd, Context, Shell, expand_home, fs, normalize, opens_shell, reads_stdin, secret};
use std::path::{Component, Path};

/// The rule of a delete on the other computer.
const DELETES: &str = "rm.remote-home-root-or-system";
/// The rules that count there.
const RULES: [&str; 2] = [DELETES, "git.push-force"];
/// The home folder of the user there, whose name is not known. A command starts in it.
const HOME: &str = "/home/~";
/// The options of `ssh` that take a value.
const SSH: Valued = Valued {
    short: "BbcDEeFIiJLlmOoPpQRSWw",
    long: &[],
};
/// The folders right under the root that belong to the system.
const SYSTEM: [&str; 21] = [
    "bin", "boot", "dev", "etc", "home", "lib", "lib32", "lib64", "libx32", "media", "mnt", "opt", "proc", "root",
    "run", "sbin", "srv", "sys", "usr", "var", "Users",
];
/// The folders in those that a computer does not run without either.
const SYSTEM_INSIDE: [&str; 15] = [
    "/etc/pam.d",
    "/etc/ssh",
    "/etc/systemd",
    "/usr/bin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/local",
    "/usr/sbin",
    "/usr/share",
    "/var/home",
    "/var/lib",
    "/var/log",
    "/var/mail",
    "/var/spool",
];
/// The arguments of `find` that leave nothing out of what it finds, and whether a value follows.
const FIND_ALL: [(&str, bool); 9] = [
    ("-delete", false),
    ("-depth", false),
    ("-ignore_readdir_race", false),
    ("-maxdepth", true),
    ("-mindepth", true),
    ("-mount", false),
    ("-print", false),
    ("-type", true),
    ("-xdev", false),
];

/// The command that `ssh` hands to the shell of the other computer: the words behind the host, with a space between them.
/// Empty when that shell reads its commands from the input.
pub(super) fn command_of(args: &[String]) -> String {
    let behind = fs::skip_opts(args, SSH);
    // Options may stand behind the host too.
    fs::skip_opts(behind.get(1..).unwrap_or_default(), SSH).join(" ")
}

/// Whether a shell in `command` reads the input that `ssh` hands on; without a command it is the one that `ssh` opens.
pub(super) fn reads_input(command: &str) -> bool {
    let reads = |stage: &Stage| {
        stage.stdin.is_empty()
            && Cmd::of(&stage.words).map_or_else(|| opens_shell(&stage.words), |cmd| reads_stdin(&cmd))
    };
    command.trim().is_empty() || split::parse(command).is_ok_and(|line| line.stages().any(reads))
}

/// The broken rules of `script` on the other computer, from its home folder on. `judged`: the commands judged so far for the call.
pub(super) fn judge(script: &str, depth: usize, judged: &mut usize) -> Vec<Blocked> {
    let cx = Context {
        cwd: HOME.into(),
        home: HOME.into(),
        child: false,
    };
    let seen = secret::Seen::default();
    let mut shell = Shell::new(script, &cx, &seen);
    shell.remote = true;
    shell.judged = *judged;
    // One that cannot be read ends here: it is not asked about.
    shell.command(script, depth, false).ok();
    *judged = shell.judged;
    shell.found
}

/// Whether a rule counts on the other computer.
pub(super) fn counts(rule: &str) -> bool {
    RULES.contains(&rule)
}

/// Blocks a recursive delete of `targets` when one of them is a home folder, the root or a system folder.
pub(super) fn delete<'a>(
    targets: impl IntoIterator<Item = &'a str>,
    sh: &Shell<'_>,
    vars: &secret::Known,
) -> Result<(), Blocked> {
    let words = targets
        .into_iter()
        .flat_map(|target| fs::expand_braces(&secret::expand(target, vars)));
    let lost = words.into_iter().find_map(|word| loses(&word, sh));
    lost.map_or(Ok(()), |what| {
        Err(Blocked {
            detail: Some(format!("It deletes {what}.")),
            ..DELETES.into()
        })
    })
}

/// What a recursive delete of `word` takes with it: `None` for anything that is no home folder, root or system folder, and for a
/// name that is known only at run time.
fn loses(word: &str, sh: &Shell<'_>) -> Option<String> {
    // `~bob` is the home folder of another user.
    let other = word
        .strip_prefix('~')
        .filter(|rest| !rest.is_empty() && !rest.starts_with('/'));
    if let Some(other) = other {
        let (_, inside) = other.split_once('/').unwrap_or((other, ""));
        let whole = inside.is_empty() || is_everything(inside);
        return whole.then(|| format!("the home folder {word}"));
    }
    let word = expand_home(word, Path::new(HOME));
    if word.contains(['$', '`', '{']) {
        return None;
    }
    if Path::new(&word).has_root() {
        return kind(&normalize(Path::new(&word)));
    }
    // After `cd x; ...` the home folder is one of them: the delete runs there when the `cd` failed.
    let bases = sh.dirs.known()?;
    bases.iter().find_map(|base| {
        let what = kind(&normalize(&base.join(&word)))?;
        Some(if sh.dirs.is_doubtful(base) {
            format!("{what} when the cd before it fails")
        } else {
            what
        })
    })
}

/// What the folder `path` is, when it is one that must stay: as the question says it.
fn kind(path: &Path) -> Option<String> {
    let names = path.components().filter_map(|part| match part {
        Component::Normal(name) => name.to_str(),
        _ => None,
    });
    let mut names: Vec<&str> = names.collect();
    // All that is in a folder is the folder.
    if names.last().is_some_and(|name| is_everything(name)) {
        names.pop();
    }
    let path = format!("/{}", names.join("/"));
    match &names[..] {
        [] => Some("everything: the root of the file system".to_owned()),
        _ if path == HOME => Some("the home folder there".to_owned()),
        ["home" | "Users"] => Some(format!("every home folder, {path}")),
        ["root"] | ["home" | "Users", _] | ["var", "home", _] => Some(format!("the home folder {path}")),
        [name] if SYSTEM.contains(name) => Some(format!("the system folder {path}")),
        _ => SYSTEM_INSIDE
            .contains(&path.as_str())
            .then(|| format!("the system folder {path}")),
    }
}

/// A glob that leaves nothing out: `*`, `.*`, `.[!.]*`.
fn is_everything(name: &str) -> bool {
    name.contains(['*', '?']) && name.chars().all(|c| "*?.[]!^".contains(c))
}

/// Blocks a `find` that deletes all it finds in such a folder. One that selects (`-name`, `-mtime`) is not asked about.
pub(super) fn find(args: &[String], sh: &Shell<'_>, vars: &secret::Known) -> Result<(), Blocked> {
    let from = args
        .iter()
        .take_while(|a| ["-H", "-L", "-P"].contains(&a.as_str()))
        .count();
    let is_root = |a: &&String| !a.starts_with(['-', '(', '!']);
    let roots: Vec<&str> = args[from..].iter().take_while(is_root).map(String::as_str).collect();
    let mut words = args[from + roots.len()..].iter().map(String::as_str);
    let mut deletes = false;
    while let Some(word) = words.next() {
        if ["-exec", "-execdir"].contains(&word) {
            let run: Vec<String> = words
                .by_ref()
                .take_while(|w| !matches!(*w, ";" | "+"))
                .map(str::to_owned)
                .collect();
            deletes |= Cmd::of(&run).is_some_and(|cmd| cmd.head == "rm");
            continue;
        }
        let Some(&(_, valued)) = FIND_ALL.iter().find(|(name, _)| *name == word) else {
            return Ok(());
        };
        deletes |= word == "-delete";
        if valued {
            words.next();
        }
    }
    match (deletes, roots.is_empty()) {
        (false, _) => Ok(()),
        (true, true) => delete(["."], sh, vars),
        (true, false) => delete(roots, sh, vars),
    }
}
