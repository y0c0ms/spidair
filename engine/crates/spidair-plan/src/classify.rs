//! Conservative bash classifier for plan mode: a command is read-only only when every simple command in it is on the
//! read-only list with read-only arguments. Anything unknown is mutating.

use spidair_bash::{Kind, Piece, Redirect, Script, Stage, SubstitutionKind, Target, Word};

/// Whether a bash command may change files or state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every simple command is on the read-only list.
    ReadOnly,
    /// Something may change files or run code; the text says what.
    Mutating(String),
}

/// Commands that are read-only with any arguments (the arguments are checked by [`classify_argv`] for the few that
/// can write: `find`, `sort`, `uniq`, `date`, `rg`).
const READ_ONLY: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "rg", "find", "pwd", "echo", "stat", "file", "which", "sort", "uniq",
    "cut", "tr", "diff", "cmp", "du", "df", "date", "printenv", "true", "false",
];

/// Commands known to change files or run code: named in the reason, same verdict as unknown commands.
const KNOWN_MUTATING: &[&str] = &[
    "rm", "mv", "cp", "mkdir", "rmdir", "touch", "chmod", "chown", "chgrp", "ln", "install", "dd", "tee", "truncate",
    "shred", "unlink", "rename", "patch", "sed", "perl", "python", "python3", "node", "ruby", "php", "sh", "bash",
    "zsh", "dash", "fish", "deno", "bun", "lua", "vi", "vim", "nvim", "nano", "emacs", "ed", "hx", "code", "xargs",
    "npm", "npx", "pnpm", "yarn", "pip", "pip3", "uv", "poetry", "cargo", "rustc", "go", "make", "cmake", "apt",
    "apt-get", "dnf", "yum", "pacman", "brew", "gem", "composer", "wget",
];

/// Commands of [`READ_ONLY`] with an option that writes or runs something: each of their arguments must be readable in the
/// text, so that none is such an option only once bash has made it.
const HAVE_WRITING_OPTIONS: &[&str] = &["find", "sort", "uniq", "git", "curl", "rg", "date", "file"];

/// Stands in a word for text that bash makes at run time: a variable, a substitution, a brace list, or a file pattern at the
/// start of a word (a file may be named `-delete`).
const RUNTIME: char = '\u{E000}';

/// Variables that hold a folder, whatever the command did before: they are kept as they are written.
const FOLDER_VARS: &[&str] = &["HOME", "PWD"];

/// `find` actions that write files or run commands.
const FIND_ACTIONS: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// `curl` options that write local files, send a body or change the method.
const CURL_LONG: &[&str] = &[
    "--output",
    "--remote-name",
    "--upload-file",
    "--request",
    "--data",
    "--form",
    "--json",
    "--cookie-jar",
    "--config",
    "--trace",
    "--dump-header",
    "--stderr",
    "--post",
    "--put",
    "--libcurl",
    "--etag-save",
    "--hsts",
    "--expand-",
];

/// `curl` short-option letters that write files or send data (`-o`, `-X`, `-d`, ...), also inside clusters (`-sO`).
const CURL_SHORT: &[char] = &['o', 'O', 'T', 'X', 'd', 'F', 'c', 'K', 'J', 'D'];

/// `git` subcommands that are read-only (their `--output` option writes a file, so it is rejected separately).
const GIT_READ_ONLY: &[&str] = &["status", "rev-parse", "ls-files", "show", "log", "diff"];

/// Long `git branch` options that create, rename, delete or change branches.
const GIT_BRANCH_WRITE: &[&str] = &[
    "--delete",
    "--move",
    "--copy",
    "--force",
    "--set-upstream",
    "--unset-upstream",
    "--edit-description",
];

/// Classifies a bash command line, read by `spidair-bash`: each simple command in it, also in groups and substitutions. A
/// redirection to a file is a write, `/dev/null` aside. What the reader is not sure about, a loop, a condition, a function, an
/// assignment and `${..}` with an operator are refused.
///
/// ```
/// use spidair_plan::{Verdict, classify_bash};
/// assert_eq!(classify_bash("git status && rg TODO src"), Verdict::ReadOnly);
/// assert!(matches!(classify_bash("ls; rm x"), Verdict::Mutating(_)));
/// ```
pub fn classify_bash(command: &str) -> Verdict {
    match spidair_bash::parse(command) {
        Ok(script) => match classify_script(&script) {
            Ok(()) => Verdict::ReadOnly,
            Err(reason) => Verdict::Mutating(reason),
        },
        Err(unread) => Verdict::Mutating(format!(
            "it holds {unread}, so it cannot be checked: write it in a simpler way"
        )),
    }
}

/// `Err`: why the script is not read-only.
fn classify_script(script: &Script) -> Result<(), String> {
    let mut stages = script.pipelines.iter().flat_map(|pipeline| &pipeline.stages);
    stages.try_for_each(classify_stage)
}

