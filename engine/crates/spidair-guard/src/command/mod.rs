//! Command safety: decides whether a tool call may run.
//!
//! The bash command is split into pipelines and simple commands ([`split`]); each command is checked by the
//! destructive rules ([`git`], [`fs`]) and the secret rules ([`secret`]). Wrappers (`sudo`, `env`, `timeout`,
//! ...) are looked through; nested shells (`bash -c`, `eval`, heredocs and pipes into a shell), command
//! substitutions, `xargs`/`parallel`/`find -exec` children and interpreter one-liners (`python -c`, `node -e`)
//! are checked as commands of their own. Rules and messages are ported from cc-safety-net (destructive commands,
//! secret paths) and the spidair secret-guard extension (environment dumps, printed secret variables).

mod dirs;
mod fs;
mod git;
mod kill;
mod refs;
mod rules;
mod secret;
mod split;
mod suite;

use dirs::Dirs;
use serde_json::Value;
use split::Stage;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

pub use refs::referenced_dirs;
pub use rules::{RuleClass, rule_class};

/// Nesting limit for shells inside shells and substitutions; deeper commands are blocked.
const MAX_DEPTH: usize = 6;
const SHELLS: [&str; 6] = ["bash", "sh", "zsh", "dash", "ksh", "fish"];

/// Where the tool call runs.
#[derive(Debug, Clone)]
pub struct Context {
    /// The agent's working directory. Recursive deletes outside it are blocked.
    pub cwd: PathBuf,
    /// The user's home directory (for `~` and the home secret paths).
    pub home: PathBuf,
    /// True for a child agent (run by a parent agent). A child may not start a whole test suite (`test.unfiltered-suite`).
    pub child: bool,
}

/// The decision for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The call may run.
    Allow,
    /// The call must not run.
    Block {
        /// Rule id, e.g. `git.reset-hard` (cc-safety-net ids where the rule comes from there).
        rule: &'static str,
        /// Short message for the model: what was blocked and what to do instead.
        reason: Cow<'static, str>,
        /// For `rm.recursive-force-root-or-home`: the path the recursive delete would remove, so the question can say
        /// what it deletes. `None` for other rules.
        target: Option<PathBuf>,
        /// The other rules the call breaks, each with its message: an answer to the question allows all of them.
        also: Vec<(&'static str, Cow<'static, str>)>,
    },
}

/// Checks one tool call before it runs.
///
/// `tool` is the Pi tool name. `bash` checks `input.command`; `read`, `grep` and `edit` check `input.path`
/// against the secret paths. Other tools are allowed. Input that cannot be checked fails closed
/// (`input.malformed`): a `bash` call without a `command` string, a `read`/`edit` call without a `path` string,
/// a `grep` call whose `path` is present but not a string (Pi's schemas: `grep.path` is optional).
///
/// ```
/// use spidair_guard::{check, Context, Verdict};
/// let cx = Context { cwd: "/work/proj".into(), home: "/home/u".into(), child: false };
/// let v = check("bash", &serde_json::json!({ "command": "git reset --hard" }), &cx);
/// assert!(matches!(v, Verdict::Block { rule: "git.reset-hard", .. }));
/// ```
pub fn check(tool: &str, input: &Value, cx: &Context) -> Verdict {
    check_noting(tool, input, cx).0
}

/// [`check`], and the secret files its rules evaluated: a file the secret rules found to be a secret path, whether or not
/// the call is then blocked. The known-value layer learns them (see `spidair_guard::learned`).
pub fn check_noting(tool: &str, input: &Value, cx: &Context) -> (Verdict, Vec<PathBuf>) {
    let seen = secret::Seen::default();
    let field = |k: &str| input.get(k).map(Value::as_str);
    let res: Check = match (tool, field("command"), field("path")) {
        ("bash", Some(Some(cmd)), _) => Shell::new(cmd, cx, &seen).whole(cmd),
        ("write", _, _) if writes_marker(input) => Err("input.redaction-marker".into()),
        ("edit", _, Some(Some(p))) => secret::tool_path(p, cx, false, &seen).and_then(|()| {
            let marked = writes_marker(input);
            when(marked, "input.redaction-marker")
        }),
        ("read" | "grep", _, Some(Some(p))) => secret::tool_path(p, cx, true, &seen),
        ("bash", ..) | ("read" | "edit", _, None) | ("read" | "grep" | "edit", _, Some(None)) => {
            Err("input.malformed".into())
        }
        _ => Ok(()),
    };
    let verdict = res.map_or_else(rules::block, |()| Verdict::Allow);
    (verdict, seen.into_inner())
}

