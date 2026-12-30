//! `kill.self-match`: `pkill -f`, `pkill` by name, `killall -r` and `pgrep -f ... | xargs kill` are blocked when the pattern
//! would hit the shell running the command, the harness, or a background job of this session; a bracketed pattern
//! (`[r]sync`) and a plain `kill <pid>` pass. The harness and the jobs are real processes here: this test process and
//! `sleep`-style children it starts and kills by PID.

use serde_json::json;
use spidair_guard::{Context, Verdict, check};

fn cx() -> Context {
    Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child: false,
    }
}

/// The rule and the message of a bash command that is blocked; `None` when it may run.
fn blocked(cmd: &str) -> Option<(&'static str, String)> {
    match check("bash", &json!({ "command": cmd }), &cx()) {
        Verdict::Allow => None,
        Verdict::Block { rule, reason, .. } => Some((rule, reason.into_owned())),
    }
}

fn is_self_match(cmd: &str) -> bool {
    matches!(blocked(cmd), Some(("kill.self-match", _)))
}

#[test]
fn a_pattern_that_matches_the_command_itself_is_blocked() {
    assert!(is_self_match("pkill -f rsync --daemon"));
    assert!(is_self_match("pkill --full 'kgnoise-zz9'"));
    assert!(is_self_match("pkill -fu root kgnoise-zz9"));
    assert!(is_self_match("pgrep -f kgnoise-zz9 | xargs kill"));
    assert!(is_self_match("pgrep -f kgnoise-zz9 | xargs -r kill -9"));
    assert!(is_self_match("killall -r 'kgnoise-zz9.*'"));
    assert!(is_self_match("sudo pkill -f kgnoise-zz9"));
    assert!(is_self_match("bash -c 'pkill -f kgnoise-zz9'"));
    // The message names what would be hit and the fix.
    let (_, msg) = blocked("pkill -f kgnoise-zz9").unwrap();
    assert!(msg.contains("the shell running it would be killed"), "{msg}");
    assert!(msg.contains("pgrep -af PATTERN"), "{msg}");
    assert!(msg.contains("[r]sync"), "{msg}");
}

#[test]
fn a_bracketed_pattern_cannot_match_its_own_text() {
    assert_eq!(blocked("pkill -f '[k]gnoise-zz9'"), None);
    assert_eq!(blocked("pkill -f \"[r]sync --daemon\""), None);
    assert_eq!(blocked("pgrep -f '[k]gnoise-zz9' | xargs kill"), None);
    assert_eq!(blocked("killall -r '[k]gnoise-zz9'"), None);
}

#[test]
fn an_option_does_not_change_the_pattern_or_the_match() {
    // `-u` takes the next word as its value: the pattern is the word after that.
    assert_eq!(blocked("pkill -fu kgnoise-zz9 '^kgnomatch-zz9$'"), None);
    assert!(
        is_self_match("pkill -fx kgnoise-zz9"),
        "-x is a flag: the pattern is still read"
    );
    // Without -f, pkill reads process names only, and `--newest` takes no pattern.
    assert_eq!(blocked("pkill --newest kgnoise-zz9"), None);
    // killall's --quiet takes no value: the pattern is an exact name, and --regexp makes it a regex.
    assert_eq!(blocked("killall --quiet kgnoise-zz9"), None);
    assert!(is_self_match("killall --regexp 'kgnoise-zz9.*'"));
}

/// Finding 13 of the code read.
#[test]
fn a_kill_by_another_way_is_seen() {
    let rule = |cmd: &str| blocked(cmd).map(|(rule, _)| rule);
    for cmd in [
        "pkill -u kgn",
        "killall -u kgn",
        "pkill --euid kgn",
        "pkill --uid=kgn -9",
        "sudo pkill -U 1000",
    ] {
        assert_eq!(rule(cmd), Some("kill.all-processes"), "{cmd}");
    }
    // The value of an option is no pattern, and each name of `killall` is one.
    assert!(is_self_match("pkill --signal KILL -f kgnoise-zz9"));
    assert!(is_self_match("killall -r '^kgnomatch-zz9$' 'kgnoise-zz9'"));
    assert!(is_self_match("kill $(pgrep -f kgnoise-zz9)"));
    assert!(is_self_match("kill -9 `pgrep -f kgnoise-zz9`"));
    assert_eq!(rule("kill $(pgrep -f '[k]gnoise-zz9')"), None);
    assert_eq!(rule("echo $(pgrep -f kgnoise-zz9)"), None);
    assert_eq!(rule("pkill -u kgn '^kgnomatch-zz9$'"), None);
}

