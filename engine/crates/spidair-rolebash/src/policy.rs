//! The role-bash policy: the pure decision of which bash command a restricted child role may run.
//!
//! Restricted roles: `spidair-lead` and `spidair-manager`. Every other role (workers, the main session, unknown) gets
//! no change. A command line passes only if EVERY simple command in it passes. The line is split on `;` `&&` `||` `|`
//! `&` and newlines (quotes respected). Anything the lexer cannot read is refused (fail closed).
//!
//! Rules (the rule name is part of the refusal text): syntax, substitution, subshell, brace, heredoc, redirect,
//! assignment, program, git, git-config, push-main, push-all, push-no-refspec, push-head, push-exec, branch-main,
//! eb, cargo, node-test, find, rg, date, tee.
//!
//! Node indexed UTF-16 code units; this port scans `char`s. The two agree on every construct the policy looks at (all
//! of them are ASCII), so the verdicts are the same.

use std::fmt;

/// The roles whose bash is restricted.
pub const RESTRICTED_ROLES: &[&str] = &["spidair-lead", "spidair-manager"];

/// Whether bash is restricted for this role.
pub fn is_restricted_role(role: &str) -> bool {
    RESTRICTED_ROLES.contains(&role)
}

/// The child's system prompt starts with this tag (pi-subagents child-launch.js: taggedPrompt). The main session has
/// none.
const ROLE_TAG: &str = "<active_agent name=\"";

/// The agent name of a child, from its system prompt. `None` for the main session or any prompt without the tag.
///
/// Finds the first `<active_agent name="X"/>` (the Node regex `/<active_agent name="([^"]*)"\s*\/>/`, not anchored).
/// The Node `roleOf(undefined)` is `None` here; Node's non-string input (e.g. `roleOf(42)`) has no Rust form, since the
/// argument is already a `&str` or absent.
pub fn role_of(system_prompt: Option<&str>) -> Option<&str> {
    let mut rest = system_prompt?;
    while let Some(at) = rest.find(ROLE_TAG) {
        let after = &rest[at + ROLE_TAG.len()..];
        if let Some(name) = tag_name(after) {
            return Some(name);
        }
        rest = after;
    }
    None
}

/// The name and the `/>` closing a tag, when `after` (the text after the opening `name="`) has them.
fn tag_name(after: &str) -> Option<&str> {
    let close = after.find('"')?;
    let name = &after[..close];
    let tail = after[close + 1..].trim_start_matches(is_js_space);
    tail.starts_with("/>").then_some(name)
}

/// JavaScript's `\s`: the `WhiteSpace` and `LineTerminator` code points of the ECMAScript spec.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// One shell word after quote removal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Word {
    /// Quotes removed, backslashes resolved.
    pub value: String,
    /// An unquoted or double-quoted `$` (the shell would expand it).
    pub expandable: bool,
    /// An unquoted `*`, `?` or `[` (the shell would expand it).
    pub glob: bool,
}

/// A redirection: the operator and its target word.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Redirect {
    /// The operator, e.g. `>`, `>&`, `&>>`.
    pub op: String,
    /// The word after the operator.
    pub target: Word,
}

/// One simple command: its words and its redirections.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Segment {
    /// The words, program first.
    pub words: Vec<Word>,
    /// The redirections, in order.
    pub redirects: Vec<Redirect>,
}

/// A refusal: the rule that failed and the detail the model sees (the Node `PolicyRefusal`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The rule name, e.g. `redirect`.
    pub rule: String,
    /// What was refused.
    pub detail: String,
}

impl Refusal {
    fn new(rule: &str, detail: impl Into<String>) -> Self {
        Self {
            rule: rule.to_owned(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.rule, self.detail)
    }
}

impl std::error::Error for Refusal {}

/// The decision for one command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every simple command passes.
    Allowed,
    /// Refused by `rule` for `detail`.
    Refused {
        /// The rule name.
        rule: String,
        /// What was refused.
        detail: String,
    },
}

type Check = Result<(), Refusal>;

fn refuse<T>(rule: &str, detail: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::new(rule, detail))
}

/// A word still being read: its value so far and whether it was quoted (a quoted number is a word, not an fd).
#[derive(Default)]
struct OpenWord {
    value: String,
    expandable: bool,
    glob: bool,
    quoted: bool,
}