/// Whether `text` holds a whole marker of the redactor, `[REDACTED:<label>]`.
fn holds_marker(text: &str) -> bool {
    text.split("[REDACTED:").skip(1).any(|rest| {
        let label = rest.split(['[', '\n']).next().unwrap_or_default();
        label.contains(']')
    })
}

/// Whether an `edit` or a `write` puts a redaction marker into a file: the model copied what the redactor showed it, and
/// the file would lose the real text. An edit that finds a marker in the file is about the marker, and passes.
fn writes_marker(input: &Value) -> bool {
    let marked = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).is_some_and(holds_marker);
    let edit = |e: &Value| marked(e, "newText") && !marked(e, "oldText");
    let edits = input.get("edits").and_then(Value::as_array);
    marked(input, "content") || edit(input) || edits.is_some_and(|edits| edits.iter().any(edit))
}

/// A word of a command line as the path it may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedPath {
    /// The command it belongs to, without its directory. Empty for a redirection without a command.
    pub head: String,
    /// It is the last word of its command, where `cp` and its like name what they write.
    pub last: bool,
    /// The word (or what follows the `=` in it), with the known variables put in.
    pub text: String,
    /// The paths it may be, from the folders its command may run in. Empty when that is known only at run time.
    pub paths: Vec<PathBuf>,
}

/// Every word of a bash command as a path, in the folder its command runs in: a `cd`, a subshell, brace lists, wrappers,
/// nested shells and substitutions are followed as the rules follow them. `None` for a command that cannot be read.
pub fn named_paths(command: &str, cwd: &Path, home: &Path) -> Option<Vec<NamedPath>> {
    let cx = Context {
        cwd: cwd.to_path_buf(),
        home: home.to_path_buf(),
        child: false,
    };
    let seen = secret::Seen::default();
    let mut shell = Shell::new(command, &cx, &seen);
    let checked = shell.command(command, 0, false);
    // A pipe into a shell and the like end the walk; the words up to there are named, and the guard refuses the call.
    let unread = checked.is_err_and(|blocked| matches!(blocked.rule, "shell.unparsed" | "shell.too-deep"));
    (!unread).then_some(shell.named)
}

/// A rule that blocks: its id, and a detail that names what the call would hit (see [`rules::block`]).
#[derive(Debug)]
struct Blocked {
    rule: &'static str,
    detail: Option<String>,
    /// The path a recursive delete would remove (see [`Verdict::Block`]).
    target: Option<PathBuf>,
    /// The other rules the same call breaks (see [`Shell::whole`]).
    also: Vec<Blocked>,
}

impl From<&'static str> for Blocked {
    fn from(rule: &'static str) -> Self {
        Self {
            rule,
            detail: None,
            target: None,
            also: Vec::new(),
        }
    }
}

/// `Err` when a rule blocks.
type Check = Result<(), Blocked>;

/// Blocks with `rule` when `hit`.
fn when(hit: bool, rule: &'static str) -> Check {
    if hit { Err(rule.into()) } else { Ok(()) }
}

/// A short option letter in any `-abc` group.
fn short<S: AsRef<str>>(args: &[S], c: char) -> bool {
    let is = |a: &str| a.starts_with('-') && !a.starts_with("--") && a.contains(c);
    args.iter().any(|a| is(a.as_ref()))
}

/// A long option, also as `--opt=value`.
fn long<S: AsRef<str>>(args: &[S], name: &str) -> bool {
    args.iter().any(|a| a.as_ref().split('=').next() == Some(name))
}

