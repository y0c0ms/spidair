//! Conservative bash classifier for plan mode: a command is read-only only when every simple command in it is on the
//! read-only list with read-only arguments. Anything unknown is mutating.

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

/// Classifies a bash command line. Splits on `;`, `&`, `|`, `(`, `)` and newlines outside quotes, checks each piece and
/// each `$(..)`, `<(..)` or backtick substitution as a command of its own. Any `>` outside quotes is a write, except
/// the descriptor duplications and `/dev/null` targets that [`harmless_redirect`] accepts.
///
/// ```
/// use spidair_plan::{Verdict, classify_bash};
/// assert_eq!(classify_bash("git status && rg TODO src"), Verdict::ReadOnly);
/// assert!(matches!(classify_bash("ls; rm x"), Verdict::Mutating(_)));
/// ```
pub fn classify_bash(command: &str) -> Verdict {
    let scan = scan(command);
    if scan.redirect {
        return Verdict::Mutating("output redirection (>) writes a file".into());
    }
    for nested in &scan.nested {
        if let Verdict::Mutating(reason) = classify_bash(nested) {
            return Verdict::Mutating(format!("command substitution: {reason}"));
        }
    }
    for piece in &scan.pieces {
        if let Verdict::Mutating(reason) = classify_piece(piece) {
            return Verdict::Mutating(reason);
        }
    }
    Verdict::ReadOnly
}

/// What [`scan`] found: simple-command pieces, substitution bodies, and whether a `>` appeared.
#[derive(Debug, Default)]
struct Scan {
    pieces: Vec<String>,
    nested: Vec<String>,
    redirect: bool,
}

/// Splits a command line into simple-command pieces (quotes kept for `shlex`) and substitution bodies.
fn scan(cmd: &str) -> Scan {
    let chars: Vec<char> = cmd.chars().collect();
    let mut out = Scan::default();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if in_single {
            in_single = c != '\'';
            cur.push(c);
            i += 1;
            continue;
        }
        // `$(` is a substitution inside double quotes too; `<(` and `>(` are text there.
        if next == Some('(') && (c == '$' || (!in_double && matches!(c, '<' | '>'))) {
            out.redirect |= c == '>';
            let (inner, end) = paren_body(&chars, i + 1);
            out.nested.push(inner);
            cur.push('_');
            i = end;
            continue;
        }
        if c == '`' {
            let (inner, end) = backtick_body(&chars, i + 1);
            out.nested.push(inner);
            cur.push('_');
            i = end;
            continue;
        }
        if c == '>'
            && !in_double
            && let Some(end) = harmless_redirect(&chars, i)
        {
            i = end;
            continue;
        }
        // A `>` inside double quotes is text, as `;` and `|` are: `rg "->" src` writes nothing.
        if c == '>' && !in_double {
            out.redirect = true;
        }
        if c == '\\' {
            cur.push(c);
            if let Some(n) = next {
                cur.push(n);
            }
            i += 2;
            continue;
        }
        if in_double {
            in_double = c != '"';
            cur.push(c);
        } else {
            match c {
                '\'' => {
                    in_single = true;
                    cur.push(c);
                }
                '"' => {
                    in_double = true;
                    cur.push(c);
                }
                ';' | '&' | '|' | '(' | ')' | '\n' | '\r' => out.pieces.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
        i += 1;
    }
    out.pieces.push(cur);
    out
}

/// The index after a `>` at `at` when the redirection only duplicates a file descriptor (`>&2`, `2>&1`) or discards
/// its output to `/dev/null` (`>/dev/null`, `2>/dev/null`). `None` for any other target, `>>` included.
fn harmless_redirect(chars: &[char], at: usize) -> Option<usize> {
    let mut j = at + 1;
    let target_end = if chars.get(j) == Some(&'&') {
        j += 1;
        let digits = chars[j..].iter().take_while(|c| c.is_ascii_digit()).count();
        (digits > 0).then_some(j + digits)?
    } else {
        while matches!(chars.get(j), Some(' ' | '\t')) {
            j += 1;
        }
        let dev_null: Vec<char> = "/dev/null".chars().collect();
        (chars.get(j..j + dev_null.len()) == Some(dev_null.as_slice())).then_some(j + dev_null.len())?
    };
    let ends_word = chars
        .get(target_end)
        .is_none_or(|c| c.is_whitespace() || ";&|()<>".contains(*c));
    ends_word.then_some(target_end)
}

/// The text inside `(` at `open` (exclusive of the parens) and the index after the matching `)`. Unclosed: to the end.
fn paren_body(chars: &[char], open: usize) -> (String, usize) {
    let mut depth = 0usize;
    for (j, &ch) in chars.iter().enumerate().skip(open) {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return (chars[open + 1..j].iter().collect(), j + 1);
                }
            }
            _ => {}
        }
    }
    (chars[open + 1..].iter().collect(), chars.len())
}

