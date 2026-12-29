//! Secret rules: no command or file tool may show a secret file or the whole environment.
//!
//! Secret paths: cc-safety-net's basenames and home paths plus secret-guard's (`.env`, `*.env`, keys, `~/.ssh`,
//! `~/.aws`, the spidair `auth.json`, `/proc/*/environ`). A command is blocked when a word that names a file it reads
//! is one of them: an argument, or the target of a `<` redirection. Text a command only prints or sends is not a path
//! (the arguments of `echo`/`printf`, a `-m` commit message, a heredoc body), so prose that mentions "credentials"
//! passes. Environment dumps (secret-guard) are blocked unless their output is redirected or filtered down to names.
//!
//! Egress: the commands that send a file's bytes (`curl` with `-d @`, `--data*`, `-F name=@`, `-T`, `--json @`; `wget`
//! `--post-file`/`--body-file`; `nc`/`ncat`/`socat` with a `<` input; `scp`/`rsync` to a `host:` target) must name a
//! literal file. A file named at run time is blocked (`secret.unresolved-upload`). Interpreter one-liners that join
//! string literals into a path and open it are checked as that path (`'/p/' + '.env'`).
//!
//! What this static guard cannot do: follow a value through a variable it does not set on the same line, a file a
//! script writes, a pipe into a sender (`cat "$f" | nc host`), `curl -d @-` from stdin, a sender other than the ones
//! listed, or a secret read by a command it does not know. Those reach the output or the network. The known-value
//! redactor (`spidair_guard::Redactor`, `LearnedSecrets`) is the backstop for what a command shows the model; egress
//! is covered only for the listed upload commands.

use super::fs::glob_matches;
use super::split;
use super::split::Stage;
use super::{Check, Cmd, Context, expand_home, is_assign, long, normalize, short, when};
use regex::Regex;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Commands that only look at a file's name or metadata.
const METADATA: [&str; 9] = ["ls", "test", "[", "[[", "stat", "du", "touch", "realpath", "file"];
const SEARCHERS: [&str; 6] = ["grep", "egrep", "fgrep", "rg", "ag", "ack"];
const COUNTERS: [&str; 4] = ["wc", "sha256sum", "md5sum", "true"];
/// Commands whose arguments are the text they print, never files they read.
const PRINTERS: [&str; 3] = ["echo", "printf", "print"];
/// Options whose value is a message, not a path: `git commit -m "..."`.
const MESSAGES: [&str; 3] = ["-m", "--message", "--body"];
/// Commands that take a message with one of them.
const MESSENGERS: [&str; 6] = ["git", "gh", "glab", "hg", "svn", "jj"];
const SECRET_WORDS: [&str; 7] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "AUTH"];
/// Under the home directory; a trailing `/` means everything inside.
const HOME_SECRETS: &str = ".ssh/ .aws/ .config/gcloud/ .kube/config .docker/config.json .config/gh/hosts.yml \
                            .config/spidair/agent/auth.json";
const KEY_PREFIXES: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];
const KEY_EXTENSIONS: [&str; 7] = [".pem", ".p12", ".pfx", ".key", ".keystore", ".jks", ".kdbx"];
const BASENAMES: &str = ".env .npmrc .pypirc .netrc .git-credentials credentials credentials.json";
const TEMPLATES: [&str; 3] = [".env.example", ".env.sample", ".env.template"];
/// Host names and options, no keys: it may be read, not written or sent.
const SSH_CONFIG: &str = ".ssh/config";
/// Commands that only print what they read, unless an option says otherwise (see [`only_reads`]).
const READERS: [&str; 11] = [
    "cat", "head", "tail", "grep", "egrep", "fgrep", "rg", "less", "more", "wc", "sed",
];
/// What a `find` pattern follows.
const FIND_PATTERNS: [&str; 8] = [
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-wholename",
    "-iwholename",
    "-regex",
    "-iregex",
];
/// Commands that pass the names a `find` prints on as text.
const LISTERS: [&str; 5] = ["head", "tail", "sort", "wc", "grep"];
/// The long options of `grep` and `rg` whose value is the next word, written in full.
const SEARCH_VALUES: [&str; 23] = [
    "file",
    "max-count",
    "after-context",
    "before-context",
    "context",
    "directories",
    "devices",
    "label",
    "binary-files",
    "exclude-from",
    "group-separator",
    "glob",
    "iglob",
    "type",
    "type-not",
    "max-depth",
    "ignore-file",
    "replace",
    "encoding",
    "threads",
    "max-columns",
    "max-filesize",
    "sort",
];
/// The files the secret rules evaluated and found to be secret (see [`super::check_noting`]).
pub(super) type Seen = RefCell<Vec<PathBuf>>;