/// A simple command with wrappers and assignments looked through.
#[derive(Debug, Clone, Copy)]
struct Cmd<'a> {
    /// The command name without its directory.
    head: &'a str,
    args: &'a [String],
    /// The folder a wrapper runs it in (`env -C DIR`, `sudo -D DIR`).
    dir: Option<&'a str>,
    /// The command line a wrapper hands on as one string (`env -S STRING`, `flock FILE -c STRING`).
    script: Option<&'a str>,
}

impl<'a> Cmd<'a> {
    fn of(words: &'a [String]) -> Option<Self> {
        let found = locate(words)?;
        let head = base_name(&words[found.at]);
        let args = &words[found.at + 1..];
        Some(Cmd {
            head,
            args,
            dir: found.dir,
            script: found.script,
        })
    }

    /// Options before `--`, and the other arguments.
    fn split_opts(&self) -> (Vec<&'a str>, Vec<&'a str>) {
        let dd = self.args.iter().position(|a| a == "--").unwrap_or(self.args.len());
        let (opts, mut pos): (Vec<&str>, Vec<&str>) = strs(&self.args[..dd]).partition(|a| a.starts_with('-'));
        pos.extend(strs(self.args.get(dd + 1..).unwrap_or_default()));
        (opts, pos)
    }
}

fn strs(words: &[String]) -> impl Iterator<Item = &str> {
    words.iter().map(String::as_str)
}

fn is_assign(w: &str) -> bool {
    let name = w.split_once('=').map_or("", |(n, _)| n);
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The name of a command without its directory: `/usr/bin/sudo` is `sudo`. A Windows program is its name without
/// `.exe`, whichever way its folder is written.
fn base_name(word: &str) -> &str {
    let name = word.rsplit('/').next().unwrap_or_default();
    match name.rsplit_once('.') {
        Some((stem, exe)) if exe.eq_ignore_ascii_case("exe") => stem.rsplit('\\').next().unwrap_or_default(),
        _ => name,
    }
}

/// The options of a command that take a value: the short letters, and the long names without their dashes.
#[derive(Clone, Copy)]
struct Valued {
    short: &'static str,
    long: &'static [&'static str],
}

impl Valued {
    /// An option word as (its letter or long name, the value attached to it, whether the next word is its value). In a
    /// group (`-Eu root`) the first letter that takes a value ends the group.
    fn read(self, word: &str) -> (&str, Option<&str>, bool) {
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
        "setsid" | "command" | "builtin" | "nohup" | "!" | "{" | "}" | "if" | "then" | "else" | "elif" | "do"
        | "while" | "until" => ("", &[]),
        _ => return None,
    };
    Some(Valued { short, long })
}

/// The command word of a simple command, and what the wrappers in front of it say about it (see [`Cmd`]).
#[derive(Default)]
struct Located<'a> {
    at: usize,
    dir: Option<&'a str>,
    script: Option<&'a str>,
}

/// Finds the command word. `env` with no command (a dump) is the command itself, and so is a wrapper that takes its
/// command as one string.
fn locate(words: &[String]) -> Option<Located<'_>> {
    let mut found = Located::default();
    let (mut i, mut env_at) = (0, None);
    while let Some(w) = words.get(i) {
        if is_assign(w) {
            i += 1;
            continue;
        }
        let name = base_name(w);
        let Some(valued) = wrapper(name) else {
            found.at = i;
            return Some(found);
        };
        let wrapper_at = i;
        if name == "env" {
            env_at = Some(i);
        }
        i = wrapper_options(words, i + 1, name, valued, &mut found);
        // The word before the command: a duration, a lock file, a new root. `flock FILE -c STRING` has options after it.
        if matches!(name, "timeout" | "flock" | "chroot") {
            i += 1;
            if name == "flock" {
                i = wrapper_options(words, i, name, valued, &mut found);
            }
        }
        if found.script.is_some() {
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
            ("env", "S" | "split-string") | ("flock", "c" | "command") => found.script = value,
            _ => {}
        }
    }
    i
}