#[test]
fn plain_kill_and_unmatched_patterns_pass() {
    assert_eq!(blocked("kill 4242"), None);
    assert_eq!(blocked("kill -9 4242"), None);
    assert_eq!(blocked("pgrep -af kgnoise-zz9"), None, "a listing kills nothing");
    // An anchored pattern does not match the command's own text, and no job or harness has this name.
    assert_eq!(blocked("pkill -f '^kgnomatch-zz9$'"), None);
    assert_eq!(blocked("killall -r '^kgnomatch-zz9$'"), None);
}

/// The harness is this test process: its name is what `pkill` by name would see.
#[cfg(target_os = "linux")]
fn harness_name() -> String {
    std::fs::read_to_string("/proc/self/comm")
        .unwrap_or_default()
        .trim_end()
        .to_string()
}

/// A regex that matches `text` but does not match its own bracketed spelling: the first character in brackets.
#[cfg(target_os = "linux")]
fn bracketed(text: &str) -> String {
    format!("[{}]{}", &text[..1], &text[1..])
}

#[cfg(target_os = "linux")]
#[test]
fn the_harness_is_not_a_target_of_pkill_by_pattern() {
    let pattern = bracketed(&harness_name());
    let (rule, msg) = blocked(&format!("pkill -f '{pattern}'")).expect("the harness must be blocked");
    assert_eq!(rule, "kill.self-match");
    assert!(msg.contains("(harness:"), "{msg}");
    assert!(msg.contains(&format!("PID {}", std::process::id())), "{msg}");
    // A pkill by name does not read the command line, but the harness name still matches.
    assert_eq!(
        blocked(&format!("pkill '{pattern}'")).map(|(r, _)| r),
        Some("kill.self-match")
    );
    assert_eq!(
        blocked(&format!("killall -r '{pattern}'")).map(|(r, _)| r),
        Some("kill.self-match")
    );
    assert_eq!(
        blocked(&format!("pgrep -f '{pattern}' | xargs kill")).map(|(r, _)| r),
        Some("kill.self-match")
    );
}

/// A background job: one `sh` child of this test process, waiting on its stdin, whose command line carries `marker`
/// (as `$0`). One process, so killing it leaves nothing behind.
#[cfg(target_os = "linux")]
struct Job(std::process::Child);

#[cfg(target_os = "linux")]
impl Job {
    fn start(marker: &str) -> Self {
        let spawned = std::process::Command::new("sh")
            .args(["-c", "read line", marker])
            .stdin(std::process::Stdio::piped())
            .spawn();
        match spawned {
            Ok(child) => Self(child),
            Err(err) => panic!("start the job: {err}"),
        }
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Job {
    fn drop(&mut self) {
        // Killed by PID, as the child handle does; the test never runs pkill.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_background_job_of_this_session_is_a_target() {
    let marker = format!(
        "kgjob{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let job = Job::start(&marker);
    let (rule, msg) = blocked(&format!("pkill -f '{}'", bracketed(&marker))).expect("the job must be blocked");
    assert_eq!(rule, "kill.self-match");
    assert!(msg.contains(&format!("PID {}", job.pid())), "{msg}");
    assert!(msg.contains("background job"), "{msg}");
    assert!(msg.contains(&marker), "the message names the job's command line: {msg}");
    // Pkill by name reads process names, and a job's name is `sh`: the job is not its target.
    assert_eq!(blocked(&format!("pkill {}", bracketed(&marker))), None);
}

/// `-f` in a `killall` group sets no full match: the name pattern `sh` is the job's name, not its command line
/// (the job's command line carries the marker, which only the full match would see).
#[cfg(target_os = "linux")]
#[test]
fn a_full_match_letter_in_a_killall_group_is_not_a_full_match() {
    let _job = Job::start("kgnoise-job-zz9");
    assert_eq!(blocked("killall -r -fu root 'kgnoise-job-zz[9]'"), None);
    // The same pattern as a full match of pkill is a hit: the job is named by its command line.
    assert!(is_self_match("pgrep -f 'kgnoise-job-zz[9]' | xargs kill"));
}

/// A `pgrep` pattern is a kill pattern only when its output feeds `xargs kill`; a listing into another command is not.
#[cfg(target_os = "linux")]
#[test]
fn a_pgrep_pattern_is_checked_only_when_it_feeds_xargs_kill() {
    let _job = Job::start("kgnoise-job-zz9");
    assert_eq!(blocked("pgrep -f 'kgnoise-job-zz[9]' | grep kill"), None);
    assert_eq!(blocked("echo kgnoise-job-zz9 | xargs kill"), None);
}