impl OpenWord {
    fn finish(self) -> Word {
        Word {
            value: self.value,
            expandable: self.expandable,
            glob: self.glob,
        }
    }
}

/// The redirect operators, longest first (the Node regex alternation order).
const REDIRECT_OPS: &[&str] = &["&>>", "&>", ">>", ">|", ">&", ">", "<<<", "<<", "<>", "<&", "<"];

/// The lexer state: the characters, the cursor, and the words and segments read so far.
struct Lexer {
    chars: Vec<char>,
    pos: usize,
    segments: Vec<Segment>,
    seg: Segment,
    word: Option<OpenWord>,
    /// A redirect operator waits for its target word.
    awaiting_target: bool,
}

impl Lexer {
    fn new(src: &str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
            segments: Vec::new(),
            seg: Segment::default(),
            word: None,
            awaiting_target: false,
        }
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn open_word(&mut self) -> &mut OpenWord {
        self.word.get_or_insert_with(OpenWord::default)
    }

    /// A backslash-escaped character in double quotes: kept, except the line continuation (a newline), which is dropped.
    fn push_escaped(&mut self, c: char) {
        if c != '\n' {
            self.open_word().value.push(c);
        }
    }

    fn flush_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        let done = word.finish();
        if self.awaiting_target {
            if let Some(last) = self.seg.redirects.last_mut() {
                last.target = done;
            }
            self.awaiting_target = false;
        } else {
            self.seg.words.push(done);
        }
    }

    fn end_segment(&mut self) -> Check {
        self.flush_word();
        if self.awaiting_target {
            return refuse("redirect", "a redirection has no target");
        }
        let seg = std::mem::take(&mut self.seg);
        if !seg.words.is_empty() || !seg.redirects.is_empty() {
            self.segments.push(seg);
        }
        Ok(())
    }

    fn add_redirect(&mut self, op: &str) {
        self.seg.redirects.push(Redirect {
            op: op.to_owned(),
            target: Word::default(),
        });
        self.awaiting_target = true;
    }

    fn single_quote(&mut self) -> Check {
        let rest = self.chars.get(self.pos + 1..).unwrap_or_default();
        let body: Vec<char> = rest.iter().copied().take_while(|&d| d != '\'').collect();
        if body.len() == rest.len() {
            return refuse("syntax", "unterminated single quote");
        }
        let w = self.open_word();
        w.value.extend(body.iter());
        w.quoted = true;
        self.pos += body.len() + 2;
        Ok(())
    }

    fn double_quote(&mut self) -> Check {
        self.open_word().quoted = true;
        self.pos += 1;
        loop {
            let Some(d) = self.peek(0) else {
                return refuse("syntax", "unterminated double quote");
            };
            if d == '"' {
                self.pos += 1;
                return Ok(());
            }
            let escape = self
                .peek(1)
                .filter(|&n| d == '\\' && ['"', '\\', '$', '`', '\n'].contains(&n));
            if let Some(n) = escape {
                self.push_escaped(n);
                self.pos += 2;
                continue;
            }
            if d == '`' {
                return refuse("substitution", "backticks run a command");
            }
            if d == '$' && self.peek(1) == Some('(') {
                return refuse("substitution", "$( ) runs a command");
            }
            if d == '$' {
                self.open_word().expandable = true;
            }
            self.open_word().value.push(d);
            self.pos += 1;
        }
    }

    fn backslash(&mut self) -> Check {
        let Some(n) = self.peek(1) else {
            return refuse("syntax", "a trailing backslash");
        };
        if n != '\n' {
            let w = self.open_word();
            w.value.push(n);
            w.quoted = true;
        }
        self.pos += 2;
        Ok(())
    }

    fn dollar(&mut self) -> Check {
        if self.peek(1) == Some('(') {
            return refuse("substitution", "$( ) runs a command");
        }
        if self.peek(1) == Some('\'') {
            return refuse("syntax", "$'...' quoting is not allowed");
        }
        let w = self.open_word();
        w.expandable = true;
        w.value.push('$');
        self.pos += 1;
        Ok(())
    }

    fn redirect(&mut self, c: char) -> Check {
        // A bare fd number right before the operator (2>file) is not a word.
        let fd_number = self.word.as_ref().is_some_and(|w| !w.quoted && is_digits(&w.value));
        if fd_number {
            self.word = None;
        } else {
            self.flush_word();
        }
        if self.awaiting_target {
            return refuse("redirect", "two redirections in a row");
        }
        let rest: String = self.chars.iter().skip(self.pos).take(4).collect();
        let op = REDIRECT_OPS
            .iter()
            .find(|op| rest.starts_with(**op))
            .map_or_else(|| c.to_string(), |op| (*op).to_owned());
        if op == "<<" || op == "<<<" {
            return refuse("heredoc", "heredocs are not allowed");
        }
        if op == "<>" {
            return refuse("redirect", "<> opens a file for writing");
        }
        self.add_redirect(&op);
        self.pos += op.len();
        Ok(())
    }

    /// One step of the scan: reads the token at the cursor and advances past it.
    fn step(&mut self, c: char) -> Check {
        let next = self.peek(1);
        match c {
            '\'' => return self.single_quote(),
            '"' => return self.double_quote(),
            '\\' => return self.backslash(),
            '`' => return refuse("substitution", "backticks run a command"),
            '$' => return self.dollar(),
            _ => {}
        }
        match c {
            ' ' | '\t' | '\r' => self.flush_word(),
            '\n' | ';' | '|' => self.end_segment()?,
            '&' if next != Some('>') => self.end_segment()?,
            '(' | ')' => return refuse("subshell", "( ) groups and subshells are not allowed"),
            // A bare {} is literal in bash (find -exec's placeholder). Any other unquoted brace may expand into words.
            '{' if next == Some('}') => {
                self.open_word().value.push_str("{}");
                self.pos += 2;
                return Ok(());
            }
            // A comment, to the line's end: a quote in it is text, and the next line is a command.
            '#' if self.word.is_none() => {
                let rest = self.chars.get(self.pos..).unwrap_or_default();
                self.pos += rest.iter().take_while(|d| **d != '\n').count();
                return Ok(());
            }
            '{' | '}' => return refuse("brace", "unquoted { or } is not allowed (brace expansion)"),
            '>' | '<' | '&' => return self.redirect(c),
            _ => {
                let w = self.open_word();
                if c == '*' || c == '?' || c == '[' {
                    w.glob = true;
                }
                w.value.push(c);
            }
        }
        self.pos += 1;
        Ok(())
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Splits a command line into simple commands. Refuses constructs that cannot be checked safely.
pub fn lex(src: &str) -> Result<Vec<Segment>, Refusal> {
    let mut lexer = Lexer::new(src);
    while let Some(c) = lexer.peek(0) {
        lexer.step(c)?;
    }
    lexer.end_segment()?;
    Ok(lexer.segments)
}

/// A redirect may write only to /tmp/... or /dev/null. Expansions and globs are refused (the target is unknown).
fn writable_target(target: &Word) -> bool {
    if target.expandable || target.glob || target.value.is_empty() {
        return false;
    }
    if target.value == "/dev/null" {
        return true;
    }
    let v = target.value.as_str();
    if !v.starts_with("/tmp/") {
        return false;
    }
    // A ".." that climbs out of /tmp is refused.
    !v.split('/').any(|part| part == "..")
}

fn check_redirect(r: &Redirect) -> Check {
    let t = r.target.value.as_str();
    if r.op == "<" {
        return Ok(()); // reading is allowed
    }
    let fd_dup = t == "-" || is_digits(t);
    if (r.op == ">&" || r.op == "<&") && fd_dup {
        return Ok(()); // 2>&1, >&2, 0<&-
    }
    if r.op == "<&" {
        return refuse("redirect", format!("'{} {t}' duplicates an input from a name", r.op));
    }
    if !writable_target(&r.target) {
        return refuse("redirect", format!("'{} {t}' writes outside /tmp and /dev/null", r.op));
    }
    Ok(())
}

/// Whether a git or push name is main or master, in any of its spellings.
fn is_main_name(name: &str) -> bool {
    let n = name.strip_prefix('+').unwrap_or(name);
    let n = n.strip_prefix("refs/heads/").unwrap_or(n);
    let n = n.strip_prefix("heads/").unwrap_or(n);
    n == "main" || n == "master" || n.ends_with("/main") || n.ends_with("/master")
}

/// The text before the first `=` (JS `split("=")[0]`).
fn before_eq(s: &str) -> &str {
    s.split_once('=').map_or(s, |(head, _)| head)
}

const GIT_NO_ARG_OPTIONS: &[&str] = &[
    "--no-pager",
    "-P",
    "--paginate",
    "--no-optional-locks",
    "--bare",
    "--no-replace-objects",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-advice",
];
const GIT_ARG_OPTIONS: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace"];
/// The `--name=value` forms of the options that take a value.
const GIT_EQ_OPTIONS: &[&str] = &["--git-dir=", "--work-tree=", "--namespace="];
const GIT_SUBCOMMANDS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "branch",
    "fetch",
    "merge",
    "rebase",
    "cherry-pick",
    "worktree",
    "push",
    "rev-parse",
    "merge-base",
    "add",
    "commit",
    "stash",
];
/// Config keys whose values run a program (or alter what runs), matched case-insensitively as substrings. A -c with
/// one of these is refused.
const GIT_CONFIG_EXEC: &[&str] = &[
    "command",
    "program",
    "pager",
    "editor",
    "helper",
    "driver",
    "textconv",
    "proxy",
    "hook",
    "askpass",
    "fsmonitor",
    "alias",
    "filter",
    "external",
    "pack",
    "include",
    "url",
    "exec",
    "browser",
    "attributesfile",
];