/// The script of `bash -c SCRIPT` (also `-lc`, `-ec` ...).
fn shell_script<'a>(cmd: &Cmd<'a>) -> Option<&'a str> {
    let mut it = strs(cmd.args);
    while let Some(a) = it.next().filter(|a| a.starts_with(['-', '+'])) {
        if matches!(a, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            it.next();
        } else if short(&[a], 'c') {
            return it.next();
        }
    }
    None
}

/// A shell that reads its script from stdin: `bash`, `sh -s` (no `-c`, no script file). `-s` reads the script from stdin
/// even when operands follow it: they are the script's arguments (`bash -s arg`).
fn reads_stdin(cmd: &Cmd<'_>) -> bool {
    let options: Vec<&String> = cmd.args.iter().take_while(|a| a.starts_with(['-', '+'])).collect();
    SHELLS.contains(&cmd.head)
        && shell_script(cmd).is_none()
        && (options.len() == cmd.args.len() || short(&options, 's'))
}

/// Interpreters whose arguments may hold code (`python -c`, `node -e`, `perl -e`, `ruby -e`, `deno eval`).
fn is_interpreter(head: &str) -> bool {
    let name = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    ["python", "py", "node", "nodejs", "perl", "ruby", "deno", "php"].contains(&name)
}

/// The last name of a call that runs its argument as a command (`os.system`, `subprocess.run`, `child_process.execSync`).
const RUNNERS: [&str; 15] = [
    "system",
    "popen",
    "exec",
    "execSync",
    "execFile",
    "execFileSync",
    "spawn",
    "spawnSync",
    "Popen",
    "run",
    "call",
    "check_call",
    "check_output",
    "getoutput",
    "getstatusoutput",
];

/// True when the code before a quoted string ends with a call to one of [`RUNNERS`]: `os.system(` or `subprocess.run([`.
fn runs_command(before: &str) -> bool {
    let Some(open) = before.trim_end().trim_end_matches('[').trim_end().strip_suffix('(') else {
        return false;
    };
    let callee = open
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .next()
        .unwrap_or_default();
    let last = callee.rsplit('.').next().unwrap_or_default();
    RUNNERS.contains(&last)
}

/// Walks a command line, with the folder each command runs in.
struct Shell<'a> {
    cx: &'a Context,
    /// Where the next command runs (see [`Dirs`]).
    dirs: Dirs,
    /// The whole bash command as the model wrote it: the command line that runs, which a kill pattern must not match.
    typed: &'a str,
    /// The secret files the rules evaluated (see [`check_noting`]).
    seen: &'a secret::Seen,
    /// The rules broken so far.
    found: Vec<Blocked>,
    /// The words read so far (see [`named_paths`]).
    named: Vec<NamedPath>,
    /// The commands in hand give their output to another command (a substitution, a string of code).
    captured: bool,
}

#[derive(Clone, Copy)]
/// What every stage of one command line shares: the simple assignments it makes (see [`secret::assignments`]), and
/// whether the line is a quoted string of interpreter code, whose words are values rather than commands.
struct Line<'a> {
    vars: &'a secret::Vars,
    /// The variables whose value at their use is known for certain (see [`fs::certain`]).
    certain: &'a secret::Vars,
    literal: bool,
    seen: &'a secret::Seen,
    /// What the pipeline shows of the names it finds (see [`secret::names_are_shown`]).
    shown: bool,
    /// The arguments of the stage in hand that name no file (see [`secret::not_files`]).
    skip: &'a [usize],
}

impl<'a> Shell<'a> {
    fn new(typed: &'a str, cx: &'a Context, seen: &'a secret::Seen) -> Self {
        Self {
            cx,
            dirs: Dirs::at(&cx.cwd),
            typed,
            seen,
            found: Vec::new(),
            named: Vec::new(),
            captured: false,
        }
    }

