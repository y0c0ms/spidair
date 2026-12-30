//! File system rules: recursive deletes, `find -delete`, `xargs`/`parallel` children, device writes, `rsync --delete`.

use super::split::{DYNAMIC, Line};
use super::{Blocked, Check, Cmd, Shell, Valued, abbreviated, expand_home, is_assign, normalize, secret, short, when};
use std::path::{Component, Path, PathBuf};

const TEMP_ROOTS: [&str; 2] = ["/tmp", "/var/tmp"];
/// Entries of `/dev` that are no disk: the streams, terminals, files in memory, and the sockets of bash (`/dev/tcp/HOST/PORT`).
const SAFE_DEVICES: [&str; 12] = [
    "null", "zero", "full", "stdout", "stderr", "tty", "pts", "ptmx", "shm", "mqueue", "tcp", "udp",
];
/// The names `PowerShell` has for `Remove-Item`.
const PS_REMOVERS: [&str; 7] = ["remove-item", "ri", "rm", "rmdir", "rd", "del", "erase"];
/// The names `cmd` has for its deletes, which take a whole tree with `/s`.
const CMD_REMOVERS: [&str; 4] = ["rd", "rmdir", "del", "erase"];
/// The `PowerShell` commands that erase a disk or a volume.
const PS_FORMATTERS: [&str; 3] = ["format-volume", "clear-disk", "initialize-disk"];
const FORMATTERS: [&str; 4] = ["newfs", "wipefs", "sgdisk", "mkswap"];
/// Stands for the folder `mktemp -d` makes: a new one, so its removal loses nothing.
const MKTEMP: &str = "/tmp/__mktemp__";
/// The most words one brace list may stand for; a longer one is not looked through.
const MAX_BRACES: usize = 64;
const XARGS: Valued = Valued {
    short: "EILPadns",
    long: &[
        "arg-file",
        "delimiter",
        "max-args",
        "max-chars",
        "max-procs",
        "process-slot-var",
    ],
};
const PARALLEL: Valued = Valued {
    short: "CILNPSadjns",
    long: &[
        "arg-file",
        "colsep",
        "delay",
        "delimiter",
        "halt",
        "joblog",
        "jobs",
        "load",
        "max-args",
        "max-procs",
        "memfree",
        "results",
        "retries",
        "sshlogin",
        "timeout",
        "tmpdir",
        "workdir",
    ],
};

/// A `/dev` path other than [`SAFE_DEVICES`] and `/dev/fd/*`. The path is normalized first, so
/// `/./dev/sda` and `//dev/sda` are the device `/dev/sda` and not some other file. Only the entry directly under `/dev`
/// names the device: `/dev/null/x` is not one.
pub(super) fn is_device(t: &str) -> bool {
    // The command's paths are POSIX on every host: read as Windows paths, `//dev/sda` would be a UNC share. So the
    // segments are read as text: empty and `.` ones dropped, `..` taken back.
    if !t.starts_with('/') {
        return false;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in t.split('/') {
        match segment {
            "" | "." => {}
            ".." => drop(segments.pop()),
            other => segments.push(other),
        }
    }
    let [first, rest @ ..] = segments.as_slice() else {
        return false;
    };
    let entry = rest.first().copied().unwrap_or_default();
    *first == "dev" && !SAFE_DEVICES.contains(&entry) && !(entry == "fd" && rest.len() > 1)
}

/// Whether the command is a recursive `rm`.
pub(super) fn rm_recursive(cmd: &Cmd<'_>) -> bool {
    let (opts, _) = cmd.split_opts();
    cmd.head == "rm" && (abbreviated(&opts, "--recursive") || short(&opts, 'r') || short(&opts, 'R'))
}

/// The switches of `robocopy` that delete: `/mir` and `/purge` what only the target has, `/move` and `/mov` the source.
const ROBOCOPY_DELETES: [&str; 4] = ["mir", "purge", "move", "mov"];

fn is_robocopy(word: &str) -> bool {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    name == "robocopy" || name == "robocopy.exe"
}

/// Whether the words hold a `robocopy` that deletes files. `/l` only lists what it would do. Git Bash makes a path of a switch
/// with one slash, so it is written with two there (`//MIR`).
fn robocopy_deletes<'a>(words: impl IntoIterator<Item = &'a str>) -> bool {
    let switches: Vec<String> = words
        .into_iter()
        .skip_while(|word| !is_robocopy(word))
        .filter(|word| word.starts_with('/'))
        .map(|word| word.trim_start_matches('/').to_ascii_lowercase())
        .collect();
    let has = |switch: &str| switches.iter().any(|word| word == switch);
    ROBOCOPY_DELETES.iter().any(|switch| has(switch)) && !has("l")
}

