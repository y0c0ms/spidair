//! The effects the host runs itself (`run_process`), and the once-per-process notes of the effects it does not apply.
//!
//! The module is a crate-level module used by `ext_host`: [`ExtHost::apply`](crate::ext_host::ExtHost::apply) calls
//! [`run_process`] and uses [`Notes`]. The process runner is portable (`std::process`), so it has no platform module.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use spidair_proctree::ProcessTree;

/// The longest the agent waits for one process, whatever the effect asks for.
const MAX_WAIT_MS: u64 = 2000;
/// How long a failed process's stderr is waited for after it exits: a descendant that inherited the pipe must not hold
/// the error back for ever.
const STDERR_DRAIN: Duration = Duration::from_millis(500);
/// How often the child is polled for its exit.
const POLL: Duration = Duration::from_millis(10);

/// Runs `program` with `args` and waits for it, at most `timeout_ms` (and at most [`MAX_WAIT_MS`]); then the child is
/// killed. No shell is involved, stdin is closed, stdout is discarded. The environment is inherited, as the Node
/// `spawn` of the herdr extension did (herdr reads its `HERDR_*` variables from it), plus `env`.
/// `Err` gives the reason: the spawn error, a non-zero exit status with the stderr the process wrote (`exit status 1:
/// <stderr>`), or the timeout.
pub(crate) fn run_process(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    timeout_ms: u64,
) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {program}: {e}"))?;
    // The child's tree: a timeout ends the processes it started too (on Windows `cmd` leaves its `ping` running, which
    // holds the pipes open).
    let mut tree = ProcessTree::assign(Some(child.id()));
    // Read on a thread: the pipe must drain while the child runs, or a chatty child would block on a full pipe. The text
    // comes back on a channel so a descendant holding the pipe cannot make the error wait without limit.
    let stderr = child.stderr.take();
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stderr {
            pipe.read_to_end(&mut bytes).ok();
        }
        let _ = stderr_tx.send(spidair_proctree::output::decode(&bytes));
    });
    let limit = Duration::from_millis(timeout_ms.min(MAX_WAIT_MS));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                tree.release();
                if status.success() {
                    return Ok(());
                }
                let code = status.code().map_or_else(|| status.to_string(), |c| c.to_string());
                let stderr = stderr_rx.recv_timeout(STDERR_DRAIN).unwrap_or_default();
                let stderr = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
                return Err(if stderr.is_empty() {
                    format!("exit status {code}")
                } else {
                    format!("exit status {code}: {stderr}")
                });
            }
            Ok(None) if started.elapsed() < limit => thread::sleep(POLL),
            Ok(None) => {
                end_tree(&mut child, &tree);
                return Err(format!("timed out after {} ms", limit.as_millis()));
            }
            Err(e) => {
                end_tree(&mut child, &tree);
                return Err(format!("cannot wait for {program}: {e}"));
            }
        }
    }
}

/// The `spidair.log` line of a failed `run_process`: the command (program and arguments), then the reason.
pub(crate) fn failure_log_line(extension: &str, program: &str, args: &[String], reason: &str) -> String {
    format!(
        "[ext {extension}] run_process failed: {program} {}: {reason}",
        args.join(" ")
    )
}