    /// Notes the words of a stage as the paths they may be.
    fn name_words(&mut self, stage: &Stage, cmd: Option<&Cmd<'_>>, line: &Line<'_>, dirs: &Dirs) {
        let head = cmd.map_or("", |cmd| cmd.head);
        let last = stage.words.len().wrapping_sub(1);
        let words = stage.words.iter().enumerate().map(|(at, word)| (word, at == last));
        for (word, last) in words.chain(stage.outputs.iter().map(|word| (word, false))) {
            let word = secret::expand(word, line.certain);
            let value = word.split_once('=').map(|(_, value)| value.to_owned());
            for text in std::iter::once(word)
                .chain(value)
                .flat_map(|word| fs::expand_braces(&word))
            {
                self.named.push(NamedPath {
                    head: head.to_owned(),
                    last,
                    paths: dirs.resolve(&text, &self.cx.home),
                    text,
                });
            }
        }
    }

    /// Checks the whole command. One answer allows all of it, so every broken rule is collected: the worst one is the
    /// block, and it carries the others.
    fn whole(mut self, src: &str) -> Check {
        if let Err(blocked) = self.command(src, 0, false) {
            self.found.push(blocked);
        }
        let mut found = self.found;
        found.sort_by_key(|blocked| rules::severity(blocked.rule));
        let mut found = found.into_iter();
        let Some(mut worst) = found.next() else { return Ok(()) };
        for other in found {
            if other.rule != worst.rule && worst.also.iter().all(|b| b.rule != other.rule) {
                worst.also.push(other);
            }
        }
        Err(worst)
    }

    /// Checks a command line that a command `depth` levels deep runs in a process of its own: a `cd` in it ends with it.
    fn child(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        let before = self.dirs.clone();
        let checked = self.command(src, depth + 1, literal);
        self.dirs = before;
        checked
    }

    /// [`Shell::child`] for a command line whose output another command takes.
    fn captured_child(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        let before = std::mem::replace(&mut self.captured, true);
        let checked = self.child(src, depth, literal);
        self.captured = before;
        checked
    }

    /// Checks a command line. `literal`: this line is a quoted string of interpreter code (see [`Shell::interpreter`]).
    /// A broken rule is collected and the rest is checked too; `Err` is a line that cannot be checked at all.
    fn command(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        when(depth > MAX_DEPTH, "shell.too-deep")?;
        let parsed = split::parse(src).ok_or("shell.unparsed")?;
        let vars = secret::assignments(&parsed);
        let certain = fs::certain(&parsed);
        let line = Line {
            vars: &vars,
            certain: &certain,
            literal,
            seen: self.seen,
            shown: false,
            skip: &[],
        };
        // The folder at each open parenthesis: a `cd` inside it ends there.
        let mut outside: Vec<(usize, Dirs)> = Vec::new();
        for (pipe, place) in parsed.pipelines.iter().zip(&parsed.places) {
            let shared = outside
                .iter()
                .zip(&place.groups)
                .take_while(|((id, _), group)| id == *group);
            let shared = shared.count();
            if let Some((_, before)) = outside.drain(shared..).next() {
                self.dirs = before;
            }
            outside.extend(place.groups[shared..].iter().map(|&group| (group, self.dirs.clone())));
            if !place.after_success {
                self.dirs.may_have_stayed();
            }
            let before = (pipe.len() > 1).then(|| self.dirs.clone());
            let cmds: Vec<Option<Cmd<'_>>> = pipe.iter().map(|s| Cmd::of(&s.words)).collect();
            let line = Line {
                shown: !self.captured && secret::names_are_shown(pipe, &parsed),
                ..line
            };
            for (i, stage) in pipe.iter().enumerate() {
                self.stage(stage, cmds[i], cmds.get(i + 1).copied().flatten(), (i, depth), &line)?;
            }
            // Each stage of a pipe is a process of its own.
            if let Some(before) = before {
                self.dirs = before;
            }
        }
        if let Some((_, before)) = outside.into_iter().next() {
            self.dirs = before;
        }
        let stages = parsed.pipelines.iter().flatten();
        let shell_in = stages.filter_map(|s| Cmd::of(&s.words)).any(|c| reads_stdin(&c));
        let bodies = if shell_in { &parsed.heredocs[..] } else { &[] };
        bodies.iter().try_for_each(|b| self.child(b, depth, false))?;
        let subs = parsed.heredoc_subs.iter();
        subs.into_iter()
            .try_for_each(|sub| self.captured_child(sub, depth, false))
    }