/// `powershell` and `pwsh`: a recursive `Remove-Item` in one statement of the script, or a script given encoded.
pub(super) fn powershell(args: &[String]) -> Check {
    let script = args.join(" ").to_ascii_lowercase();
    let encoded = args.iter().any(|a| {
        let a = a.to_ascii_lowercase();
        a == "-ec" || (a.len() > 1 && "-encodedcommand".starts_with(&a))
    });
    let removes = script.split([';', '\n']).any(|statement| {
        let words: Vec<&str> = statement
            .split(|c: char| c.is_whitespace() || "|&{}()\"'".contains(c))
            .collect();
        let recurse = |w: &&str| {
            let name = w.split(':').next().unwrap_or_default();
            name.len() > 1 && "-recurse".starts_with(name)
        };
        words.iter().any(|w| PS_REMOVERS.contains(w)) && words.iter().any(recurse)
    });
    when(encoded || removes, "rm.powershell-recursive")?;
    let copies = script
        .split([';', '\n', '|', '&'])
        .any(|statement| robocopy_deletes(statement.split(|c: char| c.is_whitespace() || "{}()\"'".contains(c))));
    when(copies, "rm.robocopy-delete")?;
    let formats = script
        .split(|c: char| c.is_whitespace() || ";|&{}()\"'".contains(c))
        .any(|w| PS_FORMATTERS.contains(&w));
    when(formats, "mkfs.device")
}

/// The script of a `cmd` call: what follows its own switches, one of which is `/c`, `/k` or `/r` (`//c` in Git Bash, which
/// makes a path of a single slash). `None` when it starts no script.
pub(super) fn cmd_script(args: &[String]) -> Option<String> {
    let switch = |a: &&String| a.starts_with('/') && a.trim_start_matches('/').chars().nth(1).is_none_or(|c| c == ':');
    let switches = args.iter().take_while(switch).count();
    let runs = args.iter().take(switches).any(|a| {
        let letter = a.trim_start_matches('/');
        ["c", "k", "r"].iter().any(|run| letter.eq_ignore_ascii_case(run))
    });
    runs.then(|| args.get(switches..).unwrap_or_default().join(" "))
}

/// `cmd /c`: a delete with `/s` (`rd /s`, `del /s`), or a `format` of a drive, in one statement of the script. `cmd` drops a
/// caret, reads its switches in any case and also glued to the name (`rd/s/q`).
pub(super) fn cmd_exe(script: &str) -> Check {
    let script = script.replace('^', "").to_ascii_lowercase();
    for statement in script.split(['&', '|', '\n']) {
        let words = statement.split(|c: char| c.is_whitespace() || "()@\"".contains(c));
        when(robocopy_deletes(words), "rm.robocopy-delete")?;
        let mut remover = false;
        let mut format = false;
        for word in statement.split(|c: char| c.is_whitespace() || "()@\"',;=".contains(c)) {
            let mut parts = word.split('/');
            let name = parts.next().unwrap_or_default();
            remover = remover || CMD_REMOVERS.contains(&name);
            format = format || matches!(name, "format" | "format.com");
            when(remover && parts.any(|switch| switch == "s"), "rm.cmd-recursive")?;
            let drive = name.len() == 2 && name.ends_with(':');
            when(format && drive, "mkfs.device")?;
        }
    }
    Ok(())
}

/// Rules for a command that is not a wrapper, shell or child runner.
pub(super) fn check(cmd: &Cmd<'_>, sh: &Shell<'_>, vars: &secret::Known) -> Check {
    let (_, pos) = cmd.split_opts();
    let to_device = pos.iter().any(|t| is_device(t));
    let of_device = cmd.args.iter().any(|a| a.strip_prefix("of=").is_some_and(is_device));
    match cmd.head {
        "rm" => {
            let git_meta = |t: &&str| Path::new(t).components().any(|c| c.as_os_str() == ".git");
            when(pos.iter().any(git_meta), "rm.git-metadata")?;
            let mut blocked = pos
                .iter()
                .filter(|_| rm_recursive(cmd))
                .filter_map(|t| classify(t, sh, vars));
            blocked.next().map_or(Ok(()), Err)
        }
        "dd" => when(of_device, "dd.device-write"),
        "tee" => when(to_device, "redirect.block-device"),
        "cp" => when(pos.last().is_some_and(|t| is_device(t)), "redirect.block-device"),
        h if (h.starts_with("mk") && h.contains("fs")) || FORMATTERS.contains(&h) => when(to_device, "mkfs.device"),
        "shred" => Err("shred.target".into()),
        head if is_robocopy(head) => {
            let words = std::iter::once(head).chain(cmd.args.iter().map(String::as_str));
            when(robocopy_deletes(words), "rm.robocopy-delete")
        }
        _ => Ok(()),
    }
}