/// The text of a backtick substitution starting after the opening backtick at `start`, and the index after the closing
/// one. Unclosed: to the end.
fn backtick_body(chars: &[char], start: usize) -> (String, usize) {
    for (j, &ch) in chars.iter().enumerate().skip(start) {
        if ch == '`' {
            return (chars[start..j].iter().collect(), j + 1);
        }
    }
    (chars[start..].iter().collect(), chars.len())
}

/// Classifies one simple command (no operators left in it).
fn classify_piece(piece: &str) -> Verdict {
    let Some(words) = shlex::split(piece) else {
        return Verdict::Mutating("unbalanced quotes: cannot check the command".into());
    };
    let argv: Vec<String> = words.into_iter().skip_while(|w| is_assignment(w)).collect();
    if argv.is_empty() {
        return Verdict::ReadOnly;
    }
    classify_argv(&argv)
}

/// `NAME=value` (a shell assignment before the command).
fn is_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Classifies a command by name and arguments.
fn classify_argv(argv: &[String]) -> Verdict {
    let name = argv[0].rsplit('/').next().unwrap_or_default();
    let rest = &argv[1..];
    match name {
        "git" => classify_git(rest),
        "find" => match rest.iter().find(|a| FIND_ACTIONS.contains(&a.as_str())) {
            Some(action) => Verdict::Mutating(format!("find {action} writes or runs commands")),
            None => Verdict::ReadOnly,
        },
        "sort"
            if rest
                .iter()
                .any(|a| writes_output(a, 'o', "--output") || a.starts_with("--compress-program")) =>
        {
            Verdict::Mutating("sort -o writes a file".into())
        }
        "uniq" if rest.iter().filter(|a| !a.starts_with('-')).count() > 1 => {
            Verdict::Mutating("uniq with an output file writes a file".into())
        }
        "date" if rest.iter().any(|a| writes_output(a, 's', "--set")) => {
            Verdict::Mutating("date --set changes the system clock".into())
        }
        "rg" if rest.iter().any(|a| a == "--pre" || a.starts_with("--pre=")) => {
            Verdict::Mutating("rg --pre runs a command".into())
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

/// True when `arg` is the long option `long` (or a prefix of it) or a short cluster containing `letter`.
fn writes_output(arg: &str, letter: char, long: &str) -> bool {
    if arg.starts_with("--") {
        return arg.starts_with(long);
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
        s if GIT_READ_ONLY.contains(&s) => !opts.iter().any(|a| a.starts_with("--output")),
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
            !GIT_BRANCH_WRITE
                .iter()
                .any(|w| w.strip_prefix("--").is_some_and(|w| long.starts_with(w)))
        } else {
            a.strip_prefix('-')
                .is_some_and(|s| !s.is_empty() && !s.contains(['d', 'D', 'm', 'M', 'c', 'C', 'f', 'u']))
        }
    })
}

/// `curl` with no option that saves a file, sends data or changes the method. A plain GET prints to stdout.
fn classify_curl(args: &[String]) -> Verdict {
    let writes = args.iter().any(|a| {
        if a.starts_with("--") {
            CURL_LONG.iter().any(|l| a.starts_with(l))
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