    /// Keeps a broken rule and goes on; a text that cannot be checked ends the walk.
    fn note(&mut self, checked: Check) -> Check {
        match checked {
            Err(blocked) if rule_class(blocked.rule) != RuleClass::Refuse => {
                self.found.push(blocked);
                Ok(())
            }
            other => other,
        }
    }

    /// Checks one stage and its substitutions; `next` reads its output. `at`: (index in the pipeline, depth);
    /// `line`: what the command line brings to each of its stages.
    fn stage(
        &mut self,
        stage: &Stage,
        cmd: Option<Cmd<'_>>,
        next: Option<Cmd<'_>>,
        at: (usize, usize),
        line: &Line<'_>,
    ) -> Check {
        let device = when(stage.outputs.iter().any(|t| fs::is_device(t)), "redirect.block-device");
        self.note(device)?;
        // The folder the stage itself runs in: a `cd` moves the ones after it, `env -C DIR` this one only.
        let dirs = match cmd.and_then(|cmd| cmd.dir) {
            Some(dir) => self.dirs.moved(&secret::expand(dir, line.certain), &self.cx.home),
            None => self.dirs.clone(),
        };
        self.name_words(stage, cmd.as_ref(), line, &dirs);
        let bases = dirs.bases(&self.cx.cwd);
        if let Some(cmd) = &cmd {
            when(at.0 > 0 && reads_stdin(cmd), "shell.pipe-to-shell")?;
            let ran = self.run(cmd, at.1, line);
            self.note(ran)?;
            kill::pipe(cmd, next.as_ref(), self.typed)?;
            if reads_stdin(cmd) {
                stage.strings.iter().try_for_each(|s| self.child(s, at.1, false))?;
            }
        }
        let skip = cmd.map_or_else(Vec::new, |cmd| {
            // Only the first stage of a pipe prints what it found itself.
            secret::not_files(&cmd, line.shown && at.0 == 0, dirs.known(), line.certain)
        });
        let line = &Line { skip: &skip, ..*line };
        for base in &bases {
            let read = secret::stage(stage, cmd.as_ref(), next.as_ref(), (base, &self.cx.home), line);
            self.note(read)?;
        }
        stage
            .subs
            .iter()
            .try_for_each(|sub| self.captured_child(sub, at.1, line.literal))
    }

