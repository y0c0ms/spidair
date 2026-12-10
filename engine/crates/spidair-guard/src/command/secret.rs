//! Secret rules: no command or file tool may show a secret file or the whole environment.
//!
//! Secret paths: cc-safety-net's basenames and home paths plus secret-guard's (`.env`, `*.env`, keys, `~/.ssh`,
//! `~/.aws`, the spidair `auth.json`, `/proc/*/environ`). A command is blocked when a word that names a file it reads
//! is one of them: an argument, or the target of a `<` redirection. Text a command only prints or sends is not a path
//! (the arguments of `echo`/`printf`, a `-m` commit message, a heredoc body), so prose that mentions "credentials"
//! passes. Environment dumps (secret-guard) are blocked unless their output is redirected or filtered down to names.

use super::split;
use super::split::Stage;
use super::{Check, Cmd, Context, expand_home, is_assign, long, normalize, short, when};
use std::collections::BTreeMap;
use std::path::Path;

/// Commands that only look at a file's name or metadata.
const METADATA: [&str; 9] = ["ls", "test", "[", "[[", "stat", "du", "touch", "realpath", "file"];
const SEARCHERS: [&str; 6] = ["grep", "egrep", "fgrep", "rg", "ag", "ack"];
const COUNTERS: [&str; 4] = ["wc", "sha256sum", "md5sum", "true"];
/// Commands whose arguments are the text they print, never files they read.
const PRINTERS: [&str; 3] = ["echo", "printf", "print"];
/// Options whose value is a message, not a path: `git commit -m "..."`.
const MESSAGES: [&str; 3] = ["-m", "--message", "--body"];
const SECRET_WORDS: [&str; 7] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH"];
/// Under the home directory; a trailing `/` means everything inside.
const HOME_SECRETS: &str = ".ssh/ .aws/ .config/gcloud/ .kube/config .docker/config.json .config/gh/hosts.yml \
                            .config/spidair/agent/auth.json";
const KEY_PREFIXES: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];
const KEY_EXTENSIONS: [&str; 7] = [".pem", ".p12", ".pfx", ".key", ".keystore", ".jks", ".kdbx"];
const BASENAMES: &str = ".env .npmrc .pypirc .netrc .git-credentials credentials credentials.json";
const TEMPLATES: [&str; 3] = [".env.example", ".env.sample", ".env.template"];

/// True for a path that holds secrets. A word like `--env-file=.env` counts through its value. Any `*.env` file
/// counts (`cloudflare.env`), not only a file called `.env`.
fn is_secret_path(word: &str, cwd: &Path, home: &Path) -> bool {
    let one = |raw: &str| {
        let abs = normalize(&cwd.join(expand_home(raw, home)));
        let name = abs.file_name().unwrap_or_default();
        let name = name.to_string_lossy().to_ascii_lowercase();
        let rel = abs.strip_prefix(home).ok();
        let home_hit = |e: &str| rel.is_some_and(|r| r.starts_with(e) && (r != Path::new(e) || !e.ends_with('/')));
        let key = KEY_PREFIXES.iter().any(|p| name.starts_with(p)) || KEY_EXTENSIONS.iter().any(|e| name.ends_with(e));
        let dotenv = name.starts_with(".env.") || Path::new(&name).extension().is_some_and(|e| e == "env");
        let env = dotenv && !TEMPLATES.contains(&name.as_str());
        let proc = abs.starts_with("/proc") && name == "environ";
        let listed = BASENAMES.split(' ').any(|b| b == name) || HOME_SECRETS.split_whitespace().any(home_hit);
        !raw.is_empty() && (listed || key || env || proc)
    };
    one(word) || word.split_once('=').is_some_and(|(_, v)| one(v))
}

/// The `read`, `grep` and `edit` tools on a secret path.
pub(super) fn tool_path(path: &str, cx: &Context) -> Check {
    when(is_secret_path(path, &cx.cwd, &cx.home), "secret.file")
}

/// Simple `NAME=value` assignments of one command line, so `F=~/x/cloudflare.env; cat $F` is caught.
pub(super) type Vars = BTreeMap<String, String>;

