//! The read-only classifier for shell commands. A command is read-only only when every simple command is on the
//! allowlist and none of them writes. Unknown programs, redirects, substitutions, wrappers (`sudo`, `xargs`, `env`),
//! `eval`, `sh -c` and anything unparsable are not read-only: when unsure, the answer is no.

use spidair_bash::{Kind, Piece, Stage, Word};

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
    let Ok(script) = spidair_bash::parse(command) else {
        return false;
    };
    let mut stages = script.pipelines.iter().flat_map(|pipeline| &pipeline.stages).peekable();
    let moves = |words: &[String]| cd && words.first().is_some_and(|program| program == "cd");
    stages.peek().is_some()
        && stages.all(|stage| plain_words(stage).is_some_and(|words| moves(&words) || simple_read_only(&words)))
}

/// The words of a simple command as its program gets them. `None` for a compound command, a redirection, and a word that the
/// shell makes something else of before the program runs: a variable, a substitution or a brace list may become an option
/// that writes (`sort {-o,out} in`). `$HOME` and `$PWD` are folders.
fn plain_words(stage: &Stage) -> Option<Vec<String>> {
    if stage.kind != Kind::Command || !stage.redirects.is_empty() {
        return None;
    }
    let text = |piece: &Piece| match piece {
        Piece::Text { text, .. } => Some(text.clone()),
        Piece::Variable { name, source, .. } if name == "HOME" || name == "PWD" => Some(source.clone()),
        _ => None,
    };
    let word = |word: &Word| {
        let plain = !word.has_brace_list();
        plain
            .then(|| word.pieces.iter().map(text).collect::<Option<String>>())
            .flatten()
    };
    stage.words.iter().map(word).collect()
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

/// The approval key pattern of a bash command: the program of the command when it is a single simple command, else the whole
/// command text. So a grant for `ls` never covers `ls && rm`, nor one for `echo` a `echo $(rm x)` or a `echo x > file`. The
/// whole text too where the first word says little: an assignment (`A=1 cargo test`) or a launcher (`sudo`, `env`, a shell or an
/// interpreter).
pub(crate) fn pattern(command: &str) -> String {
    let whole = || command.to_owned();
    let Ok(script) = spidair_bash::parse(command) else {
        return whole();
    };
    let [pipeline] = &script.pipelines[..] else {
        return whole();
    };
    let [stage] = &pipeline.stages[..] else { return whole() };
    let simple = stage.kind == Kind::Command && stage.redirects.is_empty() && stage.substitutions().is_empty();
    let program = stage.words.first().filter(|_| simple).and_then(Word::literal);
    // Written first and as it is: `! rm x` and `time rm x` are more than an `rm`.
    let named = program.filter(|name| command.trim_start().starts_with(name.as_str()) && !says_little(name));
    named.unwrap_or_else(whole)
}

/// Whether the first word `word` is an assignment or a launcher, also named by path or with a version (`python3.12`).
fn says_little(word: &str) -> bool {
    let name = word.rsplit('/').next().unwrap_or(word);
    let unversioned = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    word.split_once('=').is_some_and(|(var, _)| !var.contains('/'))
        || LAUNCHERS.contains(&name)
        || LAUNCHERS.contains(&unversioned)
}

fn simple_read_only(tokens: &[String]) -> bool {
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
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
        assert_eq!(pattern("grep 'a|b;c' x # it's"), "grep");
        // What a grant for `echo`, `env` or `bash` must not cover.
        for whole in [
            "echo evil >> ~/.bashrc",
            "echo `rm x`",
            "echo <(rm x)",
            "PATH=. echo hi",
            "env rm x",
            "/usr/bin/sudo ls",
            "bash x.sh",
            "/usr/bin/python3.12 x.py",
            "$CMD x",
            "e* x",
            "(ls)",
            "ls\nrm x",
            "echo 'open",
        ] {
            assert_eq!(pattern(whole), whole);
        }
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
            "time ls",
            "FOO=1 cargo test",
        ] {
            assert_eq!(pattern(command), command);
        }
        assert_eq!(pattern("cargo test a=b"), "cargo");
        assert_eq!(pattern("./a=b/tool x"), "./a=b/tool");
        assert_eq!(pattern("shellcheck x"), "shellcheck");
    }
}
