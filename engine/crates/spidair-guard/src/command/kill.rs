//! `kill.self-match`: a `pkill`, a `killall -r` or a `pgrep ... | xargs kill` whose pattern would hit a process that runs
//! now. Three things can be hit: the shell running the command (its command line is the command, so the pattern matches
//! the text the model wrote), the harness that runs the guard, and the background jobs of this session (the harness's
//! descendants). A bracketed pattern (`[r]sync`) does not match its own text, so it passes.

use super::{Blocked, Check, Cmd, strs, when};
use regex::Regex;
#[cfg(target_os = "linux")]
use std::collections::{HashMap, HashSet};

const RULE: &str = "kill.self-match";
/// Most processes named in one message.
const LISTED: usize = 3;
/// Longest command line shown in a message.
const SHOWN: usize = 60;

/// What a kill command matches.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    /// The regex (`killall` without `-r` is the exact name).
    source: String,
    /// Matched against the whole command line (`pkill -f`, `pgrep -f`); otherwise against the process name.
    full: bool,
    /// The pattern is also matched against the command that runs it: `pkill -f`, and `killall -r`.
    typed: bool,
}

/// A process: its id, its name and its command line (arguments joined by spaces).
#[derive(Debug)]
struct Proc {
    pid: u32,
    name: String,
    cmdline: String,
}

/// The pattern of `pkill`, `pgrep` or `killall`, with the options that decide what it matches. `None` for other
/// commands and for a call with no pattern.
fn target(cmd: &Cmd<'_>) -> Option<Target> {
    // Options that take a value (`pkill -u root`, `killall -s HUP`); the rest are flags.
    let (valued, pk) = match cmd.head {
        "pkill" | "pgrep" => ("ugGPstd", true),
        "killall" => ("suyo", false),
        _ => return None,
    };
    let (mut full, mut regex, mut pattern) = (false, false, None);
    let mut words = strs(cmd.args);
    let mut options = true;
    while let Some(w) = words.next() {
        if !options {
            pattern = pattern.or(Some(w));
        } else if w == "--" {
            options = false;
        } else if let Some(long) = w.strip_prefix("--") {
            full |= pk && long == "full";
            regex |= !pk && long == "regexp";
        } else if let Some(letters) = w
            .strip_prefix('-')
            .filter(|l| l.starts_with(|c: char| c.is_ascii_lowercase()))
        {
            // A signal name or number (`-KILL`, `-9`) is not an option of this group.
            if group(letters, pk, valued, &mut full, &mut regex) {
                words.next();
            }
        } else if !w.starts_with('-') {
            pattern = pattern.or(Some(w));
        }
    }
    let pattern = pattern?;
    if pk || regex {
        Some(Target {
            source: pattern.to_string(),
            full,
            typed: full || !pk,
        })
    } else {
        // `killall NAME` matches the name exactly.
        Some(Target {
            source: format!("^{}$", regex::escape(pattern)),
            full: false,
            typed: false,
        })
    }
}

/// Sets the flags of one option group (`-fu root`). True when the group's last letter takes the next word as its value.
fn group(letters: &str, pk: bool, valued: &str, full: &mut bool, regex: &mut bool) -> bool {
    for (i, c) in letters.char_indices() {
        match c {
            'f' if pk => *full = true,
            'r' if !pk => *regex = true,
            c if valued.contains(c) => return i + c.len_utf8() == letters.len(),
            _ => {}
        }
    }
    false
}

/// `pkill` and `killall` (see [`target`]) and the rule for their pattern.
pub(super) fn check(cmd: &Cmd<'_>, typed: &str) -> Check {
    target(cmd).map_or(Ok(()), |t| matches(&t, typed))
}

/// `kill -9 -1`: the process id -1 stands for every process of the user. The first `-1` can also be the signal
/// (`kill -1 PID`).
pub(super) fn everyone(args: &[String]) -> Check {
    let (mut signalled, mut all) = (false, false);
    let mut words = strs(args);
    while let Some(w) = words.next() {
        if w == "--" {
            all |= words.any(|w| w == "-1");
            break;
        }
        // `-s KILL` too: the name after it is no process.
        if !signalled && w.starts_with('-') {
            signalled = true;
        } else {
            all |= w == "-1";
        }
    }
    when(all, "kill.all-processes")
}

/// `pgrep PATTERN | xargs kill`: the pgrep pattern is a kill pattern.
pub(super) fn pipe(cmd: &Cmd<'_>, next: Option<&Cmd<'_>>, typed: &str) -> Check {
    let feeds_kill = next.is_some_and(|n| n.head == "xargs" && strs(n.args).any(|a| a == "kill"));
    match target(cmd) {
        Some(t) if cmd.head == "pgrep" && feeds_kill => matches(&t, typed),
        _ => Ok(()),
    }
}

/// Blocks when the pattern matches the command itself, or a process of this session that the kill would hit.
fn matches(t: &Target, typed: &str) -> Check {
    // An invalid regex makes pkill refuse, so nothing is killed.
    let Ok(re) = Regex::new(&t.source) else { return Ok(()) };
    if t.typed && re.is_match(typed) {
        return Err(Blocked {
            detail: Some("It matches this command line: the shell running it would be killed.".into()),
            ..RULE.into()
        });
    }
    let hits: Vec<Proc> = session(t.full)
        .into_iter()
        .filter(|p| re.is_match(if t.full { &p.cmdline } else { &p.name }))
        .collect();
    if hits.is_empty() {
        return Ok(());
    }
    let me = std::process::id();
    let named: Vec<String> = hits
        .iter()
        .take(LISTED)
        .map(|p| {
            let role = if p.pid == me { "harness" } else { "background job" };
            let shown: String = p.cmdline.chars().take(SHOWN).collect();
            format!("PID {} ({role}: {shown})", p.pid)
        })
        .collect();
    Err(Blocked {
        detail: Some(format!("It would hit {}.", named.join(", "))),
        ..RULE.into()
    })
}

/// The harness (this process), and when `jobs`, its descendants: the background jobs of this session.
#[cfg(target_os = "linux")]
fn session(jobs: bool) -> Vec<Proc> {
    use std::fs;

    let me = std::process::id();
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    // pid -> parent pid, from `/proc/<pid>/stat` (`pid (comm) state ppid ...`; the name may hold spaces and parens).
    let parent: HashMap<u32, u32> = dir
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(e.path().join("stat")).ok()?;
            let owner = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
            Some((pid, owner))
        })
        .collect();
    let mut members = HashSet::from([me]);
    if jobs {
        loop {
            let children: Vec<u32> = parent
                .iter()
                .filter(|(pid, owner)| members.contains(owner) && !members.contains(pid))
                .map(|(pid, _)| *pid)
                .collect();
            if children.is_empty() {
                break;
            }
            members.extend(children);
        }
    }
    members
        .into_iter()
        .map(|pid| {
            let base = format!("/proc/{pid}");
            let name = fs::read_to_string(format!("{base}/comm"))
                .unwrap_or_default()
                .trim_end()
                .to_string();
            let raw = fs::read(format!("{base}/cmdline")).unwrap_or_default();
            let cmdline = raw
                .split(|b| *b == 0)
                .filter(|w| !w.is_empty())
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ");
            Proc { pid, name, cmdline }
        })
        .collect()
}

/// Other systems have no process table to read: only the command itself is checked.
#[cfg(not(target_os = "linux"))]
fn session(_jobs: bool) -> Vec<Proc> {
    Vec::new()
}