/// The secret file a path names, if it is one: the absolute path, normalized. A word like `--env-file=.env` counts
/// through its value. Any `*.env` file counts (`cloudflare.env`), not only a file called `.env`.
fn secret_file(word: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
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
        let listed = listed || may_be_secret(&name);
        (!raw.is_empty() && (listed || key || env || proc)).then_some(abs)
    };
    one(word).or_else(|| word.split_once('=').and_then(|(_, v)| one(v)))
}

/// Whether the glob `name` names a secret file for sure when one is there: `.env*`, `.en?`, `id_*`. A wider one (`*`) is not
/// judged: the shell leaves out the names with a dot in front.
fn may_be_secret(name: &str) -> bool {
    let glob: Vec<char> = name.chars().collect();
    let names = [".env", ".env.local", ".npmrc", ".pypirc", ".netrc"];
    let hits = |names: &[&str]| {
        names
            .iter()
            .any(|secret| glob_matches(&glob, &secret.chars().collect::<Vec<_>>()))
    };
    // `.g*` is not written with a secret in mind.
    let written = name.find(['*', '?', '[']).is_some_and(|at| at > 2);
    written && (hits(&names) || hits(&KEY_PREFIXES))
}

/// `chmod` and `chown` show nothing, unless they let others read the file.
fn only_changes_who_reads(cmd: &Cmd<'_>) -> bool {
    let mode = cmd.args.iter().find(|a| !a.starts_with('-')).map_or("", String::as_str);
    let private = mode.len() >= 3 && mode.ends_with("00") && mode.chars().all(|c| c.is_ascii_digit());
    let takes = ["go-", "og-", "g-", "o-", "u+", "u-", "u="]
        .iter()
        .any(|who| mode.starts_with(who));
    cmd.head == "chmod" && (private || (takes && !mode.contains(',')))
}

/// [`secret_file`] as a check: true for a secret path, which is noted in `seen` even when the call is then blocked, so the
/// known-value layer learns the file before a later read of it.
fn secret_hit(word: &str, cwd: &Path, home: &Path, seen: &Seen) -> bool {
    secret_file(word, cwd, home).is_some_and(|file| {
        seen.borrow_mut().push(file);
        true
    })
}

/// The `read`, `grep` and `edit` tools on a secret path; `reads`: the tool only reads.
pub(super) fn tool_path(path: &str, cx: &Context, reads: bool, seen: &Seen) -> Check {
    // The file as the tool will open it (`@~/x`, `file:///x%2Eenv`), and the text as a command would name it.
    let opened = spidair_types::path::expand(path, &cx.home);
    if reads && is_ssh_config(&opened.to_string_lossy(), &cx.cwd, &cx.home) {
        return Ok(());
    }
    let hit = secret_hit(&opened.to_string_lossy(), &cx.cwd, &cx.home, seen);
    when(hit || secret_hit(path, &cx.cwd, &cx.home, seen), "secret.file")
}

/// The variables whose value at their use is known for certain (see [`super::fs::certain`]).
pub(super) type Known = BTreeMap<String, String>;
/// The values each variable may have where a command stands, so `F=~/x/cloudflare.env; cat $F` is caught.
pub(super) type Vars = BTreeMap<String, Vec<String>>;
/// Values followed for one variable, and words one word may stand for, at most.
const MAX_VALUES: usize = 16;

/// Notes the simple assignments of a pipeline: `F=~/x/a.env` makes `$F` and `${F}` stand for that value. `surely`: it runs for
/// certain, so the value before is gone. A value that holds a substitution stays as it was written.
pub(super) fn assign(pipe: &[Stage], surely: bool, vars: &mut Vars) {
    for word in pipe.iter().flat_map(|stage| &stage.words) {
        let Some((name, value)) = word
            .split_once('=')
            .filter(|(_, value)| is_assign(word) && value.len() <= 4096)
        else {
            continue;
        };
        let values = vars.entry(name.to_owned()).or_default();
        if surely {
            values.clear();
        }
        if values.len() < MAX_VALUES && values.iter().all(|v| v != value) {
            values.push(value.to_owned());
        }
    }
}

/// Notes what the loops, conditions and functions of a line set: a command in front of the assignment has it the next time.
pub(super) fn assign_in_loops(line: &split::Line, vars: &mut Vars) {
    for (pipe, place) in line.pipelines.iter().zip(&line.places) {
        if place.again {
            assign(pipe, false, vars);
        }
    }
}

/// The words `word` may be, with each value its variables may have.
fn expand_all(word: &str, vars: &Vars) -> Vec<String> {
    let mut known = vec![Known::new()];
    for (name, values) in vars
        .iter()
        .filter(|(name, _)| word.contains('$') && word.contains(name.as_str()))
    {
        let with = |value: &String| {
            let mut all = known.clone();
            for one in &mut all {
                one.insert(name.clone(), value.clone());
            }
            all
        };
        if known.len() * values.len() <= MAX_VALUES {
            known = values.iter().flat_map(with).collect();
        }
    }
    known.iter().map(|known| expand(word, known)).collect()
}

