//! Wrappers: commands that run the rest of their words (`sudo`, `env`, `timeout`), and how to find the command behind them.

use super::{base_name, is_assign, strs};

/// The options of a command that take a value: the short letters, and the long names without their dashes.
#[derive(Clone, Copy)]
pub(super) struct Valued {
    pub(super) short: &'static str,
    pub(super) long: &'static [&'static str],
}

impl Valued {
    /// An option word as (its letter or long name, the value attached to it, whether the next word is its value). In a
    /// group (`-Eu root`) the first letter that takes a value ends the group.
    pub(super) fn read(self, word: &str) -> (&str, Option<&str>, bool) {
        if let Some(long) = word.strip_prefix("--") {
            return match long.split_once('=') {
                Some((name, value)) => (name, Some(value), false),
                None => (long, None, self.long.contains(&long)),
            };
        }
        let letters = word.strip_prefix('-').unwrap_or(word);
        let Some((at, c)) = letters.char_indices().find(|&(_, c)| self.short.contains(c)) else {
            return (letters, None, false);
        };
        let rest = &letters[at + c.len_utf8()..];
        (
            &letters[at..][..c.len_utf8()],
            Some(rest).filter(|r| !r.is_empty()),
            rest.is_empty(),
        )
    }
}

/// The options with a value of a wrapper: a command that runs the rest of its words. `None`: not a wrapper.
fn wrapper(name: &str) -> Option<Valued> {
    let (short, long): (&str, &[&str]) = match name {
        "sudo" | "doas" => (
            "CDghpRrTtUu",
            &[
                "chdir",
                "chroot",
                "close-from",
                "command-timeout",
                "group",
                "host",
                "other-user",
                "prompt",
                "role",
                "type",
                "user",
            ],
        ),
        "timeout" => ("ks", &["kill-after", "signal"]),
        "nice" => ("n", &["adjustment"]),
        "ionice" => ("cnpPu", &["class", "classdata", "pid", "pgid", "uid"]),
        "env" => ("CSu", &["chdir", "split-string", "unset"]),
        "exec" => ("a", &[]),
        "time" => ("fo", &["format", "output"]),
        "stdbuf" => ("eio", &["error", "input", "output"]),
        "flock" => ("cEw", &["command", "conflict-exit-code", "timeout", "wait"]),
        "chroot" => ("", &["groups", "userspec"]),
        "chrt" => ("DPT", &["sched-deadline", "sched-period", "sched-runtime"]),
        "strace" => ("abeEIoOpPsSuUX", &["output", "attach", "env", "trace", "user"]),
        "setsid" | "command" | "builtin" | "nohup" | "taskset" | "busybox" | "chronic" | "fakeroot" | "prlimit"
        | "unbuffer" | "valgrind" => ("", &[]),
        _ => return rare_wrapper(name),
    };
    Some(Valued { short, long })
}

/// [`wrapper`] for the ones that are seen less.
fn rare_wrapper(name: &str) -> Option<Valued> {
    let (short, long): (&str, &[&str]) = match name {
        "systemd-run" => (
            "EHMpu",
            &[
                "description",
                "gid",
                "host",
                "machine",
                "nice",
                "on-active",
                "on-boot",
                "on-calendar",
                "on-startup",
                "on-unit-active",
                "on-unit-inactive",
                "property",
                "service-type",
                "setenv",
                "slice",
                "uid",
                "unit",
                "working-directory",
            ],
        ),
        "unshare" => ("GRSw", &["root", "setgid", "setuid", "wd"]),
        "nsenter" => ("GSt", &["setgid", "setuid", "target"]),
        "watch" => ("nq", &["equexit", "interval"]),
        "su" => (
            "cgGsuw",
            &[
                "command",
                "group",
                "session-command",
                "shell",
                "supp-group",
                "user",
                "whitelist-environment",
            ],
        ),
        "script" => (
            "cBEImoTO",
            &[
                "command",
                "echo",
                "log-in",
                "log-io",
                "log-out",
                "log-timing",
                "logging-format",
                "output-limit",
            ],
        ),
        "systemd-inhibit" => ("", &["mode", "what", "who", "why"]),
        "xvfb-run" => (
            "efnpsw",
            &[
                "auth-file",
                "error-file",
                "server-args",
                "server-num",
                "wait",
                "xauth-protocol",
            ],
        ),
        "numactl" => (
            "CNPmpiw",
            &["cpunodebind", "interleave", "membind", "physcpubind", "preferred"],
        ),
        "runuser" => (
            "cgGsuw",
            &["command", "group", "session-command", "shell", "supp-group", "user"],
        ),
        "pkexec" => ("", &["user"]),
        "setpriv" => ("", &["egid", "euid", "groups", "regid", "reuid", "rgid", "ruid"]),
        "caffeinate" => ("tw", &[]),
        "dbus-run-session" => ("", &["config-file", "dbus-daemon"]),
        _ => return None,
    };
    Some(Valued { short, long })
}