    /// Checks one simple command and the commands it runs.
    fn run(&mut self, cmd: &Cmd<'_>, depth: usize, line: &Line<'_>) -> Check {
        when(self.cx.child && suite::unfiltered(cmd), "test.unfiltered-suite")?;
        if let Some(dir) = cmd.dir {
            // `env -C DIR` moves this command only, and does not run it when it cannot.
            let before = self.dirs.clone();
            self.dirs = before.moved(&secret::expand(dir, line.certain), &self.cx.home);
            let checked = self.run(&Cmd { dir: None, ..*cmd }, depth, line);
            self.dirs = before;
            return checked;
        }
        if let Some(script) = cmd.script {
            return self.child(script, depth, false);
        }
        if let Some(script) = shell_script(cmd).filter(|_| SHELLS.contains(&cmd.head)) {
            // A script handed to a shell is a command line again, whatever it was quoted in.
            return self.child(script, depth, false);
        }
        if is_interpreter(cmd.head) {
            for code in cmd.args {
                self.built_paths(code)?;
                self.interpreter(code, depth)?;
            }
            return Ok(());
        }
        if ["powershell", "pwsh"]
            .iter()
            .any(|ps| cmd.head.eq_ignore_ascii_case(ps))
        {
            let checked = fs::powershell(cmd.args);
            self.note(checked)?;
            // The programs the script calls are checked as a shell would run them. It is not one, so a script that does
            // not read as one is left to the rule above.
            let script: Vec<&str> = strs(cmd.args).skip_while(|a| a.starts_with('-')).collect();
            return match self.child(&script.join(" "), depth, false) {
                Err(blocked) if blocked.rule == "shell.unparsed" => Ok(()),
                other => other,
            };
        }
        match cmd.head {
            "cd" | "pushd" | "popd" => self
                .dirs
                .change(cmd, &self.cx.home, |dir| secret::expand(dir, line.certain)),
            // Read by this shell, with its variables.
            "eval" => {
                let script = secret::expand(&cmd.args.join(" "), line.certain);
                return self.command(&script, depth + 1, false);
            }
            "trap" => {
                // `trap [--] SCRIPT SIGNAL...`. Without a signal it sets nothing, and `-`, `''` and `-p` run nothing.
                let args = cmd.args.strip_prefix(&["--".to_owned()][..]).unwrap_or(cmd.args);
                if let [script, _, ..] = args {
                    return self.child(&secret::expand(script, line.certain), depth, false);
                }
            }
            "git" => {
                let at = git::At {
                    bases: self.dirs.known(),
                    vars: line.certain,
                };
                git::check(cmd.args, &at)?;
                for script in git::exec_scripts(cmd.args) {
                    self.child(script, depth, false)?;
                }
            }
            "kill" => kill::everyone(cmd.args)?,
            "pkill" | "killall" => kill::check(cmd, self.typed)?,
            "xargs" | "parallel" | "find" => {
                for child in fs::children(cmd)? {
                    // What `xargs` reads becomes more words of a `git checkout`: paths, for all the guard knows.
                    let fed = cmd.head != "find" && child.head == "git";
                    let mut args = child.args.to_vec();
                    args.extend(fed.then(|| split::DYNAMIC.to_owned()));
                    self.run(&Cmd { args: &args, ..child }, depth + 1, line)?;
                }
                if let Some(script) = fs::parallel_script(cmd) {
                    return self.child(&script, depth, false);
                }
            }
            _ => fs::check(cmd, self, line.certain)?,
        }
        Ok(())
    }

    /// Checks the paths interpreter code builds from parts, in each folder it may run in.
    fn built_paths(&mut self, code: &str) -> Check {
        for base in self.dirs.bases(&self.cx.cwd) {
            let built = secret::built_path(code, &base, &self.cx.home, self.seen);
            self.note(built)?;
        }
        Ok(())
    }

    /// Checks the quoted strings in interpreter code (`os.system('rm -rf /')`) as shell commands. A quoted string holds
    /// a value, though: `print('set')` and `print({'env': 1})` print a string and a dict, and no rule may read the words
    /// of one as the command the operator wrote (see `secret::stage`). A string passed to a call that runs a command
    /// (see [`runs_command`]) is such a command, and is checked as one.
    fn interpreter(&mut self, code: &str, depth: usize) -> Check {
        let mut rest = code;
        while let Some(start) = rest.find(['\'', '"', '`']) {
            let end = rest[start + 1..].find(&rest[start..=start]);
            let Some(len) = end else { return Ok(()) };
            let before = &code[..code.len() - rest.len() + start];
            let literal = !runs_command(before);
            match self.captured_child(&rest[start + 1..start + 1 + len], depth, literal) {
                Err(blocked) if blocked.rule != "shell.unparsed" => return Err(blocked),
                _ => rest = &rest[start + 2 + len..],
            }
        }
        Ok(())
    }
}

/// `~`, `$HOME` and `${HOME}` at the start of a word replaced by the home directory.
fn expand_home(word: &str, home: &Path) -> String {
    for p in ["${HOME}", "$HOME", "~"] {
        if let Some(rest) = word.strip_prefix(p).filter(|r| r.is_empty() || r.starts_with('/')) {
            return format!("{}{rest}", home.display());
        }
    }
    word.to_string()
}

/// Resolves `.` and `..` without touching the file system.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => drop(out.pop()),
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