fn classify_stage(stage: &Stage) -> Result<(), String> {
    match stage.kind {
        // The commands of a group stand in the script by themselves.
        Kind::Command | Kind::Compound("(" | "{") => {}
        // `ls() { rm x; }; ls` runs the function.
        Kind::Compound("function") => return Err("a function can change what a command runs".into()),
        Kind::Compound(name) => return Err(format!("`{name}` is not on the read-only list")),
        Kind::Test => return Err("`[[` is not on the read-only list".into()),
        Kind::Arithmetic => return Err("`((` can set a variable".into()),
    }
    if !stage.redirects.iter().all(is_harmless) {
        return Err("output redirection (>) writes a file".into());
    }
    for substitution in stage.substitutions() {
        if substitution.kind == SubstitutionKind::Output {
            return Err("output redirection (>) writes a file".into());
        }
        classify_script(&substitution.script).map_err(|reason| format!("command substitution: {reason}"))?;
    }
    let argv = stage.words.iter().map(text).collect::<Result<Vec<String>, String>>()?;
    match argv.first() {
        None => Ok(()),
        // It changes what the commands after it do (`PATH=.; ls`, `GIT_EXTERNAL_DIFF=x git diff`).
        Some(word) if is_assignment(word) => {
            Err("an assignment can change what a command runs: write the value where it is used".into())
        }
        Some(_) => match classify_argv(&argv) {
            Verdict::ReadOnly => Ok(()),
            Verdict::Mutating(reason) => Err(reason),
        },
    }
}

/// Whether a redirection writes nothing: it reads, joins two descriptors (`2>&1`), or throws the output away.
fn is_harmless(redirect: &Redirect) -> bool {
    let word = match &redirect.target {
        Target::Text(_) | Target::Heredoc { .. } => return true,
        Target::Closed => return false,
        Target::Word(word) => word,
    };
    let [Piece::Text { text, quoted: false }] = &word.pieces[..] else {
        // Of what is made at run time only an input is harmless.
        return redirect.operator == "<";
    };
    match redirect.operator.as_str() {
        "<" => true,
        ">&" | "<&" => !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()),
        ">" => text == "/dev/null",
        _ => false,
    }
}

/// A word as the command gets it, with [`RUNTIME`] for what bash makes of it at run time.
fn text(word: &Word) -> Result<String, String> {
    let mut out = String::new();
    for (at, piece) in word.pieces.iter().enumerate() {
        match piece {
            Piece::Text { text, quoted } => {
                if at == 0 && !quoted && text.starts_with(['*', '?', '[']) {
                    out.push(RUNTIME);
                }
                out.push_str(text);
            }
            Piece::Variable { name, source, .. } if FOLDER_VARS.contains(&name.as_str()) => out.push_str(source),
            // The name of a pipe, whatever is written to it.
            Piece::Substitution(substitution) if substitution.kind == SubstitutionKind::Input => out.push('_'),
            Piece::Variable { .. } | Piece::Array(_) | Piece::Substitution(_) => out.push(RUNTIME),
            // `${x:=y}` sets a variable, and `${x@P}` runs what the variable holds.
            Piece::Expansion { .. } => {
                return Err("${..} with an operator cannot be checked: write the command without it".into());
            }
            Piece::Arithmetic { .. } => {
                return Err("$((..)) arithmetic cannot be checked: write the number".into());
            }
        }
    }
    if word.has_brace_list() {
        out.push(RUNTIME);
    }
    Ok(out)
}