fn is_config_exec(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    GIT_CONFIG_EXEC.iter().any(|word| lower.contains(word))
}

fn check_output_path(value: &str) -> Check {
    let target = Word {
        value: value.to_owned(),
        ..Word::default()
    };
    if value != "/dev/null" && !writable_target(&target) {
        return refuse("git", format!("--output {value} writes outside /tmp and /dev/null"));
    }
    Ok(())
}

/// The options of `git push` a role may use, `=value` aside. Any other is refused: git takes a long option by its first
/// letters (`--mirr`), and the value of an option not known here (`-o x`) would count as the remote.
const PUSH_OPTIONS: &[&str] = &[
    "--set-upstream",
    "--force",
    "--force-with-lease",
    "--force-if-includes",
    "--dry-run",
    "--quiet",
    "--verbose",
    "--delete",
    "--atomic",
    "--porcelain",
    "--progress",
    "--no-progress",
    "--no-verify",
];
/// The same as letters (`-fu`).
const PUSH_LETTERS: &str = "ufnqvd";

fn is_push_option(option: &str) -> bool {
    if option.starts_with("--") {
        let name = option.split_once('=').map_or(option, |(name, _)| name);
        return PUSH_OPTIONS.contains(&name);
    }
    let letters = option.strip_prefix('-').unwrap_or_default();
    !letters.is_empty() && letters.chars().all(|c| PUSH_LETTERS.contains(c))
}