/// The rule that blocks a recursive delete of `target`; `None` when everything it stands for is inside cwd or a temp dir.
/// The word is read as the shell will expand it: `vars` (see [`certain`]), brace lists, `~`, and the folders the command
/// may run in.
fn classify(target: &str, sh: &Shell<'_>, vars: &secret::Known) -> Option<Blocked> {
    let target = secret::expand(target, vars);
    let unknown = || Some("rm.recursive-force-dynamic-target".into());
    for written in expand_braces(&target) {
        let word = expand_home(&written, &sh.cx.home);
        // A brace that is left is a placeholder (`xargs -I{}`), a `~` another user's home.
        if word.contains(['$', '`', '{']) || word.starts_with('~') {
            return unknown();
        }
        // Were `mktemp` to fail, `$d/*` would be `/*`.
        let made = written.strip_prefix(MKTEMP).and_then(|rest| rest.strip_prefix('/'));
        if made.is_some_and(|rest| rest.split('/').next().is_none_or(is_glob)) {
            return unknown();
        }
        if Path::new(&word).has_root() {
            if let Some(blocked) = judge(&normalize(Path::new(&word)), sh, false) {
                return Some(blocked);
            }
            continue;
        }
        let Some(bases) = sh.dirs.known() else { return unknown() };
        for base in bases {
            let blocked = judge(&normalize(&base.join(&word)), sh, sh.dirs.is_doubtful(base));
            if blocked.is_some() {
                return blocked;
            }
        }
    }
    None
}

/// The rule that blocks a recursive delete of the resolved path `p`. `doubtful`: it is meant for another folder, and hits
/// this one only when the `cd` before it failed.
fn judge(p: &Path, sh: &Shell<'_>, doubtful: bool) -> Option<Blocked> {
    let name = p.file_name().map(|n| n.to_string_lossy());
    let glob = name.as_deref().is_some_and(is_glob);
    let probe = if glob { p.parent().unwrap_or(p) } else { p };
    if sh.cx.home.starts_with(probe) {
        Some(Blocked {
            target: Some(probe.to_path_buf()),
            ..Blocked::from("rm.recursive-force-root-or-home")
        })
    } else if TEMP_ROOTS.iter().any(|root| {
        let folder = PathBuf::from(spidair_types::path::shell_path(root));
        in_temp(p, Path::new(root), &folder, &sh.cx.home)
    }) {
        None
    } else if sh.cx.cwd == sh.cx.home {
        Some("rm.recursive-force-home-cwd".into())
    } else if p == sh.cx.cwd || (doubtful && name.as_deref() == Some("*") && probe == sh.cx.cwd) {
        Some("rm.recursive-force-cwd-self".into())
    } else if !p.starts_with(&sh.cx.cwd) {
        Some("rm.recursive-force-outside-cwd".into())
    } else {
        // `.*` and `.g*` take the repository with them, and so does a brace list that has it.
        let hits_git = |c: Component<'_>| {
            let part = c.as_os_str().to_string_lossy();
            glob_matches(&part.chars().collect::<Vec<_>>(), &['.', 'g', 'i', 't'])
        };
        p.components().any(hits_git).then(|| "rm.git-metadata".into())
    }
}

/// Whether `p` is something in `folder`, which the shell opens for the temp folder `root`. On Windows the two differ, and the
/// user's `TEMP` can be their home or a folder above it: that is no temp folder.
fn in_temp(p: &Path, root: &Path, folder: &Path, home: &Path) -> bool {
    let own = folder == root || !home.starts_with(folder);
    own && p.starts_with(folder) && p != folder
}

