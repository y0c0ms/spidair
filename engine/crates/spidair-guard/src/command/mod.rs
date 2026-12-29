//! Command safety: decides whether a tool call may run.
//!
//! The bash command is read by a real parser (`spidair-bash`) into pipelines and simple commands ([`split`]), and one that it is
//! not sure about is asked about (`shell.unparsed`); each command is checked by the
//! destructive rules ([`git`], [`fs`]) and the secret rules ([`secret`]). Wrappers (`sudo`, `env`, `timeout`,
//! ...) are looked through; nested shells (`bash -c`, `eval`, heredocs and pipes into a shell), command
//! substitutions, `xargs`/`parallel`/`find -exec` children and interpreter one-liners (`python -c`, `node -e`)
//! are checked as commands of their own. Of what `ssh` runs on another computer only the worst is checked ([`remote`]). Rules and messages are ported from cc-safety-net (destructive commands,
//! secret paths) and the spidair secret-guard extension (environment dumps, printed secret variables).

mod code;
mod dirs;
mod fs;
mod git;
mod kill;
mod refs;
mod remote;
mod rules;
mod secret;
mod split;
mod suite;
mod wrap;

use dirs::Dirs;
use serde_json::Value;
use split::Stage;
use std::borrow::Cow;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use wrap::{Valued, locate, opens_shell};

pub use refs::referenced_dirs;
pub use rules::{RuleClass, rule_class, takes_everything};

/// Nesting limit for shells inside shells and substitutions; deeper commands are blocked.
const MAX_DEPTH: usize = 6;
/// The most commands that are judged for one call, the ones in nested scripts included. Some rules look at the whole line for each
/// command. No command of the session files comes near it (December 2026).
const MAX_COMMANDS: usize = 2000;
/// The rule for a command line that is not surely read as bash reads it: nothing is known about it, so the operator is asked.
const UNREAD: &str = "shell.unparsed";
/// Names of stdin as a file: `source /dev/stdin <<< "..."` runs the text.
const STDIN_FILES: [&str; 3] = ["/dev/stdin", "/dev/fd/0", "/proc/self/fd/0"];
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
    let unread = checked.is_err_and(|blocked| matches!(blocked.rule, UNREAD | "shell.too-deep"));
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