fn check_push(rest: &[Word]) -> Check {
    let mut positional: Vec<&str> = Vec::new();
    for w in rest {
        let v = w.value.as_str();
        if v == "--all" || v == "--mirror" || v == "--tags" {
            return refuse("push-all", format!("git push {v} can name main"));
        }
        if v.starts_with("--receive-pack") || v.starts_with("--exec") {
            return refuse("push-exec", format!("{v} runs a remote program"));
        }
        if v.starts_with('-') {
            if !is_push_option(v) {
                return refuse(
                    "push-option",
                    format!("git push {v} is not one of the options a role may use"),
                );
            }
            continue;
        }
        if w.glob {
            return refuse("push-main", format!("the shell would expand {v} into branch names"));
        }
        positional.push(v);
    }
    if positional.len() < 2 {
        return refuse(
            "push-no-refspec",
            "name the remote and a branch: git push origin <branch> (a bare push can reach main)",
        );
    }
    for spec in positional.iter().skip(1) {
        check_refspec(spec)?;
    }
    Ok(())
}

/// One refspec after the remote: `src`, `src:dst`, `:dst`.
fn check_refspec(spec: &str) -> Check {
    let (src, dst) = match spec.split_once(':') {
        Some((src, dst)) => (src, Some(dst)),
        None => (spec, None),
    };
    let src_name = src.strip_prefix('+').unwrap_or(src);
    if dst.is_some_and(str::is_empty) {
        return refuse(
            "push-main",
            format!("'{spec}' names no destination, so it can reach main"),
        );
    }
    // `@` is git's short name of HEAD.
    if dst.is_none() && (src_name == "HEAD" || src_name == "@" || src_name.starts_with("@{")) {
        return refuse(
            "push-head",
            "git push origin HEAD can reach main: name the branch, e.g. git push origin HEAD:<branch>",
        );
    }
    if dst.is_none() && src_name.contains('*') {
        return refuse("push-main", format!("pattern '{spec}' can name main"));
    }
    if dst.is_some_and(|d| d.contains('*')) {
        return refuse("push-main", format!("pattern destination '{spec}' can name main"));
    }
    if is_main_name(src_name) {
        return refuse("push-main", format!("refspec '{spec}' names main or master"));
    }
    if dst.is_some_and(is_main_name) {
        return refuse("push-main", format!("refspec '{spec}' names main or master"));
    }
    Ok(())
}