/// The files that a program opens (see [`super::code`]).
pub(super) fn opened(files: &[String], cwd: &Path, home: &Path, seen: &Seen) -> Check {
    when(
        files.iter().any(|file| secret_hit(file, cwd, home, seen)),
        "secret.file",
    )
}

/// `$NAME` and `${NAME}` replaced by the value of a simple assignment on the same command line.
pub(super) fn expand(word: &str, vars: &Known) -> String {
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

fn is_ssh_config(word: &str, cwd: &Path, home: &Path) -> bool {
    secret_file(word, cwd, home).is_some_and(|file| file == home.join(SSH_CONFIG))
}

/// Whether the command only reads the files it names.
fn only_reads(cmd: &Cmd<'_>) -> bool {
    // `sed -i` edits the file, `less -o` writes a log over it. Long options count by any beginning of their name.
    let writes = |a: &String| match cmd.head {
        "sed" => short(&[a], 'i') || a.starts_with("--i"),
        "less" => short(&[a], 'o') || short(&[a], 'O') || a.to_ascii_lowercase().starts_with("--lo"),
        _ => false,
    };
    READERS.contains(&cmd.head) && !cmd.args.iter().any(writes)
}

/// Whether the names a `find` at the start of `pipe` prints are only shown: it runs nothing and writes no file, and what
/// follows it in the pipe passes the names on as text. `line`: the whole command line, for a command that holds it.
pub(super) fn names_are_shown(pipe: &[Stage], line: &split::Line) -> bool {
    let holds = line.places.iter().any(|place| !place.groups.is_empty())
        || line
            .stages()
            .any(|stage| stage.compound || stage.words.iter().any(|word| word == "exec"));
    let shown = |stage: &Stage| stage.outputs.iter().all(|out| out == "/dev/null");
    let lists = |stage: &Stage| {
        // `sort -o` writes the names to a file, and `sort --files0-from=-` reads the files they name.
        let more = |a: &String| short(&[a], 'o') || a.starts_with("--");
        Cmd::of(&stage.words)
            .is_some_and(|cmd| LISTERS.contains(&cmd.head) && !(cmd.head == "sort" && cmd.args.iter().any(more)))
    };
    !holds && pipe.iter().all(shown) && pipe.iter().skip(1).all(lists)
}

/// The arguments of `cmd` that name no file it reads: a pattern, a message, a test filter, the destination a template is
/// copied to. `shown`: see [`names_are_shown`]. `folders`: where the command runs, when known.
pub(super) fn not_files(cmd: &Cmd<'_>, shown: bool, folders: Option<&[PathBuf]>, vars: &Known) -> Vec<usize> {
    let args = cmd.args;
    let all = || args.iter().enumerate();
    match cmd.head {
        head if SEARCHERS.contains(&head) => searched(args, 0, head),
        "git" => {
            let sub = super::git::subcommand(args);
            match args.get(sub).map(String::as_str) {
                Some("grep") => searched(args, sub + 1, "grep"),
                // They read the name only.
                Some("check-ignore") => all().map(|(at, _)| at).collect(),
                Some("rm") if args.iter().any(|a| a == "--cached") => all().map(|(at, _)| at).collect(),
                Some("commit") => all()
                    .skip(sub)
                    .take_while(|&(_, a)| a != "--")
                    .filter(|&(_, a)| message_follows(a))
                    .map(|(at, _)| at + 1)
                    .collect(),
                _ => Vec::new(),
            }
        }
        "jq" => jq_filter(args).into_iter().collect(),
        "cargo" if args.first().is_some_and(|sub| sub == "test" || sub == "nextest") => {
            // A word with no folder and no dot is the name of a test, unless an option before it wants a file.
            let file_next = |a: &str| a.starts_with("--config") || a.ends_with("-path") || a.ends_with("-file");
            all()
                .filter(|&(at, a)| !(a.contains(['.', '/']) || (at > 0 && file_next(&args[at - 1]))))
                .map(|(at, _)| at)
                .collect()
        }
        "find" if shown => {
            let acts = |a: &String| a.starts_with("-exec") || a.starts_with("-ok") || a.starts_with("-f");
            let acts = args.iter().any(|a| acts(a) && a != "-follow" && a != "-false");
            let patterns = args
                .windows(2)
                .enumerate()
                .filter(|(_, pair)| FIND_PATTERNS.contains(&pair[0].as_str()));
            patterns.filter(|_| !acts).map(|(at, _)| at + 1).collect()
        }
        "cp" => template_destination(args, folders, vars).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Whether the word after `arg` is the message of `git commit`: `m` is the first letter of its group that takes a value,
/// and nothing is attached to it (`-am`, not `-aF` or `-Fm`).
fn message_follows(arg: &str) -> bool {
    let letters = arg.strip_prefix('-').filter(|letters| !letters.starts_with('-'));
    letters.is_some_and(|l| {
        l.find(['m', 'F', 'C', 'c', 'S', 't', 'u'])
            .is_some_and(|at| &l[at..] == "m")
    })
}

/// The words of a search from `args[from..]` that name no file: its patterns, and the globs that leave files out. With
/// no `-e` or `-f` the first word that is no option is the pattern; with one, every such word is a file.
fn searched(args: &[String], from: usize, program: &str) -> Vec<usize> {
    let (mut found, mut named, mut operand) = (Vec::new(), false, None);
    let mut i = from;
    while let Some(a) = args.get(i) {
        if a == "--" {
            operand = operand.or(Some(i + 1));
            break;
        }
        let excludes = args.get(i + 1).is_some_and(|glob| glob.starts_with('!'));
        let option = if let Some(long) = a.strip_prefix("--") {
            long_option(long, program, excludes)
        } else if let Some(letters) = a.strip_prefix('-') {
            short_group(letters, program, excludes)
        } else {
            operand = operand.or(Some(i));
            SearchOption::default()
        };
        named |= option.gives_pattern;
        if option.no_file {
            found.push(i);
        }
        if let Some(value_no_file) = option.value {
            i += 1;
            found.extend(value_no_file.then_some(i));
        }
        i += 1;
    }
    found.extend(operand.filter(|_| !named));
    found
}

/// One option word of a search.
#[derive(Default)]
struct SearchOption {
    /// It gives a pattern, or the file of patterns.
    gives_pattern: bool,
    /// The word itself names no file.
    no_file: bool,
    /// The next word is its value: `Some(true)` when that one names no file.
    value: Option<bool>,
}

/// A long option, without its dashes. `excludes`: the next word starts with `!`.
fn long_option(long: &str, program: &str, excludes: bool) -> SearchOption {
    let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
    // GNU takes a long option by any beginning that names only it.
    let regexp = "regexp".starts_with(name);
    let glob = program == "rg" && matches!(name, "glob" | "iglob");
    let leaves_out = matches!(name, "exclude" | "exclude-dir") || glob;
    let takes_next = value.is_none() && (regexp || SEARCH_VALUES.contains(&name));
    SearchOption {
        gives_pattern: regexp || "file".starts_with(name),
        no_file: value.is_some_and(|v| leaves_out && (!glob || v.starts_with('!'))),
        value: takes_next.then_some(regexp || (glob && excludes)),
    }
}

/// A group of short options, without its dash.
fn short_group(letters: &str, program: &str, excludes: bool) -> SearchOption {
    // The letters that take a value: the rest of their group, or the next word, is it.
    let valued = match program {
        "rg" => "efmABCEdgjMrtT",
        "ag" | "ack" => "ABCmgG",
        _ => "efmABCDd",
    };
    let Some(at) = letters.find(|c| valued.contains(c)) else {
        return SearchOption::default();
    };
    let (letter, attached) = letters[at..].split_at(1);
    let no_file = letter == "e" || (program == "rg" && letter == "g" && excludes);
    SearchOption {
        gives_pattern: letter == "e" || letter == "f",
        no_file: false,
        value: attached.is_empty().then_some(no_file),
    }
}

/// The filter of a `jq` call: its first operand, unless the filter comes from a file. A word with `*` may be several
/// files to the shell, so it is kept.
fn jq_filter(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while let Some(a) = args.get(i).map(String::as_str) {
        if a == "--" {
            i += 1;
            break;
        }
        let short_f = a.starts_with('-') && !a.starts_with("--") && a.contains('f');
        if short_f || a == "--from-file" || a == "--run-tests" {
            return None;
        }
        i += match a {
            // The option, a name, and a value or a file: the file is checked.
            "--arg" | "--argjson" | "--slurpfile" | "--rawfile" | "--argfile" => 3,
            "--indent" | "-L" => 2,
            _ if a.starts_with('-') && a.len() > 1 => 1,
            _ => break,
        };
    }
    args.get(i).filter(|filter| !filter.contains('*')).map(|_| i)
}

/// The destination of `cp TEMPLATE ENV-FILE` when nothing is lost by it: the file is not there, or `cp` may not replace
/// it. Only an environment file: a template copied to a new `~/.ssh/authorized_keys` would be a way in.
fn template_destination(args: &[String], folders: Option<&[PathBuf]>, vars: &Known) -> Option<usize> {
    let keeps = |a: &str| a == "-n" || a == "--no-clobber";
    let operands: Vec<(usize, String)> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| !(keeps(a) || matches!(a.as_str(), "-v" | "--verbose" | "-p")))
        .map(|(at, a)| (at, expand(a, vars)))
        .collect();
    let [(_, source), (at, dest)] = &operands[..] else {
        return None;
    };
    // Any other option (`-t DIR`, `--target-directory=DIR`) changes what the words mean.
    if operands.iter().any(|(_, word)| word.starts_with('-')) {
        return None;
    }
    let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    let target = name(dest);
    let env_suffix = Path::new(&target).extension().is_some_and(|e| e == "env");
    let env_file = target == ".env" || target.starts_with(".env.") || env_suffix;
    let free = |dir: &PathBuf| dir.join(dest).symlink_metadata().is_err();
    let known = !dest.contains(['$', '`', '~']) && folders.is_some_and(|folders| folders.iter().all(free));
    let safe = args.iter().any(|a| keeps(a)) || known;
    (env_file && TEMPLATES.contains(&name(source).as_str()) && safe).then_some(*at)
}

/// The words of a stage that can name a file it reads: the targets of `<`, and the arguments, minus those of `skip` (see
/// [`not_files`]) and the value of a message option. A printer of text has no file arguments at all, and a heredoc body is
/// never a word of the stage that started it (the splitter cuts it out).
fn file_words(st: &Stage, cmd: Option<&Cmd<'_>>, skip: &[usize], vars: &Vars) -> Vec<String> {
    let head = cmd.map_or("", |c| c.head);
    let mut out: Vec<String> = st.inputs.iter().flat_map(|w| expand_all(w, vars)).collect();
    if METADATA.contains(&head) || PRINTERS.contains(&head) || cmd.is_some_and(only_changes_who_reads) {
        return out;
    }
    let Some(cmd) = cmd else { return out };
    // The command word itself: `python -c` is checked as the command its quoted code names, and that word is a path
    // there (`.env`), not a program that runs.
    if let Some(word) = super::locate(&st.words).and_then(|found| st.words.get(found.at)) {
        out.extend(expand_all(word, vars));
    }
    let mut it = cmd.args.iter().enumerate();
    while let Some((at, word)) = it.next() {
        // For `sort`, a pager and most others `-m` takes no value: the word after it is a file.
        if MESSAGES.contains(&word.as_str()) && MESSENGERS.contains(&head) {
            it.next();
            continue;
        }
        if !skip.contains(&at) {
            let words = expand_all(word, vars);
            // `git show HEAD:.env` shows the file of that commit.
            let in_commit = words.iter().filter_map(|w| w.split_once(':')).filter(|_| head == "git");
            let in_commit: Vec<String> = in_commit.map(|(_, path)| path.to_owned()).collect();
            out.extend(words.into_iter().chain(in_commit));
        }
    }
    out
}

/// Secret rules for one stage. `base`: (cwd, home); `line`: what the
/// command line brings to each of its stages (`vars`, the simple assignments; `literal`, this stage is a quoted string
/// of interpreter code, a value there and not a command the operator wrote, see [`super::Shell::interpreter`]).
pub(super) fn stage(st: &Stage, cmd: Option<&Cmd<'_>>, base: (&Path, &Path), line: &super::Line<'_>) -> Check {
    let vars = line.vars;
    if let Some(cmd) = cmd {
        sends(st, cmd, vars, base.0, base.1, line.seen)?;
    }
    // A redirection alone and a reader may look at the SSH config.
    let reading = cmd.is_none_or(only_reads);
    let reads = file_words(st, cmd, line.skip, vars)
        .iter()
        .filter(|w| !(reading && is_ssh_config(w, base.0, base.1)))
        .any(|w| secret_hit(w, base.0, base.1, line.seen));
    when(reads, "secret.file")?;
    // A literal in code is a value, not a command: `print('set')` and `print({'env': 1})` print a string and a dict.
    // The environment a one-liner dumps is its own (`os.environ` printed whole, see [`is_dump`]).
    let dump = !line.literal && cmd.is_some_and(is_dump) && !st.hidden && !line.names;
    when(dump, "secret.dump-environment")
}

/// The whole environment: `env`, `printenv`, `set`, `export -p`, `declare -x`, or the code an interpreter one-liner
/// runs printing it (`print(os.environ)`, `console.log(process.env)`). Printing one variable, a dict of the agent's own
/// or the contents of a configuration file is not a dump.
fn is_dump(cmd: &Cmd<'_>) -> bool {
    let a = cmd.args;
    if super::code::language(cmd.head).is_some() {
        return a.iter().any(|code| prints_environment(code));
    }
    let flags = a.iter().all(|x| x.starts_with('-'));
    match cmd.head {
        "printenv" => a.iter().all(|x| x.starts_with('-')),
        "env" => {
            // `-u NAME`, `-C DIR`: the next word is the value.
            let mut words = a.iter();
            let mut runs = false;
            while let Some(word) = words.next() {
                match word.as_str() {
                    "-u" | "--unset" | "-C" | "--chdir" => drop(words.next()),
                    word => runs |= !word.starts_with('-') && !is_assign(word),
                }
            }
            !runs
        }
        "set" => a.is_empty(),
        "export" | "declare" | "typeset" => a.is_empty() || (flags && (short(a, 'p') || short(a, 'x'))),
        "xargs" => super::fs::children(cmd).is_ok_and(|children| children.iter().any(is_dump)),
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

/// Names of services in names of secret variables that do not say so (`DATABASE_URL`, `SENTRY_DSN`).
const SECRET_OWNERS: [&str; 14] = [
    "AWS",
    "AZURE",
    "DATABASE",
    "DSN",
    "GITHUB",
    "GITLAB",
    "OPENAI",
    "ANTHROPIC",
    "STRIPE",
    "SLACK",
    "NPM",
    "CLOUDFLARE",
    "REDIS",
    "POSTGRES",
];

/// A stage that keeps secret values out of a dump: `cut -d= -f1`, `sed 's/=.*//'`, `grep -o '^LC_[A-Z]*'`, `grep -v <secret
/// word>`, `grep <other>`, `wc`.
pub(super) fn names_only(n: &Cmd<'_>) -> bool {
    let a = n.args;
    let pattern = a.iter().find(|x| !x.starts_with('-'));
    let pattern = pattern.map_or(String::new(), |p| p.to_ascii_uppercase());
    let secret = SECRET_WORDS.iter().any(|w| pattern.contains(w));
    let delim = a.iter().any(|x| x == "-d=") || a.windows(2).any(|w| w[0] == "-d" && w[1] == "=");
    match n.head {
        "cut" => delim && a.iter().any(|x| x == "-f1"),
        "sed" => a.iter().any(|x| x.starts_with("s/=.*/")),
        "awk" | "gawk" | "mawk" => {
            let by_equals = a.iter().any(|x| x == "-F=") || a.windows(2).any(|w| w[0] == "-F" && w[1] == "=");
            by_equals && a.last().is_some_and(|x| x.replace(' ', "") == "{print$1}")
        }
        "grep" if short(a, 'v') || long(a, "--invert-match") => secret,
        "grep" if short(a, 'c') || short(a, 'q') => true,
        // The match alone, and the pattern can match no value.
        "grep" if short(a, 'o') && pattern.starts_with('^') && !pattern.contains(['.', '=', '\\']) => true,
        "grep" => !secret && names_harmless(&pattern),
        h => COUNTERS.contains(&h),
    }
}

/// Whether the variables that the search `pattern` finds are harmless: it says a part of a name, and no variable of a service
/// with secrets has it, nor a secret one that is set here.
fn names_harmless(pattern: &str) -> bool {
    let set = std::env::vars_os().map(|(name, _)| name.to_string_lossy().to_ascii_uppercase());
    names_harmless_among(pattern, set)
}

/// Whether the variable `name` may hold a secret: its name says so, or it is one of a service with secrets. A path of such a
/// service (`GITHUB_PATH`, which every GitHub runner has) is none.
fn variable_may_be_secret(name: &str) -> bool {
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    has(&SECRET_WORDS) || (has(&SECRET_OWNERS) && !name.ends_with("_PATH"))
}

/// [`names_harmless`] where the variables `set` are set, in capitals.
fn names_harmless_among(pattern: &str, set: impl Iterator<Item = String>) -> bool {
    let set: Vec<String> = set.filter(|name| variable_may_be_secret(name)).collect();
    let harmless = |name: &str| {
        let of_service = SECRET_OWNERS.iter().any(|w| name.contains(w) || w.contains(name));
        !of_service && !set.iter().any(|secret| secret.contains(name))
    };
    // Each alternative needs a name: `HOME|.` finds everything.
    let alternatives = pattern
        .split('|')
        .map(|one| literals(one).into_iter().max_by_key(String::len));
    alternatives
        .into_iter()
        .all(|name| name.is_some_and(|name| name.len() > 1 && harmless(&name)))
}

/// The parts of names in a regular expression, without its classes (`[A-Z_]*`).
fn literals(regex: &str) -> Vec<String> {
    let mut text = String::new();
    let mut class = false;
    for c in regex.chars() {
        class = (class || c == '[') && c != ']';
        text.push(if class || !(c.is_ascii_alphanumeric() || c == '_') {
            ' '
        } else {
            c
        });
    }
    text.split_whitespace().map(str::to_owned).collect()
}

/// Commands that send a file's bytes over the network. Their file must be a literal path, so the path rules see what
/// leaves: a file named at run time (`@"$f"`, a substitution, a glob) is blocked as `secret.unresolved-upload`, whatever
/// it holds. `curl -d @README.md` and `curl --data-binary @"$HOME/notes.md"` (the home directory is known) pass.
fn sends(st: &Stage, cmd: &Cmd<'_>, vars: &Vars, cwd: &Path, home: &Path, seen: &Seen) -> Check {
    let files: Vec<String> = match cmd.head {
        "curl" => curl_upload_files(cmd.args),
        "wget" => long_values(cmd.args, &["--post-file", "--body-file"]),
        // The input of a netcat is a `<` redirection or stdin; a redirected file is a path the guard reads.
        "nc" | "ncat" | "socat" => st.inputs.clone(),
        // `host:path` is a remote target; then every operand is a file that may be sent.
        "scp" | "rsync" if cmd.args.iter().any(|a| is_remote(a)) => {
            cmd.args.iter().filter(|a| !a.starts_with('-')).cloned().collect()
        }
        _ => return Ok(()),
    };
    for file in files.iter().flat_map(|file| expand_all(file, vars)) {
        let resolved = expand_home(&file, home);
        when(dynamic(&resolved), "secret.unresolved-upload")?;
        when(secret_hit(&resolved, cwd, home, seen), "secret.file")?;
    }
    Ok(())
}

/// Short `curl` options that take a value other than the upload ones (`-d`, `-F`, `-T`), so their value is not read.
const CURL_VALUE_SHORT: &str = "ABbCcEeHKmoPQrtuUwXxYyz";

/// The file names `curl` sends with `-d`/`--data*`/`--json` (`@file`), `-F name=@file` and `-T`/`--upload-file`.
fn curl_upload_files(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        if let Some((name, inline)) = curl_option(arg) {
            let value = inline.map(str::to_owned).or_else(|| it.next().map(str::to_owned));
            out.extend(value.and_then(|v| upload_from(name, &v)));
        }
    }
    out
}

/// The upload option an argument is, as (name, attached value): `--data-binary=@x`, `-d@x`, or `-sd` alone (no value).
fn curl_option(arg: &str) -> Option<(&str, Option<&str>)> {
    if let Some(long) = arg.strip_prefix("--") {
        let (name, inline) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
        let upload = name.starts_with("data") || matches!(name, "json" | "form" | "upload-file");
        return upload.then_some((name, inline));
    }
    let body = arg.strip_prefix('-').filter(|b| !b.is_empty())?;
    let (at, flag) = body
        .char_indices()
        .find(|&(_, c)| "dFT".contains(c) || CURL_VALUE_SHORT.contains(c))?;
    let name = match flag {
        'd' => "data",
        'F' => "form",
        'T' => "upload-file",
        _ => return None,
    };
    let attached = &body[at + flag.len_utf8()..];
    Some((name, (!attached.is_empty()).then_some(attached)))
}

/// The file an upload option sends, from its value: `@file` for data, `name=@file` for a form field, the name itself
/// for `--upload-file`. `--data-urlencode name@file` names the file after the `@`.
fn upload_from(name: &str, value: &str) -> Option<String> {
    if name == "upload-file" {
        Some(value.to_owned())
    } else if name == "form" {
        let (_, file) = value.split_once("=@")?;
        Some(file.split(';').next().unwrap_or(file).to_owned())
    } else if name == "data-urlencode" {
        value.split_once('@').map(|(_, file)| file.to_owned())
    } else {
        value.strip_prefix('@').map(str::to_owned)
    }
}

/// The values of `names` options (`--opt VALUE` or `--opt=VALUE`).
fn long_values(args: &[String], names: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        for name in names {
            if arg == *name {
                out.extend(it.next().map(str::to_owned));
            } else if let Some(value) = arg.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
                out.push(value.to_owned());
            }
        }
    }
    out
}

/// `host:path` (or `user@host:path`): a colon before any slash, after a word that is not a path.
fn is_remote(arg: &str) -> bool {
    arg.split_once(':')
        .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
}

/// A word the shell changes at run time: a variable, a substitution, a glob or a brace list.
fn dynamic(word: &str) -> bool {
    word.contains(['$', '`', '*', '?', '[', '{'])
}

/// Two or more string literals joined with `+` (`'/p/' + '.e' + "nv"`), as Python, JavaScript and Perl write them.
static CONCATENATION: LazyLock<Regex> = LazyLock::new(|| {
    #[expect(clippy::expect_used, reason = "a constant pattern, covered by the tests")]
    Regex::new(r#"(?:'[^'\n]*'|"[^"\n]*")(?:\s*\+\s*(?:'[^'\n]*'|"[^"\n]*"))+"#)
        .expect("concatenation pattern compiles")
});

/// Interpreter code that builds a secret path by joining string literals and then opens or reads it: the joined path
/// is checked as a path (`open('/p/' + '.e' + 'nv')` is `/p/.env`). Code with no literal join is not analysed here.
pub(super) fn built_path(code: &str, cwd: &Path, home: &Path, seen: &Seen) -> Check {
    if !["open", "read"].iter().any(|w| code.contains(w)) {
        return Ok(());
    }
    let hit = CONCATENATION.find_iter(code).any(|m| {
        let joined: String = m
            .as_str()
            .split('+')
            .map(|part| part.trim().trim_matches(['\'', '"']))
            .collect();
        secret_hit(&joined, cwd, home, seen)
    });
    when(hit, "secret.file")
}

#[cfg(test)]
mod tests {
    use super::{MAX_VALUES, Vars, assign, expand_all, literals, may_be_secret, names_harmless_among};
    use crate::command::split;

    /// What a search of the environment may show depends on what is set: the names here are fixed, not this machine's.
    #[test]
    fn a_search_of_the_environment_is_judged_by_the_names_that_are_set() {
        let runner = ["PATH", "GITHUB_PATH", "GITHUB_EVENT_PATH", "HOME", "LANG"];
        let harmless = |pattern: &str, more: &[&str]| {
            let set = runner.iter().chain(more).map(|&name| name.to_owned());
            names_harmless_among(pattern, set)
        };
        assert!(harmless("PATH", &[]), "the paths of a service are no secrets");
        assert!(harmless("^(LANG|LC_ALL)=", &[]));
        assert!(
            !harmless("PATH", &["SIGNING_KEY_PATH"]),
            "a name that says it is a secret"
        );
        assert!(!harmless("PATH", &["GITHUB_TOKEN_PATH"]));
        assert!(harmless("DEPLOY", &[]));
        assert!(!harmless("DEPLOY", &["DEPLOY_TOKEN"]));
        assert!(!harmless("^GIT", &[]), "a part of the name of a service");
        assert!(
            !harmless("HOOK", &["SLACK_WEBHOOK"]),
            "a variable of a service with secrets"
        );
        assert!(!harmless("GITHUB", &[]), "the service itself");
        assert!(!harmless("HOME|.", &[]), "it finds everything");
        assert!(!harmless("", &[]));
        assert!(!harmless("X", &[]), "one letter is no name");
        assert_eq!(literals("^[A-Z_]*FOO[0-9]bar"), ["FOO", "bar"]);
    }

    #[test]
    fn a_glob_is_a_secret_only_when_it_is_written_as_one() {
        for glob in [".env*", ".en?", ".npm*", "id_*", "id_rs[a]"] {
            assert!(may_be_secret(glob), "{glob}");
        }
        for glob in [".e*", ".*", "*", "id_foo*", "notes*", ".env"] {
            assert!(!may_be_secret(glob), "{glob}");
        }
    }

    fn vars(of: &[(&str, usize)]) -> Vars {
        let values = |n: usize| (0..n).map(|v| v.to_string()).collect();
        of.iter().map(|&(name, n)| (name.to_owned(), values(n))).collect()
    }

    /// A word stands for every combination of its variables, up to the limit; past it the last variable stays as written, which
    /// the rules take for a value that is known only at run time.
    #[test]
    fn a_word_stands_for_each_combination_of_its_values_up_to_the_limit() {
        assert_eq!(
            expand_all("$a-$b", &vars(&[("a", 2), ("b", 2)])),
            ["0-0", "1-0", "0-1", "1-1"]
        );
        assert_eq!(expand_all("$a-$b", &vars(&[("a", 4), ("b", 4)])).len(), MAX_VALUES);
        let over = expand_all("$a-$b", &vars(&[("a", 4), ("b", 5)]));
        assert_eq!(over, ["0-$b", "1-$b", "2-$b", "3-$b"]);
        assert_eq!(expand_all("ab", &vars(&[("a", 3)])), ["ab"], "no variable in it");
    }

    #[test]
    fn a_variable_keeps_each_of_its_values_once_up_to_the_limit() {
        let set = |script: &str| {
            let mut vars = Vars::new();
            for pipe in &split::parse(script).unwrap().pipelines {
                assign(pipe, false, &mut vars);
            }
            vars
        };
        assert_eq!(set("a=0; a=1; a=0"), vars(&[("a", 2)]));
        let many = (0..20).map(|v| format!("a={v}")).collect::<Vec<_>>().join("; ");
        assert_eq!(set(&many), vars(&[("a", MAX_VALUES)]));
        assert_eq!(set("ls --a=0"), Vars::new(), "an option");
        assert_eq!(
            set(&format!("a={}", "x".repeat(5000))),
            Vars::new(),
            "too long to follow"
        );
    }
}