/// The block of a text that cannot be judged because it holds `what`.
fn unread(what: &dyn std::fmt::Display) -> Blocked {
    Blocked {
        detail: Some(format!("It holds {what}.")),
        ..UNREAD.into()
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

/// A long option by any beginning of its name, which git and the GNU tools take when it names only that one (`--har`).
fn abbreviated<S: AsRef<str>>(args: &[S], name: &str) -> bool {
    let named = |a: &str| {
        a.split('=')
            .next()
            .is_some_and(|a| a.starts_with("--") && name.starts_with(a))
    };
    args.iter().any(|a| named(a.as_ref()))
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
    /// The words that `env -S STRING` puts behind the ones of its string.
    more: &'a [String],
    /// Its name stands alone, without a folder and without a wrapper: a function of that name is called.
    bare: bool,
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
            more: found.more,
            bare: !words[found.at].contains('/') && words[..found.at].iter().all(|word| is_assign(word)),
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

/// The words as a command line that has them again.
fn quoted<S: AsRef<str>>(words: impl IntoIterator<Item = S>) -> String {
    let quoted = words
        .into_iter()
        .map(|word| format!("'{}'", word.as_ref().replace('\'', "'\\''")));
    quoted.collect::<Vec<_>>().join(" ")
}

fn strs(words: &[String]) -> impl Iterator<Item = &str> {
    words.iter().map(String::as_str)
}

/// `x=1`, `x+=1`, `x[0]=1`, and an element whose number is known only at run time.
fn is_assign(w: &str) -> bool {
    let name = w.split_once('=').map_or("", |(n, _)| n);
    let name = name.strip_suffix('+').unwrap_or(name);
    let name = match name.split_once('[') {
        Some((name, index)) if index.ends_with(']') => name,
        _ => name
            .strip_prefix(split::DYNAMIC)
            .map_or(name, |rest| if rest.is_empty() { "x" } else { name }),
    };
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

/// The command line that a wrapper hands on, given its string `script`. `env` goes on with the words of the string and the ones
/// behind it.
fn handed_on<'a>(script: &'a str, cmd: &Cmd<'_>, vars: &secret::Known) -> Cow<'a, str> {
    if cmd.head != "env" {
        return script.into();
    }
    let more = quoted(cmd.more.iter().map(|word| secret::expand(word, vars)));
    format!("env {} {more}", secret::expand(script, vars)).into()
}

/// The words behind a shell's name as the shell takes them.
#[derive(Default)]
struct ShellArgs<'a> {
    /// The script of `-c SCRIPT` (also `-lc`, `-euo pipefail -c`): the first word that is no option, wherever the `-c` is.
    script: Option<&'a str>,
    /// The first word that is no option, without a `-c`: a script file.
    file: Option<&'a str>,
    /// `-s`: the script comes from stdin even when words follow; they are its arguments (`bash -s arg`).
    stdin: bool,
    /// `--version` or `--help`: it runs nothing.
    tells: bool,
}

impl<'a> ShellArgs<'a> {
    fn of(args: &'a [String]) -> Self {
        let mut out = Self::default();
        let mut words = strs(args);
        let mut runs_text = false;
        let first = loop {
            match words.next() {
                Some("-" | "--") => break words.next(),
                Some("--rcfile" | "--init-file") => drop(words.next()),
                Some(word) if word.starts_with("--") => out.tells |= matches!(word, "--version" | "--help"),
                Some(word) if word.starts_with(['-', '+']) => {
                    runs_text |= short(&[word], 'c');
                    out.stdin |= short(&[word], 's');
                    // `-euo pipefail`: each `o` takes a word.
                    let named = word.matches(['o', 'O']).count();
                    words.by_ref().take(named).for_each(drop);
                }
                other => break other,
            }
        };
        if runs_text {
            out.script = first;
        } else {
            out.file = first;
        }
        out
    }
}

/// The script of `bash -c SCRIPT`.
fn shell_script<'a>(cmd: &Cmd<'a>) -> Option<&'a str> {
    ShellArgs::of(cmd.args).script
}

/// A shell that reads its script from stdin: `bash`, `sh -s` (no `-c`, no script file).
fn reads_stdin(cmd: &Cmd<'_>) -> bool {
    let args = ShellArgs::of(cmd.args);
    let named = args.file.is_some_and(|file| STDIN_FILES.contains(&file));
    match cmd.head {
        "source" | "." => named,
        head => {
            let runs_stdin = args.file.is_none() || named || args.stdin;
            SHELLS.contains(&head) && args.script.is_none() && runs_stdin && !args.tells
        }
    }
}

/// The words of a command as it gets them, as far as its options go: `$OPTS` and `"${ARGS[@]}"` are the words that they hold, and an
/// option that a variable may hold counts as given (`${FORCE:+--force}`).
fn with_options(args: &[String], line: &Line<'_>) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        let name = arg
            .strip_prefix('$')
            .map(|name| name.strip_prefix('{').and_then(|n| n.strip_suffix('}')).unwrap_or(name));
        let name = name.map(|name| name.replace("[*]", "[@]")).unwrap_or_default();
        if let Some(value) = line.certain.get(&name) {
            out.extend(value.split_whitespace().map(str::to_owned));
            continue;
        }
        out.push(secret::expand(arg, line.certain));
        let held = line.vars.get(&name).into_iter().flatten().map(String::as_str);
        let written = name
            .split_once(":+")
            .or_else(|| name.split_once(":-"))
            .map(|(_, value)| value);
        let options = held.chain(written).filter(|value| value.starts_with('-'));
        out.extend(options.flat_map(str::split_whitespace).map(str::to_owned));
    }
    out
}

/// An interpreter that reads its program from stdin: `python3 -`, or with options alone that name no other program.
fn program_on_stdin(cmd: &Cmd<'_>) -> bool {
    let count = cmd.args.iter().take_while(|a| a.starts_with('-') && *a != "-").count();
    let (options, operands) = cmd.args.split_at(count);
    // Another program, or none at all.
    let names = |a: &String| {
        (!a.starts_with("--") && a.contains(['c', 'e', 'm', 'p', 'r']))
            || ["--eval", "--version", "--help", "-V", "-v", "-h"].contains(&a.as_str())
    };
    code::language(cmd.head).is_some() && !options.iter().any(names) && operands.first().is_none_or(|a| a == "-")
}

/// Commands that fetch a text from elsewhere, or unpack one that nobody can read.
const FETCHERS: [&str; 5] = ["curl", "wget", "nc", "base64", "xxd"];