/// `NAME=value` (a shell assignment before the command).
fn is_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Classifies a command by name and arguments.
fn classify_argv(argv: &[String]) -> Verdict {
    if argv[0].contains(RUNTIME) {
        return Verdict::Mutating("the command's name is known at run time only".into());
    }
    let name = match argv[0].rsplit_once('/') {
        None => argv[0].as_str(),
        Some(("/bin" | "/usr/bin", name)) => name,
        Some(_) => return Verdict::Mutating(format!("`{}` runs a program by its path", argv[0])),
    };
    let rest = &argv[1..];
    if HAVE_WRITING_OPTIONS.contains(&name) && rest.iter().any(|a| a.contains(RUNTIME)) {
        return Verdict::Mutating(format!(
            "an argument of `{name}` is made at run time (a variable, $(..), {{..}} or a leading *) and may be an option that writes: write it out, or as ./*"
        ));
    }
    match name {
        "git" => classify_git(rest),
        "find" => match rest.iter().find(|a| FIND_ACTIONS.contains(&a.as_str())) {
            Some(action) => Verdict::Mutating(format!("find {action} writes or runs commands")),
            None => Verdict::ReadOnly,
        },
        "sort"
            if rest
                .iter()
                .any(|a| writes_output(a, 'o', "--output") || is_long(a, "--compress-program")) =>
        {
            Verdict::Mutating("sort -o writes a file".into())
        }
        // A pattern may stand for two files, and the second is the output.
        "uniq"
            if rest.iter().filter(|a| *a == "-" || !a.starts_with('-')).count() > 1
                || rest.iter().any(|a| a.contains(['*', '?', '['])) =>
        {
            Verdict::Mutating("uniq with an output file writes a file".into())
        }
        "date" if rest.iter().any(|a| writes_output(a, 's', "--set")) => {
            Verdict::Mutating("date --set changes the system clock".into())
        }
        "rg" if rest
            .iter()
            .any(|a| a == "--pre" || a.starts_with("--pre=") || a.starts_with("--hostname-bin")) =>
        {
            Verdict::Mutating("rg --pre and --hostname-bin run a command".into())
        }
        "file" if rest.iter().any(|a| writes_output(a, 'C', "--compile")) => {
            Verdict::Mutating("file -C writes a magic file".into())
        }
        // A directory change does not mutate anything; `cd` with no argument is read-only too.
        "cd" => Verdict::ReadOnly,
        "curl" => classify_curl(rest),
        "wget" => Verdict::Mutating("wget saves downloads to disk".into()),
        _ if READ_ONLY.contains(&name) => Verdict::ReadOnly,
        _ if KNOWN_MUTATING.contains(&name) => Verdict::Mutating(format!("`{name}` may change files or run code")),
        _ => Verdict::Mutating(format!("`{name}` is not on the read-only list")),
    }
}

/// True when `arg` is the long option `long`, also shortened as GNU programs take it (`--out=f`).
fn is_long(arg: &str, long: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    name.len() > 2 && (name.starts_with(long) || long.starts_with(name))
}

/// True when `arg` is the long option `long` (see [`is_long`]) or a short cluster containing `letter`.
fn writes_output(arg: &str, letter: char, long: &str) -> bool {
    if arg.starts_with("--") {
        return is_long(arg, long);
    }
    arg.strip_prefix('-').is_some_and(|s| s.contains(letter))
}

/// `git <sub> ...`: read-only subcommands and `branch` listings. Global options before the subcommand are refused
/// except `-C <path>` and `--no-pager`, since `-c` and friends can run configured programs.
fn classify_git(args: &[String]) -> Verdict {
    let mut rest = args.iter();
    let sub = loop {
        match rest.next().map(String::as_str) {
            Some("-C") => {
                rest.next();
            }
            Some("--no-pager" | "-P") => {}
            Some(opt) if opt.starts_with('-') => {
                return Verdict::Mutating(format!("git option `{opt}` may run configured programs"));
            }
            Some(sub) => break sub,
            None => return Verdict::Mutating("git without a subcommand".into()),
        }
    };
    let opts: Vec<&str> = rest.map(String::as_str).collect();
    let read_only = match sub {
        // `--ext-diff` runs the program that the repository's own config names.
        s if GIT_READ_ONLY.contains(&s) => !opts.iter().any(|a| is_long(a, "--output") || is_long(a, "--ext-diff")),
        "branch" => branch_is_listing(&opts),
        _ => false,
    };
    if read_only {
        Verdict::ReadOnly
    } else {
        Verdict::Mutating(format!("git {sub} may change the repository"))
    }
}

/// `git branch` with only listing options: no branch name, no delete/move/copy/force/upstream change.
fn branch_is_listing(opts: &[&str]) -> bool {
    opts.iter().all(|a| {
        if let Some(long) = a.strip_prefix("--") {
            !GIT_BRANCH_WRITE.iter().any(|w| {
                w.strip_prefix("--")
                    .is_some_and(|w| long.starts_with(w) || w.starts_with(long))
            })
        } else {
            a.strip_prefix('-')
                .is_some_and(|s| !s.is_empty() && !s.contains(['d', 'D', 'm', 'M', 'c', 'C', 'f', 'u']))
        }
    })
}

/// `curl` with no option that saves a file, sends data or changes the method. A plain GET prints to stdout.
fn classify_curl(args: &[String]) -> Verdict {
    let writes = args.iter().any(|a| {
        // `-w '%output{file}'` writes a file.
        if a.contains("%output") {
            return true;
        }
        if a.starts_with("--") {
            a != "--cookie" && CURL_LONG.iter().any(|l| is_long(a, l))
        } else {
            a.strip_prefix('-')
                .is_some_and(|s| s.contains(|c| CURL_SHORT.contains(&c)))
        }
    });
    if writes {
        Verdict::Mutating("curl option saves a file, sends data or changes the method".into())
    } else {
        Verdict::ReadOnly
    }
}