/// The simple assignments of a command line: `F=~/x/a.env` makes `$F` and `${F}` stand for that value. A later
/// assignment wins, and a value that holds a substitution stays as it was written (it is only known at run time).
pub(super) fn assignments(line: &split::Line) -> Vars {
    let mut vars = Vars::new();
    for stage in line.pipelines.iter().flatten() {
        for word in &stage.words {
            if let Some((name, value)) = word.split_once('=')
                && is_assign(word)
                && value.len() <= 4096
            {
                vars.insert(name.to_owned(), value.to_owned());
            }
        }
    }
    vars
}

/// `$NAME` and `${NAME}` replaced by the value of a simple assignment on the same command line.
fn expand(word: &str, vars: &Vars) -> String {
    if vars.is_empty() || !word.contains('$') {
        return word.to_owned();
    }
    let (mut out, mut rest) = (String::new(), word);
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (inner, braced) = match after.strip_prefix('{') {
            Some(braced) => (braced, true),
            None => (after, false),
        };
        let end = inner
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(inner.len());
        let name = &inner[..end];
        let closed = !braced || inner[end..].starts_with('}');
        if let Some(value) = vars.get(name).filter(|_| !name.is_empty() && closed) {
            out.push_str(value);
            // Skip `$`+name, and `{` and `}` too when the name was braced.
            rest = &after[end + 2 * usize::from(braced)..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The words of a stage that can name a file it reads: the targets of `<`, and the arguments, minus a searcher's
/// pattern and the value of a message option. A printer of text has no file arguments at all, and a heredoc body is
/// never a word of the stage that started it (the splitter cuts it out).
fn file_words(st: &Stage, cmd: Option<&Cmd<'_>>, pattern: Option<&str>, vars: &Vars) -> Vec<String> {
    let head = cmd.map_or("", |c| c.head);
    let mut out: Vec<String> = st.inputs.iter().map(|w| expand(w, vars)).collect();
    if METADATA.contains(&head) || PRINTERS.contains(&head) {
        return out;
    }
    let Some(cmd) = cmd else { return out };
    // The command word itself: `python -c` is checked as the command its quoted code names, and that word is a path
    // there (`.env`), not a program that runs.
    if let Some(word) = super::locate(&st.words).and_then(|at| st.words.get(at)) {
        out.push(expand(word, vars));
    }
    let mut it = cmd.args.iter();
    while let Some(word) = it.next() {
        if MESSAGES.contains(&word.as_str()) {
            it.next();
            continue;
        }
        if Some(word.as_str()) != pattern {
            out.push(expand(word, vars));
        }
    }
    out
}

/// Secret rules for one stage; `next` is the stage its output is piped into. `base`: (cwd, home); `line`: what the
/// command line brings to each of its stages (`vars`, the simple assignments; `literal`, this stage is a quoted string
/// of interpreter code, a value there and not a command the operator wrote, see [`super::Shell::interpreter`]).
pub(super) fn stage(
    st: &Stage,
    cmd: Option<&Cmd<'_>>,
    next: Option<&Cmd<'_>>,
    base: (&Path, &Path),
    line: &super::Line<'_>,
) -> Check {
    let vars = line.vars;
    let searcher = cmd.filter(|c| SEARCHERS.contains(&c.head));
    let pattern = searcher.and_then(|c| c.args.iter().find(|a| !a.starts_with('-')));
    let reads = file_words(st, cmd, pattern.map(String::as_str), vars)
        .iter()
        .any(|w| is_secret_path(w, base.0, base.1));
    when(reads, "secret.file")?;
    // A literal in code is a value, not a command: `print('set')` and `print({'env': 1})` print a string and a dict.
    // The environment a one-liner dumps is its own (`os.environ` printed whole, see [`is_dump`]).
    let dump = !line.literal && cmd.is_some_and(is_dump) && !st.hidden && !next.is_some_and(names_only);
    when(dump, "secret.dump-environment")
}

/// The whole environment: `env`, `printenv`, `set`, `export -p`, `declare -x`, or the code an interpreter one-liner
/// runs printing it (`print(os.environ)`, `console.log(process.env)`). Printing one variable, a dict of the agent's own
/// or the contents of a configuration file is not a dump.
fn is_dump(cmd: &Cmd<'_>) -> bool {
    let a = cmd.args;
    if super::is_interpreter(cmd.head) {
        return a.iter().any(|code| prints_environment(code));
    }
    let flags = a.iter().all(|x| x.starts_with('-'));
    match cmd.head {
        "printenv" | "env" => a.iter().all(|x| x.starts_with('-') || is_assign(x)),
        "set" => a.is_empty(),
        "export" | "declare" | "typeset" => a.is_empty() || (flags && a.iter().any(|x| x == "-p" || x == "-x")),
        _ => false,
    }
}

/// Calls that only carry a value through to the printer, and members that still hand over every variable.
const ENV_WRAPPERS: [&str; 7] = [
    "dict(",
    "list(",
    "sorted(",
    "str(",
    "json.dumps(",
    "JSON.stringify(",
    "pprint.pformat(",
];
const ENV_WHOLE: [&str; 6] = ["items()", "keys()", "values()", "entries()", "copy()", "to_dict()"];
/// What prints its argument, in the one-liners this guard reads, and the name of the environment object in them.
const ENV_PRINTERS: [&str; 4] = ["print(", "console.log(", "console.dir(", "console.table("];
const ENVIRONMENTS: [&str; 2] = ["os.environ", "process.env"];

/// Interpreter code that prints the whole environment rather than one value of it: `print(os.environ)`,
/// `print(dict(os.environ))`, `print(json.dumps(dict(os.environ)))`, `console.log(process.env)`,
/// `console.log({...process.env})`. `os.environ['HOME']`, `process.env.HOME`, `len(os.environ)` and a dict the code
/// builds itself (`print({'env': 1})`) print something else.
fn prints_environment(code: &str) -> bool {
    ENV_PRINTERS.iter().any(|printer| {
        code.match_indices(printer)
            .any(|(at, _)| prints_whole_environment(printed_value(code, at + printer.len())))
    })
}

/// The value a printer call starting at `at` prints, past the wrapper calls and dict spreads around it.
fn printed_value(code: &str, at: usize) -> &str {
    let mut rest = code[at..].trim_start();
    loop {
        if let Some(inner) = ENV_WRAPPERS.iter().find_map(|w| rest.strip_prefix(w)) {
            rest = inner.trim_start();
        } else if let Some(spread) = dict_spread(rest) {
            rest = spread;
        } else {
            return rest;
        }
    }
}

/// What follows the `{` of a dict spread (`{**os.environ}`, `{...process.env}`), when `rest` starts one.
fn dict_spread(rest: &str) -> Option<&str> {
    let inner = rest.strip_prefix('{')?.trim_start();
    let inner = inner
        .strip_prefix("**")
        .or_else(|| inner.strip_prefix("..."))
        .unwrap_or(inner);
    Some(inner.trim_start())
}

/// Whether a printed value is the environment itself: `os.environ`, `process.env.items()`, `{**process.env}` closed
/// after it. An index (`os.environ['HOME']`), a member (`process.env.HOME`) or anything else is one value.
fn prints_whole_environment(printed: &str) -> bool {
    ENVIRONMENTS.iter().any(|env| {
        let Some(tail) = printed.strip_prefix(env) else {
            return false;
        };
        let tail = ENV_WHOLE.iter().fold(tail, |t, w| t.strip_prefix(w).unwrap_or(t));
        let tail = tail.trim_start();
        tail.starts_with(')') || tail.starts_with('}') || tail.starts_with(',')
    })
}

/// A stage that keeps secret values out of a dump: `cut -d= -f1`, `grep -v <secret word>`, `grep <other>`, `wc`.
fn names_only(n: &Cmd<'_>) -> bool {
    let a = n.args;
    let pattern = a.iter().find(|x| !x.starts_with('-'));
    let pattern = pattern.map_or(String::new(), |p| p.to_ascii_uppercase());
    let secret = SECRET_WORDS.iter().any(|w| pattern.contains(w));
    let delim = a.iter().any(|x| x == "-d=") || a.windows(2).any(|w| w[0] == "-d" && w[1] == "=");
    match n.head {
        "cut" => delim && a.iter().any(|x| x == "-f1"),
        "grep" => !pattern.is_empty() && (short(a, 'v') || long(a, "--invert-match")) == secret,
        h => COUNTERS.contains(&h),
    }
}