/// Programs that run a command in the environment of a project with `run`, and the options with a value in front of the command.
const PROJECT_RUNNERS: [&str; 4] = ["uv", "poetry", "pipenv", "pdm"];
const PROJECT_OPTIONS: Valued = Valued {
    short: "pwP",
    long: &[
        "directory",
        "extra",
        "group",
        "index",
        "only-group",
        "package",
        "project",
        "python",
        "with",
        "with-editable",
        "with-requirements",
    ],
};

/// The command word of a simple command, and what the wrappers in front of it say about it (see [`super::Cmd`]).
#[derive(Default)]
pub(super) struct Located<'a> {
    pub(super) at: usize,
    pub(super) dir: Option<&'a str>,
    pub(super) script: Option<&'a str>,
    pub(super) more: &'a [String],
}

/// Finds the command word. `env` with no command (a dump) is the command itself, and so is a wrapper that takes its
/// command as one string.
pub(super) fn locate(words: &[String]) -> Option<Located<'_>> {
    let mut found = Located::default();
    let (mut i, mut env_at) = (0, None);
    while let Some(w) = words.get(i) {
        if is_assign(w) {
            i += 1;
            continue;
        }
        let name = base_name(w);
        // `uv run python -`, but not with a file that it reads itself (`--env-file`).
        let runs = words.get(i + 1).is_some_and(|word| word == "run") && PROJECT_RUNNERS.contains(&name);
        if runs && !words.iter().any(|word| word.starts_with("--env-file")) {
            i = wrapper_options(words, i + 2, name, PROJECT_OPTIONS, &mut found);
            continue;
        }
        let Some(valued) = wrapper(name) else {
            found.at = i;
            return Some(found);
        };
        let wrapper_at = i;
        if name == "env" {
            env_at = Some(i);
        }
        i = wrapper_options(words, i + 1, name, valued, &mut found);
        // `watch` gives its words to a shell.
        if let Some(text) = words.get(i).filter(|text| name == "watch" && text.contains(' ')) {
            found.script = Some(text);
        }
        // The word before the command: a duration, a lock file, a new root. `flock FILE -c STRING` has options after it.
        let of_user = |word: &String| word.starts_with("-u") || word.starts_with("--user");
        let names_user = name == "runuser" && !words[wrapper_at..i].iter().any(of_user);
        if names_user
            || matches!(
                name,
                "timeout" | "flock" | "chroot" | "chrt" | "taskset" | "su" | "script"
            )
        {
            i += 1;
            if matches!(name, "flock" | "su" | "runuser" | "script") {
                i = wrapper_options(words, i, name, valued, &mut found);
            }
        }
        if found.script.is_some() {
            if name == "env" {
                found.more = words.get(i..).unwrap_or_default();
            }
            found.at = wrapper_at;
            return Some(found);
        }
    }
    found.at = env_at?;
    Some(found)
}

/// Passes over the options of the wrapper `name` from `words[i]` on (a `-` alone is one: `env - CMD` is `env -i CMD`), noting
/// a folder and a command string; the index after them.
fn wrapper_options<'a>(
    words: &'a [String],
    mut i: usize,
    name: &str,
    valued: Valued,
    found: &mut Located<'a>,
) -> usize {
    while let Some(word) = words.get(i).filter(|a| a.starts_with('-')) {
        i += 1;
        if word == "--" {
            break;
        }
        let (option, attached, takes_next) = valued.read(word);
        let mut value = attached;
        if takes_next {
            value = words.get(i).map(String::as_str);
            i += 1;
        }
        match (name, option) {
            ("sudo" | "doas", "D" | "chdir") | ("env", "C" | "chdir") => found.dir = value,
            ("env", "S" | "split-string") => {
                // The words of the string come first, and what follows is read behind them: options too.
                found.script = value;
                break;
            }
            ("flock" | "su" | "runuser" | "script", "c" | "command") => found.script = value,
            _ => {}
        }
    }
    i
}

/// Whether the words are a wrapper that starts a shell when it gets no command: `sudo -i`, `su bob`.
pub(super) fn opens_shell(words: &[String]) -> bool {
    let mut words = strs(words).skip_while(|word| is_assign(word)).map(base_name);
    words.any(|word| {
        matches!(
            word,
            "su" | "sudo" | "doas" | "runuser" | "chroot" | "unshare" | "nsenter"
        )
    })
}
