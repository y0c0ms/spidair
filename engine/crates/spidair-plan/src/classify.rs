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

/// Commands of [`READ_ONLY`] with an option that writes or runs something: each of their arguments must be readable in the
/// text, so that none is such an option only once bash has made it.
const HAVE_WRITING_OPTIONS: &[&str] = &["find", "sort", "uniq", "git", "curl", "rg", "date", "file"];

/// Stands in a [`Scan`]'s piece for text that bash makes at run time: a variable, a substitution, a brace list, or a file
/// pattern at the start of a word (a file may be named `-delete`).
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

/// Classifies a bash command line. Splits on `;`, `&`, `|`, `(`, `)` and newlines outside quotes, checks each piece and
/// each `$(..)`, `<(..)` or backtick substitution as a command of its own. Any `>` outside quotes is a write, except
/// the descriptor duplications and `/dev/null` targets that [`harmless_redirect`] accepts. A comment is skipped as bash skips
/// it. What the scan does not model (`$'..'`, a here-document, `${..}` with an operator, an assignment) is refused: read
/// otherwise than bash reads it, it would hide the command behind it.
///
/// ```
/// use spidair_plan::{Verdict, classify_bash};
/// assert_eq!(classify_bash("git status && rg TODO src"), Verdict::ReadOnly);
/// assert!(matches!(classify_bash("ls; rm x"), Verdict::Mutating(_)));
/// ```
pub fn classify_bash(command: &str) -> Verdict {
    let scan = scan(command);
    if let Some(what) = scan.unmodelled {
        return Verdict::Mutating(format!("{what} cannot be checked: write the command without it"));
    }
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
    /// A construct the scan does not read as bash does.
    unmodelled: Option<&'static str>,
}

