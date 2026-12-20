//! Command safety: decides whether a tool call may run.
//!
//! The bash command is split into pipelines and simple commands ([`split`]); each command is checked by the
//! destructive rules ([`git`], [`fs`]) and the secret rules ([`secret`]). Wrappers (`sudo`, `env`, `timeout`,
//! ...) are looked through; nested shells (`bash -c`, `eval`, heredocs and pipes into a shell), command
//! substitutions, `xargs`/`parallel`/`find -exec` children and interpreter one-liners (`python -c`, `node -e`)
//! are checked as commands of their own. Rules and messages are ported from cc-safety-net (destructive commands,
//! secret paths) and the spidair secret-guard extension (environment dumps, printed secret variables).

mod fs;
mod git;
mod kill;
mod refs;
mod rules;
mod secret;
mod split;
mod suite;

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
    let res = match (tool, field("command"), field("path")) {
        ("bash", Some(Some(cmd)), _) => Shell {
            cx,
            moved: false,
            typed: cmd,
            seen: &seen,
        }
        .command(cmd, 0, false),
        ("read" | "grep" | "edit", _, Some(Some(p))) => secret::tool_path(p, cx, &seen),
        ("bash", ..) | ("read" | "edit", _, None) | ("read" | "grep" | "edit", _, Some(None)) => {
            Err("input.malformed".into())
        }
        _ => Ok(()),
    };
    let verdict = res.err().map_or(Verdict::Allow, rules::block);
    (verdict, seen.into_inner())
}

/// A rule that blocks: its id, and a detail that names what the call would hit (see [`rules::block`]).
#[derive(Debug)]
struct Blocked {
    rule: &'static str,
    detail: Option<String>,
    /// The path a recursive delete would remove (see [`Verdict::Block`]).
    target: Option<PathBuf>,
}

impl From<&'static str> for Blocked {
    fn from(rule: &'static str) -> Self {
        Self {
            rule,
            detail: None,
            target: None,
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
}

impl<'a> Cmd<'a> {
    fn of(words: &'a [String]) -> Option<Self> {
        let k = locate(words)?;
        let head = words[k].rsplit('/').next().unwrap_or_default();
        let args = &words[k + 1..];
        Some(Cmd { head, args })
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

/// Option flags that take a value, per wrapper command. `None`: not a wrapper.
fn wrapper(w: &str) -> Option<&'static [&'static str]> {
    Some(match w {
        "sudo" | "doas" => &["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-U"],
        "timeout" => &["-s", "-k", "--signal", "--kill-after"],
        "nice" | "ionice" => &["-n", "-c", "-p"],
        "env" => &["-u", "-C", "--unset", "--chdir"],
        "exec" => &["-a"],
        "time" => &["-f", "-o"],
        "command" | "builtin" | "nohup" | "stdbuf" | "!" | "{" | "}" | "if" | "then" | "else" | "elif" | "do"
        | "while" | "until" => &[],
        _ => return None,
    })
}

/// Index of the command word. `env` with no command (a dump) is the command itself.
fn locate(words: &[String]) -> Option<usize> {
    let (mut i, mut env_at) = (0, None);
    while let Some(w) = words.get(i) {
        if is_assign(w) {
            i += 1;
            continue;
        }
        let Some(valued) = wrapper(w) else { return Some(i) };
        if w == "env" {
            env_at = Some(i);
        }
        i += 1;
        while let Some(a) = words.get(i).filter(|a| a.starts_with('-') && a.len() > 1) {
            i += if valued.contains(&a.as_str()) { 2 } else { 1 };
        }
        i += usize::from(w == "timeout");
    }
    env_at
}

/// The script of `bash -c SCRIPT` (also `-lc`, `-ec` ...).
fn shell_script<'a>(cmd: &Cmd<'a>) -> Option<&'a str> {
    let mut it = strs(cmd.args);
    while let Some(a) = it.next().filter(|a| a.starts_with(['-', '+'])) {
        if a == "-o" || a == "+o" {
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

/// Walks a command line. After a `cd` the directory is only known at run time.
struct Shell<'a> {
    cx: &'a Context,
    moved: bool,
    /// The whole bash command as the model wrote it: the command line that runs, which a kill pattern must not match.
    typed: &'a str,
    /// The secret files the rules evaluated (see [`check_noting`]).
    seen: &'a secret::Seen,
}

/// What every stage of one command line shares: the simple assignments it makes (see [`secret::assignments`]), and
/// whether the line is a quoted string of interpreter code, whose words are values rather than commands.
struct Line<'a> {
    vars: &'a secret::Vars,
    literal: bool,
    seen: &'a secret::Seen,
}

impl Shell<'_> {
    /// Checks a command line. `literal`: this line is a quoted string of interpreter code (see [`Shell::interpreter`]).
    fn command(&mut self, src: &str, depth: usize, literal: bool) -> Check {
        when(depth > MAX_DEPTH, "shell.too-deep")?;
        let parsed = split::parse(src).ok_or("shell.unparsed")?;
        let vars = secret::assignments(&parsed);
        let line = Line {
            vars: &vars,
            literal,
            seen: self.seen,
        };
        for pipe in &parsed.pipelines {
            let cmds: Vec<Option<Cmd<'_>>> = pipe.iter().map(|s| Cmd::of(&s.words)).collect();
            for (i, stage) in pipe.iter().enumerate() {
                self.stage(stage, cmds[i], cmds.get(i + 1).copied().flatten(), (i, depth), &line)?;
            }
        }
        let stages = parsed.pipelines.iter().flatten();
        let shell_in = stages.filter_map(|s| Cmd::of(&s.words)).any(|c| reads_stdin(&c));
        let bodies = if shell_in { &parsed.heredocs[..] } else { &[] };
        bodies.iter().try_for_each(|b| self.command(b, depth + 1, false))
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
        when(stage.outputs.iter().any(|t| fs::is_device(t)), "redirect.block-device")?;
        if let Some(cmd) = &cmd {
            when(at.0 > 0 && reads_stdin(cmd), "shell.pipe-to-shell")?;
            self.run(cmd, at.1)?;
            kill::pipe(cmd, next.as_ref(), self.typed)?;
        }
        secret::stage(stage, cmd.as_ref(), next.as_ref(), (&self.cx.cwd, &self.cx.home), line)?;
        stage
            .subs
            .iter()
            .try_for_each(|sub| self.command(sub, at.1 + 1, line.literal))
    }

    /// Checks one simple command and the commands it runs.
    fn run(&mut self, cmd: &Cmd<'_>, depth: usize) -> Check {
        when(self.cx.child && suite::unfiltered(cmd), "test.unfiltered-suite")?;
        if let Some(script) = shell_script(cmd).filter(|_| SHELLS.contains(&cmd.head)) {
            // A script handed to a shell is a command line again, whatever it was quoted in.
            return self.command(script, depth + 1, false);
        }
        if is_interpreter(cmd.head) {
            for code in cmd.args {
                secret::built_path(code, &self.cx.cwd, &self.cx.home, self.seen)?;
                self.interpreter(code, depth)?;
            }
            return Ok(());
        }
        match cmd.head {
            "cd" => self.moved = true,
            "eval" => return self.command(&cmd.args.join(" "), depth + 1, false),
            "git" => git::check(cmd.args)?,
            "pkill" | "killall" => kill::check(cmd, self.typed)?,
            "xargs" | "parallel" | "find" => {
                for child in fs::children(cmd)? {
                    self.run(&child, depth + 1)?;
                }
            }
            _ => fs::check(cmd, self)?,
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
            match self.command(&rest[start + 1..start + 1 + len], depth + 1, literal) {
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