fn is_glob(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

/// Whether the glob `pattern` matches `name`. As in the shell, only a written `.` matches a leading one. A bracket is taken
/// to match any character: when unsure, it matches.
pub(super) fn glob_matches(pattern: &[char], name: &[char]) -> bool {
    if name.first() == Some(&'.') && pattern.first() != Some(&'.') {
        return false;
    }
    glob_rest(pattern, name)
}

fn glob_rest(pattern: &[char], name: &[char]) -> bool {
    match (pattern, name) {
        ([], []) => true,
        (['*', rest @ ..], _) => (0..=name.len()).any(|k| glob_rest(rest, &name[k..])),
        (['[', rest @ ..], [_, tail @ ..]) => {
            let after = rest
                .iter()
                .skip(1)
                .position(|&c| c == ']')
                .map_or(rest.len(), |k| k + 2);
            glob_rest(&rest[after..], tail)
        }
        (['?', rest @ ..], [_, tail @ ..]) => glob_rest(rest, tail),
        ([p, rest @ ..], [c, tail @ ..]) if p == c => glob_rest(rest, tail),
        _ => false,
    }
}

/// The words a brace list stands for: `{a,b}/c` is `a/c` and `b/c`. A range (`{1..3}`) gives its first word: the others
/// differ in letters and digits only. A brace that is no list stays, and so does the whole word when it stands for more than
/// [`MAX_BRACES`]: some of them alone would hide the others.
pub(super) fn expand_braces(whole: &str) -> Vec<String> {
    let (mut done, mut open) = (Vec::new(), vec![whole.to_owned()]);
    while let Some(word) = open.pop() {
        if done.len() + open.len() >= MAX_BRACES {
            return vec![whole.to_owned()];
        }
        match brace_list(&word) {
            Some(words) => open.extend(words),
            None => done.push(word),
        }
    }
    done
}

/// The words of the first brace list or range in `word` that holds no other brace; `None` when there is none. The lists around
/// it are read in the words it gives.
fn brace_list(word: &str) -> Option<Vec<String>> {
    word.match_indices('{').find_map(|(start, _)| {
        let inner = &word[start + 1..];
        let (inside, after) = inner.split_at(inner.find(['{', '}'])?);
        let after = after.strip_prefix('}')?;
        let joined = |part: &str| format!("{}{part}{after}", &word[..start]);
        if inside.contains(',') {
            return Some(inside.split(',').map(joined).collect());
        }
        let (first, _) = inside.split_once("..").filter(|(first, _)| !first.is_empty())?;
        Some(vec![joined(first)])
    })
}

/// The variables whose value a later command surely sees: set once in the whole line, to a text or to a new folder of
/// `mktemp -d`, by a command of its own that no condition, pipe or parenthesis holds, and not used before. A name that
/// stands anywhere else as a word (`for d in`, `read d`) is not certain.
pub(super) fn certain(line: &Line) -> secret::Known {
    let mut vars = secret::Known::new();
    let words: Vec<&String> = line.stages().flat_map(|stage| &stage.words).collect();
    let mut before = 0;
    for (pipe, place) in line.pipelines.iter().zip(&line.places) {
        let count: usize = pipe.iter().map(|stage| stage.words.len()).sum();
        let surely = place.groups.is_empty() && place.surely;
        if let ([stage], true) = (&pipe[..], surely)
            && stage.words.iter().all(|w| is_assign(w))
        {
            // `ARGS=(push --force)` is what `"${ARGS[@]}"` stands for.
            if let ([word], [items]) = (&stage.words[..], &stage.arrays[..])
                && let Some((name, _)) = word.split_once('=')
                && is_named_once(name, &words)
            {
                vars.insert(format!("{name}[@]"), items.join(" "));
            }
            let assigned = stage.words.iter().filter_map(|w| w.split_once('='));
            let certain = assigned.filter(|(name, _)| is_named_once(name, &words) && !is_used(name, &words[..before]));
            vars.extend(certain.map(|(name, value)| (name.to_owned(), known_value(value, &stage.subs).to_owned())));
        }
        before += count;
    }
    vars
}

/// The value of an assignment whose command has the substitutions `subs`: the folder of a `mktemp -d` has a name to go by.
fn known_value<'a>(value: &'a str, subs: &[Line]) -> &'a str {
    match subs {
        [sub] if value == DYNAMIC && makes_temp_dir(sub) => MKTEMP,
        _ => value,
    }
}

/// Whether the variable `name` is a word, or assigned, exactly once.
fn is_named_once(name: &str, words: &[&String]) -> bool {
    let names = |w: &&&String| {
        let rest = w.strip_prefix(name);
        rest.is_some_and(|r| r.is_empty() || r.starts_with(['=', '+', '[']))
    };
    words.iter().filter(names).count() == 1
}