/// Whether a substitution of the stage gets its text from elsewhere.
fn fetches(stage: &Stage) -> bool {
    let mut commands = stage.subs.iter().flat_map(split::Line::stages);
    commands.any(|stage| Cmd::of(&stage.words).is_some_and(|cmd| FETCHERS.contains(&cmd.head)))
}

/// Whether a script is the output of a command alone.
fn is_made(script: &str) -> bool {
    script.trim() == split::DYNAMIC || script == split::PIPED
}

/// Whether the command runs a script that nobody has seen: `bash <(...)`, which is a pipe into a shell, and `bash -c "$(...)"`,
/// `eval` or `source` of a fetched text (`eval "$(ssh-agent)"` is everyday), or a program of another language made that way.
fn runs_unseen_script(stage: &Stage, cmd: &Cmd<'_>) -> bool {
    let on_stdin = reads_stdin(cmd) || program_on_stdin(cmd);
    if on_stdin && stage.stdin.iter().any(|text| is_made(text)) && fetches(stage) {
        return true;
    }
    if SHELLS.contains(&cmd.head) {
        return match shell_script(cmd) {
            Some(script) => is_made(script) && fetches(stage),
            None => cmd.args.iter().any(|a| a == split::PIPED),
        };
    }
    if code::language(cmd.head).is_some() {
        let file = cmd.args.iter().find(|a| !a.starts_with('-'));
        let is_code = |option: &str| short(&[option], 'c') || short(&[option], 'e') || option == "--eval";
        let mut pairs = cmd.args.windows(2);
        return file.is_some_and(|file| file == split::PIPED)
            || (pairs.any(|pair| is_code(&pair[0]) && is_made(&pair[1])) && fetches(stage));
    }
    matches!(cmd.head, "eval" | "source" | ".") && cmd.args.iter().any(|a| is_made(a)) && fetches(stage)
}

/// The texts that a substitution of the stage prints as they are: `bash -c "$(cat <<'E' ...)"`.
fn printed(stage: &Stage) -> Vec<String> {
    let commands = stage.subs.iter().flat_map(split::Line::stages);
    let texts = commands.filter_map(|stage| {
        let cmd = Cmd::of(&stage.words)?;
        match cmd.head {
            "cat" => Some(stage.stdin.join("\n")),
            "echo" => Some(cmd.args.join(" ")),
            _ => None,
        }
    });
    texts.filter(|text| !text.is_empty()).collect()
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
    /// The variables that the shell around a substitution has set.
    inherited: secret::Vars,
    /// Where the shells of the line in hand run that got no text of their own: the here-document of a group around them is
    /// their script.
    waiting: Vec<Dirs>,
    /// The functions of the lines in hand: the name, the line and the body in it.
    functions: Vec<(String, Rc<split::Line>, Range<usize>)>,
    /// The commands judged so far (see [`MAX_COMMANDS`]).
    judged: usize,
    /// The commands run on another computer: only a few rules count (see [`remote`]).
    remote: bool,
}

