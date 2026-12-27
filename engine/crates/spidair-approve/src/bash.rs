//! The read-only classifier for shell commands. A command is read-only only when every simple command is on the
//! allowlist and none of them writes. Unknown programs, redirects, substitutions, wrappers (`sudo`, `xargs`, `env`),
//! `eval`, `sh -c` and anything unparsable are not read-only: when unsure, the answer is no.

/// Programs that never write (given the argument checks in [`args_read_only`]).
const PROGRAMS: &[&str] = &[
    "cat", "head", "tail", "ls", "grep", "rg", "find", "wc", "sort", "uniq", "cut", "tr", "echo", "printf", "pwd",
    "which", "stat", "file", "du", "df", "tree",
];
/// `git` subcommands that never write (`branch` only without a name, see [`git_read_only`]).
const GIT: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
    "branch",
];

/// The simple commands of `command`: the parts between `|`, `;`, `&` (covers `&&` and `||`) and newlines, trimmed,
/// empty parts dropped.
fn segments(command: &str) -> Vec<&str> {
    command
        .split(['|', ';', '&', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether `command` only reads: every simple command is allowlisted and none redirects or substitutes.
pub fn is_read_only(command: &str) -> bool {
    reads_only(command, false)
}

/// [`is_read_only`], where a `cd` may stand between the commands: it writes nothing. For the question about the agent's
/// own files only. Approval mode "ask" keeps asking, since `git` in another repository runs what that one configures.
pub(crate) fn is_read_only_after_cd(command: &str) -> bool {
    reads_only(command, true)
}

fn reads_only(command: &str, cd: bool) -> bool {
    if command.contains(['`', '<', '>']) || command.contains("$(") || expands(command) {
        return false;
    }
    let segs = segments(command);
    !segs.is_empty()
        && segs.iter().all(|s| {
            let moves = |tokens: &[String]| cd && tokens.first().is_some_and(|program| program == "cd");
            shlex::split(s).is_some_and(|tokens| moves(&tokens) || simple_read_only(&tokens))
        })
}

/// Whether the shell rewrites a word of `command` into something else before it runs: a variable, an ANSI-C string or a
/// brace list may become an option that writes (`sort {-o,out} in`). `$HOME` and `$PWD` are folders, and a `$` in single
/// quotes, or with no name after it (`grep 'x$'`), is text.
fn expands(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let (mut quote, mut i) = (None, 0);
    while let Some(&c) = chars.get(i) {
        let rest = &chars[i + 1..];
        match (quote, c) {
            (Some('\''), _) => quote = (c != '\'').then_some('\''),
            (_, '\\') => i += 1,
            (Some(_), '"') => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (_, '$') if !is_plain_dollar(rest, quote.is_some()) => return true,
            (None, '{')
                if rest
                    .iter()
                    .take_while(|&&c| !c.is_whitespace())
                    .any(|&c| c == ',' || c == '.') =>
            {
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Whether the `$` before `rest` is text, or a folder variable whose value is no option.
fn is_plain_dollar(rest: &[char], quoted: bool) -> bool {
    let name: String = rest
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
        .collect();
    if name == "HOME" || name == "PWD" {
        return true;
    }
    let special = |c: &char| c.is_ascii_alphanumeric() || "_{([*@#?$!-".contains(*c) || (!quoted && "'\"".contains(*c));
    !rest.first().is_some_and(special)
}

/// First words that run another program or code given to them: a grant for one would cover anything.
const LAUNCHERS: &[&str] = &[
    "!",
    "{",
    ".",
    "source",
    "eval",
    "exec",
    "command",
    "builtin",
    "coproc",
    "sudo",
    "doas",
    "su",
    "env",
    "xargs",
    "parallel",
    "nohup",
    "nice",
    "ionice",
    "timeout",
    "time",
    "stdbuf",
    "setsid",
    "watch",
    "flock",
    "chroot",
    "unshare",
    "nsenter",
    "systemd-run",
    "strace",
    "ssh",
    "find",
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "busybox",
    "pwsh",
    "powershell",
    "cmd",
    "python",
    "node",
    "bun",
    "deno",
    "perl",
    "ruby",
    "php",
    "lua",
    "awk",
    "npx",
    "uvx",
    "bunx",
];

/// The approval key pattern of a bash command: the program of its first command when it is a single simple command,
/// else the whole command text (so a grant for `ls` never covers `ls && rm`, nor one for `echo` a `echo $(rm x)` or a
/// `echo x > file`). The whole text too where the first word says little: an assignment (`A=1 cargo test`) or a
/// launcher (`sudo`, `env`, a shell or an interpreter).
pub(crate) fn pattern(command: &str) -> String {
    let segs = segments(command);
    match segs.as_slice() {
        [only] if !command.contains(['`', '<', '>']) && !command.contains("$(") => {
            let first = first_word(only);
            if says_little(&first) { command.to_owned() } else { first }
        }
        _ => command.to_owned(),
    }
}

/// Whether the first word `word` is an assignment or a launcher, also named by path or with a version (`python3.12`).
fn says_little(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or(word);
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    word.split_once('=').is_some_and(|(var, _)| !var.contains('/'))
        || LAUNCHERS.contains(&name)
        || LAUNCHERS.contains(&unversioned)
}

fn first_word(segment: &str) -> String {
    match shlex::split(segment) {
        Some(tokens) => tokens.into_iter().next().unwrap_or_default(),
        None => segment.split_whitespace().next().unwrap_or_default().to_owned(),
    }
}

fn simple_read_only(tokens: &[String]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    if args.iter().any(|a| a.contains(['>', '<'])) {
        return false;
    }
    if program == "git" {
        return git_read_only(args);
    }
    PROGRAMS.contains(&program.as_str()) && args_read_only(program, args)
}

/// Per-program argument checks: flags that write a file or run another program.
fn args_read_only(program: &str, args: &[String]) -> bool {
    let writes = args.iter().any(|a| match program {
        "find" => {
            matches!(a.as_str(), "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fls")
                || a.starts_with("-fprint")
        }
        // GNU takes a long option by any beginning that names only it, and `o` anywhere in a group of short ones.
        "sort" => {
            let group = short_flags(a).find(|c| "okStT".contains(*c));
            group == Some('o') || abbreviates(a, "--output", 3) || abbreviates(a, "--compress-program", 4)
        }
        "tree" => short_flags(a).any(|c| c == 'o' || c == 'R'),
        "file" => short_flags(a).any(|c| c == 'C') || abbreviates(a, "--compile", 4),
        "rg" => ["--pre", "--hostname-bin"].contains(&a.split('=').next().unwrap_or(a)),
        _ => false,
    });
    if writes {
        return false;
    }
    if program == "uniq" {
        // `uniq IN OUT` writes OUT
        return args.iter().filter(|a| !a.starts_with('-') || *a == "-").count() <= 1;
    }
    true
}

/// Whether `arg` is the long option `name`, also shortened to at least `least` characters, with or without a value.
fn abbreviates(arg: &str, name: &str, least: usize) -> bool {
    let written = arg.split('=').next().unwrap_or(arg);
    written.len() >= least && name.starts_with(written)
}

/// The letters of a short-flag cluster (`-aR` gives `a`, `R`); none for long flags and operands.
fn short_flags(arg: &str) -> impl Iterator<Item = char> + '_ {
    let cluster = arg
        .strip_prefix('-')
        .filter(|rest| !rest.starts_with('-'))
        .unwrap_or("");
    cluster.chars()
}

/// `git SUB ARGS`: `SUB` must be allowlisted (no global options before it); no flag that deletes, moves, copies or
/// writes to a file; `branch` with no name (listing only).
fn git_read_only(args: &[String]) -> bool {
    let Some((sub, rest)) = args.split_first() else {
        return false;
    };
    if !GIT.contains(&sub.as_str()) {
        return false;
    }
    let writes = rest.iter().any(|a| {
        a.starts_with("--output")
            || a.starts_with("--delete")
            || a.starts_with("--move")
            || a.starts_with("--copy")
            || a.starts_with("--edit-description")
            || a.starts_with("--set-upstream")
            || a.starts_with("--unset-upstream")
            || a.starts_with("--track")
            || a.starts_with("--force")
            || short_flags(a)
                .any(|c| matches!(c, 'd' | 'D' | 'm' | 'c') || (sub == "branch" && matches!(c, 'u' | 'M' | 'C')))
    });
    if writes {
        return false;
    }
    sub != "branch" || rest.iter().all(|a| a.starts_with('-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_split_on_separators() {
        assert_eq!(
            segments("a && b || c | d; e & f\ng"),
            ["a", "b", "c", "d", "e", "f", "g"]
        );
        assert_eq!(segments("  "), Vec::<&str>::new());
    }

    #[test]
    fn a_cd_is_read_only_only_where_asked_for() {
        assert!(!is_read_only("cd x && ls"));
        assert!(is_read_only_after_cd("cd x && ls"));
        assert!(is_read_only_after_cd("ls; cd x; cat a | head"));
        assert!(!is_read_only_after_cd("cd x && rm a"));
        assert!(!is_read_only_after_cd("cd x > a"));
        assert!(!is_read_only_after_cd("cdx a"));
        assert!(!is_read_only_after_cd(""));
    }

    #[test]
    fn pattern_is_program_for_single_commands_and_text_for_compound() {
        assert_eq!(pattern("cargo build --release"), "cargo");
        assert_eq!(pattern("ls -la"), "ls");
        assert_eq!(pattern("ls && rm x"), "ls && rm x");
        assert_eq!(pattern(""), "");
        assert_eq!(pattern("echo $(rm -rf build)"), "echo $(rm -rf build)");
        assert_eq!(pattern("echo x > file"), "echo x > file");
    }

    #[test]
    fn a_grant_for_a_launcher_or_behind_an_assignment_is_for_the_exact_command() {
        for command in [
            "sudo ls",
            "env ls",
            "bash x.sh",
            "/usr/bin/env ls",
            "python3 a.py",
            "python3.12 a.py",
            ". ./env.sh",
            "find . -delete",
            "xargs rm",
            "! rm x",
            "FOO=1 cargo test",
        ] {
            assert_eq!(pattern(command), command);
        }
        assert_eq!(pattern("cargo test a=b"), "cargo");
        assert_eq!(pattern("./a=b/tool x"), "./a=b/tool");
        assert_eq!(pattern("shellcheck x"), "shellcheck");
    }
}