/// Kills a child that is still running and reaps it. Errors are ignored: the child may have exited meanwhile.
fn stop(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Ends the child and the descendants it started, including ones in a session of their own (a bash command uses
/// `setsid`): the tree is read while the child still lives, then killed as a tree and as a process group.
fn end_tree(child: &mut std::process::Child, tree: &ProcessTree) {
    #[cfg(unix)]
    {
        let descendants = spidair_proctree::tree_pids(child.id());
        tree.kill();
        spidair_proctree::kill(&descendants);
    }
    #[cfg(not(unix))]
    tree.kill();
    stop(child);
}

/// Notes that are shown once per process: [`Notes::first`] is true the first time a key is seen.
#[derive(Debug, Default)]
pub(crate) struct Notes {
    seen: HashSet<String>,
}

impl Notes {
    /// True the first time `key` is passed; false after that.
    pub(crate) fn first(&mut self, key: &str) -> bool {
        self.seen.insert(key.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext_host::tests::test_log;
    use crate::ext_host::{ExtHost, Output, Queued};
    use serde_json::{Value, json};
    use spidair_agent::{Agent, AgentConfig, ToolHook};
    use spidair_ext::effect::Effect;
    use spidair_types::{AssistantEvent, CancelToken, Model, Result, StreamRequest};
    use std::sync::{Arc, PoisonError};
    use tokio::sync::mpsc;

    /// What the screen was asked to show: the notes, and the status lines as (key, text).
    #[derive(Default)]
    struct Lines {
        notes: Vec<String>,
        statuses: Vec<(String, Option<String>)>,
    }

    impl Output for Lines {
        fn note(&mut self, line: &str) {
            self.notes.push(line.to_owned());
        }

        fn set_status(&mut self, key: &str, text: Option<&str>) {
            self.statuses.push((key.to_owned(), text.map(str::to_owned)));
        }

        fn append_entry(&mut self, _entry_type: &str, _data: Value) -> Result<()> {
            Ok(())
        }
    }

    /// A guard that lets every call through: the effects here do not involve tools.
    struct Allow;

    impl ToolHook for Allow {
        fn before(&self, _tool: &str, _args: &Value) -> std::result::Result<(), String> {
            Ok(())
        }

        fn after(&self, _tool: &str, out: spidair_types::ToolOutput) -> spidair_types::ToolOutput {
            out
        }
    }

    /// A provider that never answers; the effects under test never start a run.
    struct Silent;

    impl spidair_types::Provider for Silent {
        fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            let (_tx, rx) = mpsc::channel(1);
            rx
        }
    }

    fn host() -> ExtHost {
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        ExtHost::new(Arc::new(Allow), &all, Vec::new())
    }

    fn agent() -> Agent {
        Agent::new(AgentConfig::new(Arc::new(Silent), Model::default()))
    }

    fn queue(host: &ExtHost, effects: Vec<Effect>) {
        let mut pending = host.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.extend(effects.into_iter().map(|effect| Queued::Effect {
            extension: "probe".to_owned(),
            effect,
        }));
    }

    fn run(effects: Vec<Effect>) -> Vec<String> {
        run_lines(effects).notes
    }

    fn run_lines(effects: Vec<Effect>) -> Lines {
        let host = host();
        queue(&host, effects);
        let mut out = Lines::default();
        host.apply(&agent(), &mut out);
        out
    }

    fn process(program: &str, args: &[&str], timeout_ms: u64) -> Effect {
        Effect::RunProcess {
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env: BTreeMap::new(),
            timeout_ms,
        }
    }

    /// A program that exits zero: `/bin/true`, or `cmd /C exit 0` on Windows.
    fn exits_zero() -> (String, Vec<String>) {
        #[cfg(unix)]
        return ("/bin/true".to_owned(), Vec::new());
        #[cfg(windows)]
        return ("cmd".to_owned(), vec!["/C".to_owned(), "exit 0".to_owned()]);
    }

    /// A program that exits one: `/bin/false`, or `cmd /C exit 1` on Windows.
    fn exits_one() -> (String, Vec<String>) {
        #[cfg(unix)]
        return ("/bin/false".to_owned(), Vec::new());
        #[cfg(windows)]
        return ("cmd".to_owned(), vec!["/C".to_owned(), "exit 1".to_owned()]);
    }

    /// A program that runs for about ten seconds: `/bin/sleep 10`, or `ping` for ten seconds on Windows (no console is
    /// needed, and Wine ships it).
    fn sleeps() -> (String, Vec<String>) {
        #[cfg(unix)]
        return ("/bin/sleep".to_owned(), vec!["10".to_owned()]);
        #[cfg(windows)]
        return (
            "cmd".to_owned(),
            vec!["/C".to_owned(), "ping -n 11 127.0.0.1 >nul".to_owned()],
        );
    }

    fn process_of((program, args): (String, Vec<String>), timeout_ms: u64) -> Effect {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        process(&program, &args, timeout_ms)
    }

    #[test]
    fn a_process_that_exits_zero_is_ok() {
        let (program, args) = exits_zero();
        assert_eq!(run_process(&program, &args, &BTreeMap::new(), 2000), Ok(()));
    }

    #[test]
    fn a_failing_process_gives_its_status() {
        let (program, args) = exits_one();
        let err = run_process(&program, &args, &BTreeMap::new(), 2000).unwrap_err();
        assert!(err.starts_with("exit status"), "{err}");
    }

    #[test]
    fn a_missing_program_gives_the_spawn_error() {
        let err = run_process("/nonexistent/spidair-no-such-bin", &[], &BTreeMap::new(), 2000).unwrap_err();
        assert!(
            err.starts_with("cannot start /nonexistent/spidair-no-such-bin"),
            "{err}"
        );
    }

    #[test]
    fn a_slow_process_is_killed_at_the_timeout() {
        let started = Instant::now();
        let (program, args) = sleeps();
        let err = run_process(&program, &args, &BTreeMap::new(), 300).unwrap_err();
        assert_eq!(err, "timed out after 300 ms");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[test]
    fn the_wait_is_capped_at_two_seconds_whatever_the_effect_asks() {
        let started = Instant::now();
        let (program, args) = sleeps();
        let err = run_process(&program, &args, &BTreeMap::new(), 60_000).unwrap_err();
        assert_eq!(err, "timed out after 2000 ms");
        // The cap is the message above; the wall time only has to show that the 60 s asked for was not waited. A 3 s bound
        // measured the scheduler under load (a Windows runner took 3.03 s, CI run 48758037235).
        assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    }

    #[test]
    fn notes_are_shown_once_per_key() {
        let mut notes = Notes::default();
        assert!(notes.first("a"));
        assert!(!notes.first("a"));
        assert!(notes.first("b"));
    }

    /// A program that makes the directory `path`, the trace that it ran.
    fn makes_dir(path: &std::path::Path) -> (String, Vec<String>) {
        let path = path.display().to_string();
        #[cfg(unix)]
        return ("mkdir".to_owned(), vec![path]);
        #[cfg(windows)]
        return ("cmd".to_owned(), vec!["/C".to_owned(), "mkdir".to_owned(), path]);
    }

    #[test]
    fn a_run_process_that_runs_is_silent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let marker = dir.path().join("ran");
        let lines: Vec<String> = run(vec![process_of(makes_dir(&marker), 2000)]);
        assert!(lines.is_empty(), "{lines:?}");
        assert!(marker.is_dir(), "the program ran");
    }

    /// Asserts that the log holds the failure line of `program` with `args`, with `reason` after it.
    fn assert_failure_logged(log: &std::path::Path, program: &str, args: &[String], reason: &str) {
        let line = format!(
            "spidair: [ext probe] run_process failed: {program} {}: {reason}",
            args.join(" ")
        );
        let logged = std::fs::read_to_string(log).expect("the log");
        assert!(logged.contains(&line), "{line} in {logged}");
    }

    #[test]
    fn a_failing_run_process_is_logged_and_not_shown() {
        let log = test_log();
        let (program, args) = exits_one();
        let out = run_lines(vec![process_of((program.clone(), args.clone()), 2000)]);
        assert_failure_logged(&log, &program, &args, "exit status 1");
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        assert!(
            out.statuses.is_empty(),
            "no footer status for an optional integration: {:?}",
            out.statuses
        );
    }

    #[test]
    fn a_missing_run_process_program_is_logged_and_not_shown() {
        let log = test_log();
        let out = run_lines(vec![process("/nonexistent/spidair-no-such-bin", &[], 2000)]);
        assert_failure_logged(
            &log,
            "/nonexistent/spidair-no-such-bin",
            &[],
            "cannot start /nonexistent/spidair-no-such-bin",
        );
        assert!(out.notes.is_empty(), "{:?}", out.notes);
        assert!(out.statuses.is_empty(), "{:?}", out.statuses);
    }

    #[test]
    fn the_failure_log_line_has_the_command_then_the_reason() {
        let args = vec!["pane".to_owned(), "report-agent".to_owned(), "w5:p1M".to_owned()];
        assert_eq!(
            failure_log_line("herdr", "/opt/herdr", &args, "exit status 1: pane_not_found"),
            "[ext herdr] run_process failed: /opt/herdr pane report-agent w5:p1M: exit status 1: pane_not_found"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_process_reports_its_stderr_and_status() {
        let args = vec!["-c".to_owned(), "echo boom >&2; exit 3".to_owned()];
        let err = run_process("/bin/sh", &args, &BTreeMap::new(), 2000).unwrap_err();
        assert_eq!(err, "exit status 3: boom");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_gets_the_extra_environment() {
        let args = vec!["-c".to_owned(), "test \"$SPIDAIR_PROBE\" = yes".to_owned()];
        let env = [("SPIDAIR_PROBE".to_owned(), "yes".to_owned())].into();
        assert_eq!(run_process("/bin/sh", &args, &env, 2000), Ok(()));
        assert!(run_process("/bin/sh", &args, &BTreeMap::new(), 2000).is_err());
    }

    #[test]
    fn events_emit_is_dropped_silently() {
        let lines = run(vec![
            Effect::EventsEmit {
                channel: "thinking.guard".to_owned(),
                data: json!({"n": 1}),
            },
            Effect::EventsEmit {
                channel: "thinking.guard".to_owned(),
                data: json!({"n": 2}),
            },
        ]);
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn each_unapplied_kind_is_noted_once_per_process() {
        let issue = || Effect::FileIssue {
            base_url: "https://f.example".to_owned(),
            repo: "o/r".to_owned(),
            token_file: "~/t".to_owned(),
            label: "l".to_owned(),
            label_color: "#000000".to_owned(),
            title: "t".to_owned(),
            body: "b".to_owned(),
            comment: "c".to_owned(),
        };
        let user = || Effect::SendUserMessage {
            text: "hi".to_owned(),
            deliver_as: None,
        };
        let lines = run(vec![issue(), user(), issue(), user(), issue()]);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines.iter().any(|l| l.ends_with("not applied: file_issue")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.ends_with("not applied: send_user_message")),
            "{lines:?}"
        );
    }

    /// A failed child whose background descendant keeps stderr open does not hold the error back: the exit is reported
    /// within the short drain.
    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_stderr_does_not_hold_back_a_failed_exit() {
        let started = Instant::now();
        let args = vec!["-c".to_owned(), "sleep 30 & exit 1".to_owned()];
        let err = run_process("/bin/sh", &args, &BTreeMap::new(), 2000).unwrap_err();
        assert!(err.starts_with("exit status 1"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }

    /// A timeout ends a descendant that started a session of its own (as a bash command does with setsid).
    #[cfg(unix)]
    #[test]
    fn a_timeout_ends_a_descendant_in_its_own_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("pid");
        let script = format!("setsid sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let err = run_process("/bin/sh", &["-c".to_owned(), script], &BTreeMap::new(), 300).unwrap_err();
        assert_eq!(err, "timed out after 300 ms");
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("pid written")
            .trim()
            .parse()
            .expect("pid");
        let deadline = Instant::now() + Duration::from_secs(3);
        while spidair_proctree::pid_alive(pid) && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        let alive = spidair_proctree::pid_alive(pid);
        if alive {
            spidair_proctree::kill(&[pid]);
        }
        assert!(!alive, "the setsid descendant {pid} is gone");
    }
}