#[derive(Clone, Copy)]
/// What every stage of one pipeline shares: the values its variables may have (see [`secret::assign`]), and
/// whether the line is a quoted string of interpreter code, whose words are values rather than commands.
struct Line<'a> {
    vars: &'a secret::Vars,
    /// The variables whose value at their use is known for certain (see [`fs::certain`]).
    certain: &'a secret::Known,
    literal: bool,
    seen: &'a secret::Seen,
    /// What the pipeline shows of the names it finds (see [`secret::names_are_shown`]).
    shown: bool,
    /// A later stage of the pipe lets only names through (see [`secret::names_only`]).
    names: bool,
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
            inherited: secret::Vars::new(),
            waiting: Vec::new(),
            functions: Vec::new(),
            judged: 0,
            remote: false,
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

    /// Runs `check` for commands in a process of its own: a `cd` in it ends with it. `captured`: another command takes its
    /// output.
    fn apart(&mut self, captured: bool, check: impl FnOnce(&mut Self) -> Check) -> Check {
        let dirs = self.dirs.clone();
        self.dirs.settle();
        let before = self.captured;
        self.captured |= captured;
        let checked = check(self);
        self.captured = before;
        self.dirs = dirs;
        checked
    }

    /// [`Shell::apart`], in the folders `dirs`.
    fn at(&mut self, dirs: &Dirs, check: impl FnOnce(&mut Self) -> Check) -> Check {
        self.apart(false, |sh| {
            sh.dirs = dirs.clone();
            sh.dirs.settle();
            check(sh)
        })
    }

    /// Checks a command line that a command `depth` levels deep runs in a process of its own.
    fn child(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        self.apart(false, |sh| sh.command(src, depth + 1, literal))
    }

    /// Checks the substitutions of a stage: they have the variables of the shell they are in.
    fn substitutions(&mut self, subs: &[split::Line], depth: usize, line: &Line<'_>) -> Check {
        let before = std::mem::replace(&mut self.inherited, line.vars.clone());
        let checked = subs
            .iter()
            .try_for_each(|sub| self.apart(true, |sh| sh.line(sub, depth + 1, line.literal)));
        self.inherited = before;
        checked
    }

    /// Checks a command line. `literal`: this line is a quoted string of interpreter code (see [`Shell::interpreter`]).
    /// A broken rule is collected and the rest is checked too; `Err` is a line that cannot be checked at all.
    fn command(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        let parsed = split::parse(src).map_err(|what| unread(&what))?;
        self.line(&parsed, depth, literal)
    }

    /// [`Shell::command`] for a line that is read already.
    fn line(&mut self, parsed: &split::Line, depth: usize, literal: bool) -> Check {
        when(depth > MAX_DEPTH, "shell.too-deep")?;
        self.judged += parsed.stages().count();
        if self.judged > MAX_COMMANDS {
            return Err(unread(&format!("more than {MAX_COMMANDS} commands")));
        }
        // A shell inside `| { ...; }` or `>(...)` reads what the pipe brings.
        let mut fed = parsed
            .pipelines
            .iter()
            .zip(&parsed.places)
            .filter(|(_, place)| place.fed);
        let piped = fed.any(|(pipe, _)| {
            let first = pipe.first().filter(|first| first.stdin.is_empty());
            let cmd = first.and_then(|first| Cmd::of(&first.words));
            cmd.is_some_and(|cmd| reads_stdin(&cmd) || program_on_stdin(&cmd))
        });
        when(piped && !self.remote, "shell.pipe-to-shell")?;
        let waiting = std::mem::take(&mut self.waiting);
        self.define(parsed);
        let certain = fs::certain(parsed);
        // What a loop sets at its end, the start of it has the next time.
        let mut vars = self.inherited.clone();
        secret::assign_in_loops(parsed, &mut vars);
        // The folder at each process of its own: a `cd` inside it ends there.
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
            secret::assign(pipe, place.surely && place.groups.is_empty(), &mut vars);
            let line = Line {
                vars: &vars,
                certain: &certain,
                literal,
                seen: self.seen,
                shown: !self.captured && secret::names_are_shown(pipe, parsed),
                names: false,
                skip: &[],
            };
            self.pipeline(pipe, depth, &line)?;
        }
        if let Some((_, before)) = outside.into_iter().next() {
            self.dirs = before;
        }
        self.waiting = waiting;
        Ok(())
    }

    /// Notes the functions of a line.
    fn define(&mut self, parsed: &split::Line) {
        if parsed.functions.is_empty() {
            return;
        }
        let whole = Rc::new(parsed.clone());
        let defined = parsed.functions.iter();
        self.functions
            .extend(defined.map(|(name, body)| (name.clone(), Rc::clone(&whole), body.clone())));
    }

    /// Checks the body of the function that `cmd` calls, with the arguments of the call in it, in the folder of the call. The
    /// body alone was judged where it stands.
    fn call(&mut self, cmd: &Cmd<'_>, depth: usize) -> Check {
        let named = self
            .functions
            .iter()
            .rposition(|(name, ..)| cmd.bare && name == cmd.head);
        let Some(at) = named else { return Ok(()) };
        // A function that calls itself is followed once: it is not known in its own body.
        let before = self.functions.clone();
        let (_, line, body) = self.functions.remove(at);
        let checked = self.body(&line, &body, cmd, depth);
        self.functions = before;
        checked
    }

    fn body(&mut self, line: &split::Line, body: &Range<usize>, cmd: &Cmd<'_>, depth: usize) -> Check {
        // `"$@"` behind a `shift` is without the first ones.
        let stages = line.pipelines[body.clone()].iter().flatten();
        let shifts = stages
            .filter(|stage| stage.words.first().is_some_and(|word| word == "shift"))
            .count();
        for skipped in 0..=shifts.min(cmd.args.len()) {
            let called = line.called(body, &cmd.args[skipped..]);
            self.apart(false, |sh| sh.line(&called, depth + 1, false))?;
        }
        Ok(())
    }

    /// Checks the texts that a stage gives to a shell: to its own command, which runs in `dirs`, or to the shells in the group it
    /// is.
    fn shell_input(&mut self, stage: &Stage, cmd: Option<&Cmd<'_>>, dirs: &Dirs, depth: usize) -> Check {
        let shell = cmd.filter(|cmd| reads_stdin(cmd));
        let opened = cmd.is_none() && opens_shell(&stage.words);
        if stage.stdin.is_empty() {
            if shell.is_some() && stage.inputs.is_empty() {
                self.waiting.push(dirs.clone());
            }
            return Ok(());
        }
        let places = match shell {
            // It is this shell that reads the text: a `cd` in it stays.
            Some(cmd) if matches!(cmd.head, "source" | ".") => {
                let mut texts = stage.stdin.iter();
                return texts.try_for_each(|text| self.command(text, depth + 1, false));
            }
            Some(_) => vec![dirs.clone()],
            None if opened => vec![dirs.clone()],
            None if stage.compound => std::mem::take(&mut self.waiting),
            None => return Ok(()),
        };
        for (place, text) in places
            .iter()
            .flat_map(|place| stage.stdin.iter().map(move |text| (place, text)))
        {
            self.at(place, |sh| sh.command(text, depth + 1, false))?;
        }
        Ok(())
    }

    fn pipeline(&mut self, pipe: &[Stage], depth: usize, line: &Line<'_>) -> Check {
        // Each stage of a pipe is a process of its own.
        let before = (pipe.len() > 1).then(|| self.dirs.clone());
        let cmds: Vec<Option<Cmd<'_>>> = pipe.iter().map(|s| Cmd::of(&s.words)).collect();
        for (i, stage) in pipe.iter().enumerate() {
            let line = Line {
                names: cmds[i..].iter().flatten().any(secret::names_only),
                ..*line
            };
            self.stage(stage, cmds[i], cmds.get(i + 1).copied().flatten(), (i, depth), &line)?;
        }
        if let Some(before) = before {
            self.dirs = before;
        }
        Ok(())
    }

    /// Keeps a broken rule and goes on; a text that cannot be checked ends the walk.
    fn note(&mut self, checked: Check) -> Check {
        match checked {
            Err(blocked) if self.remote => {
                self.found.extend(remote::counts(blocked.rule).then_some(blocked));
                Ok(())
            }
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
        if self.remote {
            return self.remote_stage(stage, cmd, at.1, line);
        }
        let device = when(stage.outputs.iter().any(|t| fs::is_device(t)), "redirect.block-device");
        self.note(device)?;
        // The folder the stage itself runs in: a `cd` moves the ones after it, `env -C DIR` this one only.
        let dirs = match cmd.and_then(|cmd| cmd.dir) {
            Some(dir) => self.dirs.moved(&secret::expand(dir, line.certain), &self.cx.home),
            None => self.dirs.clone(),
        };
        self.name_words(stage, cmd.as_ref(), line, &dirs);
        let bases = dirs.bases(&self.cx.cwd);
        let read = self.shell_input(stage, cmd.as_ref(), &dirs, at.1);
        self.note(read)?;
        if let Some(cmd) = cmd.filter(|cmd| cmd.head == "ssh") {
            self.handed_over(stage, &cmd, at.1, line);
        }
        if let Some(cmd) = &cmd {
            let program = program_on_stdin(cmd);
            let piped = at.0 > 0 && (reads_stdin(cmd) || (program && stage.stdin.is_empty()));
            when(piped || runs_unseen_script(stage, cmd), "shell.pipe-to-shell")?;
            if let Some(language) = code::language(cmd.head).filter(|_| program) {
                let mut texts = stage.stdin.iter();
                self.at(&dirs, |sh| texts.try_for_each(|text| sh.script(text, language, at.1)))?;
            }
            let made = match shell_script(cmd).filter(|_| SHELLS.contains(&cmd.head)) {
                Some(script) => is_made(script),
                None => cmd.head == "eval" && cmd.args.iter().any(|a| is_made(a)),
            };
            for text in printed(stage).iter().filter(|_| made) {
                self.at(&dirs, |sh| sh.command(text, at.1 + 1, false))?;
            }
            kill::substituted(cmd, &stage.subs, self.typed)?;
            let ran = self.run(cmd, at.1, line);
            self.note(ran)?;
            kill::pipe(cmd, next.as_ref(), self.typed)?;
        }
        for cmd in stage.arrays.iter().filter_map(|words| Cmd::of(words)) {
            let ran = self.apart(true, |sh| sh.run(&cmd, at.1 + 1, line));
            self.note(ran)?;
        }
        let skip = cmd.map_or_else(Vec::new, |cmd| {
            // Only the first stage of a pipe prints what it found itself.
            secret::not_files(&cmd, line.shown && at.0 == 0, dirs.known(), line.certain)
        });
        let line = &Line { skip: &skip, ..*line };
        for base in &bases {
            let read = secret::stage(stage, cmd.as_ref(), (base, &self.cx.home), line);
            self.note(read)?;
        }
        self.substitutions(&stage.subs, at.1, line)
    }

    /// Checks a script handed to PowerShell or `cmd`; `None` for any other command. The programs the script calls are checked
    /// as a shell would run them. Neither is one, so a script that does not read as one is left to the rules of its own.
    fn windows_shell(&mut self, cmd: &Cmd<'_>, depth: usize) -> Option<Check> {
        let is = |name: &str| cmd.head.eq_ignore_ascii_case(name);
        let (checked, script) = if is("powershell") || is("pwsh") {
            let script: Vec<&str> = strs(cmd.args).skip_while(|a| a.starts_with('-')).collect();
            (fs::powershell(cmd.args), script.join(" "))
        } else if is("cmd") {
            let Some(script) = fs::cmd_script(cmd.args) else {
                return Some(Ok(()));
            };
            (fs::cmd_exe(&script), script)
        } else {
            return None;
        };
        if let Err(blocked) = self.note(checked) {
            return Some(Err(blocked));
        }
        Some(match self.child(&script, depth, false) {
            Err(blocked) if blocked.rule == UNREAD => Ok(()),
            other => other,
        })
    }

    /// [`Shell::stage`] on another computer.
    fn remote_stage(&mut self, stage: &Stage, cmd: Option<Cmd<'_>>, depth: usize, line: &Line<'_>) -> Check {
        let dirs = self.dirs.clone();
        let read = self.shell_input(stage, cmd.as_ref(), &dirs, depth);
        self.note(read)?;
        if let Some(cmd) = &cmd {
            let ran = self.run(cmd, depth, line);
            self.note(ran)?;
        }
        let read = self.substitutions(&stage.subs, depth, line);
        self.note(read)
    }

    /// Checks the scripts that `ssh` gives to a shell of the other computer without having them among its words: a here-document,
    /// and the text of `"$(cat <<E ...)"`.
    fn handed_over(&mut self, stage: &Stage, cmd: &Cmd<'_>, depth: usize, line: &Line<'_>) {
        let command = remote::command_of(&with_options(cmd.args, line));
        if is_made(&command) {
            for text in &printed(stage) {
                self.elsewhere(text, depth);
            }
        } else if !stage.stdin.is_empty() && remote::reads_input(&command) {
            for text in &stage.stdin {
                self.elsewhere(text, depth);
            }
        }
    }

    /// Checks a script that runs on another computer.
    fn elsewhere(&mut self, script: &str, depth: usize) {
        let broken = remote::judge(script, depth, &mut self.judged);
        self.found.extend(broken);
    }

    /// Checks one simple command and the commands it runs.
    fn run(&mut self, cmd: &Cmd<'_>, depth: usize, line: &Line<'_>) -> Check {
        // `xargs`, `find -exec` and their like run commands without a line of their own.
        when(depth > MAX_DEPTH, "shell.too-deep")?;
        when(self.cx.child && suite::unfiltered(cmd), "test.unfiltered-suite")?;
        self.call(cmd, depth)?;
        if let Some(dir) = cmd.dir {
            // `env -C DIR` moves this command only, and does not run it when it cannot.
            let before = self.dirs.clone();
            self.dirs = before.moved(&secret::expand(dir, line.certain), &self.cx.home);
            let checked = self.run(&Cmd { dir: None, ..*cmd }, depth, line);
            self.dirs = before;
            return checked;
        }
        if let Some(script) = cmd.script {
            return self.child(&handed_on(script, cmd, line.certain), depth, false);
        }
        if let Some(script) = shell_script(cmd).filter(|_| SHELLS.contains(&cmd.head)) {
            // A script handed to a shell is a command line again, whatever it was quoted in.
            return self.child(&secret::expand(script, line.certain), depth, false);
        }
        // `A='git reset --hard'; $A`: the command is what the variable holds.
        let named = secret::expand(cmd.head, line.certain);
        if named != cmd.head && !named.trim().is_empty() {
            return self.child(&format!("{named} {}", quoted(cmd.args)), depth, false);
        }
        if let Some(language) = code::language(cmd.head) {
            for text in cmd.args {
                self.built_paths(text)?;
                self.interpreter(text, language, depth)?;
            }
            return Ok(());
        }
        if let Some(checked) = self.windows_shell(cmd, depth) {
            return checked;
        }
        self.run_program(cmd, depth, line)
    }

    /// [`Shell::run`] for a program that is known by its name.
    fn run_program(&mut self, cmd: &Cmd<'_>, depth: usize, line: &Line<'_>) -> Check {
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
                let args = with_options(cmd.args, line);
                git::check(&args, &at)?;
                for script in git::exec_scripts(&args) {
                    self.child(&script, depth, false)?;
                }
            }
            "ssh" => {
                let command = remote::command_of(&with_options(cmd.args, line));
                self.elsewhere(&command, depth);
            }
            "find" if self.remote => remote::find(cmd.args, self, line.certain)?,
            "rm" if self.remote => {
                let args = &with_options(cmd.args, line);
                let cmd = Cmd { args, ..*cmd };
                if fs::rm_recursive(&cmd) {
                    remote::delete(cmd.split_opts().1, self, line.certain)?;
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
            "rm" => fs::check(
                &Cmd {
                    args: &with_options(cmd.args, line),
                    ..*cmd
                },
                self,
                line.certain,
            )?,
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

    /// Checks the string literals of a one-line program (`python -c`) as shell commands. A literal holds a value, though:
    /// `print('set')` and `print({'env': 1})` print a string and a dict, and no rule may read the words of one as the command
    /// the operator wrote (see `secret::stage`). What a call runs (see [`code::Run`]) is such a command.
    fn interpreter(&mut self, code: &str, language: code::Language, depth: usize) -> Check {
        let program = code::read(code, language);
        self.runs(&program.runs, depth)?;
        for text in program.opens.iter().chain(&program.texts) {
            match self.apart(true, |sh| sh.command(text, depth + 1, true)) {
                // A value that is no command line.
                Err(blocked) if blocked.rule == UNREAD => {}
                other => other?,
            }
        }
        Ok(())
    }

    /// Checks a program of many lines. Its literals are mostly text (it edits a file, say), so only what it runs and the
    /// files it opens count.
    fn script(&mut self, code: &str, language: code::Language, depth: usize) -> Check {
        let program = code::read(code, language);
        self.built_paths(code)?;
        for base in self.dirs.bases(&self.cx.cwd) {
            let opened = secret::opened(&program.opens, &base, &self.cx.home, self.seen);
            self.note(opened)?;
        }
        self.runs(&program.runs, depth)
    }

    /// Checks the commands that a program runs.
    fn runs(&mut self, runs: &[code::Run], depth: usize) -> Check {
        runs.iter().try_for_each(|run| match run {
            code::Run::Text(text) => self.apart(true, |sh| sh.command(text, depth + 1, false)),
            code::Run::Perhaps(text) => match self.apart(true, |sh| sh.command(text, depth + 1, false)) {
                // It is no command, then.
                Err(blocked) if blocked.rule == UNREAD => Ok(()),
                other => other,
            },
            code::Run::Words(words) => self.apart(true, |sh| sh.command(&quoted(words), depth + 1, false)),
        })
    }
}

/// The path a word of a command names, as the shell opens it: `~`, `$HOME` and `${HOME}` at its start are the home directory,
/// and on Windows `/tmp` and `/c/x` are what Git Bash has there (see [`spidair_types::path::shell_path`]).
fn expand_home(word: &str, home: &Path) -> String {
    for p in ["${HOME}", "$HOME", "~"] {
        if let Some(rest) = word.strip_prefix(p).filter(|r| r.is_empty() || r.starts_with('/')) {
            return format!("{}{rest}", home.display());
        }
    }
    // What is known only at run time stays in the word: folded with a `..` it would be gone.
    if word.contains(['$', '`', '{']) {
        return word.to_string();
    }
    spidair_types::path::shell_path(word)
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