fn check_branch(rest: &[Word]) -> Check {
    let has_option = rest.iter().any(|w| w.value.starts_with('-'));
    let names: Vec<&Word> = rest.iter().filter(|w| !w.value.starts_with('-')).collect();
    if has_option && names.iter().any(|w| is_main_name(&w.value)) {
        return refuse(
            "branch-main",
            "git branch with an option (delete, rename, force) names main or master",
        );
    }
    if has_option && names.iter().any(|w| w.glob) {
        return refuse("branch-main", "a glob with a branch option is not allowed");
    }
    Ok(())
}

fn check_git(args: &[Word]) -> Check {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let v = arg.value.as_str();
        if GIT_NO_ARG_OPTIONS.contains(&v) {
            i += 1;
            continue;
        }
        if GIT_ARG_OPTIONS.contains(&v) {
            let Some(value) = args.get(i + 1) else {
                return refuse("git", format!("{v} needs a value"));
            };
            if v == "-c" && is_config_exec(before_eq(&value.value)) {
                let key = before_eq(&value.value);
                return refuse("git-config", format!("-c {key} can run a program"));
            }
            i += 2;
            continue;
        }
        if GIT_EQ_OPTIONS.iter().any(|prefix| v.starts_with(prefix)) {
            i += 1;
            continue;
        }
        if v.starts_with('-') {
            return refuse("git", format!("global option {v} is not allowed"));
        }
        break;
    }
    let Some(sub) = args.get(i) else {
        return refuse("git", "no git subcommand");
    };
    let sub = sub.value.as_str();
    let rest = args.get(i + 1..).unwrap_or_default();
    if !GIT_SUBCOMMANDS.contains(&sub) {
        return refuse("git", format!("git {sub} is not allowed"));
    }
    for (j, w) in rest.iter().enumerate() {
        if w.expandable {
            return refuse("git", "git arguments must be literal: $ is not expanded here");
        }
        if w.value == "--output" {
            check_output_path(rest.get(j + 1).map_or("", |next| next.value.as_str()))?;
        } else if let Some(path) = w.value.strip_prefix("--output=") {
            check_output_path(path)?;
        }
    }
    if sub == "push" {
        check_push(rest)?;
    }
    if sub == "branch" {
        check_branch(rest)?;
    }
    Ok(())
}

const CARGO_SUBCOMMANDS: &[&str] = &["nextest", "clippy", "check", "test", "deny", "metadata", "tree"];

fn check_cargo(args: &[Word]) -> Check {
    let mut i = 0;
    if args.first().is_some_and(|w| w.value.starts_with('+')) {
        i += 1;
    }
    let Some(sub) = args.get(i) else {
        return refuse("cargo", "no cargo subcommand");
    };
    let sub = sub.value.as_str();
    if sub.starts_with('-') {
        return refuse("cargo", "cargo options before the subcommand are not allowed");
    }
    if !CARGO_SUBCOMMANDS.contains(&sub) {
        return refuse("cargo", format!("cargo {sub} is not allowed"));
    }
    for w in args.iter().skip(i + 1) {
        if w.value == "--config" || w.value.starts_with("--config=") {
            return refuse("cargo", "--config can run a program");
        }
    }
    Ok(())
}

// node --test with optional arguments: test files, and the runner options that cannot run or write anything.
const NODE_TEST_OPTIONS: &[&str] = &[
    "--test-name-pattern",
    "--test-skip-pattern",
    "--test-timeout",
    "--test-concurrency",
    "--test-only",
    "--test-force-exit",
    "--test-reporter",
];

fn check_node_test(args: &[Word]) -> Check {
    for w in args {
        if !w.value.starts_with('-') {
            continue;
        }
        let name = before_eq(&w.value);
        if !NODE_TEST_OPTIONS.contains(&name) {
            return refuse("node-test", format!("node --test option {name} is not allowed"));
        }
    }
    Ok(())
}

