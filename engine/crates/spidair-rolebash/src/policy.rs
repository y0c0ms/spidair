//! The role-bash policy: the pure decision of which bash command a restricted child role may run.
//!
//! Restricted roles: `spidair-lead` and `spidair-manager`. Every other role (workers, the main session, unknown) gets
//! no change. A command line passes only if EVERY simple command in it passes. The line is read by `spidair-bash`. What that is
//! not sure about is refused (fail closed): nobody can be asked here, the role runs without a screen.
//!
//! Rules (the rule name is part of the refusal text): syntax, substitution, subshell, brace, heredoc, redirect,
//! assignment, expansion, program, git, git-config, push-main, push-all, push-no-refspec, push-head, push-exec, branch-main,
//! eb, cargo, node-test, find, rg, date, tee.

use std::fmt;

use spidair_bash::{Kind, Piece, Stage, Target};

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
    /// It holds a variable (the shell would expand it).
    pub expandable: bool,
    /// An unquoted `*`, `?` or `[` (the shell would expand it).
    pub glob: bool,
    /// It holds a text that the line itself can make: `$_` is the last word of the command before, and `${x@P}` runs what `x`
    /// holds. No list of options sees it.
    pub made: bool,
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

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Reads a command line (`spidair-bash`) into its simple commands. Refuses what a role may not use at all: substitutions,
/// here-documents, groups, loops, and a text the reader is not sure about.
pub fn lex(src: &str) -> Result<Vec<Segment>, Refusal> {
    let script = match spidair_bash::parse(src) {
        Ok(script) => script,
        Err(_) if src.trim_end().ends_with(['>', '<']) => return refuse("redirect", "a redirection has no target"),
        Err(unread) => return refuse("syntax", format!("it holds {unread}")),
    };
    let stages = script.pipelines.iter().flat_map(|pipeline| &pipeline.stages);
    stages.map(segment).collect()
}

fn segment(stage: &Stage) -> Result<Segment, Refusal> {
    match stage.kind {
        Kind::Command => {}
        Kind::Compound("(") | Kind::Arithmetic => {
            return refuse("subshell", "( ) groups and subshells are not allowed");
        }
        Kind::Compound("{") => return refuse("brace", "a { } group is not allowed"),
        Kind::Compound(name) => return refuse("program", format!("{name} is not an allowed command")),
        Kind::Test => return refuse("program", "[[ is not an allowed command"),
    }
    let mut out = Segment::default();
    for redirect in &stage.redirects {
        let target = match &redirect.target {
            Target::Heredoc { .. } | Target::Text(_) => return refuse("heredoc", "heredocs are not allowed"),
            Target::Closed => Word {
                value: "-".to_owned(),
                ..Word::default()
            },
            Target::Word(word) => read_word(word)?,
        };
        out.redirects.push(Redirect {
            op: redirect.operator.trim_end_matches('-').to_owned(),
            target,
        });
    }
    out.words = stage.words.iter().map(read_word).collect::<Result<_, _>>()?;
    Ok(out)
}

/// Whether the line can make the value of a variable (see [`Word::made`]). Assignments are refused, so the value of any other one
/// comes from outside.
fn is_made(source: &str) -> bool {
    let inner = source.trim_start_matches(['$', '{']);
    let end = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(inner.len());
    let status = matches!(source, "$?" | "$#" | "$$" | "$!" | "${?}" | "${#}");
    let (name, operator) = inner.split_at(end);
    let sets_or_runs = operator.starts_with(['@', '=']) || operator.starts_with(":=");
    // One in the other: `${x:-${_}}`.
    !status && (name.is_empty() || name == "_" || sets_or_runs || operator.contains('$'))
}

fn read_word(word: &spidair_bash::Word) -> Result<Word, Refusal> {
    if !word.substitutions().is_empty() {
        return refuse("substitution", "$( ), <( ) and backticks run a command");
    }
    let mut out = Word::default();
    for piece in &word.pieces {
        match piece {
            Piece::Text { text, quoted } => {
                out.glob |= !quoted && text.contains(['*', '?', '[']);
                out.value.push_str(text);
            }
            Piece::Variable { source, .. } | Piece::Expansion { source, .. } => {
                out.expandable = true;
                out.made |= is_made(source);
                out.value.push_str(source);
            }
            Piece::Array(_) => return refuse("assignment", "an array is not allowed"),
            Piece::Arithmetic { .. } | Piece::Substitution(_) => {
                return refuse("substitution", "$(( )) is not allowed");
            }
        }
    }
    if word.has_brace_list() {
        return refuse("brace", "an unquoted { is not allowed (brace expansion)");
    }
    Ok(out)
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
    "cmd",
    "protocol",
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

/// Long options that name a program git runs, or open an editor whose program the environment names. Git takes a long option
/// by any beginning that names only it.
const GIT_EXEC_OPTIONS: &[&str] = &[
    "--exec",
    "--upload-pack",
    "--receive-pack",
    "--interactive",
    "--ext-diff",
    "--textconv",
];

/// Refuses an option of `git SUB` that runs a program, and an address that names one (`ext::sh -c ...`).
fn check_git_exec(sub: &str, arg: &str) -> Check {
    let name = before_eq(arg);
    let long = name.len() > 2 && GIT_EXEC_OPTIONS.iter().any(|option| option.starts_with(name));
    // `-x CMD`, `-i`, also in a group.
    let letters = arg.strip_prefix('-').filter(|letters| !letters.starts_with('-'));
    let short = sub == "rebase" && letters.is_some_and(|letters| letters.contains(['x', 'i']));
    if (long && sub != "push") || short {
        return refuse("git", format!("git {sub} {arg} runs a program"));
    }
    if matches!(sub, "fetch" | "push") && arg.contains("::") {
        return refuse("git", format!("{arg} names a program as the remote"));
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
        check_git_exec(sub, &w.value)?;
        if w.value == "--output" {
            check_output_path(rest.get(j + 1).map_or("", |next| next.value.as_str()))?;
        } else if let Some((name, path)) = w.value.split_once('=')
            && name.starts_with("--")
            && "--output".starts_with(name)
        {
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
        if w.value == "--fix" {
            return refuse("cargo", "--fix edits files: delegate it to a worker");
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

/// The reporters node has itself; another name is a module that it loads.
const NODE_REPORTERS: &[&str] = &["spec", "tap", "dot", "junit", "lcov"];

fn check_node_test(args: &[Word]) -> Check {
    for (at, w) in args.iter().enumerate() {
        if !w.value.starts_with('-') {
            continue;
        }
        let name = before_eq(&w.value);
        if !NODE_TEST_OPTIONS.contains(&name) {
            return refuse("node-test", format!("node --test option {name} is not allowed"));
        }
        if name == "--test-reporter" {
            let next = || args.get(at + 1).map_or("", |next| next.value.as_str());
            let reporter = w.value.split_once('=').map_or_else(next, |(_, value)| value);
            if !NODE_REPORTERS.contains(&reporter) {
                return refuse(
                    "node-test",
                    format!("the reporter {reporter} is a module that node would load"),
                );
            }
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
    check_argv(&seg.words)?;
    match seg.words.iter().find(|w| w.made) {
        Some(w) => refuse(
            "expansion",
            format!("{} is made by the shell at run time: write the value", w.value),
        ),
        None => Ok(()),
    }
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