/// Whether a word reads the variable `name`.
fn is_used(name: &str, words: &[&String]) -> bool {
    let (plain, braced) = (format!("${name}"), format!("${{{name}"));
    words.iter().any(|w| w.contains(&plain) || w.contains(&braced))
}

/// Whether a substitution is one `mktemp` that makes a folder.
fn makes_temp_dir(sub: &Line) -> bool {
    let [pipe] = &sub.pipelines[..] else { return false };
    let [stage] = &pipe[..] else { return false };
    let folder = |w: &String| w == "--directory" || (w.starts_with('-') && !w.starts_with("--") && w.contains('d'));
    stage.subs.is_empty() && stage.words.first().is_some_and(|w| w == "mktemp") && stage.words.iter().any(folder)
}

/// The command line `parallel 'rm -rf {}' ::: a b` runs through a shell, when its command is written as one word.
pub(super) fn parallel_script(cmd: &Cmd<'_>) -> Option<String> {
    let words = match cmd.head {
        "parallel" => children_words(cmd.args),
        _ => return None,
    };
    let script = words.first().is_some_and(|word| word.contains(char::is_whitespace));
    script.then(|| words.join(" ").replace("{}", DYNAMIC))
}

/// The command of a `parallel` call: the words after its options and before its `:::` lists.
fn children_words(args: &[String]) -> &[String] {
    let end = args.iter().position(|a| a.starts_with(":::")).unwrap_or(args.len());
    skip_opts(&args[..end], PARALLEL)
}

/// The child commands of `xargs`, `parallel`, or of each `find -exec`; blocks a recursive `rm` in any of them, and
/// `find -delete`.
pub(super) fn children<'a>(cmd: &Cmd<'a>) -> Result<Vec<Cmd<'a>>, Blocked> {
    let args = cmd.args;
    let (rule, runs): (&str, Vec<&'a [String]>) = match cmd.head {
        "find" => {
            let deletes = |a: &String| a == "-delete" || expand_braces(a).iter().any(|word| word == "-delete");
            when(args.iter().any(deletes), "find.delete")?;
            let exec = ["-exec", "-execdir", "-ok", "-okdir"];
            let mut runs = Vec::new();
            let mut from = 0;
            while let Some(found) = args[from..].iter().position(|a| exec.contains(&a.as_str())) {
                let at = from + found;
                let end = args[at..].iter().position(|a| a == ";" || a == "+").map(|k| at + k);
                runs.push(&args[at + 1..end.unwrap_or(args.len())]);
                let Some(end) = end else { break };
                from = end + 1;
            }
            ("find.exec-rm-recursive-force", runs)
        }
        "parallel" => ("parallel.rm-recursive-force-dynamic", vec![children_words(args)]),
        _ => {
            let words = skip_opts(args, XARGS);
            ("xargs.rm-recursive-force-dynamic", vec![words])
        }
    };
    let mut children = Vec::new();
    for words in runs {
        if let Some(child) = Cmd::of(words) {
            when(rm_recursive(&child), rule)?;
            children.push(child);
        }
    }
    Ok(children)
}

/// The words after the leading options (a `-` alone is one: `env - CMD` is `env -i CMD`).
pub(super) fn skip_opts(args: &[String], valued: Valued) -> &[String] {
    let mut i = 0;
    while let Some(a) = args.get(i).filter(|a| a.starts_with('-')) {
        i += 1;
        if a == "--" {
            break;
        }
        i += usize::from(valued.read(a).2);
    }
    args.get(i..).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temp_folder_that_holds_the_home_is_none() {
        let (tmp, home) = (Path::new("/tmp"), Path::new("/c/Users/u"));
        let elsewhere = Path::new("/c/Users/u/Temp");
        for (p, folder, want) in [
            ("/tmp/x", tmp, true),
            ("/tmp", tmp, false),
            ("/etc", tmp, false),
            ("/c/Users/u/Temp/x", elsewhere, true),
            ("/c/Users/u/Temp", elsewhere, false),
            ("/c/Users/u/x", elsewhere, false),
            ("/c/Users/u/x", home, false),
            ("/c/work", Path::new("/c"), false),
        ] {
            assert_eq!(
                in_temp(Path::new(p), tmp, folder, home),
                want,
                "{p} in {}",
                folder.display()
            );
        }
        // The folder of that name itself is one wherever the home is.
        assert!(in_temp(Path::new("/tmp/x"), tmp, tmp, Path::new("/tmp/home")));
    }
}