/// What a `$` at the cursor is, and the index after it.
enum Dollar {
    /// Text: a lone `$`, or a variable of [`FOLDER_VARS`].
    Text(usize),
    /// A value known at run time only.
    Runtime(usize),
    /// Not modelled.
    Refused(&'static str),
}

/// Reads the `$` at `at` (not one of `$(`, which the scan takes itself).
fn dollar(chars: &[char], at: usize, in_double: bool) -> Dollar {
    let name_end = |from: usize| {
        let len = chars[from..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
            .count();
        from + len
    };
    let variable = |from: usize, end: usize| {
        let name: String = chars[from..end].iter().collect();
        if FOLDER_VARS.contains(&name.as_str()) {
            Dollar::Text(end)
        } else {
            Dollar::Runtime(end)
        }
    };
    match chars.get(at + 1) {
        Some('\'' | '"') if !in_double => Dollar::Refused("$'..' quoting"),
        Some('[') => Dollar::Refused("$[..] arithmetic"),
        Some('{') => {
            // The closing brace is left to the scan, as text of the same word.
            let end = name_end(at + 2);
            if chars.get(end) == Some(&'}') {
                variable(at + 2, end)
            } else {
                Dollar::Refused("${..} with an operator")
            }
        }
        Some(c) if c.is_ascii_digit() || "?$!#@*-".contains(*c) => Dollar::Runtime(at + 2),
        Some(c) if c.is_ascii_alphabetic() || *c == '_' => variable(at + 1, name_end(at + 1)),
        _ => Dollar::Text(at + 1),
    }
}

/// `{}` and `@{1}` are text; any other brace may be a list, which bash turns into words.
fn is_literal_brace(chars: &[char], at: usize) -> bool {
    let word = |c: &&char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let end = at + 1 + chars[at + 1..].iter().take_while(word).count();
    chars.get(end) == Some(&'}')
}

/// Splits a command line into simple-command pieces (quotes kept for `shlex`) and substitution bodies.
fn scan(cmd: &str) -> Scan {
    let mut scanner = Scanner {
        chars: cmd.chars().collect(),
        at: 0,
        in_double: false,
        word_start: true,
        cur: String::new(),
        out: Scan::default(),
    };
    while scanner.at < scanner.chars.len() && scanner.out.unmodelled.is_none() {
        scanner.step();
    }
    scanner.end_piece();
    scanner.out
}

/// The scan behind [`scan`].
struct Scanner {
    chars: Vec<char>,
    at: usize,
    in_double: bool,
    /// The next character starts a word (bash then reads a `#` as a comment).
    word_start: bool,
    /// The piece so far.
    cur: String,
    out: Scan,
}

impl Scanner {
    fn next(&self) -> Option<char> {
        self.chars.get(self.at + 1).copied()
    }

    fn end_piece(&mut self) {
        self.out.pieces.push(std::mem::take(&mut self.cur));
    }

    /// Takes `text` into the piece and goes on at `end`.
    fn take(&mut self, text: char, end: usize) {
        self.cur.push(text);
        self.at = end;
    }

    /// Reads what is at the cursor.
    fn step(&mut self) {
        let c = self.chars[self.at];
        let starts_word = std::mem::replace(&mut self.word_start, false);
        // Quotes, escapes and what bash makes of a `$` come first: they mean the same in double quotes.
        if self.escape(c, starts_word) || self.substitution(c) || self.variable(c) {
            return;
        }
        if self.in_double {
            // A `>` inside double quotes is text, as `;` and `|` are: `rg "->" src` writes nothing.
            self.in_double = c != '"';
            return self.take(c, self.at + 1);
        }
        match c {
            '\'' => self.single_quoted(),
            '#' if starts_word => {
                let comment = self.chars[self.at..].iter().take_while(|c| **c != '\n');
                self.at += comment.count();
                self.word_start = true;
            }
            '<' if self.next() == Some('<') => self.here_string(),
            '>' => self.redirect(),
            ';' | '&' | '|' | '(' | ')' | '\n' | '\r' => {
                self.word_start = true;
                self.end_piece();
                self.at += 1;
            }
            '{' if !is_literal_brace(&self.chars, self.at) => self.take(RUNTIME, self.at + 1),
            _ => {
                if starts_word && matches!(c, '*' | '?' | '[') {
                    self.cur.push(RUNTIME);
                }
                self.in_double = c == '"';
                self.word_start = matches!(c, ' ' | '\t');
                self.take(c, self.at + 1);
            }
        }
    }

    /// A backslash and the character it keeps from bash. At a line's end it joins the lines: the word goes on.
    fn escape(&mut self, c: char, starts_word: bool) -> bool {
        if c != '\\' {
            return false;
        }
        match self.next() {
            Some('\n') => self.word_start = starts_word,
            next => self.cur.extend([Some(c), next].into_iter().flatten()),
        }
        self.at += 2;
        true
    }

    /// `$(..)`, `<(..)`, `>(..)` and backticks. `$(` is a substitution inside double quotes too; `<(` and `>(` are text there.
    fn substitution(&mut self, c: char) -> bool {
        let opens = self.next() == Some('(') && (c == '$' || (!self.in_double && matches!(c, '<' | '>')));
        let (inner, end) = match c {
            '`' => backtick_body(&self.chars, self.at + 1),
            _ if opens => paren_body(&self.chars, self.at + 2),
            _ => return false,
        };
        self.out.redirect |= c == '>';
        self.out.nested.push(inner);
        // A process substitution is a path (`/dev/fd/63`), whatever the command in it prints.
        self.take(if matches!(c, '<' | '>') { '_' } else { RUNTIME }, end);
        true
    }

    fn variable(&mut self, c: char) -> bool {
        if c != '$' {
            return false;
        }
        match dollar(&self.chars, self.at, self.in_double) {
            Dollar::Text(end) => {
                self.cur.extend(&self.chars[self.at..end]);
                self.at = end;
            }
            Dollar::Runtime(end) => self.take(RUNTIME, end),
            Dollar::Refused(what) => self.out.unmodelled = Some(what),
        }
        true
    }

    /// To the closing quote, or to the end: `shlex` then refuses the piece.
    fn single_quoted(&mut self) {
        let body = self.chars[self.at + 1..].iter().take_while(|c| **c != '\'').count();
        let end = (self.at + body + 2).min(self.chars.len());
        self.cur.extend(&self.chars[self.at..end]);
        self.at = end;
    }

    /// `<<<` is text for the command; the body of a `<<` is not read here.
    fn here_string(&mut self) {
        if self.chars.get(self.at + 2) == Some(&'<') {
            self.cur.push_str("<<<");
            self.at += 3;
        } else {
            self.out.unmodelled = Some("a here-document");
        }
    }

    fn redirect(&mut self) {
        if let Some(end) = harmless_redirect(&self.chars, self.at) {
            self.at = end;
        } else {
            self.out.redirect = true;
            self.take('>', self.at + 1);
        }
    }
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

/// The text from `start`, which is inside a `(`, to the matching `)`, and the index after that. Unclosed: to the end.
fn paren_body(chars: &[char], start: usize) -> (String, usize) {
    let mut depth = 1usize;
    for (j, &ch) in chars.iter().enumerate().skip(start) {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (chars[start..j].iter().collect(), j + 1);
        }
    }
    (chars[start..].iter().collect(), chars.len())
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
    match words.first() {
        None => Verdict::ReadOnly,
        // It changes what the commands after it do (`PATH=.; ls`, `GIT_EXTERNAL_DIFF=x git diff`).
        Some(word) if is_assignment(word) => {
            Verdict::Mutating("an assignment can change what a command runs: write the value where it is used".into())
        }
        Some(_) => classify_argv(&words),
    }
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