const FIND_BAD: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
];

const PLAIN_PROGRAMS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "du", "df", "cd", "echo", "pwd",
];
const GATE_SCRIPTS: &[&str] = &["engine/tools/gate.sh", "tools/gate.sh"];
const EB_PROGRAMS: &[&str] = &["eb", "~/scr/eb"];

/// Whether the word is an identifier followed by `=` (a variable assignment such as `FOO=1`).
fn is_assignment(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    let rest = chars.as_str();
    let ident_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    rest[ident_len..].starts_with('=')
}

/// `argv`: the words of one simple command, program first. Used for the shell line and, recursively, for what eb wraps.
fn check_argv(words: &[Word]) -> Check {
    let Some((program, args)) = words.split_first() else {
        return refuse("program", "empty command");
    };
    if program.expandable || program.glob {
        return refuse("program", format!("{} is expanded by the shell", program.value));
    }
    let name = program.value.as_str();
    if is_assignment(name) {
        return refuse(
            "assignment",
            format!("{name} sets a variable: env prefixes and assignments are not allowed"),
        );
    }
    if name == "tee" {
        return refuse("tee", "tee writes files: use a redirect to /tmp instead");
    }
    if EB_PROGRAMS.contains(&name) {
        if matches!(args, [only] if only.value == "status") {
            return Ok(());
        }
        if args.is_empty() {
            return refuse("eb", "eb needs a command");
        }
        if args.first().is_some_and(|w| w.value.starts_with('-')) {
            return refuse("eb", "eb options are not allowed");
        }
        return check_argv(args);
    }
    if name == "git" {
        return check_git(args);
    }
    if name == "cargo" {
        return check_cargo(args);
    }
    if GATE_SCRIPTS.contains(&name) {
        return Ok(());
    }
    if name == "npm" {
        let values: Vec<&str> = args.iter().map(|w| w.value.as_str()).collect();
        if !matches!(values.as_slice(), ["test"] | ["run", "preflight"]) {
            return refuse("program", "npm is allowed only as npm test and npm run preflight");
        }
        return Ok(());
    }
    if name == "node" {
        if args.first().map(|w| w.value.as_str()) != Some("--test") {
            return refuse("program", "node is allowed only as node --test");
        }
        return check_node_test(args.get(1..).unwrap_or_default());
    }
    if PLAIN_PROGRAMS.contains(&name) {
        return Ok(());
    }
    if name == "rg" {
        for w in args {
            let v = w.value.as_str();
            if v == "--pre" || v.starts_with("--pre=") || v.starts_with("--hostname-bin") {
                return refuse("rg", format!("{v} runs a program"));
            }
        }
        return Ok(());
    }
    if name == "find" {
        for w in args {
            if FIND_BAD.contains(&w.value.as_str()) {
                return refuse("find", format!("{} runs a command or writes files", w.value));
            }
        }
        return Ok(());
    }
    if name == "date" {
        for w in args {
            let v = w.value.as_str();
            if v.starts_with("-s") || v.starts_with("--set") {
                return refuse("date", "date can set the clock");
            }
        }
        return Ok(());
    }
    refuse("program", format!("{name} is not an allowed command"))
}

fn check_segment(seg: &Segment) -> Check {
    for r in &seg.redirects {
        check_redirect(r)?;
    }
    if seg.words.is_empty() {
        return refuse("program", "a redirection without a command");
    }
    check_argv(&seg.words)
}

fn check_command(command: &str) -> Check {
    let segments = lex(command)?;
    if segments.is_empty() {
        return refuse("program", "empty command");
    }
    for seg in &segments {
        check_segment(seg)?;
    }
    Ok(())
}

/// The decision for one bash command line. Parse failures come back as refusals (rule `syntax` and friends).
pub fn decide_bash(command: &str) -> Verdict {
    match check_command(command) {
        Ok(()) => Verdict::Allowed,
        Err(refusal) => Verdict::Refused {
            rule: refusal.rule,
            detail: refusal.detail,
        },
    }
}

/// The text the model sees when a command is refused.
pub fn refusal_message(agent: &str, rule_name: &str, reason: &str) -> String {
    format!(
        "bash is restricted for role {agent}: {rule_name}: {reason}. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker."
    )
}
